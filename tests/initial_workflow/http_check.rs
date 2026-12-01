use super::{DOCS, TestProject, Value, check_output, fs, layer, run};
use serde_json::json;
use std::{
    io::{self, Read},
    os::fd::AsRawFd,
    process::{Child, ChildStdout, Command, Stdio},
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
        let mut command = Command::new("python3");
        command
            .arg(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/tests/fixtures/mcp_http_server.py"
            ))
            .arg(mode)
            .arg(folder.path().join("methods"));
        Self::launch(&mut command, folder, Duration::from_secs(10))
            .unwrap_or_else(|error| panic!("HTTP fixture ({mode}): {error}"))
    }

    fn launch(
        command: &mut Command,
        folder: tempfile::TempDir,
        timeout: Duration,
    ) -> Result<Self, String> {
        let mut server = Self {
            child: command
                .stdout(Stdio::piped())
                .spawn()
                .map_err(|e| format!("cannot spawn: {e}"))?,
            folder,
            url: String::new(),
        };
        let stdout = server.child.stdout.take().expect("piped fixture stdout");
        let line = read_ready(stdout, timeout)
            .map_err(|e| format!("cannot read ready notification: {e}"))?;
        let url = line.trim();
        if !line.ends_with('\n')
            || !(url.starts_with("http://127.0.0.1:") || url.starts_with("https://127.0.0.1:"))
        {
            let status = server
                .child
                .try_wait()
                .map_err(|e| format!("cannot inspect child: {e}"))?;
            return Err(match status {
                Some(status) => {
                    format!("fixture exited before sending a valid ready notification ({status})")
                }
                None => {
                    "fixture returned no valid ready notification; see its standard error".into()
                }
            });
        }
        server.url = url.to_owned();
        Ok(server)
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

fn read_ready(mut stdout: ChildStdout, timeout: Duration) -> io::Result<String> {
    let started = Instant::now();
    let mut bytes = Vec::new();
    let mut buffer = [0; 256];
    let mut fd = libc::pollfd {
        fd: stdout.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    while bytes.len() < 4096 {
        let remaining = timeout.saturating_sub(started.elapsed());
        if remaining.is_zero() {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                format!("no ready notification within {timeout:?}"),
            ));
        }
        let millis = remaining.as_millis().clamp(1, i32::MAX as u128) as i32;
        // This pipe has one reader. POSIX read returns available bytes or EOF
        // as soon as poll signals it, even when there is no newline yet.
        match unsafe { libc::poll(&mut fd, 1, millis) } {
            0 => continue,
            -1 => {
                let error = io::Error::last_os_error();
                if error.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(error);
            }
            _ => (),
        }
        let n = stdout.read(&mut buffer)?;
        if let Some(end) = buffer[..n].iter().position(|b| *b == b'\n') {
            bytes.extend_from_slice(&buffer[..=end]);
            break;
        }
        if n == 0 {
            break;
        }
        bytes.extend_from_slice(&buffer[..n]);
    }
    String::from_utf8(bytes).map_err(|_| io::Error::other("ready notification is not UTF-8"))
}

#[test]
fn fixture_startup_has_a_deadline_and_reports_early_exit() {
    for (script, timeout, expected) in [
        (
            "import time; print('partial', end='', flush=True); time.sleep(60)",
            Duration::from_millis(100),
            "no ready notification",
        ),
        (
            "raise SystemExit(23)",
            Duration::from_secs(3),
            "ready notification",
        ),
        (
            "import socket\nfirst = socket.socket()\nfirst.bind(('127.0.0.1', 0))\nsecond = socket.socket()\nsecond.bind(first.getsockname())",
            Duration::from_secs(3),
            "ready notification",
        ),
    ] {
        let start = Instant::now();
        let mut command = Command::new("python3");
        let outcome = Server::launch(
            command.args(["-c", script]),
            tempfile::tempdir().unwrap(),
            timeout,
        );
        let Err(error) = outcome else {
            panic!("unexpected ready notification")
        };
        assert!(error.contains(expected), "{error}");
        assert!(start.elapsed() < Duration::from_secs(4));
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
