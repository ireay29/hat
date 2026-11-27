use super::{DOCS, TestProject, Value, check_output, fs, layer, run};
use serde_json::json;
use std::{
    io::{BufRead, BufReader},
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};

struct Server {
    child: Child,
    folder: tempfile::TempDir,
    url: String,
}

impl Server {
    fn start(mode: &str) -> Self {
        let folder = tempfile::tempdir().unwrap();
        let mut child = Command::new("python3")
            .arg(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/tests/fixtures/mcp_http_server.py"
            ))
            .arg(mode)
            .arg(folder.path().join("methods"))
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut line = String::new();
        BufReader::new(child.stdout.take().unwrap())
            .read_line(&mut line)
            .unwrap();
        assert!(
            line.starts_with("http://127.0.0.1:") || line.starts_with("https://127.0.0.1:"),
            "loopback fixture failed to start"
        );
        Self {
            child,
            folder,
            url: line.trim().to_owned(),
        }
    }

    fn methods(&self) -> String {
        fs::read_to_string(self.folder.path().join("methods")).unwrap_or_default()
    }

    fn project(&self) -> TestProject {
        let p = TestProject::new().unwrap();
        fs::write(
            p.hat_dir
                .with_file_name("docs")
                .join("mcp/internal-docs.yaml"),
            format!("transport: http\nurl: {}\n", self.url),
        )
        .unwrap();
        run(&p, &["install", DOCS], 0);
        layer(&p, &["use", "docs"], 0);
        p
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn mcp(p: &TestProject, args: &[&str]) -> Command {
    let mut command = p.command();
    command
        .env("NO_PROXY", "127.0.0.1")
        .env("no_proxy", "127.0.0.1")
        .arg("mcp")
        .args(args)
        .args(["--project", "hp-site", "--json"]);
    command
}

fn result(command: &mut Command, code: i32) -> Value {
    let output = command.output().unwrap();
    for bytes in [&output.stdout, &output.stderr] {
        let text = String::from_utf8_lossy(bytes);
        assert!(
            !text.contains("private-test-session") && !text.contains("private-test-error-detail")
        );
    }
    check_output(output, code)
}

#[test]
fn http_check_negotiates_pages_and_session_lifecycle_once_for_both_apps() {
    for (mode, expected) in [
        (
            "json",
            "initialize notifications/initialized tools/list tools/list close",
        ),
        (
            "stateless",
            "initialize notifications/initialized tools/list tools/list",
        ),
        (
            "sse",
            "initialize notifications/initialized tools/list reply tools/list close",
        ),
        (
            "resume",
            "initialize notifications/initialized tools/list resume tools/list close",
        ),
        (
            "expire",
            "initialize notifications/initialized tools/list initialize notifications/initialized tools/list tools/list close",
        ),
    ] {
        let server = Server::start(mode);
        let p = server.project();
        layer(&p, &["doctor"], 0);
        layer(&p, &["clean"], 0);
        layer(&p, &["sync"], 0);
        assert!(result(&mut mcp(&p, &["list"]), 0)["servers"][0]["last_check"].is_null());
        assert_eq!(server.methods(), "");
        let checked = result(&mut mcp(&p, &["check", "internal-docs"]), 0);
        let rows = checked["servers"].as_array().unwrap();
        assert_eq!(rows.len(), 2);
        for row in rows {
            let check = &row["last_check"];
            assert_eq!(check["outcome"], "success");
            assert_eq!(check["authentication"], "tool_list_accessible");
            assert_eq!(check["stale"], false);
            assert_eq!(
                check["tools"],
                json!([
                    "lookup",
                    if mode == "stateless" {
                        "lookup"
                    } else {
                        "[redacted]"
                    }
                ])
            );
        }
        assert_eq!(
            result(&mut mcp(&p, &["list"]), 0)["servers"],
            checked["servers"]
        );
        let changed = result(mcp(&p, &["list"]).env("NO_PROXY", "*"), 0);
        assert_eq!(changed["servers"][0]["last_check"]["stale"], true);
        layer(&p, &["off", "docs"], 0);
        assert_eq!(
            server.methods().lines().collect::<Vec<_>>().join(" "),
            expected,
            "{mode}"
        );
    }
}

#[test]
fn http_check_records_failures_under_the_requested_runtime_only() {
    for (mode, outcome, auth) in [
        (
            "unauthorized",
            "authentication_required",
            "authentication_required",
        ),
        ("forbidden", "access_denied", "access_denied"),
        ("redirect", "redirect_refused", "not_established"),
        ("wrong-id", "protocol_error", "not_established"),
        ("untrusted-tls", "connection_failed", "not_established"),
        ("oversized", "response_too_large", "not_established"),
    ] {
        let server = Server::start(mode);
        let p = server.project();
        let checked = result(
            &mut mcp(&p, &["check", "internal-docs", "--runtime", "codex"]),
            8,
        );
        let record = &checked["servers"][0]["last_check"];
        assert_eq!(record["outcome"], outcome, "{mode}");
        assert_eq!(record["authentication"], auth);
        assert_eq!(record["tools"], json!([]));
        let rows = result(&mut mcp(&p, &["list"]), 0);
        assert!(rows["servers"][0]["last_check"].is_null());
        assert_eq!(&rows["servers"][1]["last_check"], record);
        if mode == "untrusted-tls" {
            assert_eq!(server.methods(), "");
        }
        if mode == "redirect" || mode == "unauthorized" {
            assert_eq!(server.methods(), "initialize\n");
        }
    }
}

#[test]
fn http_check_enforces_a_single_deadline_and_persists_interruption() {
    let server = Server::start("stalled");
    let p = server.project();
    let check = mcp(&p, &["check", "internal-docs"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(8);
    while !server.methods().contains("tools/list") && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(server.methods().contains("tools/list"));
    assert_eq!(unsafe { libc::kill(check.id() as i32, libc::SIGINT) }, 0);
    let stopped = check_output(check.wait_with_output().unwrap(), 8);
    assert_eq!(stopped["servers"][0]["last_check"]["outcome"], "cancelled");
    let server = Server::start("slow-pages");
    let p = server.project();
    let timed = result(&mut mcp(&p, &["check", "internal-docs"]), 8);
    assert_eq!(timed["servers"][0]["last_check"]["outcome"], "timeout");
    assert_eq!(
        server
            .methods()
            .lines()
            .filter(|m| *m == "tools/list")
            .count(),
        2
    );
    assert_eq!(
        result(&mut mcp(&p, &["list"]), 0)["servers"],
        timed["servers"]
    );
}
