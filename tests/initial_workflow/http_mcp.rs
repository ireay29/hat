use super::{
    DOCS, JSON_CONFIG, TOML_CONFIG, TestProject, Value, count, diagnostic, edit_mcp_configs, fs,
    layer, mcp_configs, rollback, run,
};
use serde_json::json;
use std::path::PathBuf;

const URL: &str = "https://docs.example.com:8443/mcp?workspace=team%20docs";

fn definition(p: &TestProject) -> PathBuf {
    p.hat_dir
        .with_file_name("docs")
        .join("mcp/internal-docs.yaml")
}

fn install_http(p: &TestProject) {
    fs::write(definition(p), format!("transport: http\nurl: {URL}\n")).unwrap();
    run(p, &["check", DOCS], 0);
    run(p, &["install", DOCS], 0);
}

#[test]
fn http_mcp_use_list_off_and_rollback_preserve_other_entries() {
    let p = TestProject::new().unwrap();
    mcp_configs(&p);
    install_http(&p);
    fs::remove_file(definition(&p)).unwrap();
    let before = p.snapshot().unwrap();
    let preview = layer(&p, &["use", "docs", "--dry-run"], 0);
    for file in preview["files"].as_array().unwrap() {
        assert_eq!(
            file["servers"],
            json!([{"name":"internal-docs","action":"add"}])
        );
    }
    assert_eq!(p.snapshot().unwrap(), before);
    layer(&p, &["use", "docs"], 0);
    let claude: Value =
        serde_json::from_slice(&fs::read(p.project_dir.join(JSON_CONFIG)).unwrap()).unwrap();
    assert_eq!(
        claude["mcpServers"]["internal-docs"],
        json!({"type":"http","url":URL})
    );
    let codex: toml::Table =
        toml::from_str(&fs::read_to_string(p.project_dir.join(TOML_CONFIG)).unwrap()).unwrap();
    assert_eq!(
        serde_json::to_value(&codex["mcp_servers"]["internal-docs"]).unwrap(),
        json!({"url":URL})
    );
    layer(&p, &["doctor"], 0);
    assert_eq!(count(&p, "mcp_checks"), 0);
    let list = diagnostic(&p, &["list"], "unused-private-token", 0);
    let rows = list["servers"].as_array().unwrap();
    assert_eq!(rows.len(), 2);
    assert!(
        rows.iter()
            .all(|s| s["placement"] == "applied" && s["last_check"].is_null())
    );
    edit_mcp_configs(&p, "old", "team-edit");
    let worn = p.snapshot().unwrap();
    layer(&p, &["off", "docs"], 0);
    for path in [JSON_CONFIG, TOML_CONFIG] {
        let text = fs::read_to_string(p.project_dir.join(path)).unwrap();
        assert!(text.contains("team-edit") && !text.contains("internal-docs"));
    }
    rollback(&p, 0);
    assert_eq!(p.snapshot().unwrap(), worn);
}

#[test]
fn http_mcp_conflicts_in_either_app_block_all_changes() {
    for path in [JSON_CONFIG, TOML_CONFIG] {
        let p = TestProject::new().unwrap();
        install_http(&p);
        mcp_configs(&p);
        let config = p.project_dir.join(path);
        let entry = match path {
            JSON_CONFIG => {
                json!({"mcpServers":{"internal-docs":{"type":"http","url":URL}}}).to_string()
            }
            _ => format!("[mcp_servers.internal-docs]\nurl = '{URL}'\n"),
        };
        fs::write(&config, entry).unwrap();
        let before = p.snapshot().unwrap();
        layer(&p, &["use", "docs"], 3);
        assert_eq!(p.snapshot().unwrap(), before);
        assert_eq!(count(&p, "history"), 0);
        fs::remove_file(&config).unwrap();
        layer(&p, &["fusion", "docs"], 0);
        let managed = fs::read_to_string(&config).unwrap();
        fs::write(&config, managed.replace("8443", "443")).unwrap();
        let edited = p.snapshot().unwrap();
        layer(&p, &["off", "docs"], 3);
        assert_eq!(p.snapshot().unwrap(), edited);
        assert_eq!(count(&p, "history"), 1);
    }
}

#[test]
fn http_mcp_rejects_invalid_urls_and_mixed_transports_during_registration() {
    let p = TestProject::new().unwrap();
    let asset = definition(&p);
    for invalid in [
        "transport: http",
        "transport: http\nurl: /private-marker",
        "transport: http\nurl: ftp://example.org/private-marker",
        "transport: http\nurl: https:///private-marker",
        "transport: http\nurl: 'https://example.org/private marker'",
        "transport: http\nurl: 'https://example.org/${PRIVATE_TOKEN}'",
        "transport: http\nurl: https://example.org:99999/private-marker",
        "transport: http\nurl: https://user:private-marker@example.org",
        "transport: http\nurl: https://example.org/mcp#private-marker",
        "transport: http\nurl: https://example.org/mcp\nargs: []",
        "transport: http\nurl: https://example.org/mcp\ncommand: private-marker",
        "transport: http\nurl: https://example.org/mcp\nenv_vars: []",
        "transport: http\nurl: https://example.org/mcp\nheaders: {Authorization: private-marker}",
        "transport: stdio\ncommand: true\nurl: https://example.org/private-marker",
        "transport: http\nurl: https://example.org/mcp\nurl: https://example.org/private-marker",
    ] {
        fs::write(&asset, invalid).unwrap();
        for cmd in ["check", "install"] {
            let result = run(&p, &[cmd, DOCS], 2);
            assert!(!result.to_string().contains("private-marker"));
        }
    }
    for url in ["http://127.0.0.1:8080/mcp", "http://[::1]:3000/mcp"] {
        fs::write(
            &asset,
            format!("name: local\ntransport: http\nurl: '{url}'\n"),
        )
        .unwrap();
        run(&p, &["check", DOCS], 0);
    }
    assert_eq!(p.snapshot().unwrap(), p.initial);
}

#[test]
fn switching_from_stdio_to_http_marks_previous_checks_stale() {
    let p = super::diagnostic_project("ok");
    let token = "unused-private-token";
    let check = diagnostic(&p, &["check", "internal-docs"], token, 0);
    let original = p.snapshot().unwrap();
    let manifest = p.hat_dir.with_file_name("docs").join("hat.yaml");
    fs::write(
        &manifest,
        fs::read_to_string(&manifest)
            .unwrap()
            .replace("1.0.0", "2.0.0"),
    )
    .unwrap();
    install_http(&p);
    layer(&p, &["use", "docs@2.0.0"], 0);
    let list = diagnostic(&p, &["list"], token, 0);
    for row in list["servers"].as_array().unwrap() {
        assert_eq!(row["placement"], "applied");
        assert_eq!(row["last_check"]["stale"], true);
    }
    for path in [JSON_CONFIG, TOML_CONFIG] {
        let text = fs::read_to_string(p.project_dir.join(path)).unwrap();
        assert!(text.contains(URL) && !text.contains("command") && !text.contains("DOCS_TOKEN"));
    }
    rollback(&p, 0);
    assert_eq!(p.snapshot().unwrap(), original);
    assert_eq!(
        diagnostic(&p, &["list"], token, 0)["servers"],
        check["servers"]
    );
}

#[test]
fn http_mcp_shared_selection_restores_only_the_selected_runtime() {
    let sender = TestProject::new().unwrap();
    install_http(&sender);
    layer(&sender, &["use", "docs", "--runtime", "codex"], 0);
    let export = tempfile::tempdir().unwrap();
    let path = export.path().join("share.json");
    let share = path.to_str().unwrap();
    layer(&sender, &["export", "--output", share], 0);
    let text = fs::read_to_string(&path).unwrap();
    assert!(!text.contains(URL));
    assert_eq!(
        serde_json::from_str::<Value>(&text).unwrap()["environment_variables"],
        json!([])
    );

    let receiver = TestProject::new().unwrap();
    install_http(&receiver);
    fs::remove_file(definition(&receiver)).unwrap();
    layer(&receiver, &["sync", "--from", share], 0);
    let worn = receiver.snapshot().unwrap();
    assert_eq!(worn, sender.snapshot().unwrap());
    assert!(!receiver.project_dir.join(JSON_CONFIG).exists());
    layer(&receiver, &["clean"], 0);
    assert_eq!(receiver.snapshot().unwrap(), receiver.initial);
    layer(&receiver, &["sync"], 0);
    assert_eq!(receiver.snapshot().unwrap(), worn);
}
