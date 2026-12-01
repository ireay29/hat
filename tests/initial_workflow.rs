#[path = "initial_workflow/asset_selection.rs"]
mod asset_selection;
#[path = "initial_workflow/authoring.rs"]
mod authoring;
#[path = "initial_workflow/catalog_resilience.rs"]
mod catalog_resilience;
#[cfg(target_os = "macos")]
#[path = "initial_workflow/destination_conflicts.rs"]
mod destination_conflicts;
#[path = "initial_workflow/http_check.rs"]
mod http_check;
#[path = "initial_workflow/http_mcp.rs"]
mod http_mcp;
#[path = "initial_workflow/robustness.rs"]
mod robustness;
#[path = "initial_workflow/runtime_validation.rs"]
mod runtime_validation;
mod support;

use std::{fs, io, path::Path};

use hat::core::Runtime;
use support::TestProject;

#[test]
fn help_starts_the_built_cli_with_an_isolated_project() -> io::Result<()> {
    let fixture = TestProject::new()?;
    let output = fixture.command().arg("--help").output()?;

    assert!(output.status.success(), "{output:?}");
    assert!(String::from_utf8_lossy(&output.stdout).contains("Usage: hat"));
    assert!(output.stderr.is_empty());
    assert!(fs::read_dir(&fixture.data_dir)?.next().is_none());
    assert_eq!(fixture.snapshot()?, fixture.initial);
    Ok(())
}

#[test]
fn unknown_command_reports_the_unrecognized_name() -> io::Result<()> {
    let fixture = TestProject::new()?;
    let output = fixture
        .command()
        .args(["unknown-command", "argument"])
        .output()?;

    assert_eq!(output.status.code(), Some(2));
    assert!(output.stdout.is_empty());
    assert!(String::from_utf8_lossy(&output.stderr).contains("\"unknown-command\""));
    Ok(())
}

#[test]
fn rendered_files_and_changes_to_original_bytes_are_visible_in_the_snapshot() -> io::Result<()> {
    let fixture = TestProject::new()?;
    let other = TestProject::new()?;
    assert_ne!(fixture.data_dir, other.data_dir);
    assert_ne!(fixture.project_dir, other.project_dir);
    assert!(!fixture.data_dir.starts_with(&fixture.project_dir));
    assert!(fixture.initial.contains_key(Path::new("CLAUDE.md")));
    assert!(fixture.initial.contains_key(Path::new("AGENTS.md")));

    let manifest = fs::read_to_string(fixture.hat_dir.join("hat.yaml"))?;
    assert!(manifest.contains("id: studio/marketing"));
    assert!(manifest.contains("version: \"1.2.0\""));
    let instruction = fs::read(fixture.hat_dir.join("instructions/brand.md"))?;
    let agents_path = fixture.project_dir.join("AGENTS.md");
    let agents = fs::read(&agents_path)?;

    let claude = Runtime::ClaudeCode.render_instruction(&instruction, None);
    assert_eq!(claude.path, Path::new(".claude/rules/hat.md"));
    assert_eq!(claude.content, instruction);
    let codex = Runtime::Codex.render_instruction(&instruction, Some(&agents));
    assert_eq!(codex.path, Path::new("AGENTS.override.md"));
    assert_eq!(codex.content, [&instruction[..], b"\n", &agents].concat());

    let claude_file = fixture.project_dir.join(claude.path);
    let codex_file = fixture.project_dir.join(codex.path);
    fs::create_dir_all(claude_file.parent().expect("output has a parent"))?;
    fs::write(&claude_file, claude.content)?;
    fs::write(&codex_file, codex.content)?;
    assert_ne!(fixture.snapshot()?, fixture.initial);
    assert_eq!(other.snapshot()?, other.initial);

    fs::remove_file(claude_file)?;
    fs::remove_dir(fixture.project_dir.join(".claude/rules"))?;
    fs::remove_dir(fixture.project_dir.join(".claude"))?;
    fs::remove_file(codex_file)?;
    assert_eq!(fixture.snapshot()?, fixture.initial);

    fs::write(&agents_path, b"Edited project instructions.\n")?;
    assert_ne!(fixture.snapshot()?, fixture.initial);
    Ok(())
}

#[test]
fn codex_keeps_existing_instruction_bytes_and_handles_a_missing_original() {
    let hat = b"hat instruction";
    let original = b"original\r\nsecond line";

    assert_eq!(
        Runtime::Codex
            .render_instruction(hat, Some(original))
            .content,
        b"hat instruction\n\noriginal\r\nsecond line"
    );
    assert_eq!(Runtime::Codex.render_instruction(hat, None).content, hat);
    assert_eq!(
        Runtime::Codex
            .render_instruction(b"hat\r\n\r\n", Some(b"original"))
            .content,
        b"hat\r\n\r\noriginal"
    );
}

use std::process::Output;

use rusqlite::Connection;
use serde_json::Value;
use sha2::{Digest, Sha256};

fn run(project: &TestProject, args: &[&str], code: i32) -> Value {
    let output = project.command().args(args).arg("--json").output().unwrap();
    check_output(output, code)
}

fn check_output(output: Output, code: i32) -> Value {
    assert_eq!(output.status.code(), Some(code), "{output:?}");
    let envelope: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(envelope["schema_version"], 1);
    let result = &envelope["result"];
    for key in ["target", "source", "failure_reason", "next_action"] {
        assert!(result.get(key).is_some(), "{key} missing in {result}");
    }
    for key in ["failure_reason", "next_action"] {
        if code == 0 {
            assert!(result[key].is_null(), "{result}");
        } else {
            assert!(
                result[key].as_str().is_some_and(|s| !s.is_empty()),
                "{result}"
            );
        }
    }
    result.clone()
}

fn install(project: &TestProject) -> Value {
    run(project, &["install", "./my-hats/marketing"], 0)
}

fn apply(project: &TestProject) -> Value {
    run(
        project,
        &["use", "marketing@1.2.0", "--project", "hp-site"],
        0,
    )
}

fn status(project: &TestProject, code: i32) -> Value {
    run(project, &["status", "--project", "hp-site"], code)
}

fn rollback(project: &TestProject, code: i32) -> Value {
    run(project, &["rollback", "--project", "hp-site"], code)
}

fn recover(project: &TestProject, code: i32) -> Value {
    run(project, &["recover", "--project", "hp-site"], code)
}

fn run_with_home(
    project: &TestProject,
    home: &Path,
    data: Option<&Path>,
    args: &[&str],
    code: i32,
) -> Value {
    let mut command = project.command();
    command.env("HOME", home).env_remove("HAT_DATA_DIR");
    if let Some(data) = data {
        command.env("HAT_DATA_DIR", data);
    }
    check_output(command.args(args).arg("--json").output().unwrap(), code)
}

#[test]
fn first_registration_creates_the_standard_home_layout() {
    let project = TestProject::new().unwrap();
    let home = tempfile::tempdir().unwrap();
    let root = home.path().join(".hat");
    let run = |args: &[&str], code| run_with_home(&project, home.path(), None, args, code);
    run(&["status", "--project", "hp-site"], 0);
    run(
        &["use", "marketing", "--project", "hp-site", "--dry-run"],
        2,
    );
    assert!(!root.exists());
    run(&["install", "./my-hats/marketing"], 0);
    assert!(root.join("my-hats").is_dir());
    assert!(root.join("closet").is_dir());
    assert!(root.join("data/hat.sqlite3").is_file());
    // A hat may live under the standard root or in a separate working copy.
    let hat = root.join("my-hats/marketing");
    fs::rename(&project.hat_dir, &hat).unwrap();
    run(&["install", hat.to_str().unwrap()], 0);
    run(&["use", "marketing", "--project", "hp-site"], 0);
    run(&["rollback", "--project", "hp-site"], 0);
    assert_eq!(project.snapshot().unwrap(), project.initial);
}

#[test]
fn upgrade_keeps_one_catalog_for_registered_hats_and_project_history() {
    let project = TestProject::new().unwrap();
    let home = tempfile::tempdir().unwrap();
    let legacy = home.path().join("Library/Application Support/Hat");
    let storage = home.path().join(".hat/data");
    let run =
        |dir: Option<&Path>, args: &[&str]| run_with_home(&project, home.path(), dir, args, 0);
    run(Some(&legacy), &["install", "./my-hats/marketing"]);
    run(Some(&legacy), &["use", "marketing", "--project", "hp-site"]);
    let original = run(Some(&legacy), &["status", "--project", "hp-site"]);
    assert_eq!(run(None, &["status", "--project", "hp-site"]), original);
    assert!(!home.path().join(".hat").exists());
    run(None, &["install", "./my-hats/marketing"]);
    assert_eq!(
        storage.canonicalize().unwrap(),
        legacy.canonicalize().unwrap()
    );
    run(None, &["rollback", "--project", "hp-site"]);
    assert!(run(Some(&legacy), &["status", "--project", "hp-site"])["selection"].is_null());
    assert_eq!(project.snapshot().unwrap(), project.initial);
    let db = Connection::open(legacy.join("hat.sqlite3")).unwrap();
    assert_eq!(
        db.query_row("SELECT COUNT(*) FROM history", [], |row| row
            .get::<_, i64>(0))
            .unwrap(),
        2
    );
}

#[test]
fn existing_standard_database_takes_priority_and_custom_storage_is_isolated() {
    let project = TestProject::new().unwrap();
    let home = tempfile::tempdir().unwrap();
    let legacy = home.path().join("Library/Application Support/Hat");
    let storage = home.path().join(".hat/data");
    let run =
        |dir: Option<&Path>, args: &[&str]| run_with_home(&project, home.path(), dir, args, 0);
    run(Some(&legacy), &["install", "./my-hats/marketing"]);
    run(Some(&legacy), &["use", "marketing", "--project", "hp-site"]);
    assert!(!home.path().join(".hat").exists());
    run(Some(&storage), &["install", "./my-hats/marketing"]);
    assert!(run(None, &["status", "--project", "hp-site"])["selection"].is_null());
    assert!(run(Some(&legacy), &["status", "--project", "hp-site"])["selection"].is_object());
}

#[test]
fn status_identifies_the_active_legacy_directory_when_standard_data_is_empty() {
    let project = TestProject::new().unwrap();
    let home = tempfile::tempdir().unwrap();
    let legacy = home.path().join("Library/Application Support/Hat");
    let new = home.path().join(".hat/data");
    fs::create_dir_all(&new).unwrap();
    run_with_home(
        &project,
        home.path(),
        Some(&legacy),
        &["install", "./my-hats/marketing"],
        0,
    );
    run_with_home(
        &project,
        home.path(),
        None,
        &["install", "./my-hats/marketing"],
        0,
    );
    let result = run_with_home(
        &project,
        home.path(),
        None,
        &["status", "--project", "hp-site"],
        0,
    );
    assert_eq!(
        Path::new(result["storage_directory"].as_str().unwrap()),
        legacy.canonicalize().unwrap()
    );
    assert_eq!(fs::read_dir(new).unwrap().count(), 0);
}

#[test]
fn status_checks_the_codex_input_without_changing_the_generated_file() {
    for original_exists in [true, false] {
        let project = TestProject::new().unwrap();
        let path = project.project_dir.join("AGENTS.md");
        let original = fs::read(&path).unwrap();
        if !original_exists {
            fs::remove_file(&path).unwrap();
        }
        install(&project);
        apply(&project);
        let output = project.project_dir.join("AGENTS.override.md");
        let generated = fs::read(&output).unwrap();
        if original_exists {
            fs::remove_file(&path).unwrap();
        } else {
            fs::write(&path, b"").unwrap();
        }
        assert_eq!(
            status(&project, 0)["apps"][1]["state"],
            "needs_regeneration"
        );
        fs::write(&path, b"different instructions").unwrap();
        let result = status(&project, 0);
        assert_eq!(result["apps"][0]["state"], "applied");
        assert_eq!(result["apps"][1]["state"], "needs_regeneration");
        assert_eq!(fs::read(&output).unwrap(), generated);
        if original_exists {
            fs::write(&path, original).unwrap();
        } else {
            fs::remove_file(&path).unwrap();
        }
        assert_eq!(status(&project, 0)["apps"][1]["state"], "applied");
        assert_eq!(count(&project, "history"), 1);
    }
}

#[test]
fn status_reads_a_legacy_selection_and_independent_ordered_selections() {
    let project = TestProject::new().unwrap();
    install(&project);
    run(
        &project,
        &[
            "use",
            "marketing",
            "--project",
            "hp-site",
            "--runtime",
            "codex",
        ],
        0,
    );
    let db = Connection::open(project.data_dir.join("hat.sqlite3")).unwrap();
    let raw: String = db
        .query_row("SELECT selection FROM projects", [], |r| r.get(0))
        .unwrap();
    let mut selection: Value = serde_json::from_str(&raw).unwrap();
    let hat = selection["hat"].clone();
    selection.as_object_mut().unwrap().remove("hats");
    selection.as_object_mut().unwrap().remove("render_version");
    selection
        .as_object_mut()
        .unwrap()
        .remove("version_requests");
    let save = |selection: &Value| {
        db.execute(
            "UPDATE projects SET selection = ?1",
            [selection.to_string()],
        )
        .unwrap();
        align_fixture_history(&db);
    };
    save(&selection);
    let old = status(&project, 0);
    assert_eq!(old["selection"]["render_version"], 1);
    assert!(old["apps"][1]["versions"][0]["request"].is_null());
    assert_eq!(old["apps"][1]["versions"][0]["applied_version"], "1.2.0");
    assert!(run_text(&project, &["status"]).contains("requested: unknown"));
    assert_eq!(old["apps"][0]["hats"], serde_json::json!([]));
    assert_eq!(old["apps"][1]["hats"], serde_json::json!([hat]));
    let mut second = hat.clone();
    second["id"] = serde_json::json!("studio/design");
    selection.as_object_mut().unwrap().remove("hat");
    selection["hats"] = serde_json::json!({"claude-code":[second],"codex":[hat,second]});
    save(&selection);
    let mixed = status(&project, 0);
    assert_eq!(mixed["apps"][0]["state"], "not_applied");
    assert_eq!(mixed["apps"][0]["hats"], serde_json::json!([second]));
    assert_eq!(mixed["apps"][1]["hats"], serde_json::json!([hat, second]));
    assert_eq!(count(&project, "history"), 1);
}

#[test]
fn applying_a_partially_placed_selection_only_creates_the_missing_runtime() {
    let project = TestProject::new().unwrap();
    install(&project);
    run(
        &project,
        &[
            "use",
            "marketing",
            "--project",
            "hp-site",
            "--runtime",
            "claude-code",
        ],
        0,
    );
    let db = Connection::open(project.data_dir.join("hat.sqlite3")).unwrap();
    db.execute("UPDATE projects SET selection = json_set(selection, '$.hats.codex', json_array(json_extract(selection,'$.hat')))",[]).unwrap();
    align_fixture_history(&db);
    let before = project.snapshot().unwrap();
    let state = status(&project, 0);
    assert_eq!(state["apps"][1]["state"], "not_applied");
    assert_eq!(apply(&project)["changed"], true);
    assert_eq!(status(&project, 0)["apps"][1]["state"], "applied");
    rollback(&project, 0);
    assert_eq!(project.snapshot().unwrap(), before);
    assert_eq!(status(&project, 0)["apps"], state["apps"]);
}

// These fixtures model a previously committed state, including its history.
fn align_fixture_history(db: &Connection) {
    db.execute("UPDATE history SET after_state = (SELECT selection FROM projects WHERE projects.path = history.path) WHERE sequence = (SELECT MAX(sequence) FROM history)", []).unwrap();
}

fn install_design(project: &TestProject, change_instructions: bool) {
    let path = project.hat_dir.join("hat.yaml");
    let manifest = fs::read_to_string(&path)
        .unwrap()
        .replace("studio/marketing", "studio/design")
        .replace("1.2.0", "2.0.0");
    fs::write(path, manifest).unwrap();
    if change_instructions {
        fs::write(
            project.hat_dir.join("instructions/brand.md"),
            "Use the design rules.\n",
        )
        .unwrap();
    }
    install(project);
}

const SWITCH: &[&str] = &["use", "design", "--project", "hp-site"];

#[test]
fn use_switches_versions_and_targets_and_rollback_restores_both() {
    for (initial, next) in [
        ("both", "both"),
        ("both", "codex"),
        ("claude-code", "codex"),
        ("codex", "claude-code"),
        ("codex", "both"),
    ] {
        let project = TestProject::new().unwrap();
        install(&project);
        install_design(&project, true);
        run(
            &project,
            &[
                "use",
                "marketing",
                "--runtime",
                initial,
                "--project",
                "hp-site",
            ],
            0,
        );
        let before = project.snapshot().unwrap();
        let old_status = status(&project, 0);
        let mut args = SWITCH.to_vec();
        args.extend(["--runtime", next]);
        let mut preview = args.clone();
        preview.push("--dry-run");
        let plan = run(&project, &preview, 0);
        for file in plan["files"].as_array().unwrap() {
            let name = file["runtime"].as_str().unwrap();
            let action = if next != "both" && next != name {
                "remove"
            } else if initial == "both" || initial == name {
                "replace"
            } else {
                "create"
            };
            assert_eq!(file["action"], action);
        }
        assert_eq!(before, project.snapshot().unwrap());
        assert_eq!(count(&project, "history"), 1);
        let changed = run(&project, &args, 0);
        assert_eq!(changed["selection"]["hat"]["id"], "studio/design");
        for (runtime, path) in [
            ("claude-code", ".claude/rules/hat.md"),
            ("codex", "AGENTS.override.md"),
        ] {
            let path = project.project_dir.join(path);
            if next == "both" || runtime == next {
                assert!(
                    fs::read_to_string(path)
                        .unwrap()
                        .starts_with("Use the design rules.")
                );
            } else {
                assert!(!path.exists());
            }
        }
        assert_eq!(run(&project, SWITCH, 0)["changed"], false);
        assert_eq!(count(&project, "history"), 2);
        rollback(&project, 0);
        assert_eq!(before, project.snapshot().unwrap());
        assert_eq!(old_status["apps"], status(&project, 0)["apps"]);
        assert_eq!(count(&project, "history"), 3);
    }
}

#[test]
fn use_without_a_version_upgrades_only_the_previously_selected_runtime() {
    let project = TestProject::new().unwrap();
    install(&project);
    run(
        &project,
        &[
            "use",
            "marketing",
            "--runtime",
            "codex",
            "--project",
            "hp-site",
        ],
        0,
    );
    let before = project.snapshot().unwrap();
    let path = project.hat_dir.join("hat.yaml");
    let manifest = fs::read_to_string(&path).unwrap().replace("1.2.0", "2.0.0");
    fs::write(path, manifest).unwrap();
    fs::write(
        project.hat_dir.join("instructions/brand.md"),
        b"version two",
    )
    .unwrap();
    install(&project);
    run(&project, &["use", "marketing", "--project", "hp-site"], 0);
    let result = status(&project, 0);
    assert_eq!(result["apps"][0]["state"], "not_selected");
    assert_eq!(result["apps"][1]["hats"][0]["version"], "2.0.0");
    rollback(&project, 0);
    assert_eq!(before, project.snapshot().unwrap());
    assert_eq!(
        status(&project, 0)["apps"][1]["hats"][0]["version"],
        "1.2.0"
    );
}

#[test]
fn switching_identical_output_still_changes_the_selected_hat() {
    let project = TestProject::new().unwrap();
    install(&project);
    apply(&project);
    let before = project.snapshot().unwrap();
    install_design(&project, false);
    assert_eq!(run(&project, SWITCH, 0)["changed"], true);
    assert_eq!(
        status(&project, 0)["selection"]["hat"]["id"],
        "studio/design"
    );
    assert_eq!(before, project.snapshot().unwrap());
    rollback(&project, 0);
    assert_eq!(
        status(&project, 0)["selection"]["hat"]["id"],
        "studio/marketing"
    );
}

#[test]
fn switch_protects_edited_outputs_and_rollback_checks_original_inputs() {
    let project = TestProject::new().unwrap();
    install(&project);
    apply(&project);
    install_design(&project, true);
    let claude = project.project_dir.join(".claude/rules/hat.md");
    let original = fs::read(&claude).unwrap();
    fs::write(&claude, b"personal draft").unwrap();
    let edited = project.snapshot().unwrap();
    for args in [SWITCH.to_vec(), [SWITCH, &["--runtime", "codex"]].concat()] {
        let result = run(&project, &args, 3);
        assert_eq!(result["issues"][0]["path"], ".claude/rules/hat.md");
        assert!(
            result["issues"][0]["reason"]
                .as_str()
                .unwrap()
                .contains("current line")
        );
        assert_eq!(edited, project.snapshot().unwrap());
    }
    assert_eq!(count(&project, "history"), 1);
    fs::write(claude, original).unwrap();
    run(&project, SWITCH, 0);
    fs::write(project.project_dir.join("AGENTS.md"), b"new instructions").unwrap();
    let edited = project.snapshot().unwrap();
    let error = rollback(&project, 3);
    assert!(
        error["message"]
            .as_str()
            .unwrap()
            .contains("studio/marketing@1.2.0")
    );
    assert_eq!(edited, project.snapshot().unwrap());
    assert_eq!(count(&project, "history"), 2);
}

fn layer(project: &TestProject, args: &[&str], code: i32) -> Value {
    run(project, &[args, &["--project", "hp-site"]].concat(), code)
}

fn setup_layers() -> TestProject {
    let project = TestProject::new().unwrap();
    install(&project);
    run(&project, &["install", "my-hats/design"], 0);
    project
}

#[test]
fn status_distinguishes_requested_locked_and_observed_versions() {
    let p = setup_layers();
    layer(&p, &["use", "marketing", "--runtime", "codex"], 0);
    layer(&p, &["fusion", "marketing@1.2.0", "--runtime", "both"], 0);
    let apps = status(&p, 0)["apps"].clone();
    assert_eq!(apps[0]["versions"][0]["request"], "explicit");
    assert_eq!(
        apps[1]["versions"][0],
        serde_json::json!({
            "hat": "studio/marketing", "request": "automatic", "locked_version": "1.2.0", "applied_version": "1.2.0"
        })
    );
    assert_eq!(
        run(&p, &["status", "--all"], 0)["projects"][0]["apps"],
        apps
    );

    let before = p.snapshot().unwrap();
    let preview = layer(&p, &["use", "marketing@1.2.0", "--dry-run"], 0);
    assert_eq!(preview["version_requests_changed"], true);
    assert_eq!(status(&p, 0)["apps"], apps);
    assert_eq!(apply(&p)["changed"], true);
    assert_eq!(
        status(&p, 0)["apps"][1]["versions"][0]["request"],
        "explicit"
    );
    assert_eq!(p.snapshot().unwrap(), before);
    assert_eq!(apply(&p)["changed"], false);
    rollback(&p, 0);
    assert_eq!(status(&p, 0)["apps"], apps);

    layer(&p, &["clean"], 0);
    let clean = status(&p, 0);
    assert_eq!(clean["apps"][1]["versions"][0]["locked_version"], "1.2.0");
    assert!(clean["apps"][1]["versions"][0]["applied_version"].is_null());
    assert!(run_text(&p, &["status"]).contains("applied: not applied"));
    layer(&p, &["sync"], 0);
    assert_eq!(status(&p, 0)["apps"], apps);
    fs::write(p.project_dir.join("AGENTS.override.md"), "My edited rules").unwrap();
    let edited = status(&p, 0);
    assert_eq!(edited["apps"][1]["state"], "modified");
    assert!(edited["apps"][1]["versions"][0]["applied_version"].is_null());
    assert_eq!(edited["apps"][0]["versions"], apps[0]["versions"]);
    assert!(run_text(&p, &["status"]).contains("applied: unconfirmed"));
}

#[test]
fn fusion_appends_in_order_and_off_and_rollback_restore_the_middle_hat() {
    let p = setup_layers();
    let path = p.hat_dir.join("hat.yaml");
    fs::write(
        &path,
        fs::read_to_string(&path)
            .unwrap()
            .replace("studio/marketing", "studio/review"),
    )
    .unwrap();
    fs::write(p.hat_dir.join("instructions/brand.md"), "Last review").unwrap();
    install(&p);
    layer(&p, &["fusion", "marketing"], 0);
    let original = p.snapshot().unwrap();
    let preview = layer(
        &p,
        &[
            "fusion",
            "design",
            "--runtime",
            "codex",
            "--dry-run",
            "--show-content",
        ],
        0,
    );
    assert_eq!(preview["files"].as_array().unwrap().len(), 1);
    assert_eq!(preview["files"][0]["sources"][0]["hat"], "studio/marketing");
    assert_eq!(
        preview["files"][0]["sources"][1]["path"],
        "instructions/design.md"
    );
    let combined = preview["files"][0]["content"].as_str().unwrap();
    let brand = include_str!("fixtures/my-hats/marketing/instructions/brand.md");
    let design = include_str!("fixtures/my-hats/design/instructions/design.md");
    let agents = include_str!("fixtures/hp-site/AGENTS.md");
    assert_eq!(combined, format!("{brand}\n{design}\n{agents}"));
    assert_eq!(p.snapshot().unwrap(), original);
    layer(&p, &["fusion", "design", "--runtime", "codex"], 0);
    layer(&p, &["fusion", "review"], 0);
    layer(&p, &["fusion", "design", "--runtime", "both"], 0);
    let before = p.snapshot().unwrap();
    let apps = status(&p, 0)["apps"].clone();
    assert_eq!(apps[0]["hats"][2]["id"], "studio/design");
    assert_eq!(apps[1]["hats"][1]["id"], "studio/design");
    let n = count(&p, "history");
    let err = layer(&p, &["off"], 2);
    assert!(err["message"].as_str().unwrap().contains("studio/review"));
    assert_eq!(layer(&p, &["fusion", "design"], 0)["changed"], false);
    assert_eq!(count(&p, "history"), n);
    layer(&p, &["off", "design", "--runtime", "codex"], 0);
    let new = fs::read_to_string(p.project_dir.join("AGENTS.override.md")).unwrap();
    assert_eq!(new, format!("{brand}\nLast review\n\n{agents}"));
    assert_eq!(status(&p, 0)["apps"][0], apps[0]);
    rollback(&p, 0);
    assert_eq!(p.snapshot().unwrap(), before);
    assert_eq!(status(&p, 0)["apps"], apps);

    run(&p, SWITCH, 0);
    rollback(&p, 0);
    assert_eq!(p.snapshot().unwrap(), before);
    assert_eq!(status(&p, 0)["apps"], apps);
}

#[test]
fn off_last_hat_keeps_registration_and_rollback_restores_it() {
    let p = setup_layers();
    let empty = p.snapshot().unwrap();
    assert_eq!(layer(&p, &["off"], 0)["message"], "No hat applied");
    layer(&p, &["fusion", "marketing", "--runtime", "codex"], 0);
    let before = p.snapshot().unwrap();
    let plan = layer(&p, &["off", "--dry-run"], 0);
    assert_eq!(plan["files"][0]["action"], "remove");
    assert_eq!(p.snapshot().unwrap(), before);
    layer(&p, &["off", "studio/marketing"], 0);
    assert_eq!(p.snapshot().unwrap(), empty);
    assert_eq!(count(&p, "projects"), 0);
    assert_eq!(count(&p, "hats"), 2);
    assert_eq!(
        layer(&p, &["off", "--runtime", "codex"], 0)["changed"],
        false
    );
    assert_eq!(count(&p, "history"), 2);
    rollback(&p, 0);
    assert_eq!(p.snapshot().unwrap(), before);
    assert_eq!(status(&p, 0)["apps"][0]["state"], "not_selected");
    assert_eq!(rollback(&p, 0)["changed"], false);
}

#[test]
fn layers_preserve_edits_outside_the_change_and_block_edits_inside_it() {
    let p = setup_layers();
    apply(&p);
    let claude = p.project_dir.join(".claude/rules/hat.md");
    fs::write(&claude, "my notes").unwrap();
    let before = p.snapshot().unwrap();
    assert_eq!(layer(&p, &["fusion", "marketing"], 0)["changed"], false);
    layer(&p, &["fusion", "design"], 3);
    layer(&p, &["off", "marketing"], 3);
    assert_eq!(before, p.snapshot().unwrap());
    assert_eq!(count(&p, "history"), 1);
    layer(&p, &["fusion", "design", "--runtime", "codex"], 0);
    assert_eq!(fs::read(&claude).unwrap(), b"my notes");
    rollback(&p, 0);
    assert_eq!(before, p.snapshot().unwrap());
    layer(&p, &["off", "--runtime", "codex"], 0);
    assert_eq!(
        layer(&p, &["off", "--runtime", "codex"], 0)["message"],
        "No hat applied"
    );
    rollback(&p, 0);
    assert_eq!(before, p.snapshot().unwrap());
}

#[test]
fn fusion_checks_versions_across_apps_and_composes_from_pins() {
    let p = setup_layers();
    layer(&p, &["fusion", "marketing", "--runtime", "codex"], 0);
    let path = p.hat_dir.join("hat.yaml");
    fs::write(
        &path,
        fs::read_to_string(&path).unwrap().replace("1.2.0", "2.0.0"),
    )
    .unwrap();
    install(&p);
    let err = layer(&p, &["fusion", "marketing", "--runtime", "claude-code"], 3);
    assert!(
        err["next_action"]
            .as_str()
            .unwrap()
            .contains("hat off studio/marketing --project hp-site")
    );
    assert!(
        err["next_action"]
            .as_str()
            .unwrap()
            .contains("studio/marketing@2.0.0 --runtime claude-code --project hp-site")
    );
    run(&p, &["unregister", "studio/marketing@2.0.0"], 0);
    run(&p, &["unregister", "studio/marketing@1.2.0"], 0);
    layer(&p, &["fusion", "design"], 0);
    assert_eq!(status(&p, 0)["apps"][0]["state"], "not_selected");
    layer(&p, &["off", "design"], 0);
    assert_eq!(status(&p, 0)["apps"][1]["hats"][0]["version"], "1.2.0");
    layer(&p, &["off", "marketing"], 0);
    rollback(&p, 0);
    assert_eq!(status(&p, 0)["apps"][1]["hats"][0]["version"], "1.2.0");
}

#[test]
fn off_preserves_unplaced_selections_and_requires_an_unambiguous_name() {
    let p = setup_layers();
    let path = p.hat_dir.join("hat.yaml");
    fs::write(
        &path,
        fs::read_to_string(&path)
            .unwrap()
            .replace("studio/marketing", "sales/marketing"),
    )
    .unwrap();
    install(&p);
    layer(&p, &["fusion", "studio/marketing"], 0);
    layer(&p, &["fusion", "sales/marketing"], 0);
    let err = layer(&p, &["off", "marketing"], 2);
    assert!(
        err["message"]
            .as_str()
            .unwrap()
            .contains("sales/marketing, studio/marketing")
    );
    // Simulate the persisted state after cleaning both runtimes.
    let db = Connection::open(p.data_dir.join("hat.sqlite3")).unwrap();
    db.execute("UPDATE projects SET selection=json_set(selection,'$.placements',json('[]'),'$.created',json('[]'),'$.parents',json_object('',json_extract(selection,'$.root')))",[]).unwrap();
    align_fixture_history(&db);
    fs::remove_dir_all(p.project_dir.join(".claude")).unwrap();
    fs::remove_file(p.project_dir.join("AGENTS.override.md")).unwrap();
    let before = p.snapshot().unwrap();
    layer(&p, &["off", "sales/marketing"], 0);
    assert_eq!(p.snapshot().unwrap(), before);
    let apps = status(&p, 0)["apps"].clone();
    assert!(
        apps.as_array()
            .unwrap()
            .iter()
            .all(|r| r["state"] == "not_applied" && r["hats"].as_array().unwrap().len() == 1)
    );
    rollback(&p, 0);
    assert_eq!(p.snapshot().unwrap(), before);
    assert_eq!(
        status(&p, 0)["apps"][0]["hats"].as_array().unwrap().len(),
        2
    );
}

#[test]
fn fusion_validates_the_whole_stack_size_and_runtime_before_writing() {
    let p = setup_layers();
    apply(&p);
    let before = p.snapshot().unwrap();
    let path = p.hat_dir.join("hat.yaml");
    let manifest = fs::read_to_string(&path)
        .unwrap()
        .replace("studio/marketing", "studio/long");
    fs::write(&path, &manifest).unwrap();
    fs::write(p.hat_dir.join("instructions/brand.md"), "A".repeat(32768)).unwrap();
    install(&p);
    let preview = layer(&p, &["fusion", "long", "--dry-run", "--show-content"], 2);
    assert!(
        preview["issues"][0]["reason"]
            .as_str()
            .unwrap()
            .contains("limit")
    );
    assert!(
        preview["files"]
            .as_array()
            .unwrap()
            .iter()
            .all(|f| f.get("content").is_none())
    );
    layer(&p, &["fusion", "long"], 2);
    fs::write(
        &path,
        manifest
            .replace("studio/long", "studio/one")
            .replace("claude-code, codex", "claude-code"),
    )
    .unwrap();
    install(&p);
    layer(&p, &["fusion", "one"], 2);
    assert_eq!(p.snapshot().unwrap(), before);
    assert_eq!(count(&p, "history"), 1);
}

#[test]
fn missing_placement_blocks_every_change_and_leaves_files_and_history_intact() {
    let p = setup_layers();
    apply(&p);
    let before = p.snapshot().unwrap();
    let db = Connection::open(p.data_dir.join("hat.sqlite3")).unwrap();
    db.execute(
        "UPDATE projects SET selection = json_remove(selection, '$.placements[1]')",
        [],
    )
    .unwrap();
    for args in [
        &["off", "marketing"][..],
        &["off"],
        &["off", "--dry-run"],
        &["fusion", "design"],
        &["fusion", "marketing"],
        &["use", "marketing"],
        &["use", "design", "--dry-run"],
        &["rollback"],
        &["status"],
    ] {
        let err = layer(&p, args, 5);
        assert!(err["message"].as_str().unwrap().contains("latest history"));
        assert_eq!(p.snapshot().unwrap(), before);
    }
    assert_eq!(count(&p, "operations"), 0);
    assert_eq!(count(&p, "history"), 1);
    assert_eq!(count(&p, "projects"), 1);
}

fn run_text(p: &TestProject, args: &[&str]) -> String {
    let out = p
        .command()
        .args(args)
        .args(["--project", "hp-site"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    String::from_utf8(out.stdout).unwrap()
}

#[test]
fn short_names_consider_current_project_pins_and_registered_hats() {
    let p = setup_layers();
    apply(&p);
    let path = p.hat_dir.join("hat.yaml");
    fs::write(
        &path,
        fs::read_to_string(&path)
            .unwrap()
            .replace("studio/marketing", "sales/marketing"),
    )
    .unwrap();
    install(&p);
    for command in ["deprecate", "unregister"] {
        let err = run(&p, &[command, "marketing@1.2.0"], 2);
        assert!(err["message"].as_str().unwrap().contains("ambiguous"));
    }
    run(&p, &["unregister", "studio/marketing@1.2.0"], 0);
    let before = p.snapshot().unwrap();
    assert!(run_text(&p, &["status"]).contains("Codex   studio/marketing@1.2.0"));
    for verb in ["use", "fusion"] {
        for name in ["marketing", "marketing@1.2.0"] {
            let err = layer(&p, &[verb, name], 2);
            assert!(
                err["message"]
                    .as_str()
                    .unwrap()
                    .contains("sales/marketing, studio/marketing")
            );
        }
    }
    assert_eq!(p.snapshot().unwrap(), before);
    assert_eq!(count(&p, "history"), 1);
    let result = layer(&p, &["fusion", "sales/marketing", "--runtime", "codex"], 0);
    assert_eq!(result["source"], "sales/marketing@1.2.0");
    let result = run_text(&p, &["status"]);
    assert!(result.contains("Codex   studio/marketing@1.2.0 → sales/marketing@1.2.0"));
}

#[test]
fn layer_text_reports_each_stack_and_actual_placement() {
    let p = setup_layers();
    apply(&p);
    fs::write(
        p.project_dir.join(".claude/rules/hat.md"),
        "my local change",
    )
    .unwrap();
    let added = run_text(&p, &["fusion", "design", "--runtime", "codex"]);
    for line in [
        "Claude Code   marketing@1.2.0",
        "Codex   marketing@1.2.0 → design@2.0.0",
        "claude-code: modified (.claude/rules/hat.md)",
        "codex: applied (AGENTS.override.md)",
        CODEX_INSTRUCTION_NOTICE,
    ] {
        assert!(added.contains(line), "{added}");
    }
    let removed = run_text(&p, &["off", "design", "--runtime", "codex"]);
    assert!(removed.contains("Codex   marketing@1.2.0\n"));
    let removed = run_text(&p, &["off", "--runtime", "codex"]);
    assert!(removed.contains("Codex   No hat applied\n"));
    assert!(removed.contains("codex: not_selected"));
    assert!(removed.contains(CODEX_INSTRUCTION_NOTICE));
}

const CODEX_INSTRUCTION_NOTICE: &str = "To pick up this change, start a new Codex chat. To keep this chat, fully quit Codex, reopen it, and resume the chat.";

#[test]
fn reload_notice_follows_codex_instruction_file_changes() {
    let p = setup_layers();
    run(&p, &["install", PROOFREADER], 0);
    for (args, expected) in [
        (&["use", "marketing", "--dry-run"][..], false),
        (&["use", "marketing", "--runtime", "claude-code"], false),
        (&["use", "marketing", "--runtime", "both"], true),
        (&["use", "marketing"], false),
        (&["fusion", "proofreader", "--runtime", "codex"], false),
        (&["off", "proofreader", "--runtime", "codex"], false),
        (&["fusion", "design", "--runtime", "claude-code"], false),
        (&["fusion", "design", "--runtime", "both"], true),
        (&["fusion", "design"], false),
        (&["off", "design", "--runtime", "claude-code"], false),
        (&["use", "marketing", "--runtime", "claude-code"], true),
        (&["off"], false),
    ] {
        let output = run_text(&p, args);
        assert_eq!(
            output.matches(CODEX_INSTRUCTION_NOTICE).count(),
            usize::from(expected),
            "{args:?}: {output}"
        );
    }
}

#[test]
fn off_ambiguity_preserves_the_requested_scope_and_preview() {
    let p = setup_layers();
    let scoped = p.project_dir.with_file_name("copy's project");
    fs::create_dir(&scoped).unwrap();
    let scope = "copy's project";
    run(&p, &["use", "marketing", "--project", scope], 0);
    run(&p, &["fusion", "design", "--project", scope], 0);
    for preview in [false, true] {
        let mut args = vec!["off", "--runtime", "codex", "--project", scope];
        if preview {
            args.push("--dry-run");
        }
        let error = run(&p, &args, 2);
        let hint = error["next_action"].as_str().unwrap();
        assert!(
            hint.contains("hat off <name> --runtime codex --project 'copy'\"'\"'s project'"),
            "{hint}"
        );
        assert_eq!(hint.contains("--dry-run"), preview);
    }
}

#[test]
fn layer_json_names_the_resolved_hat_even_after_the_last_removal() {
    let p = setup_layers();
    assert!(layer(&p, &["off"], 0)["source"].is_null());
    for args in [
        &["fusion", "marketing", "--dry-run"][..],
        &["fusion", "marketing"],
        &["fusion", "marketing"],
        &["off", "--dry-run"],
        &["off"],
    ] {
        let result = layer(&p, args, 0);
        assert_eq!(result["source"], "studio/marketing@1.2.0");
        if args == ["off"] {
            assert!(result["selection"].is_null());
        }
    }
}

#[test]
fn layer_json_reports_the_same_observed_apps_as_status() {
    let p = setup_layers();
    let empty = layer(&p, &["off"], 0);
    assert_eq!(empty["apps"], status(&p, 0)["apps"]);
    apply(&p);
    fs::write(
        p.project_dir.join("AGENTS.md"),
        "updated project instructions",
    )
    .unwrap();
    for (args, changed) in [
        (&["fusion", "design", "--runtime", "claude-code"][..], true),
        (&["fusion", "design", "--runtime", "claude-code"][..], false),
        (&["off", "design", "--runtime", "claude-code"][..], true),
    ] {
        let result = layer(&p, args, 0);
        assert_eq!(result["changed"], changed);
        assert_eq!(result["apps"], status(&p, 0)["apps"]);
        assert_eq!(result["apps"][1]["state"], "needs_regeneration");
    }
    fs::write(p.project_dir.join(".claude/rules/hat.md"), "my notes").unwrap();
    let removed = layer(&p, &["off", "--runtime", "codex"], 0);
    assert_eq!(removed["apps"], status(&p, 0)["apps"]);
    assert_eq!(removed["apps"][0]["state"], "modified");
    assert_eq!(removed["apps"][1]["state"], "not_selected");
}

fn assert_registered_hat(selected: &Value, installed: &Value) {
    for key in ["id", "version", "manifest_sha256", "instruction_sha256"] {
        assert!(installed[key].is_string());
        assert_eq!(selected[key], installed[key], "{key}");
    }
}

fn original_hashes(project: &TestProject) -> [String; 2] {
    ["CLAUDE.md", "AGENTS.md"].map(|name| {
        let bytes = fs::read(project.project_dir.join(name)).unwrap();
        format!("{:x}", Sha256::digest(bytes))
    })
}

fn count(project: &TestProject, table: &str) -> i64 {
    Connection::open(project.data_dir.join("hat.sqlite3"))
        .unwrap()
        .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |row| {
            row.get(0)
        })
        .unwrap()
}

#[test]
fn install_preview_apply_status_and_rollback_through_the_cli_for_all_targets() {
    for (runtime, claude, codex) in [
        ("claude-code", true, false),
        ("codex", false, true),
        ("both", true, true),
    ] {
        let project = TestProject::new().unwrap();
        let hashes = original_hashes(&project);
        let hat = install(&project);
        assert_eq!(hat["id"], "studio/marketing");
        assert_eq!(hat["version"], "1.2.0");
        let store = project.data_dir.join("hat.sqlite3");
        let db_before_dry_run = fs::read(&store).unwrap();
        let args = [
            "use",
            "marketing@1.2.0",
            "--project",
            "hp-site",
            "--runtime",
            runtime,
        ];
        let mut preview = args.to_vec();
        preview.push("--dry-run");
        preview.push("--show-content");
        let plan = run(&project, &preview, 0);
        assert_eq!(
            plan["files"].as_array().unwrap().len(),
            usize::from(claude) + usize::from(codex)
        );
        assert_eq!(project.snapshot().unwrap(), project.initial);
        assert_eq!(fs::read(&store).unwrap(), db_before_dry_run);
        assert!(status(&project, 0)["selection"].is_null());

        let applied = run(&project, &args, 0);
        assert_eq!(applied["changed"], true);
        let status_during = status(&project, 0);
        assert_registered_hat(&status_during["selection"]["hat"], &hat);
        assert_eq!(
            status_during["apps"][0]["state"],
            if claude { "applied" } else { "not_selected" }
        );
        assert_eq!(
            status_during["apps"][1]["state"],
            if codex { "applied" } else { "not_selected" }
        );
        assert_eq!(
            project.project_dir.join(".claude/rules/hat.md").exists(),
            claude
        );
        assert_eq!(
            project.project_dir.join("AGENTS.override.md").exists(),
            codex
        );
        for file in plan["files"].as_array().unwrap() {
            assert_eq!(file["source"]["hat"], "studio/marketing");
            assert_eq!(file["source"]["version"], "1.2.0");
            assert_eq!(file["source"]["path"], "instructions/brand.md");
            assert_eq!(file["previous"]["state"], "absent");
            assert_eq!(
                fs::read_to_string(project.project_dir.join(file["path"].as_str().unwrap()))
                    .unwrap(),
                file["content"].as_str().unwrap(),
            );
        }
        let kept = run(&project, &preview, 0);
        for file in kept["files"].as_array().unwrap() {
            assert_eq!(file["action"], "keep");
            assert_eq!(file["previous"]["state"], "file");
            let bytes = fs::read(project.project_dir.join(file["path"].as_str().unwrap())).unwrap();
            assert_eq!(
                file["previous"]["sha256"],
                format!("{:x}", Sha256::digest(bytes))
            );
            assert!(file["previous"].get("content").is_none());
        }
        assert_eq!(original_hashes(&project), hashes);
        assert_eq!(count(&project, "projects"), 1);
        assert_eq!(count(&project, "history"), 1);
        assert_eq!(count(&project, "operations"), 0);
        assert_eq!(
            apply(&project)["changed"],
            false,
            "implicit target uses the saved runtime"
        );
        assert_eq!(count(&project, "history"), 1);

        assert_eq!(rollback(&project, 0)["changed"], true);
        assert_eq!(project.snapshot().unwrap(), project.initial);
        assert_eq!(original_hashes(&project), hashes);
        assert!(status(&project, 0)["selection"].is_null());
        assert_eq!(count(&project, "projects"), 0);
        assert_eq!(count(&project, "history"), 2);
        assert_eq!(count(&project, "operations"), 0);
        assert_eq!(count(&project, "hats"), 1);
        assert!(recover(&project, 0)["operation"].is_null());
    }
}

#[test]
fn install_uses_the_registered_snapshot_and_rejects_changes_or_missing_material() {
    let project = TestProject::new().unwrap();
    let original = project.hat_dir.join("instructions/brand.md");
    let bytes = fs::read(&original).unwrap();
    let installed = install(&project);
    let snapshot_blobs = count(&project, "blobs");
    assert_eq!(
        installed["instruction_sha256"],
        format!("{:x}", Sha256::digest(&bytes))
    );
    assert_eq!(install(&project), installed);
    fs::write(&original, b"changed after install").unwrap();
    run(&project, &["install", "./my-hats/marketing"], 3);
    let preview = run(
        &project,
        &[
            "use",
            "marketing",
            "--project",
            "hp-site",
            "--dry-run",
            "--show-content",
        ],
        0,
    );
    assert_eq!(
        preview["files"][0]["content"],
        String::from_utf8(bytes).unwrap()
    );
    fs::remove_file(&original).unwrap();
    run(&project, &["install", "./my-hats/marketing"], 4);
    std::os::unix::fs::symlink(project.project_dir.join("AGENTS.md"), &original).unwrap();
    run(&project, &["install", "./my-hats/marketing"], 2);
    assert_eq!(count(&project, "hats"), 1);
    assert_eq!(count(&project, "blobs"), snapshot_blobs);
}

#[test]
fn corrupted_catalog_blob_is_rejected_before_any_output_changes() {
    let project = TestProject::new().unwrap();
    install(&project);
    Connection::open(project.data_dir.join("hat.sqlite3"))
        .unwrap()
        .execute(
            "UPDATE blobs SET bytes = X'FF' WHERE digest = (SELECT instruction FROM hats)",
            [],
        )
        .unwrap();
    let result = run(&project, &["use", "marketing", "--project", "hp-site"], 5);
    assert!(result["message"].as_str().unwrap().contains("SHA-256"));
    assert_eq!(project.snapshot().unwrap(), project.initial);
}

#[test]
fn catalog_resolves_semver_and_requires_a_full_id_when_short_name_is_ambiguous() {
    let project = TestProject::new().unwrap();
    let path = project.hat_dir.join("hat.yaml");
    let manifest = fs::read_to_string(&path).unwrap();
    for version in ["1.2.0", "1.9.0", "1.10.0"] {
        fs::write(&path, manifest.replace("1.2.0", version)).unwrap();
        install(&project);
    }
    let args = ["use", "marketing", "--project", "hp-site", "--dry-run"];
    assert_eq!(run(&project, &args, 0)["hat"]["version"], "1.10.0");
    fs::write(
        &path,
        manifest.replace("studio/marketing", "sales/marketing"),
    )
    .unwrap();
    install(&project);
    let result = run(&project, &args, 2);
    let message = result["message"].as_str().unwrap();
    assert!(message.contains("studio/marketing") && message.contains("sales/marketing"));
    assert_eq!(
        run(
            &project,
            &[
                "use",
                "studio/marketing@1.9.0",
                "--project",
                "hp-site",
                "--dry-run"
            ],
            0,
        )["hat"]["version"],
        "1.9.0"
    );
}

#[test]
fn version_selection_explains_when_all_installed_versions_are_deprecated() {
    let project = TestProject::new().unwrap();
    let path = project.hat_dir.join("hat.yaml");
    let template = fs::read_to_string(&path).unwrap();
    let register = |version: &str, lifecycle: &str| {
        fs::write(
            &path,
            template
                .replace("1.2.0", version)
                .replace("ready", lifecycle),
        )
        .unwrap();
        install(&project);
    };
    register("2.0.0", "deprecated");
    register("3.0.0", "deprecated");
    let select = |name: &str, code| run(&project, &["use", name, "--project", "hp-site"], code);
    let error = select("marketing", 2);
    assert!(
        error["failure_reason"]
            .as_str()
            .unwrap()
            .contains("all installed versions")
    );
    assert!(
        error["failure_reason"]
            .as_str()
            .unwrap()
            .contains("deprecated")
    );
    assert!(
        error["next_action"]
            .as_str()
            .unwrap()
            .contains("studio/marketing@VERSION")
    );
    assert_eq!(error["target"], "hp-site");
    assert_eq!(error["source"], "marketing");
    assert!(
        !select("marketing@4.0.0", 2)["message"]
            .as_str()
            .unwrap()
            .contains("deprecated")
    );
    assert_eq!(project.snapshot().unwrap(), project.initial);
    assert_eq!(count(&project, "history"), 0);
    assert_eq!(
        select("marketing@2.0.0", 0)["selection"]["hat"]["version"],
        "2.0.0"
    );
    rollback(&project, 0);
    register("1.2.0", "ready");
    assert_eq!(
        select("marketing", 0)["selection"]["hat"]["version"],
        "1.2.0"
    );
}

#[test]
fn invalid_arguments_have_a_versioned_result_and_a_separate_diagnostic() {
    let project = TestProject::new().unwrap();
    let out = project
        .command()
        .args(["use", "--project", "hp-site", "--json"])
        .output()
        .unwrap();
    assert!(String::from_utf8_lossy(&out.stderr).contains("hat use NAME[@VERSION]"));
    let envelope: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(envelope["kind"], "error");
    let error = check_output(out, 2);
    assert_eq!(error["code"], 2);
    assert_eq!(error["target"], "hp-site");
    assert!(error["source"].is_null());
    assert_eq!(error["failure_reason"], error["message"]);
    assert!(
        error["next_action"]
            .as_str()
            .unwrap()
            .contains("hat use NAME[@VERSION]")
    );
}

#[test]
fn empty_unmanaged_file_and_a_symlink_each_block_all_placement() {
    let project = TestProject::new().unwrap();
    install(&project);
    let output = project.project_dir.join("AGENTS.override.md");
    fs::write(&output, b"").unwrap();
    let blocked = project.snapshot().unwrap();
    for options in [
        vec!["use", "marketing", "--project", "hp-site", "--dry-run"],
        vec!["use", "marketing", "--project", "hp-site"],
    ] {
        let result = run(&project, &options, 3);
        assert_eq!(result["issues"][0]["path"], "AGENTS.override.md");
        if options.contains(&"--dry-run") {
            let previous = &result["files"][1]["previous"];
            assert_eq!(previous["state"], "file");
            assert_eq!(previous["sha256"], format!("{:x}", Sha256::digest(b"")));
            assert!(previous.get("content").is_none());
        }
        assert_eq!(project.snapshot().unwrap(), blocked);
    }
    fs::File::options()
        .write(true)
        .open(&output)
        .unwrap()
        .set_len(16 * 1024 * 1024)
        .unwrap();
    let preview = run(
        &project,
        &["use", "marketing", "--project", "hp-site", "--dry-run"],
        3,
    );
    assert_eq!(preview["files"][1]["previous"]["state"], "unavailable");
    assert!(
        preview["issues"][0]["reason"]
            .as_str()
            .unwrap()
            .contains("unmanaged file")
    );
    fs::remove_file(output).unwrap();
    let outside = project.data_dir.join("outside");
    fs::create_dir(&outside).unwrap();
    std::os::unix::fs::symlink(&outside, project.project_dir.join(".claude")).unwrap();
    let blocked = project.snapshot().unwrap();
    assert_eq!(
        run(&project, &["use", "marketing", "--project", "hp-site"], 3)["issues"][0]["path"],
        ".claude"
    );
    assert_eq!(project.snapshot().unwrap(), blocked);
    assert!(fs::read_dir(outside).unwrap().next().is_none());
    assert!(status(&project, 0)["selection"].is_null());
    assert_eq!(count(&project, "history"), 0);
}

#[test]
fn codex_planning_checks_the_budget_and_handles_a_missing_or_fallback_original() {
    let project = TestProject::new().unwrap();
    install(&project);
    let original = project.project_dir.join("AGENTS.md");
    fs::write(&original, "X".repeat(32 * 1024)).unwrap();
    let args = [
        "use",
        "marketing",
        "--project",
        "hp-site",
        "--dry-run",
        "--show-content",
    ];
    assert_eq!(
        run(&project, &args, 2)["issues"][0]["path"],
        "AGENTS.override.md"
    );
    fs::remove_file(original).unwrap();
    let plan = run(&project, &args, 0);
    assert_eq!(plan["files"][1]["content"], plan["files"][0]["content"]);
    let config = project.data_dir.join("codex-home/config.toml");
    fs::create_dir_all(config.parent().unwrap()).unwrap();
    fs::write(
        &config,
        "project_doc_fallback_filenames = [\"INSTRUCTIONS.md\"]\n",
    )
    .unwrap();
    fs::write(project.project_dir.join("INSTRUCTIONS.md"), "keep fallback").unwrap();
    let result = run(&project, &args, 2);
    assert!(
        result["issues"][0]["reason"]
            .as_str()
            .unwrap()
            .contains("fallback")
    );
    fs::write(project.project_dir.join("AGENTS.md"), b"").unwrap();
    assert!(
        run(&project, &args, 0)["issues"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    assert!(status(&project, 0)["selection"].is_null());
}

#[test]
fn codex_budget_counts_ancestor_instructions_from_the_configured_root() {
    let project = TestProject::new().unwrap();
    install(&project);
    let root = project.project_dir.parent().unwrap();
    fs::write(root.join(".custom-root"), b"").unwrap();
    fs::write(root.join("AGENTS.md"), "X".repeat(130)).unwrap();
    let config = project.data_dir.join("codex-home/config.toml");
    fs::create_dir_all(config.parent().unwrap()).unwrap();
    fs::write(
        &config,
        "project_root_markers = [\".custom-root\"]\nproject_doc_max_bytes = 140\n",
    )
    .unwrap();

    let args = ["use", "marketing", "--project", "hp-site", "--dry-run"];
    let result = run(&project, &args, 2);
    assert!(
        result["issues"][0]["reason"]
            .as_str()
            .unwrap()
            .contains("10 bytes")
    );
    fs::write(root.join("AGENTS.override.md"), b"").unwrap();
    assert!(
        run(&project, &args, 0)["issues"]
            .as_array()
            .unwrap()
            .is_empty()
    );
}

#[test]
fn rollback_blocks_edits_to_managed_files_and_preserves_other_edits() {
    let project = TestProject::new().unwrap();
    install(&project);
    apply(&project);
    let output = project.project_dir.join("AGENTS.override.md");
    let generated = fs::read(&output).unwrap();
    fs::write(&output, b"user edit").unwrap();
    let edited = project.snapshot().unwrap();
    rollback(&project, 3);
    assert_eq!(project.snapshot().unwrap(), edited);
    assert_eq!(status(&project, 0)["apps"][1]["state"], "modified");
    fs::write(output, generated).unwrap();
    fs::write(project.project_dir.join("AGENTS.md"), b"new original").unwrap();
    let later = project.project_dir.join(".claude/rules/local.md");
    fs::write(&later, b"keep local rule").unwrap();
    rollback(&project, 0);
    assert_eq!(
        fs::read(project.project_dir.join("AGENTS.md")).unwrap(),
        b"new original"
    );
    assert_eq!(fs::read(later).unwrap(), b"keep local rule");
    assert!(!project.project_dir.join(".claude/rules/hat.md").exists());
    assert!(status(&project, 0)["selection"].is_null());
    assert_eq!(count(&project, "hats"), 1);
}

#[test]
fn incomplete_placement_record_is_reported_before_using_its_paths() {
    let project = TestProject::new().unwrap();
    install(&project);
    apply(&project);
    let before = project.snapshot().unwrap();
    let db = Connection::open(project.data_dir.join("hat.sqlite3")).unwrap();
    let original: String = db
        .query_row("SELECT selection FROM projects", [], |r| r.get(0))
        .unwrap();
    let mut selection: Value = serde_json::from_str(&original).unwrap();
    selection["parents"]
        .as_object_mut()
        .unwrap()
        .remove(".claude/rules");
    db.execute(
        "UPDATE projects SET selection = ?1",
        [selection.to_string()],
    )
    .unwrap();
    for command in ["status", "rollback"] {
        let error = run(&project, &[command, "--project", "hp-site"], 5);
        let msg = error["message"].as_str().unwrap();
        assert!(
            msg.contains("hp-site") && msg.contains(".claude/rules") && msg.contains("backup"),
            "{msg}"
        );
    }
    assert_eq!(count(&project, "operations"), 0);
    assert_eq!(before, project.snapshot().unwrap());
    db.execute("UPDATE projects SET selection = ?1", [original])
        .unwrap();
    rollback(&project, 0);
}

#[test]
fn auxiliary_codex_inputs_must_stay_inside_the_repository() {
    use std::os::unix::fs::symlink;
    let project = TestProject::new().unwrap();
    install(&project);
    let root = project.project_dir.parent().unwrap();
    fs::create_dir(root.join(".git")).unwrap();
    let outside = tempfile::tempdir().unwrap();
    let external = outside.path().join("config.toml");
    fs::write(&external, "project_doc_max_bytes = 32768").unwrap();
    let config = project.project_dir.join(".codex");
    fs::create_dir(&config).unwrap();
    symlink(&external, config.join("config.toml")).unwrap();
    let args = ["use", "marketing", "--project", "hp-site", "--dry-run"];
    let blocked = |file: &str| {
        let issues = run(&project, &args, 2)["issues"].to_string();
        assert!(
            issues.contains(file) && issues.contains("outside"),
            "{issues}"
        );
    };
    blocked("config.toml");
    fs::remove_file(config.join("config.toml")).unwrap();
    fs::remove_dir(&config).unwrap();
    symlink(outside.path(), &config).unwrap();
    blocked("config.toml");
    fs::remove_file(&external).unwrap();
    blocked("config.toml");
    fs::write(&external, "external file").unwrap();
    fs::remove_file(&config).unwrap();
    symlink(&external, root.join("AGENTS.md")).unwrap();
    blocked("AGENTS.md");
    fs::remove_file(root.join("AGENTS.md")).unwrap();
    fs::create_dir(&config).unwrap();
    fs::write(
        config.join("config.toml"),
        "project_doc_fallback_filenames = ['TEAM.md']",
    )
    .unwrap();
    fs::remove_file(project.project_dir.join("AGENTS.md")).unwrap();
    let fallback = project.project_dir.join("TEAM.md");
    symlink(&external, &fallback).unwrap();
    blocked("TEAM.md");
    fs::remove_file(&fallback).unwrap();
    let inside = project.project_dir.join("empty.md");
    fs::write(&inside, "").unwrap();
    symlink(&inside, fallback).unwrap();
    run(&project, &args, 0);
}

#[test]
fn rollback_reports_missing_replaced_and_edited_outputs_without_printing_their_contents() {
    let project = TestProject::new().unwrap();
    install(&project);
    apply(&project);
    let path = project.project_dir.join("AGENTS.override.md");
    let bytes = fs::read(&path).unwrap();
    let mut changed = b"PRIVATE EDIT\n".to_vec();
    changed.extend_from_slice(&bytes);
    fs::write(&path, changed).unwrap();
    let error = rollback(&project, 3);
    let msg = error["message"].as_str().unwrap();
    assert!(
        msg.contains("edited")
            && msg.contains("original empty range at start of file, current line 1")
            && !msg.contains("PRIVATE EDIT"),
        "{msg}"
    );
    let lines: Vec<_> = bytes.split_inclusive(|b| *b == b'\n').collect();
    assert!(lines.len() >= 3);
    fs::write(&path, lines[..lines.len() - 2].concat()).unwrap();
    let error = rollback(&project, 3);
    assert!(error["message"].as_str().unwrap().contains(&format!(
        "original lines {}-{}, current empty range after line {}",
        lines.len() - 1,
        lines.len(),
        lines.len() - 2
    )));
    fs::write(&path, b"private replacement").unwrap();
    let error = rollback(&project, 3);
    assert!(
        error["message"]
            .as_str()
            .unwrap()
            .contains(&format!("original lines 1-{}, current line 1", lines.len()))
    );
    assert!(!error.to_string().contains("private replacement"));
    fs::remove_file(&path).unwrap();
    assert!(
        rollback(&project, 3)["message"]
            .as_str()
            .unwrap()
            .contains("removed")
    );
    fs::create_dir(&path).unwrap();
    assert!(
        rollback(&project, 3)["message"]
            .as_str()
            .unwrap()
            .contains("replaced")
    );
    assert!(project.project_dir.join(".claude/rules/hat.md").is_file());
}

#[test]
fn rollback_accepts_an_editor_save_after_the_original_bytes_are_restored() {
    let project = TestProject::new().unwrap();
    install(&project);
    apply(&project);
    let path = project.project_dir.join("AGENTS.override.md");
    let original = fs::read(&path).unwrap();
    let swap = project.project_dir.join("editor-save");
    fs::write(
        &swap,
        [original.as_slice(), b"private changed line\n"].concat(),
    )
    .unwrap();
    fs::rename(&swap, &path).unwrap();
    let error = rollback(&project, 3);
    let msg = error["message"].as_str().unwrap();
    assert!(
        msg.contains("replaced") && msg.contains("line") && !msg.contains("private changed line")
    );
    fs::write(&swap, original).unwrap();
    fs::rename(&swap, &path).unwrap();
    assert_eq!(status(&project, 0)["apps"][1]["state"], "applied");
    assert_eq!(apply(&project)["changed"], false);
    rollback(&project, 0);
    assert_eq!(project.snapshot().unwrap(), project.initial);
}

#[test]
fn only_an_explicit_conflict_free_preview_prints_instruction_text() {
    let project = TestProject::new().unwrap();
    install(&project);
    let marker = "PRIVATE_LOCAL_INSTRUCTION";
    fs::write(project.project_dir.join("AGENTS.md"), marker).unwrap();
    let args = ["use", "marketing", "--project", "hp-site"];
    for conflict in [false, true] {
        if conflict {
            fs::write(
                project.project_dir.join("AGENTS.override.md"),
                b"PRIVATE_OUTPUT",
            )
            .unwrap();
        }
        for json in [false, true] {
            let mut cases = vec![
                (vec!["--dry-run"], false),
                (vec!["--dry-run", "--show-content"], !conflict),
            ];
            if conflict {
                cases.push((vec![], false));
            }
            for (options, show) in cases {
                let mut command = project.command();
                command.args(args).args(options);
                if json {
                    command.arg("--json");
                }
                let out = command.output().unwrap();
                assert_eq!(
                    out.status.code(),
                    Some(if conflict { 3 } else { 0 }),
                    "{out:?}"
                );
                assert_eq!(String::from_utf8_lossy(&out.stdout).contains(marker), show);
                assert!(!String::from_utf8_lossy(&out.stderr).contains(marker));
                assert!(!String::from_utf8_lossy(&out.stdout).contains("PRIVATE_OUTPUT"));
                assert!(!String::from_utf8_lossy(&out.stderr).contains("PRIVATE_OUTPUT"));
            }
        }
    }
}

#[cfg(feature = "verification-faults")]
mod interruption {
    use super::*;
    use std::{
        os::unix::process::ExitStatusExt,
        path::PathBuf,
        process::{Child, Stdio},
        thread,
        time::{Duration, Instant},
    };

    const USE: &[&str] = &["use", "marketing", "--project", "hp-site"];
    const ROLLBACK: &[&str] = &["rollback", "--project", "hp-site"];
    const CLAUDE: &str = ".claude/rules/hat.md";
    const CODEX: &str = "AGENTS.override.md";

    #[test]
    fn interrupted_update_recovers_the_version_and_matching_files() {
        for checkpoint in ["before-commit", "after-commit"] {
            let p = TestProject::new().unwrap();
            install(&p);
            apply(&p);
            let original = p.snapshot().unwrap();
            install_updated_marketing(&p);
            Paused::start(
                &p,
                &["update", "--to", "2.0.0", "--project", "hp-site"],
                checkpoint,
                false,
            )
            .kill();
            status(&p, 7);
            recover(&p, 0);
            if checkpoint == "after-commit" {
                assert_eq!(status(&p, 0)["selection"]["hat"]["version"], "2.0.0");
                for path in [CLAUDE, CODEX] {
                    assert!(
                        fs::read_to_string(p.project_dir.join(path))
                            .unwrap()
                            .starts_with("Updated local rules.")
                    );
                }
                rollback(&p, 0);
            }
            assert_eq!(status(&p, 0)["selection"]["hat"]["version"], "1.2.0");
            assert_eq!(p.snapshot().unwrap(), original);
        }
    }

    struct Paused {
        child: Option<Child>,
        marker: PathBuf,
    }

    impl Paused {
        fn start(project: &TestProject, args: &[&str], checkpoint: &str, fail: bool) -> Self {
            let marker = project.data_dir.join("pause-marker");
            let mut command = project.command();
            command
                .args(args)
                .arg("--json")
                .env("HAT_VERIFY_PAUSE", checkpoint)
                .env("HAT_VERIFY_MARKER", &marker)
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());
            if fail {
                command.env("HAT_VERIFY_FAIL", checkpoint);
            }
            let mut paused = Self {
                child: Some(command.spawn().unwrap()),
                marker,
            };
            let until = Instant::now() + Duration::from_secs(12);
            while !paused.marker.exists() {
                let child = paused.child.as_mut().unwrap();
                if child.try_wait().unwrap().is_some() {
                    panic!(
                        "process exited before reaching {checkpoint}: {:?}",
                        paused.child.take().unwrap().wait_with_output().unwrap()
                    );
                }
                assert!(Instant::now() < until, "did not reach {checkpoint}");
                thread::sleep(Duration::from_millis(10));
            }
            assert_eq!(fs::read_to_string(&paused.marker).unwrap(), checkpoint);
            paused
        }

        fn kill(mut self) {
            let mut child = self.child.take().unwrap();
            child.kill().unwrap();
            assert_eq!(child.wait().unwrap().signal(), Some(libc::SIGKILL));
        }

        fn release(mut self, code: i32) -> Value {
            fs::write(self.marker.with_extension("release"), b"").unwrap();
            let until = Instant::now() + Duration::from_secs(12);
            loop {
                if self.child.as_mut().unwrap().try_wait().unwrap().is_some() {
                    break;
                }
                assert!(
                    Instant::now() < until,
                    "the released operation did not finish"
                );
                thread::sleep(Duration::from_millis(10));
            }
            check_output(self.child.take().unwrap().wait_with_output().unwrap(), code)
        }
    }

    impl Drop for Paused {
        fn drop(&mut self) {
            if let Some(child) = &mut self.child {
                let _ = child.kill();
                let _ = child.wait();
            }
            let _ = fs::remove_file(&self.marker);
            let _ = fs::remove_file(self.marker.with_extension("release"));
        }
    }

    #[test]
    fn recover_mcp_keeps_an_unrelated_edit_made_after_the_crash_even_if_recovery_is_interrupted() {
        for initial in ["existing", "new"] {
            let p = TestProject::new().unwrap();
            run(&p, &["install", DOCS], 0);
            if initial == "existing" {
                mcp_configs(&p);
            }
            let point = if initial == "existing" {
                "after-exchange:.codex/config.toml"
            } else {
                "after-publish:.codex/config.toml"
            };
            Paused::start(
                &p,
                &["fusion", "docs", "--project", "hp-site"],
                point,
                false,
            )
            .kill();
            let path = p.project_dir.join(TOML_CONFIG);
            let current = fs::read_to_string(&path).unwrap();
            fs::write(
                &path,
                current.replace("'old'", "'edited'")
                    + "\n[mcp_servers.added_by_user]\ncommand='user'\n",
            )
            .unwrap();
            Paused::start(
                &p,
                &["recover", "--project", "hp-site"],
                "after-mcp-recovery-exchange:.codex/config.toml",
                false,
            )
            .kill();
            recover(&p, 0);
            let restored = fs::read_to_string(&path).unwrap();
            assert!(!restored.contains("internal-docs"));
            assert!(restored.contains("added_by_user"));
            if initial == "existing" {
                assert!(restored.contains("'edited'"));
            }
            assert!(status(&p, 0)["selection"].is_null());
            assert_eq!(count(&p, "history"), 0);
        }
    }

    #[test]
    fn recover_mcp_after_off_merges_back_into_a_user_edited_document_and_protects_name_collisions()
    {
        for conflict in [false, true] {
            let p = TestProject::new().unwrap();
            run(&p, &["install", DOCS], 0);
            layer(&p, &["use", "docs", "--runtime", "claude-code"], 0);
            Paused::start(
                &p,
                &["off", "docs", "--project", "hp-site"],
                "after-detach:.mcp.json",
                false,
            )
            .kill();
            let path = p.project_dir.join(JSON_CONFIG);
            let user = if conflict {
                r#"{"mcpServers":{"internal-docs":{"command":"user"}}}"#
            } else {
                r#"{"mcpServers":{"unrelated":{"command":"user"}}}"#
            };
            fs::write(&path, user).unwrap();
            if conflict {
                recover(&p, 7);
                assert_eq!(fs::read_to_string(&path).unwrap(), user);
                fs::write(&path, r#"{"mcpServers":{"unrelated":{"command":"user"}}}"#).unwrap();
            }
            recover(&p, 0);
            let json: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
            assert_eq!(json["mcpServers"]["unrelated"]["command"], "user");
            assert_eq!(
                json["mcpServers"]["internal-docs"]["command"],
                "internal-docs-server"
            );
            assert_eq!(status(&p, 0)["apps"][0]["state"], "applied");
        }
    }
    #[test]
    fn interrupted_mcp_edits_restore_the_correct_shared_file_and_selection() {
        for (verb, point) in [
            ("use", "after-exchange:.mcp.json"),
            ("off", "after-exchange:.codex/config.toml"),
            ("off", "after-commit"),
            ("rollback", "after-exchange:.mcp.json"),
        ] {
            let p = TestProject::new().unwrap();
            run(&p, &["install", DOCS], 0);
            mcp_configs(&p);
            if verb != "use" {
                layer(&p, &["use", "docs"], 0);
            }
            edit_mcp_configs(&p, "old", "latest");
            let before = p.snapshot().unwrap();
            let args = if verb == "rollback" {
                vec![verb, "--project", "hp-site"]
            } else {
                vec![verb, "docs", "--project", "hp-site"]
            };
            Paused::start(&p, &args, point, false).kill();
            status(&p, 7);
            recover(&p, 0);
            if point == "after-commit" {
                assert!(status(&p, 0)["selection"].is_null());
                for path in [JSON_CONFIG, TOML_CONFIG] {
                    let text = fs::read_to_string(p.project_dir.join(path)).unwrap();
                    assert!(text.contains("latest") && !text.contains("internal-docs"));
                }
            } else {
                assert_eq!(p.snapshot().unwrap(), before);
                assert_eq!(status(&p, 0)["selection"].is_null(), verb == "use");
            }
        }
    }
    #[test]
    fn interrupted_agent_fusion_and_off_recover_the_expected_stack() {
        for (verb, checkpoint) in [
            ("fusion", "after-publish:.codex/agents/reviewer.toml"),
            ("off", "after-detach:.codex/agents/reviewer.toml"),
            ("off", "after-commit"),
        ] {
            let p = setup_layers();
            run(&p, &["install", EDITOR], 0);
            apply(&p);
            let base = p.snapshot().unwrap();
            if verb == "off" {
                layer(&p, &["fusion", "editor"], 0);
            }
            let before = p.snapshot().unwrap();
            Paused::start(
                &p,
                &[verb, "editor", "--project", "hp-site"],
                checkpoint,
                false,
            )
            .kill();
            status(&p, 7);
            recover(&p, 0);
            assert_eq!(
                p.snapshot().unwrap(),
                if checkpoint == "after-commit" {
                    base
                } else {
                    before
                }
            );
            assert_eq!(
                status(&p, 0)["apps"][1]["hats"].as_array().unwrap().len(),
                if verb == "off" && checkpoint != "after-commit" {
                    2
                } else {
                    1
                }
            );
        }
    }

    #[test]
    fn interrupted_skill_placement_and_removal_recover_files_and_selection() {
        for point in [
            "after-publish:.agents/skills/proofread/SKILL.md",
            "before-commit",
            "after-commit",
        ] {
            let p = TestProject::new().unwrap();
            run(&p, &["install", PROOFREADER], 0);
            let removing = point != "after-publish:.agents/skills/proofread/SKILL.md";
            if removing {
                layer(&p, &["use", "proofreader"], 0);
            }
            let before = p.snapshot().unwrap();
            let verb = if removing { "off" } else { "use" };
            Paused::start(
                &p,
                &[verb, "proofreader", "--project", "hp-site"],
                point,
                false,
            )
            .kill();
            status(&p, 7);
            recover(&p, 0);
            if point == "after-commit" {
                assert_eq!(p.snapshot().unwrap(), p.initial);
                assert!(status(&p, 0)["selection"].is_null());
            } else {
                assert_eq!(p.snapshot().unwrap(), before);
                assert_eq!(status(&p, 0)["selection"].is_object(), removing);
            }
        }
    }

    #[test]
    fn all_projects_tracks_committed_changes_and_clean_recovery() {
        for checkpoint in ["before-commit", "after-commit"] {
            let p = TestProject::new().unwrap();
            install(&p);
            Paused::start(&p, USE, checkpoint, false).kill();
            let committed = checkpoint == "after-commit";
            let list = run(&p, &["status", "--all"], if committed { 7 } else { 0 });
            assert_eq!(
                list["projects"].as_array().unwrap().len(),
                usize::from(committed)
            );
            if committed {
                assert_eq!(list["projects"][0]["state"], "recovery_required");
            }
            recover(&p, 0);
            if !committed {
                apply(&p);
            }
            let before = p.snapshot().unwrap();
            Paused::start(&p, &["clean", "--project", "hp-site"], checkpoint, false).kill();
            let json = p
                .command()
                .args(["status", "--all", "--json"])
                .output()
                .unwrap();
            let text = p.command().args(["status", "--all"]).output().unwrap();
            assert_eq!(text.status.code(), Some(7));
            let diagnostics = String::from_utf8(json.stderr.clone()).unwrap();
            let list = check_output(json, 7);
            let expected = list["projects"][0]["diagnostic"].as_str().unwrap();
            assert!(diagnostics.lines().any(|line| line == expected));
            assert!(
                String::from_utf8(text.stderr)
                    .unwrap()
                    .lines()
                    .any(|line| line == expected)
            );
            assert_eq!(
                list["projects"][0]["hats"]["codex"][0]["id"],
                "studio/marketing"
            );
            recover(&p, 0);
            if committed {
                assert_eq!(p.snapshot().unwrap(), p.initial);
                rollback(&p, 0);
            }
            assert_eq!(p.snapshot().unwrap(), before);
        }
    }

    #[test]
    fn interrupted_first_sync_from_recovers_the_expected_project_state() {
        let sender = TestProject::new().unwrap();
        install(&sender);
        apply(&sender);
        let shared_dir = tempfile::tempdir().unwrap();
        let file = shared_dir.path().join("configuration.json");
        let source = file.to_str().unwrap();
        layer(&sender, &["export", "--output", source], 0);
        for point in ["before-commit", "after-commit"] {
            let receiver = TestProject::new().unwrap();
            install(&receiver);
            Paused::start(
                &receiver,
                &["sync", "--from", source, "--project", "hp-site"],
                point,
                false,
            )
            .kill();
            assert_eq!(status(&receiver, 7)["pending"]["operation"], "sync");
            recover(&receiver, 0);
            if point == "after-commit" {
                assert_eq!(
                    status(&receiver, 0)["selection"]["hat"]["id"],
                    "studio/marketing"
                );
                rollback(&receiver, 0);
            }
            assert!(status(&receiver, 0)["selection"].is_null());
            assert_eq!(receiver.snapshot().unwrap(), receiver.initial);
        }
    }

    #[test]
    fn interrupted_sync_recovers_before_and_after_commit() {
        for point in ["before-commit", "after-commit"] {
            let p = TestProject::new().unwrap();
            install(&p);
            layer(&p, &["use", "marketing", "--runtime", "claude-code"], 0);
            let db = Connection::open(p.data_dir.join("hat.sqlite3")).unwrap();
            db.execute("UPDATE projects SET selection=json_set(selection,'$.hats.codex',json_extract(selection,'$.hats.claude-code'))", []).unwrap();
            align_fixture_history(&db);
            let before = p.snapshot().unwrap();
            Paused::start(&p, &["sync", "--project", "hp-site"], point, false).kill();
            assert_eq!(status(&p, 7)["pending"]["operation"], "sync");
            layer(&p, &["sync"], 7);
            recover(&p, 0);
            if point == "after-commit" {
                assert_eq!(status(&p, 0)["apps"][1]["state"], "applied");
                rollback(&p, 0);
            }
            assert_eq!(status(&p, 0)["apps"][1]["state"], "not_applied");
            assert_eq!(p.snapshot().unwrap(), before);
        }
    }

    #[test]
    fn interrupted_fusion_and_final_off_recover_the_correct_selection() {
        for verb in ["fusion", "off"] {
            for point in ["before-commit", "after-commit"] {
                let p = setup_layers();
                apply(&p);
                let before = p.snapshot().unwrap();
                let name = if verb == "fusion" {
                    "design"
                } else {
                    "marketing"
                };
                Paused::start(&p, &[verb, name, "--project", "hp-site"], point, false).kill();
                assert_eq!(status(&p, 7)["pending"]["operation"], verb);
                recover(&p, 0);
                if point == "after-commit" {
                    let selected = status(&p, 0);
                    if verb == "off" {
                        assert!(selected["selection"].is_null());
                    } else {
                        assert_eq!(selected["apps"][0]["hats"][1]["id"], "studio/design");
                    }
                    rollback(&p, 0);
                }
                assert_eq!(p.snapshot().unwrap(), before);
                assert_eq!(status(&p, 0)["selection"]["hat"]["id"], "studio/marketing");
            }
        }
    }

    #[test]
    fn status_reports_recovery_and_inconsistent_history_together() {
        for point in ["before-commit", "after-commit"] {
            let p = setup_layers();
            apply(&p);
            let before = p.snapshot().unwrap();
            Paused::start(
                &p,
                &["fusion", "design", "--project", "hp-site"],
                point,
                false,
            )
            .kill();
            let pending = status(&p, 7)["pending"].clone();
            let db = Connection::open(p.data_dir.join("hat.sqlite3")).unwrap();
            db.execute("UPDATE history SET after_state = json_remove(after_state, '$.placements[1]') WHERE sequence = (SELECT MAX(sequence) FROM history)", []).unwrap();

            let result = status(&p, 7);
            assert_eq!(result["pending"], pending);
            assert_eq!(result["pending"]["operation"], "fusion");
            assert_eq!(result["pending"]["committed"], point == "after-commit");
            assert!(
                result["record_error"]
                    .as_str()
                    .unwrap()
                    .contains("latest history")
            );
            assert!(
                result["next_action"]
                    .as_str()
                    .unwrap()
                    .contains("hat recover")
            );
            assert!(result["apps"].as_array().unwrap().is_empty());
            let out = p
                .command()
                .args(["status", "--project", "hp-site"])
                .output()
                .unwrap();
            assert_eq!(out.status.code(), Some(7));
            let text = String::from_utf8(out.stderr).unwrap();
            for expected in [
                "latest history",
                "Recovery required for fusion",
                "hat recover",
                pending["backup"].as_str().unwrap(),
            ] {
                assert!(text.contains(expected), "{text}");
            }
            assert!(
                !String::from_utf8(out.stdout)
                    .unwrap()
                    .contains("No hat applied")
            );
            recover(&p, 0);
            assert_eq!(count(&p, "operations"), 0);
            status(&p, 5);
            if point == "before-commit" {
                assert_eq!(p.snapshot().unwrap(), before);
            } else {
                assert!(
                    fs::read_to_string(p.project_dir.join("AGENTS.override.md"))
                        .unwrap()
                        .contains(
                            include_str!("fixtures/my-hats/design/instructions/design.md").trim()
                        )
                );
            }
        }
    }

    #[test]
    fn restoring_after_final_off_can_be_interrupted_and_retried() {
        let p = setup_layers();
        apply(&p);
        let before = p.snapshot().unwrap();
        layer(&p, &["off"], 0);
        Paused::start(
            &p,
            &["rollback", "--project", "hp-site"],
            "before-commit",
            false,
        )
        .kill();
        assert_eq!(status(&p, 7)["pending"]["operation"], "rollback");
        recover(&p, 0);
        assert_eq!(p.snapshot().unwrap(), p.initial);
        assert!(status(&p, 0)["selection"].is_null());
        rollback(&p, 0);
        assert_eq!(p.snapshot().unwrap(), before);
    }

    #[test]
    fn input_change_during_fusion_retries_the_original_operation() {
        let p = setup_layers();
        layer(&p, &["use", "marketing", "--runtime", "claude-code"], 0);
        let args = [
            "fusion",
            "design",
            "--runtime",
            "codex",
            "--project",
            "hp-site",
        ];
        let paused = Paused::start(&p, &args, "before-commit", false);
        fs::write(p.project_dir.join("AGENTS.md"), "updated instructions").unwrap();
        let err = paused.release(3);
        assert!(
            err["message"]
                .as_str()
                .unwrap()
                .contains("retry the original command")
        );
        assert!(!err["message"].as_str().unwrap().contains("hat use"));
        run(&p, &args, 0);
        assert_eq!(
            status(&p, 0)["apps"][0]["hats"][0]["id"],
            "studio/marketing"
        );
    }

    #[test]
    fn interrupted_exchanges_restore_or_keep_the_committed_switch() {
        for (checkpoint, fail) in [
            ("after-exchange:.claude/rules/hat.md", false),
            ("before-publish:AGENTS.override.md", true),
            ("before-commit", false),
            ("after-commit", false),
        ] {
            let project = TestProject::new().unwrap();
            install(&project);
            apply(&project);
            install_design(&project, true);
            let before = project.snapshot().unwrap();
            let paused = Paused::start(&project, SWITCH, checkpoint, fail);
            if fail {
                paused.release(6);
            } else {
                paused.kill();
                status(&project, 7);
                recover(&project, 0);
            }
            let committed = checkpoint == "after-commit";
            let selected = status(&project, 0);
            assert_eq!(
                selected["selection"]["hat"]["id"],
                if committed {
                    "studio/design"
                } else {
                    "studio/marketing"
                }
            );
            assert_eq!(count(&project, "operations"), 0);
            assert_eq!(count(&project, "history"), if committed { 2 } else { 1 });
            if committed {
                rollback(&project, 0);
            }
            assert_eq!(before, project.snapshot().unwrap());
        }
    }

    #[test]
    fn interrupted_switch_rollback_and_a_second_interrupted_recovery_can_resume() {
        let project = TestProject::new().unwrap();
        install(&project);
        apply(&project);
        let original = project.snapshot().unwrap();
        install_design(&project, true);
        run(&project, SWITCH, 0);
        let switched = project.snapshot().unwrap();
        Paused::start(
            &project,
            ROLLBACK,
            "after-exchange:AGENTS.override.md",
            false,
        )
        .kill();
        Paused::start(
            &project,
            &["recover", "--project", "hp-site"],
            "after-restore:AGENTS.override.md",
            false,
        )
        .kill();
        recover(&project, 0);
        assert_eq!(project.snapshot().unwrap(), switched);
        assert_eq!(
            status(&project, 0)["selection"]["hat"]["id"],
            "studio/design"
        );
        assert_eq!(count(&project, "history"), 2);
        rollback(&project, 0);
        assert_eq!(project.snapshot().unwrap(), original);
    }

    #[test]
    fn switch_recovery_preserves_later_edits_to_original_and_generated_files() {
        let project = TestProject::new().unwrap();
        install(&project);
        apply(&project);
        install_design(&project, true);
        let before = project.snapshot().unwrap();
        let base = project.project_dir.join("AGENTS.md");
        let input = fs::read(&base).unwrap();
        let output = project.project_dir.join(CODEX);
        Paused::start(&project, SWITCH, "after-exchange:AGENTS.override.md", false).kill();
        fs::write(&output, b"a later manual edit").unwrap();
        recover(&project, 7);
        assert_eq!(fs::read(&output).unwrap(), b"a later manual edit");
        let saved = project.project_dir.join("saved-edit");
        fs::rename(&output, &saved).unwrap();
        fs::write(&base, b"a newer original").unwrap();
        recover(&project, 7);
        assert!(!output.exists());
        assert_eq!(fs::read(&base).unwrap(), b"a newer original");
        assert_eq!(fs::read(&saved).unwrap(), b"a later manual edit");
        fs::write(&base, input).unwrap();
        fs::rename(saved, project.data_dir.join("saved-edit")).unwrap();
        recover(&project, 0);
        assert_eq!(project.snapshot().unwrap(), before);
        assert_eq!(count(&project, "history"), 1);
    }

    #[test]
    fn switch_restores_an_editor_save_that_races_with_exchange() {
        let project = TestProject::new().unwrap();
        install(&project);
        apply(&project);
        install_design(&project, true);
        let old_claude = fs::read(project.project_dir.join(CLAUDE)).unwrap();
        let paused = Paused::start(&project, SWITCH, "before-publish:AGENTS.override.md", false);
        let replacement = project.project_dir.join("save");
        fs::write(&replacement, b"editor save").unwrap();
        fs::rename(replacement, project.project_dir.join(CODEX)).unwrap();
        paused.release(3);
        assert_eq!(
            fs::read(project.project_dir.join(CODEX)).unwrap(),
            b"editor save"
        );
        assert_eq!(
            fs::read(project.project_dir.join(CLAUDE)).unwrap(),
            old_claude
        );
        assert_eq!(count(&project, "history"), 1);
    }

    #[test]
    fn concurrent_save_to_shared_mcp_preserves_the_added_server() {
        let p = TestProject::new().unwrap();
        run(&p, &["install", DOCS], 0);
        mcp_configs(&p);
        let before = fs::read(p.project_dir.join(TOML_CONFIG)).unwrap();
        let paused = Paused::start(
            &p,
            &["fusion", "docs", "--project", "hp-site"],
            "before-publish:.mcp.json",
            false,
        );
        let mcp = p.project_dir.join(JSON_CONFIG);
        let edited = fs::read_to_string(&mcp).unwrap().replacen(
            "\"team\" :",
            "\"new-server\": {\"command\": \"local\"}, \"team\" :",
            1,
        );
        assert!(edited.contains("new-server"));
        fs::write(&mcp, &edited).unwrap();
        paused.release(3);
        assert_eq!(fs::read_to_string(mcp).unwrap(), edited);
        assert_eq!(fs::read(p.project_dir.join(TOML_CONFIG)).unwrap(), before);
        assert!(status(&p, 0)["selection"].is_null());
        assert_eq!(count(&p, "history"), 0);
    }

    #[test]
    fn concurrent_save_to_managed_skill_survives_version_update() {
        let p = TestProject::new().unwrap();
        run(&p, &["install", PROOFREADER], 0);
        layer(&p, &["use", "proofreader"], 0);
        let source = p.hat_dir.with_file_name("proofreader");
        let manifest = source.join("hat.yaml");
        fs::write(
            &manifest,
            fs::read_to_string(&manifest)
                .unwrap()
                .replace("1.0.0", "2.0.0"),
        )
        .unwrap();
        let rules = source.join("skills/proofread/SKILL.md");
        fs::write(&rules, fs::read_to_string(&rules).unwrap() + "\nNew rule\n").unwrap();
        run(&p, &["install", PROOFREADER], 0);
        let before = fs::read(p.project_dir.join(CLAUDE_SKILL)).unwrap();
        let paused = Paused::start(
            &p,
            &["update", "--to", "2.0.0", "--project", "hp-site"],
            &format!("before-publish:{CODEX_SKILL}"),
            false,
        );
        let skill = p.project_dir.join(CODEX_SKILL);
        let edited = fs::read_to_string(&skill).unwrap() + "\nMy correction\n";
        fs::write(&skill, &edited).unwrap();
        paused.release(3);
        assert_eq!(fs::read_to_string(skill).unwrap(), edited);
        assert_eq!(fs::read(p.project_dir.join(CLAUDE_SKILL)).unwrap(), before);
        assert_eq!(status(&p, 0)["selection"]["hat"]["version"], "1.0.0");
        assert_eq!(count(&p, "history"), 1);
    }

    #[test]
    fn failed_second_runtime_write_preserves_selection_and_allows_retry() {
        for verb in ["use", "fusion", "off"] {
            let p = setup_layers();
            apply(&p);
            if verb == "off" {
                layer(&p, &["fusion", "design"], 0);
            }
            let state = status(&p, 0)["apps"].clone();
            let before = p.snapshot().unwrap();
            let history = count(&p, "history");
            let args = [verb, "design", "--project", "hp-site"];
            let paused = Paused::start(&p, &args, "before-publish:AGENTS.override.md", true);
            paused.release(6);
            assert_eq!(status(&p, 0)["apps"], state);
            assert_eq!(p.snapshot().unwrap(), before);
            assert_eq!(count(&p, "history"), history);
            run(&p, &args, 0);
            assert_eq!(count(&p, "history"), history + 1);
        }
    }

    #[test]
    fn recovery_reclaims_only_the_empty_prepublication_staging_directory() {
        for args in [USE, ROLLBACK] {
            let project = TestProject::new().unwrap();
            install(&project);
            if args == ROLLBACK {
                apply(&project);
            }
            let before = project.snapshot().unwrap();
            Paused::start(&project, args, "after-work-mkdir", false).kill();
            let pending = status(&project, 7);
            let work = Path::new(pending["pending"]["backup"].as_str().unwrap());
            assert!(work.is_dir());
            let unknown = work.join("user-file");
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(work, fs::Permissions::from_mode(0o700)).unwrap();
            fs::write(&unknown, "keep").unwrap();
            fs::set_permissions(work, fs::Permissions::from_mode(0o500)).unwrap();
            recover(&project, 7);
            assert_eq!(fs::read_to_string(&unknown).unwrap(), "keep");
            fs::set_permissions(work, fs::Permissions::from_mode(0o700)).unwrap();
            fs::remove_file(unknown).unwrap();
            fs::set_permissions(work, fs::Permissions::from_mode(0o500)).unwrap();
            recover(&project, 0);
            assert_eq!(before, project.snapshot().unwrap());
            recover(&project, 0);
        }
    }

    #[test]
    fn recover_reclaims_a_complete_staged_entry_written_before_its_identity_was_saved() {
        for path in [".claude/rules", CODEX] {
            let p = TestProject::new().unwrap();
            install(&p);
            Paused::start(&p, USE, &format!("after-stage-write:{path}"), false).kill();
            assert_eq!(status(&p, 7)["pending"]["operation"], "use");
            assert_eq!(recover(&p, 0)["operation"], "use");
            assert_eq!(p.snapshot().unwrap(), p.initial);
            assert_eq!(count(&p, "history"), 0);
        }

        let p = TestProject::new().unwrap();
        install(&p);
        apply(&p);
        let before = p.snapshot().unwrap();
        let selection = status(&p, 0)["selection"].clone();
        install_updated_marketing(&p);
        Paused::start(
            &p,
            &["update", "--to", "2.0.0", "--project", "hp-site"],
            "after-stage-write:AGENTS.override.md",
            false,
        )
        .kill();
        assert_eq!(status(&p, 7)["pending"]["operation"], "update");
        assert_eq!(recover(&p, 0)["operation"], "update");
        assert_eq!(status(&p, 0)["selection"], selection);
        assert_eq!(p.snapshot().unwrap(), before);
        assert_eq!(count(&p, "history"), 1);
    }

    #[test]
    fn recover_keeps_a_staged_mcp_file_if_its_permissions_or_contents_changed() {
        use std::os::unix::fs::PermissionsExt;

        let p = TestProject::new().unwrap();
        run(&p, &["install", DOCS], 0);
        mcp_configs(&p);
        edit_mcp_configs(&p, "old", "unowned-private-token");
        let config = p.project_dir.join(TOML_CONFIG);
        fs::set_permissions(&config, fs::Permissions::from_mode(0o640)).unwrap();
        let before = p.snapshot().unwrap();
        Paused::start(
            &p,
            &["use", "docs", "--project", "hp-site", "--runtime", "codex"],
            "after-stage-write:.codex/config.toml",
            false,
        )
        .kill();
        let pending = status(&p, 7);
        let stage = Path::new(pending["pending"]["backup"].as_str().unwrap()).join("entry-0");
        let staged = fs::read(&stage).unwrap();
        let db = Connection::open(p.data_dir.join("hat.sqlite3")).unwrap();
        for query in [
            "SELECT count(*) FROM blobs WHERE instr(bytes, 'unowned-private-token') > 0",
            "SELECT count(*) FROM operations WHERE instr(journal, 'unowned-private-token') > 0",
        ] {
            assert_eq!(
                db.query_row(query, [], |row| row.get::<_, i64>(0)).unwrap(),
                0
            );
        }
        drop(db);

        fs::set_permissions(&stage, fs::Permissions::from_mode(0o600)).unwrap();
        let diagnostic = recover(&p, 7);
        assert!(!diagnostic.to_string().contains("unowned-private-token"));
        assert_eq!(fs::read(&stage).unwrap(), staged);
        fs::set_permissions(&stage, fs::Permissions::from_mode(0o640)).unwrap();
        fs::write(&stage, b"keep this edit").unwrap();
        recover(&p, 7);
        assert_eq!(fs::read(&stage).unwrap(), b"keep this edit");

        fs::write(&stage, staged).unwrap();
        recover(&p, 0);
        assert_eq!(p.snapshot().unwrap(), before);
        assert_eq!(
            fs::metadata(&config).unwrap().permissions().mode() & 0o777,
            0o640
        );
    }

    #[test]
    fn recover_does_not_treat_a_moved_preexisting_parent_as_already_removed() {
        for existing in [".claude", ".claude/rules"] {
            let p = TestProject::new().unwrap();
            install(&p);
            fs::create_dir_all(p.project_dir.join(existing)).unwrap();
            let original_parent = p.project_dir.join(".claude");
            fs::write(original_parent.join("local.md"), "keep local rules").unwrap();
            let before = p.snapshot().unwrap();
            Paused::start(&p, USE, "before-commit", false).kill();
            let moved = p.project_dir.join("moved-claude");
            fs::rename(&original_parent, &moved).unwrap();
            let diagnostic = recover(&p, 7);
            assert!(
                diagnostic["message"]
                    .as_str()
                    .unwrap()
                    .contains("pre-existing parent")
            );
            assert!(moved.join("rules/hat.md").is_file());
            assert_eq!(
                fs::read_to_string(moved.join("local.md")).unwrap(),
                "keep local rules"
            );
            assert_eq!(status(&p, 7)["pending"]["operation"], "use");

            fs::rename(&moved, &original_parent).unwrap();
            recover(&p, 0);
            assert_eq!(p.snapshot().unwrap(), before);
        }
    }

    #[test]
    fn recover_distinguishes_a_moved_hat_directory_from_completed_cleanup() {
        let p = TestProject::new().unwrap();
        install(&p);
        Paused::start(&p, USE, "before-commit", false).kill();
        let created = p.project_dir.join(".claude");
        let moved = p.project_dir.join("moved-claude");
        fs::rename(&created, &moved).unwrap();
        let diagnostic = recover(&p, 7);
        assert!(
            diagnostic["message"]
                .as_str()
                .unwrap()
                .contains("created parent")
        );
        assert!(moved.join("rules/hat.md").is_file());
        fs::rename(moved, &created).unwrap();

        Paused::start(
            &p,
            &["recover", "--project", "hp-site"],
            "after-recover-create:.claude",
            false,
        )
        .kill();
        assert!(!created.exists());
        assert_eq!(status(&p, 7)["pending"]["operation"], "use");
        recover(&p, 0);
        assert_eq!(p.snapshot().unwrap(), p.initial);
    }

    #[test]
    fn recover_resumes_use_and_rollback_with_a_legacy_selection_in_the_journal() {
        for command in [SWITCH, ROLLBACK] {
            let project = TestProject::new().unwrap();
            install(&project);
            install_design(&project, true);
            apply(&project);
            let applied = project.snapshot().unwrap();
            Paused::start(&project, command, "before-commit", false).kill();
            let db = Connection::open(project.data_dir.join("hat.sqlite3")).unwrap();
            db.execute(
            "UPDATE operations SET journal = json_remove(journal, '$.render_version', '$.previous.render_version', '$.previous.hats')",
            [],
        )
        .unwrap();
            db.execute(
            "UPDATE projects SET selection = json_remove(selection, '$.render_version', '$.hats')",
            [],
        )
        .unwrap();
            assert_eq!(status(&project, 7)["pending"]["operation"], command[0]);
            recover(&project, 0);
            assert_eq!(project.snapshot().unwrap(), applied);
            assert_eq!(
                status(&project, 0)["apps"][1]["hats"][0]["id"],
                "studio/marketing"
            );
            assert_eq!(count(&project, "history"), 1);
        }
    }

    #[test]
    fn recover_accepts_a_private_empty_reservation_from_the_previous_journal_format() {
        use std::os::unix::fs::PermissionsExt;
        let project = TestProject::new().unwrap();
        install(&project);
        Paused::start(&project, USE, "after-work-mkdir", false).kill();
        let pending = status(&project, 7);
        let work = Path::new(pending["pending"]["backup"].as_str().unwrap());
        fs::set_permissions(work, fs::Permissions::from_mode(0o700)).unwrap();
        // A new reservation with the wrong mode must be left alone.
        recover(&project, 7);
        assert!(work.is_dir());
        let db = Connection::open(project.data_dir.join("hat.sqlite3")).unwrap();
        db.execute(
            "UPDATE operations SET journal = json_remove(journal, '$.read_only_reservation')",
            [],
        )
        .unwrap();
        recover(&project, 0);
        assert_eq!(project.snapshot().unwrap(), project.initial);
    }

    #[test]
    fn editing_the_input_during_rollback_recovery_retires_the_stale_override() {
        let project = TestProject::new().unwrap();
        install(&project);
        apply(&project);
        Paused::start(&project, ROLLBACK, "before-commit", false).kill();
        let original = project.project_dir.join("AGENTS.md");
        let previous = fs::read(&original).unwrap();
        let paused = Paused::start(
            &project,
            &["recover", "--project", "hp-site"],
            "after-restore:AGENTS.override.md",
            false,
        );
        fs::write(&original, "updated during recovery").unwrap();
        paused.release(7);
        assert!(!project.project_dir.join(CODEX).exists());
        let pending = status(&project, 7);
        let backup = Path::new(pending["pending"]["backup"].as_str().unwrap());
        assert!(backup.join("entry-1").is_file());
        fs::write(original, previous).unwrap();
        recover(&project, 0);
        rollback(&project, 0);
        assert_eq!(project.snapshot().unwrap(), project.initial);
    }

    #[test]
    fn active_writer_is_busy_but_a_dead_writer_needs_recovery() {
        let project = TestProject::new().unwrap();
        install(&project);
        let paused = Paused::start(&project, USE, "before-commit", false);
        let busy = status(&project, 0);
        assert_eq!(busy["in_progress"], true);
        assert!(busy["pending"].is_null());
        paused.kill();
        assert_eq!(status(&project, 7)["in_progress"], false);
        recover(&project, 0);
    }

    #[test]
    fn recovering_a_rollback_checks_the_original_codex_input_before_restoring() {
        for had_original in [true, false] {
            let project = TestProject::new().unwrap();
            let original = project.project_dir.join("AGENTS.md");
            let bytes = fs::read(&original).unwrap();
            if !had_original {
                fs::remove_file(&original).unwrap();
            }
            install(&project);
            apply(&project);
            Paused::start(&project, ROLLBACK, "before-commit", false).kill();
            fs::write(&original, b"new project instruction").unwrap();
            let error = recover(&project, 7);
            assert!(error["message"].as_str().unwrap().contains("AGENTS.md"));
            assert!(!project.project_dir.join(CODEX).exists());
            assert_eq!(fs::read(&original).unwrap(), b"new project instruction");
            assert!(project.project_dir.join(CLAUDE).exists());
            status(&project, 7);
            if had_original {
                let replacement = project.project_dir.join("saved.md");
                fs::write(&replacement, bytes).unwrap();
                fs::rename(replacement, original).unwrap();
            } else {
                fs::remove_file(original).unwrap();
            }
            recover(&project, 0);
            assert_eq!(status(&project, 0)["apps"][1]["state"], "applied");
        }
    }

    #[test]
    fn second_application_write_failure_is_reversed_and_returns_six() {
        let project = TestProject::new().unwrap();
        install(&project);
        let paused = Paused::start(&project, USE, "before-publish:AGENTS.override.md", true);
        assert!(project.project_dir.join(CLAUDE).exists());
        assert!(!project.project_dir.join(CODEX).exists());
        assert!(
            paused.release(6)["message"]
                .as_str()
                .unwrap()
                .contains("injected write failure")
        );
        assert_eq!(project.snapshot().unwrap(), project.initial);
        assert!(status(&project, 0)["selection"].is_null());
        assert_eq!(count(&project, "operations"), 0);
        assert_eq!(count(&project, "history"), 0);
        apply(&project);
    }

    #[test]
    fn sigkill_after_both_outputs_before_commit_requires_recovery_and_reverts_both() {
        let project = TestProject::new().unwrap();
        install(&project);
        let hashes = original_hashes(&project);
        let paused = Paused::start(&project, USE, "before-commit", false);
        assert!(project.project_dir.join(CLAUDE).exists());
        assert!(project.project_dir.join(CODEX).exists());
        assert!(
            run(&project, ROLLBACK, 3)["message"]
                .as_str()
                .unwrap()
                .contains("another Hat operation")
        );
        paused.kill();

        let interrupted = status(&project, 7);
        assert_eq!(interrupted["pending"]["operation"], "use");
        assert_eq!(interrupted["pending"]["committed"], false);
        assert!(interrupted["selection"].is_null());
        run(&project, USE, 7);
        assert_eq!(recover(&project, 0)["operation"], "use");
        assert!(recover(&project, 0)["operation"].is_null());
        assert_eq!(project.snapshot().unwrap(), project.initial);
        assert_eq!(original_hashes(&project), hashes);
        assert_eq!(count(&project, "projects"), 0);
        assert_eq!(count(&project, "history"), 0);
        assert_eq!(count(&project, "operations"), 0);
    }

    #[test]
    fn sigkill_during_rollback_reinstates_files_and_retains_the_previous_selection() {
        for checkpoint in ["after-detach:.claude/rules/hat.md", "before-commit"] {
            let project = TestProject::new().unwrap();
            install(&project);
            let selected = apply(&project)["selection"].clone();
            let before = project.snapshot().unwrap();
            let paused = Paused::start(&project, ROLLBACK, checkpoint, false);
            assert!(!project.project_dir.join(CLAUDE).exists());
            if checkpoint == "before-commit" {
                assert!(!project.project_dir.join(".claude").exists());
                assert!(!project.project_dir.join(CODEX).exists());
            }
            paused.kill();
            let interrupted = status(&project, 7);
            assert_eq!(interrupted["pending"]["operation"], "rollback");
            assert_eq!(interrupted["selection"], selected);
            assert_eq!(recover(&project, 0)["operation"], "rollback");
            assert_eq!(project.snapshot().unwrap(), before);
            assert_eq!(status(&project, 0)["selection"], selected);
            assert_eq!(count(&project, "history"), 1);
            rollback(&project, 0);
            assert_eq!(project.snapshot().unwrap(), project.initial);
        }
    }

    #[test]
    fn competing_output_creation_is_preserved_and_the_other_output_is_reverted() {
        let project = TestProject::new().unwrap();
        install(&project);
        let paused = Paused::start(&project, USE, "before-publish:AGENTS.override.md", false);
        assert!(project.project_dir.join(CLAUDE).exists());
        fs::write(project.project_dir.join(CODEX), b"externally created").unwrap();
        paused.release(3);
        assert_eq!(
            fs::read(project.project_dir.join(CODEX)).unwrap(),
            b"externally created"
        );
        assert!(!project.project_dir.join(".claude").exists());
        assert!(status(&project, 0)["selection"].is_null());
        assert_eq!(count(&project, "history"), 0);
    }

    #[test]
    fn external_change_between_removal_check_and_rename_is_restored() {
        let project = TestProject::new().unwrap();
        install(&project);
        apply(&project);
        let paused = Paused::start(
            &project,
            ROLLBACK,
            "before-detach-rename:AGENTS.override.md",
            false,
        );
        let replacement = project.data_dir.join("replacement");
        fs::write(&replacement, b"atomically edited").unwrap();
        fs::rename(replacement, project.project_dir.join(CODEX)).unwrap();
        paused.release(3);
        assert_eq!(
            fs::read(project.project_dir.join(CODEX)).unwrap(),
            b"atomically edited"
        );
        assert!(project.project_dir.join(CLAUDE).exists());
        assert_eq!(status(&project, 0)["apps"][1]["state"], "modified");
        assert_eq!(count(&project, "history"), 1);
    }

    #[test]
    fn recovery_preserves_the_backup_and_a_concurrent_replacement_when_both_exist() {
        let project = TestProject::new().unwrap();
        install(&project);
        apply(&project);
        let before = project.snapshot().unwrap();
        let generated = fs::read(project.project_dir.join(CODEX)).unwrap();
        let paused = Paused::start(&project, ROLLBACK, "after-detach:AGENTS.override.md", false);
        fs::write(project.project_dir.join(CODEX), b"external replacement").unwrap();
        paused.kill();
        let pending = status(&project, 7)["pending"].clone();
        let backup = PathBuf::from(pending["backup"].as_str().unwrap());
        let error = recover(&project, 7);
        let message = error["message"].as_str().unwrap();
        assert!(
            message.contains("AGENTS.override.md") && message.contains(backup.to_str().unwrap())
        );
        assert_eq!(
            fs::read(project.project_dir.join(CODEX)).unwrap(),
            b"external replacement"
        );
        assert_eq!(fs::read(backup.join("entry-1")).unwrap(), generated);
        fs::rename(
            project.project_dir.join(CODEX),
            project.data_dir.join("saved-external-file"),
        )
        .unwrap();
        recover(&project, 0);
        assert_eq!(project.snapshot().unwrap(), before);
        assert_eq!(
            fs::read(project.data_dir.join("saved-external-file")).unwrap(),
            b"external replacement"
        );
        assert_eq!(count(&project, "operations"), 0);
    }

    #[test]
    fn original_changed_before_commit_is_preserved_and_stale_outputs_are_reverted() {
        let project = TestProject::new().unwrap();
        install(&project);
        let paused = Paused::start(&project, USE, "before-commit", false);
        fs::write(project.project_dir.join("AGENTS.md"), b"new original").unwrap();
        paused.release(3);
        assert_eq!(
            fs::read(project.project_dir.join("AGENTS.md")).unwrap(),
            b"new original"
        );
        assert!(!project.project_dir.join(".claude").exists());
        assert!(!project.project_dir.join(CODEX).exists());
        assert!(status(&project, 0)["selection"].is_null());
    }
    #[test]
    fn persisted_commit_succeeds_after_an_error_when_cleanup_completes() {
        let project = TestProject::new().unwrap();
        install(&project);
        let result = Paused::start(&project, USE, "after-commit", true).release(0);
        assert_eq!(result["changed"], true);
        assert_eq!(result["selection"], status(&project, 0)["selection"]);
        assert_eq!(count(&project, "operations"), 0);
        assert_eq!(count(&project, "history"), 1);
        assert!(
            project.project_dir.join(CLAUDE).is_file() && project.project_dir.join(CODEX).is_file()
        );
        let result = Paused::start(&project, ROLLBACK, "after-commit", true).release(0);
        assert_eq!(result["changed"], true);
        assert!(status(&project, 0)["selection"].is_null());
        assert_eq!(project.snapshot().unwrap(), project.initial);
        assert_eq!(count(&project, "operations"), 0);
        assert_eq!(count(&project, "history"), 2);
    }

    #[test]
    fn committed_application_requires_recovery_if_cleanup_is_blocked() {
        let project = TestProject::new().unwrap();
        install(&project);
        let paused = Paused::start(&project, USE, "after-commit", true);
        let work = fs::read_dir(&project.project_dir)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .find(|path| {
                path.file_name()
                    .unwrap()
                    .as_encoded_bytes()
                    .starts_with(b".hat-operation-")
            })
            .unwrap();
        let extra = work.join("user-file");
        fs::write(&extra, b"preserve").unwrap();
        paused.release(7);
        let pending = status(&project, 7);
        assert_eq!(pending["pending"]["committed"], true);
        assert_eq!(
            pending["pending"]["backup"],
            work.canonicalize().unwrap().to_str().unwrap()
        );
        assert_eq!(fs::read(&extra).unwrap(), b"preserve");
        assert_eq!(count(&project, "history"), 1);
        fs::remove_file(&extra).unwrap();
        recover(&project, 0);
        assert!(status(&project, 0)["selection"].is_object());
        assert_eq!(count(&project, "operations"), 0);
        assert_eq!(count(&project, "history"), 1);
    }

    #[test]
    fn commit_survives_process_death_during_final_cleanup() {
        let project = TestProject::new().unwrap();
        let hat = install(&project);
        Paused::start(&project, USE, "after-commit", false).kill();
        let applied = status(&project, 7);
        assert_eq!(applied["pending"]["committed"], true);
        assert_registered_hat(&applied["selection"]["hat"], &hat);
        assert_eq!(recover(&project, 0)["operation"], "use");
        assert!(project.project_dir.join(CLAUDE).is_file());
        assert!(project.project_dir.join(CODEX).is_file());
        assert_eq!(count(&project, "history"), 1);

        Paused::start(&project, ROLLBACK, "after-commit", false).kill();
        let removed = status(&project, 7);
        assert_eq!(removed["pending"]["committed"], true);
        assert!(removed["selection"].is_null());
        assert_eq!(recover(&project, 0)["operation"], "rollback");
        assert_eq!(project.snapshot().unwrap(), project.initial);
        assert_eq!(count(&project, "history"), 2);
        assert_eq!(count(&project, "operations"), 0);
    }

    #[test]
    fn different_data_directories_cannot_write_the_same_project_at_once() {
        let project = TestProject::new().unwrap();
        install(&project);
        let other_store = project.data_dir.join("other-store");
        check_output(
            project
                .command()
                .env("HAT_DATA_DIR", &other_store)
                .args(["install", "./my-hats/marketing", "--json"])
                .output()
                .unwrap(),
            0,
        );
        let paused = Paused::start(&project, USE, "before-publish:AGENTS.override.md", false);
        let error = check_output(
            project
                .command()
                .env("HAT_DATA_DIR", &other_store)
                .args(USE)
                .arg("--json")
                .output()
                .unwrap(),
            3,
        );
        assert!(
            error["message"]
                .as_str()
                .unwrap()
                .contains("another Hat operation")
        );
        paused.release(0);
        rollback(&project, 0);
        assert_eq!(project.snapshot().unwrap(), project.initial);
    }
}

const PROOFREADER: &str = "my-hats/proofreader";
const CODEX_SKILL: &str = ".agents/skills/proofread/SKILL.md";
const CLAUDE_SKILL: &str = ".claude/skills/proofread/SKILL.md";

#[test]
fn local_skill_snapshot_preserves_attachments_and_only_removes_managed_files() {
    use std::os::unix::fs::PermissionsExt;
    let p = TestProject::new().unwrap();
    let source = p
        .hat_dir
        .with_file_name("proofreader")
        .join("skills/proofread");
    fs::create_dir(source.join("scripts")).unwrap();
    let script = source.join("scripts/tool");
    fs::write(&script, [255, 0, 10]).unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o700)).unwrap();
    run(&p, &["install", PROOFREADER], 0);
    fs::set_permissions(&script, fs::Permissions::from_mode(0o600)).unwrap();
    run(&p, &["install", PROOFREADER], 3);
    fs::remove_dir_all(&source).unwrap();
    let preview = layer(&p, &["use", "proofreader", "--dry-run"], 0);
    assert_eq!(preview["files"].as_array().unwrap().len(), 4);
    assert_eq!(p.snapshot().unwrap(), p.initial);
    layer(&p, &["use", "proofreader"], 0);
    let tool = p.project_dir.join(".agents/skills/proofread/scripts/tool");
    assert_eq!(fs::read(&tool).unwrap(), [255, 0, 10]);
    assert_ne!(fs::metadata(&tool).unwrap().permissions().mode() & 0o111, 0);
    assert!(!p.project_dir.join("AGENTS.override.md").exists());
    assert!(!p.project_dir.join(".claude/rules/hat.md").exists());
    fs::set_permissions(&tool, fs::Permissions::from_mode(0o600)).unwrap();
    assert_eq!(status(&p, 0)["apps"][1]["state"], "modified");
    let issue = layer(&p, &["off", "proofreader"], 3);
    assert!(
        issue["issues"][0]["reason"]
            .as_str()
            .unwrap()
            .contains("executable permission changed")
    );
    fs::set_permissions(&tool, fs::Permissions::from_mode(0o700)).unwrap();
    let extra = tool.with_file_name("mine");
    fs::write(&extra, "mine").unwrap();
    let applied = p.snapshot().unwrap();
    layer(&p, &["off", "proofreader"], 0);
    assert!(extra.is_file());
    assert!(!tool.exists());
    assert!(!p.project_dir.join(CLAUDE_SKILL).exists());
    rollback(&p, 0);
    assert_eq!(p.snapshot().unwrap(), applied);
    assert_ne!(fs::metadata(tool).unwrap().permissions().mode() & 0o111, 0);
}

#[test]
fn same_skill_blocks_fusion_before_writes_but_can_be_switched_or_used_in_separate_apps() {
    let p = TestProject::new().unwrap();
    run(&p, &["install", PROOFREADER], 0);
    let manifest = p.hat_dir.with_file_name("proofreader").join("hat.yaml");
    fs::write(
        &manifest,
        fs::read_to_string(&manifest)
            .unwrap()
            .replace("studio/proofreader", "studio/editor"),
    )
    .unwrap();
    run(&p, &["install", PROOFREADER], 0);
    layer(&p, &["use", "proofreader", "--runtime", "codex"], 0);
    let before = p.snapshot().unwrap();
    let issue = layer(&p, &["fusion", "editor", "--runtime", "both"], 3);
    assert_eq!(issue["issues"][0]["path"], CODEX_SKILL);
    for owner in [
        "studio/editor",
        "studio/proofreader",
        "self/skills/proofread",
    ] {
        assert!(
            issue["issues"][0]["reason"]
                .as_str()
                .unwrap()
                .contains(owner)
        );
    }
    assert_eq!(p.snapshot().unwrap(), before);
    assert_eq!(count(&p, "history"), 1);
    layer(&p, &["fusion", "editor", "--runtime", "claude-code"], 0);
    assert!(p.project_dir.join(CLAUDE_SKILL).is_file());
    layer(&p, &["use", "editor", "--runtime", "codex"], 0);
    assert_eq!(p.snapshot().unwrap(), before);
    assert_eq!(status(&p, 0)["apps"][1]["hats"][0]["id"], "studio/editor");
}

#[test]
fn local_skill_conflicts_and_manual_edits_keep_the_whole_project_intact() {
    let p = setup_layers();
    run(&p, &["install", PROOFREADER], 0);
    apply(&p);
    let user_skill = p.project_dir.join(CODEX_SKILL);
    fs::create_dir_all(user_skill.parent().unwrap()).unwrap();
    let before = p.snapshot().unwrap();
    layer(&p, &["fusion", "proofreader"], 3);
    assert_eq!(p.snapshot().unwrap(), before);
    fs::remove_dir(user_skill.parent().unwrap()).unwrap();
    layer(&p, &["fusion", "proofreader"], 0);
    fs::write(&user_skill, "a user edit\n").unwrap();
    let before = p.snapshot().unwrap();
    assert_eq!(status(&p, 0)["apps"][1]["path"], CODEX_SKILL);
    for args in [vec!["off", "proofreader"], vec!["use", "design"]] {
        let issues = layer(&p, &args, 3);
        assert!(issues["issues"].as_array().unwrap().iter().any(|i| i["path"]==CODEX_SKILL && i["reason"].as_str().unwrap().contains("line")));
        assert_eq!(p.snapshot().unwrap(), before);
    }
    rollback(&p, 3);
    assert_eq!(p.snapshot().unwrap(), before);
}

#[test]
fn skill_requires_its_entry_point_and_refuses_source_and_project_symlinks() {
    use std::os::unix::fs::symlink;
    let p = TestProject::new().unwrap();
    let source = p
        .hat_dir
        .with_file_name("proofreader")
        .join("skills/proofread");
    let entry = source.join("SKILL.md");
    let bytes = fs::read(&entry).unwrap();
    fs::remove_file(&entry).unwrap();
    run(&p, &["install", PROOFREADER], 2);
    symlink(p.project_dir.join("AGENTS.md"), &entry).unwrap();
    run(&p, &["install", PROOFREADER], 2);
    fs::remove_file(&entry).unwrap();
    fs::write(&entry, bytes).unwrap();
    run(&p, &["install", PROOFREADER], 0);
    symlink(&source, p.project_dir.join(".agents")).unwrap();
    let before = p.snapshot().unwrap();
    layer(&p, &["use", "proofreader"], 3);
    assert_eq!(p.snapshot().unwrap(), before);
}

#[test]
fn switching_a_mixed_hat_replaces_its_skill_and_rollback_restores_the_old_tree() {
    let p = TestProject::new().unwrap();
    let manifest = p.hat_dir.join("hat.yaml");
    let first = fs::read_to_string(&manifest).unwrap()
        + "  - { from: self, kind: skills, path: skills/proofread }\n";
    fs::write(&manifest, &first).unwrap();
    let skill = p.hat_dir.join("skills/proofread");
    fs::create_dir_all(&skill).unwrap();
    let header = "---\nname: proofread\ndescription: Proofread release notes.\n---\n";
    fs::write(skill.join("SKILL.md"), format!("{header}First revision")).unwrap();
    fs::write(skill.join("old.txt"), "original attachment").unwrap();
    install(&p);
    apply(&p);
    let before = p.snapshot().unwrap();
    fs::write(&manifest, first.replace("1.2.0", "1.3.0")).unwrap();
    fs::write(skill.join("SKILL.md"), format!("{header}Second revision")).unwrap();
    fs::remove_file(skill.join("old.txt")).unwrap();
    fs::write(skill.join("new.txt"), "new attachment").unwrap();
    install(&p);
    layer(&p, &["use", "marketing"], 0);
    for entry in [CLAUDE_SKILL, CODEX_SKILL] {
        let entry = p.project_dir.join(entry);
        assert_eq!(
            fs::read_to_string(&entry).unwrap(),
            format!("{header}Second revision")
        );
        assert!(!entry.with_file_name("old.txt").exists());
        assert!(entry.with_file_name("new.txt").is_file());
    }
    rollback(&p, 0);
    assert_eq!(p.snapshot().unwrap(), before);
}

const EDITOR: &str = "my-hats/editor";
const CODEX_AGENT: &str = ".codex/agents/reviewer.toml";
const CLAUDE_AGENT: &str = ".claude/agents/reviewer.md";

#[test]
fn agent_snapshot_renders_each_format_and_survives_off_and_rollback() {
    let p = setup_layers();
    let author = p.hat_dir.with_file_name("editor");
    let path = author.join("agents/reviewer.yaml");
    let definition = "description: 'Review: terminology and quotes'\ninstructions: |\n  Start with \"review\".\n  ---\n  Finish.\n";
    fs::write(&path, definition).unwrap();
    run(&p, &["install", EDITOR], 0);
    fs::write(&path, definition.replace("Finish.", "Stop.")).unwrap();
    run(&p, &["install", EDITOR], 3);
    fs::remove_dir_all(author).unwrap();
    let preview = layer(&p, &["use", "editor", "--dry-run"], 0);
    assert_eq!(preview["files"].as_array().unwrap().len(), 2);
    assert_eq!(p.snapshot().unwrap(), p.initial);
    layer(&p, &["use", "editor"], 0);
    let text = fs::read_to_string(p.project_dir.join(CLAUDE_AGENT)).unwrap();
    let (header, body) = text
        .strip_prefix("---\n")
        .unwrap()
        .split_once("\n---\n")
        .unwrap();
    let claude: Value = yaml_serde::from_str(header).unwrap();
    let codex: toml::Table =
        toml::from_str(&fs::read_to_string(p.project_dir.join(CODEX_AGENT)).unwrap()).unwrap();
    assert_eq!(claude["name"], "reviewer");
    assert_eq!(codex["name"].as_str(), Some("reviewer"));
    assert_eq!(
        codex["description"].as_str(),
        claude["description"].as_str()
    );
    assert_eq!(body, "Start with \"review\".\n---\nFinish.\n");
    assert_eq!(codex["developer_instructions"].as_str(), Some(body));
    assert!(!p.project_dir.join("AGENTS.override.md").exists());
    let applied = p.snapshot().unwrap();
    layer(&p, &["off", "editor"], 0);
    assert_eq!(p.snapshot().unwrap(), p.initial);
    rollback(&p, 0);
    assert_eq!(p.snapshot().unwrap(), applied);
    layer(&p, &["use", "design"], 0);
    assert!(!p.project_dir.join(CODEX_AGENT).exists());
    rollback(&p, 0);
    assert_eq!(p.snapshot().unwrap(), applied);
}

#[test]
fn agent_name_conflicts_and_edits_block_changes_before_either_app_is_updated() {
    let p = setup_layers();
    run(&p, &["install", EDITOR], 0);
    apply(&p);
    let codex = p.project_dir.join(CODEX_AGENT);
    fs::create_dir_all(codex.parent().unwrap()).unwrap();
    fs::write(&codex, "user file").unwrap();
    let before = p.snapshot().unwrap();
    layer(&p, &["fusion", "editor"], 3);
    assert_eq!(p.snapshot().unwrap(), before);
    fs::remove_file(&codex).unwrap();
    let alias = codex.with_file_name("team.toml");
    fs::write(
        &alias,
        "name='reviewer'\ndescription='Team reviewer'\ndeveloper_instructions='Team rules'",
    )
    .unwrap();
    let before = p.snapshot().unwrap();
    let issue = layer(&p, &["fusion", "editor"], 3);
    assert!(
        issue["issues"][0]["reason"]
            .as_str()
            .unwrap()
            .contains("team.toml")
    );
    assert_eq!(p.snapshot().unwrap(), before);
    fs::remove_file(alias).unwrap();
    layer(&p, &["fusion", "editor", "--runtime", "codex"], 0);
    assert!(!p.project_dir.join(CLAUDE_AGENT).exists());
    let manifest = p.hat_dir.with_file_name("editor").join("hat.yaml");
    fs::write(
        &manifest,
        fs::read_to_string(&manifest)
            .unwrap()
            .replace("studio/editor", "studio/style"),
    )
    .unwrap();
    run(&p, &["install", EDITOR], 0);
    let before = p.snapshot().unwrap();
    let issue = layer(&p, &["fusion", "style", "--runtime", "both"], 3);
    let reason = issue["issues"][0]["reason"].as_str().unwrap();
    for part in ["studio/editor", "studio/style", "self/agents/reviewer.yaml"] {
        assert!(reason.contains(part));
    }
    assert_eq!(p.snapshot().unwrap(), before);
    layer(&p, &["fusion", "style", "--runtime", "claude-code"], 0);
    fs::write(&codex, "edited agent").unwrap();
    let before = p.snapshot().unwrap();
    assert_eq!(status(&p, 0)["apps"][1]["state"], "modified");
    layer(&p, &["off", "editor"], 3);
    layer(&p, &["use", "design"], 3);
    assert_eq!(p.snapshot().unwrap(), before);
}

#[test]
fn invalid_agent_definitions_are_rejected_at_install() {
    let p = TestProject::new().unwrap();
    let path = p
        .hat_dir
        .with_file_name("editor")
        .join("agents/reviewer.yaml");
    for yaml in [
        "name: ../other\ndescription: x\ninstructions: y",
        "name: a\ndescription: x",
        "description: ' '\ninstructions: 'ok'",
        "description: x\ninstructions: y\nmisspelled: z",
    ] {
        fs::write(&path, yaml).unwrap();
        let reply = run(&p, &["install", EDITOR], 2);
        assert!(
            reply["failure_reason"]
                .as_str()
                .unwrap()
                .contains("agents/reviewer.yaml")
        );
    }
    assert_eq!(p.snapshot().unwrap(), p.initial);
}

const DOCS: &str = "my-hats/docs";
const JSON_CONFIG: &str = ".mcp.json";
const TOML_CONFIG: &str = ".codex/config.toml";

fn mcp_configs(p: &TestProject) {
    fs::create_dir(p.project_dir.join(".codex")).unwrap();
    fs::write(
        p.project_dir.join(TOML_CONFIG),
        "# Private team settings\n[mcp_servers.team]\ncommand = 'old' # keep me\n",
    )
    .unwrap();
    fs::write(p.project_dir.join(JSON_CONFIG), "{ \"mcpServers\" : { \"team\" : {\"command\" : \"old\"} }, \"other\": 123456789012345678901234567890 }\n").unwrap();
}

fn edit_mcp_configs(p: &TestProject, before: &str, after: &str) {
    for name in [TOML_CONFIG, JSON_CONFIG] {
        let path = p.project_dir.join(name);
        let text = fs::read_to_string(&path).unwrap();
        fs::write(path, text.replace(before, after)).unwrap();
    }
}

#[test]
fn mcp_merge_preserves_user_servers_and_snapshots_definitions() {
    let p = TestProject::new().unwrap();
    run(&p, &["install", DOCS], 0);
    mcp_configs(&p);
    let original = p.snapshot().unwrap();
    let preview = layer(
        &p,
        &[
            "fusion",
            "docs",
            "--runtime",
            "codex",
            "--dry-run",
            "--show-content",
        ],
        0,
    );
    assert_eq!(
        preview["files"][0]["servers"][0],
        serde_json::json!({"name":"internal-docs","action":"add"})
    );
    assert_eq!(preview["files"][0]["path"], TOML_CONFIG);
    assert!(!preview.to_string().contains("Private team settings"));
    assert_eq!(p.snapshot().unwrap(), original);
    let src = p
        .hat_dir
        .with_file_name("docs")
        .join("mcp/internal-docs.yaml");
    fs::write(
        &src,
        fs::read_to_string(&src)
            .unwrap()
            .replace("internal-docs-server", "different"),
    )
    .unwrap();
    run(&p, &["install", DOCS], 3);
    fs::remove_file(src).unwrap();
    layer(&p, &["fusion", "docs", "--runtime", "codex"], 0);
    assert!(
        !fs::read_to_string(p.project_dir.join(JSON_CONFIG))
            .unwrap()
            .contains("internal-docs")
    );
    layer(&p, &["fusion", "docs", "--runtime", "both"], 0);
    let json: Value =
        serde_json::from_slice(&fs::read(p.project_dir.join(JSON_CONFIG)).unwrap()).unwrap();
    let toml: toml::Table =
        toml::from_str(&fs::read_to_string(p.project_dir.join(TOML_CONFIG)).unwrap()).unwrap();
    assert_eq!(
        json["mcpServers"]["internal-docs"]["env"]["DOCS_TOKEN"],
        "${DOCS_TOKEN}"
    );
    assert_eq!(
        toml["mcp_servers"]["internal-docs"]["command"].as_str(),
        Some("internal-docs-server")
    );
    assert_eq!(
        toml["mcp_servers"]["internal-docs"]["env_vars"][0].as_str(),
        Some("DOCS_TOKEN")
    );
    edit_mcp_configs(&p, "old", "user-edit");
    assert_eq!(status(&p, 0)["apps"][1]["state"], "applied");
    layer(&p, &["off", "docs"], 0);
    let without = p.snapshot().unwrap();
    for path in [JSON_CONFIG, TOML_CONFIG] {
        let text = fs::read_to_string(p.project_dir.join(path)).unwrap();
        assert!(text.contains("user-edit"));
        assert!(!text.contains("internal-docs"));
    }
    rollback(&p, 0);
    assert_eq!(status(&p, 0)["apps"][0]["state"], "applied");
    layer(&p, &["off", "docs"], 0);
    assert_eq!(p.snapshot().unwrap(), without);
    edit_mcp_configs(&p, "user-edit", "old");
    assert_eq!(p.snapshot().unwrap(), original);
}

#[test]
fn mcp_conflicts_and_added_fields_block_every_output() {
    let p = TestProject::new().unwrap();
    let author = p.hat_dir.with_file_name("docs");
    let manifest = author.join("hat.yaml");
    let mixed = fs::read_to_string(&manifest).unwrap()
        + "  - {from: self, kind: instructions, path: brand.md}\n";
    fs::write(&manifest, &mixed).unwrap();
    fs::write(author.join("brand.md"), "test").unwrap();
    run(&p, &["install", DOCS], 0);
    let path = p.project_dir.join(JSON_CONFIG);
    fs::write(
        &path,
        r#"{"mcpServers":{"internal-docs":{"command":"true"}}}"#,
    )
    .unwrap();
    let before = p.snapshot().unwrap();
    layer(&p, &["use", "docs"], 3);
    assert_eq!(p.snapshot().unwrap(), before);
    fs::remove_file(&path).unwrap();
    layer(&p, &["use", "docs"], 0);
    fs::write(&manifest, mixed.replace("studio/docs", "other/reader")).unwrap();
    run(&p, &["install", DOCS], 0);
    let before = p.snapshot().unwrap();
    let fail = layer(&p, &["fusion", "reader"], 3);
    let issue = fail["issues"][0]["reason"].as_str().unwrap();
    assert!(
        issue.contains("studio/docs")
            && issue.contains("other/reader")
            && issue.contains("self/mcp/internal-docs.yaml")
    );
    assert_eq!(p.snapshot().unwrap(), before);
    let saved = fs::read(&path).unwrap();
    let mut json: Value = serde_json::from_slice(&saved).unwrap();
    json["mcpServers"]["internal-docs"]["extra"] = Value::from("private-value");
    fs::write(&path, json.to_string()).unwrap();
    let edited = p.snapshot().unwrap();
    assert_eq!(status(&p, 0)["apps"][0]["state"], "modified");
    for cmd in [
        &["off", "docs"][..],
        &["use", "reader"][..],
        &["rollback"][..],
    ] {
        let failure = layer(&p, cmd, 3).to_string();
        assert!(failure.contains("internal-docs") && !failure.contains("private-value"));
        assert_eq!(p.snapshot().unwrap(), edited);
    }
    fs::write(path, saved).unwrap();
    layer(&p, &["use", "reader"], 0);
    layer(&p, &["off", "reader"], 0);
    assert_eq!(p.snapshot().unwrap(), p.initial);
}

#[test]
fn mcp_first_rollback_unmerges_the_current_file_and_preserves_existing_empty_groups() {
    let p = TestProject::new().unwrap();
    run(&p, &["install", DOCS], 0);
    mcp_configs(&p);
    fs::write(p.project_dir.join(JSON_CONFIG), "{\"mcpServers\":{}}\n").unwrap();
    layer(&p, &["use", "docs"], 0);
    edit_mcp_configs(&p, "old", "after-use");
    rollback(&p, 0);
    assert_eq!(
        fs::read_to_string(p.project_dir.join(JSON_CONFIG)).unwrap(),
        "{\"mcpServers\":{}}\n"
    );
    assert_eq!(
        fs::read_to_string(p.project_dir.join(TOML_CONFIG)).unwrap(),
        "# Private team settings\n[mcp_servers.team]\ncommand = 'after-use' # keep me\n"
    );
}

#[test]
fn mcp_switches_versions_and_only_touches_servers_in_the_selected_runtime() {
    let p = TestProject::new().unwrap();
    run(&p, &["install", DOCS], 0);
    layer(&p, &["use", "docs"], 0);
    let first = p.snapshot().unwrap();
    let author = p.hat_dir.with_file_name("docs");
    let manifest = author.join("hat.yaml");
    fs::write(
        &manifest,
        fs::read_to_string(&manifest)
            .unwrap()
            .replace("1.0.0", "2.0.0"),
    )
    .unwrap();
    let src = author.join("mcp/internal-docs.yaml");
    fs::write(
        &src,
        fs::read_to_string(&src)
            .unwrap()
            .replace("internal-docs-server", "server-two"),
    )
    .unwrap();
    run(&p, &["install", DOCS], 0);
    layer(&p, &["use", "docs@2.0.0", "--runtime", "codex"], 0);
    assert!(!p.project_dir.join(JSON_CONFIG).exists());
    assert!(
        fs::read_to_string(p.project_dir.join(TOML_CONFIG))
            .unwrap()
            .contains("server-two")
    );
    rollback(&p, 0);
    assert_eq!(p.snapshot().unwrap(), first);
    let manifest_text = fs::read_to_string(&manifest)
        .unwrap()
        .replace("studio/docs", "studio/references");
    fs::write(manifest, manifest_text).unwrap();
    fs::write(
        &src,
        "name: references\ncommand: ref-server\ntransport: stdio\n",
    )
    .unwrap();
    run(&p, &["install", DOCS], 0);
    layer(&p, &["fusion", "references", "--runtime", "claude-code"], 0);
    layer(&p, &["off", "docs", "--runtime", "claude-code"], 0);
    let cfg: Value =
        serde_json::from_slice(&fs::read(p.project_dir.join(JSON_CONFIG)).unwrap()).unwrap();
    assert!(cfg["mcpServers"]["internal-docs"].is_null());
    assert_eq!(cfg["mcpServers"]["references"]["command"], "ref-server");
    assert!(
        fs::read_to_string(p.project_dir.join(TOML_CONFIG))
            .unwrap()
            .contains("internal-docs-server")
    );
}

#[test]
fn mcp_rejects_unsafe_paths_and_unsupported_settings_without_exposing_values() {
    let p = TestProject::new().unwrap();
    let src = p
        .hat_dir
        .with_file_name("docs")
        .join("mcp/internal-docs.yaml");
    let valid = fs::read_to_string(&src).unwrap();
    for suffix in ["env: {TOKEN: private-token}", "enabled_tools: []"] {
        fs::write(&src, format!("{valid}\n{suffix}")).unwrap();
        assert!(
            !run(&p, &["install", DOCS], 2)
                .to_string()
                .contains("private-token")
        );
    }
    fs::write(src, valid).unwrap();
    run(&p, &["install", DOCS], 0);
    let path = p.project_dir.join(JSON_CONFIG);
    std::os::unix::fs::symlink(p.project_dir.join("CLAUDE.md"), &path).unwrap();
    let before = p.snapshot().unwrap();
    layer(&p, &["use", "docs"], 3);
    assert_eq!(p.snapshot().unwrap(), before);
    fs::remove_file(&path).unwrap();
    fs::write(&path, "{\"mcpServers\":{},\"mcpServers\":{}}").unwrap();
    layer(&p, &["use", "docs"], 3);
    assert!(!p.project_dir.join(TOML_CONFIG).exists());
}

#[test]
fn mcp_shared_configs_keep_file_permissions_and_unowned_secrets_out_of_the_catalog() {
    use std::os::unix::fs::PermissionsExt;
    let p = TestProject::new().unwrap();
    run(&p, &["install", DOCS], 0);
    mcp_configs(&p);
    edit_mcp_configs(&p, "old", "unowned-private-token");
    for path in [JSON_CONFIG, TOML_CONFIG] {
        fs::set_permissions(p.project_dir.join(path), fs::Permissions::from_mode(0o640)).unwrap();
    }
    layer(&p, &["use", "docs"], 0);
    rollback(&p, 0);
    for path in [JSON_CONFIG, TOML_CONFIG] {
        assert_eq!(
            fs::metadata(p.project_dir.join(path))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o640
        );
    }
    let db = Connection::open(p.data_dir.join("hat.sqlite3")).unwrap();
    let stored: i64 = db
        .query_row(
            "SELECT count(*) FROM blobs WHERE instr(bytes,CAST('unowned-private-token' AS BLOB))>0",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(stored, 0);
}

#[test]
fn mcp_placement_never_starts_the_command_or_expands_credentials() {
    let p = TestProject::new().unwrap();
    let marker = p.data_dir.join("started");
    let src = p
        .hat_dir
        .with_file_name("docs")
        .join("mcp/internal-docs.yaml");
    let yaml = serde_json::json!({"transport":"stdio","command":"/usr/bin/touch","args":[marker],"env_vars":["DOCS_TOKEN"]});
    fs::write(src, yaml.to_string()).unwrap();
    for args in [
        vec!["install", DOCS],
        vec![
            "fusion",
            "docs",
            "--project",
            "hp-site",
            "--dry-run",
            "--show-content",
        ],
        vec!["fusion", "docs", "--project", "hp-site"],
        vec!["off", "docs", "--project", "hp-site"],
        vec!["rollback", "--project", "hp-site"],
    ] {
        let output = p
            .command()
            .args(args)
            .arg("--json")
            .env("DOCS_TOKEN", "private-env-value")
            .output()
            .unwrap();
        assert!(output.status.success());
        assert!(!String::from_utf8_lossy(&output.stdout).contains("private-env-value"));
        assert!(!String::from_utf8_lossy(&output.stderr).contains("private-env-value"));
        assert!(!marker.exists());
    }
    for path in [JSON_CONFIG, TOML_CONFIG] {
        let text = fs::read_to_string(p.project_dir.join(path)).unwrap();
        assert!(text.contains("DOCS_TOKEN") && !text.contains("private-env-value"));
    }
}

fn diagnostic_project(mode: &str) -> TestProject {
    let p = TestProject::new().unwrap();
    let config = p
        .hat_dir
        .with_file_name("docs")
        .join("mcp/internal-docs.yaml");
    fs::write(config, serde_json::to_vec(&serde_json::json!({
        "command":"python3","transport":"stdio","args":["server.py",mode],"env_vars":["DOCS_TOKEN"]
    })).unwrap()).unwrap();
    fs::write(
        p.project_dir.join("server.py"),
        include_bytes!("fixtures/mcp_check_server.py"),
    )
    .unwrap();
    run(&p, &["install", "my-hats/docs"], 0);
    run(&p, &["use", "docs", "--project", "hp-site"], 0);
    p
}

fn diagnostic(p: &TestProject, args: &[&str], token: &str, code: i32) -> Value {
    let output = p
        .command()
        .env("DOCS_TOKEN", token)
        .arg("mcp")
        .args(args)
        .args(["--project", "hp-site", "--json"])
        .output()
        .unwrap();
    assert!(!String::from_utf8_lossy(&output.stdout).contains(token));
    assert!(!String::from_utf8_lossy(&output.stderr).contains(token));
    check_output(output, code)
}

#[test]
fn mcp_checks_paginate_once_record_scope_and_expire_without_reconnecting() {
    let p = diagnostic_project("ok");
    let token = "private-test-credential";
    let list = diagnostic(&p, &["list"], token, 0);
    assert_eq!(list["servers"].as_array().unwrap().len(), 2);
    assert!(list["servers"][0]["last_check"].is_null());
    assert!(!p.project_dir.join("server.methods").exists());
    let checked = diagnostic(&p, &["check", "internal-docs"], token, 0);
    for row in checked["servers"].as_array().unwrap() {
        assert_eq!(row["last_check"]["outcome"], "success");
        assert_eq!(
            row["last_check"]["tools"],
            serde_json::json!(["lookup", "[redacted]"])
        );
        assert_eq!(row["last_check"]["stale"], false);
    }
    assert_eq!(
        diagnostic(&p, &["list"], token, 0)["servers"],
        checked["servers"]
    );
    assert_eq!(
        diagnostic(&p, &["list"], "changed-credential", 0)["servers"][1]["last_check"]["stale"],
        true
    );
    let db = Connection::open(p.data_dir.join("hat.sqlite3")).unwrap();
    db.execute("UPDATE mcp_checks SET checked_at=unixepoch()-86400", [])
        .unwrap();
    assert_eq!(
        diagnostic(&p, &["list"], token, 0)["servers"][0]["last_check"]["stale"],
        true
    );
    let config = p.project_dir.join(".mcp.json");
    fs::write(
        &config,
        fs::read_to_string(&config)
            .unwrap()
            .replace("python3", "modified-cmd"),
    )
    .unwrap();
    assert_eq!(
        diagnostic(&p, &["list"], token, 0)["servers"][0]["placement"],
        "modified"
    );
    diagnostic(&p, &["check", "internal-docs"], token, 2);
    diagnostic(
        &p,
        &["check", "internal-docs", "--runtime", "claude-code"],
        token,
        3,
    );
    diagnostic(&p, &["check", "unknown"], token, 2);
    assert_eq!(
        fs::read_to_string(p.project_dir.join("server.methods")).unwrap(),
        "initialize\nnotifications/initialized\ntools/list\ntools/list\n"
    );
    let updated = diagnostic(
        &p,
        &["check", "internal-docs", "--runtime", "codex"],
        token,
        0,
    );
    assert_eq!(updated["servers"].as_array().unwrap().len(), 1);
    let path = p.data_dir.join("hat.sqlite3");
    assert!(
        !fs::read(path)
            .unwrap()
            .windows(token.len())
            .any(|s| s == token.as_bytes())
    );
}

#[test]
fn mcp_reports_peer_errors_without_persisting_server_messages() {
    let p = diagnostic_project("error");
    let token = "sensitive-error-payload";
    let result = diagnostic(
        &p,
        &["check", "internal-docs", "--runtime", "codex"],
        token,
        8,
    );
    assert_eq!(
        result["servers"][0]["last_check"]["outcome"],
        "url_elicitation_required"
    );
    let rows = diagnostic(&p, &["list"], token, 0);
    assert!(rows["servers"][0]["last_check"].is_null());
    assert_eq!(
        rows["servers"][1]["last_check"],
        result["servers"][0]["last_check"]
    );
}

#[test]
fn mcp_timeout_terminates_a_stalled_server() {
    let p = diagnostic_project("hang");
    let result = diagnostic(
        &p,
        &["check", "internal-docs", "--runtime", "codex"],
        "private-timeout-token",
        8,
    );
    assert_eq!(result["servers"][0]["last_check"]["outcome"], "timeout");
    let pid = fs::read_to_string(p.project_dir.join("server.pid"))
        .unwrap()
        .parse::<i32>()
        .unwrap();
    assert_eq!(unsafe { libc::kill(pid, 0) }, -1);
    assert_eq!(io::Error::last_os_error().raw_os_error(), Some(libc::ESRCH));
}

#[test]
fn mcp_interrupt_terminates_the_server_and_records_cancellation() {
    use std::{
        process::Stdio,
        time::{Duration, Instant},
    };
    let p = diagnostic_project("hang");
    let child = p
        .command()
        .env("DOCS_TOKEN", "private-cancel-token")
        .args([
            "mcp",
            "check",
            "internal-docs",
            "--project",
            "hp-site",
            "--json",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let marker = p.project_dir.join("server.methods");
    let deadline = Instant::now() + Duration::from_secs(8);
    while !marker.exists() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(marker.exists());
    assert_eq!(unsafe { libc::kill(child.id() as i32, libc::SIGINT) }, 0);
    let result = check_output(child.wait_with_output().unwrap(), 8);
    assert_eq!(result["servers"][0]["last_check"]["outcome"], "cancelled");
    let pid = fs::read_to_string(p.project_dir.join("server.pid"))
        .unwrap()
        .parse::<i32>()
        .unwrap();
    assert_eq!(unsafe { libc::kill(pid, 0) }, -1);
    assert_eq!(io::Error::last_os_error().raw_os_error(), Some(libc::ESRCH));
}

#[test]
fn mcp_list_reads_legacy_records_without_creating_tables_or_launching_a_server() {
    let p = diagnostic_project("ok");
    let db = Connection::open(p.data_dir.join("hat.sqlite3")).unwrap();
    db.execute_batch("DROP TABLE mcp_checks; DROP TABLE mcp_check_key")
        .unwrap();
    let rows = diagnostic(&p, &["list"], "private-test-credential", 0);
    assert_eq!(rows["servers"][0]["placement"], "applied");
    assert!(rows["servers"][0]["last_check"].is_null());
    assert!(!db.table_exists(None, "mcp_checks").unwrap());
    let out = p
        .command()
        .env_remove("DOCS_TOKEN")
        .args([
            "mcp",
            "check",
            "internal-docs",
            "--project",
            "hp-site",
            "--json",
        ])
        .output()
        .unwrap();
    let failed = check_output(out, 8);
    assert_eq!(failed["failure_reason"], "missing_environment_variable");
    assert!(!p.project_dir.join("server.methods").exists());
}

#[test]
fn create_check_install_and_use_a_new_hat_without_editing_the_template() {
    let p = TestProject::new().unwrap();
    let home = tempfile::tempdir().unwrap();
    let run = |args: &[&str], code| run_with_home(&p, home.path(), None, args, code);
    let hat = home.path().join(".hat/my-hats/design");
    let path = hat.to_str().unwrap();
    let created = run(&["create", "design"], 0);
    assert_eq!(
        Path::new(created["target"].as_str().unwrap()),
        hat.canonicalize().unwrap()
    );
    assert!(hat.join("hat.yaml").is_file());
    assert!(!home.path().join(".hat/data").exists());
    let checked = run(&["check", path], 0);
    assert_eq!(checked["id"], "local/design");
    assert_eq!(checked["version"], "0.1.0");
    assert!(!home.path().join(".hat/data").exists());
    assert_eq!(p.snapshot().unwrap(), p.initial);
    assert_eq!(run(&["install", path], 0), checked);
    run(&["use", "design", "--project", "hp-site"], 0);
    let instruction = fs::read_to_string(hat.join("instructions/main.md")).unwrap();
    for output in [".claude/rules/hat.md", "AGENTS.override.md"] {
        assert!(
            fs::read_to_string(p.project_dir.join(output))
                .unwrap()
                .contains(&instruction)
        );
    }
    fs::write(hat.join("hat.yaml"), "author's edited manifest").unwrap();
    run(&["create", "design"], 3);
    assert_eq!(
        fs::read_to_string(hat.join("hat.yaml")).unwrap(),
        "author's edited manifest"
    );
}

#[test]
fn create_uses_the_exact_destination_and_refuses_existing_directories_and_links() {
    let p = TestProject::new().unwrap();
    let home = tempfile::tempdir().unwrap();
    let run = |args: &[&str], code| run_with_home(&p, home.path(), None, args, code);
    let dir = home.path().join("custom hat");
    let path = dir.to_str().unwrap();
    run(&["create", "team/design", "--dir", path], 0);
    assert_eq!(run(&["check", path], 0)["id"], "team/design");
    assert!(!home.path().join(".hat").exists());
    run(&["create", "--kind", "closet"], 0);
    let closet = home.path().join(".hat/closet");
    for kind in ["instructions", "skills", "agents", "mcp"] {
        assert!(closet.join(kind).is_dir());
    }
    run(&["create", "--kind", "closet"], 3);
    let link = home.path().join("link");
    std::os::unix::fs::symlink(home.path().join("absent"), &link).unwrap();
    run(&["create", "x", "--dir", link.to_str().unwrap()], 3);
    assert!(link.is_symlink());
    run(&["create", "x", "--dir", home.path().to_str().unwrap()], 3);
    assert!(!home.path().join("hat.yaml").exists());
    run(&["create", "../invalid"], 2);
    run(&["create", "--kind", "invalid"], 2);
}

#[test]
fn check_and_install_validate_the_same_assets_without_registering_on_check() {
    let p = TestProject::new().unwrap();
    for name in ["marketing", "proofreader", "editor", "docs"] {
        let source = format!("my-hats/{name}");
        run(&p, &["check", &source], 0);
    }
    assert!(!p.data_dir.join("hat.sqlite3").exists());
    fs::remove_file(
        p.hat_dir
            .with_file_name("proofreader")
            .join("skills/proofread/SKILL.md"),
    )
    .unwrap();
    let source = "my-hats/proofreader";
    let checked = run(&p, &["check", source], 2);
    assert!(
        checked["message"]
            .as_str()
            .unwrap()
            .contains("skills/proofread/SKILL.md")
    );
    assert_eq!(
        checked["message"],
        run(&p, &["install", source], 2)["message"]
    );
    assert!(!p.data_dir.join("hat.sqlite3").exists());
}

#[test]
fn concurrent_creation_publishes_one_complete_hat() {
    use std::process::Stdio;
    let p = TestProject::new().unwrap();
    let dir = p.project_dir.join("new-hat");
    let children: Vec<_> = (0..4)
        .map(|_| {
            p.command()
                .args(["create", "design", "--dir"])
                .arg(&dir)
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .unwrap()
        })
        .collect();
    let mut codes: Vec<_> = children
        .into_iter()
        .map(|mut c| c.wait().unwrap().code().unwrap())
        .collect();
    codes.sort();
    assert_eq!(codes, [0, 3, 3, 3]);
    run(&p, &["check", dir.to_str().unwrap()], 0);
}

#[test]
fn list_includes_every_version_and_show_uses_the_same_selection_as_use() {
    let p = TestProject::new().unwrap();
    let manifest_path = p.hat_dir.join("hat.yaml");
    let original = fs::read_to_string(&manifest_path).unwrap();
    for (version, lifecycle) in [
        ("1.9.0", "draft"),
        ("2.0.0", "deprecated"),
        ("1.10.0", "ready"),
    ] {
        fs::write(
            &manifest_path,
            original
                .replace("1.2.0", version)
                .replace("ready", lifecycle),
        )
        .unwrap();
        install(&p);
    }
    let hats = run(&p, &["list"], 0)["hats"].clone();
    assert_eq!(
        hats,
        serde_json::json!([
            {"id":"studio/marketing","version":"2.0.0","lifecycle":"deprecated","locally_deprecated":false,"capability_verification":"not_verified"},
            {"id":"studio/marketing","version":"1.10.0","lifecycle":"ready","locally_deprecated":false,"capability_verification":"not_verified"},
            {"id":"studio/marketing","version":"1.9.0","lifecycle":"draft","locally_deprecated":false,"capability_verification":"not_verified"}
        ])
    );
    let latest = run(&p, &["show", "marketing"], 0);
    assert_eq!(
        latest["version"],
        run(
            &p,
            &["use", "marketing", "--project", "hp-site", "--dry-run"],
            0
        )["hat"]["version"]
    );
    assert_eq!(
        run(&p, &["show", "marketing@2.0.0"], 0)["lifecycle"],
        "deprecated"
    );
    fs::write(
        &manifest_path,
        original.replace("studio/marketing", "sales/marketing"),
    )
    .unwrap();
    install(&p);
    let err = run(&p, &["show", "marketing@1.9.0"], 2);
    let reason = err["message"].as_str().unwrap();
    assert!(reason.contains("studio/marketing") && reason.contains("sales/marketing"));
    assert_eq!(
        run(&p, &["show", "studio/marketing@1.9.0"], 0)["version"],
        "1.9.0"
    );
    assert_eq!(run(&p, &["list"], 0)["hats"][0]["id"], "sales/marketing");
    assert_eq!(count(&p, "history"), 0);
    assert_eq!(p.snapshot().unwrap(), p.initial);
}

#[test]
fn show_describes_the_registered_assets_and_purposes_after_source_removal() {
    let p = TestProject::new().unwrap();
    let hats = p.hat_dir.parent().unwrap();
    for (source, destination) in [
        ("editor/agents/reviewer.yaml", "roles/editor.yaml"),
        ("docs/mcp/internal-docs.yaml", "servers/docs.yaml"),
        (
            "proofreader/skills/proofread/SKILL.md",
            "skills/proofread/SKILL.md",
        ),
    ] {
        let path = p.hat_dir.join(destination);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::copy(hats.join(source), path).unwrap();
    }
    let path = p.hat_dir.join("hat.yaml");
    let mut manifest = fs::read_to_string(&path).unwrap();
    manifest.push_str("  - {from: self, kind: agents, path: roles/editor.yaml}\n  - {from: self, kind: skills, path: skills/proofread}\n  - {from: self, kind: mcp, path: servers/docs.yaml}\ncapabilities:\n  - id: review\n    description: Review a draft\n    assets: [self/skills/proofread]\n");
    fs::write(path, manifest).unwrap();
    install(&p);
    fs::remove_dir_all(&p.hat_dir).unwrap();
    let before = fs::read(p.data_dir.join("hat.sqlite3")).unwrap();
    let show = run(&p, &["show", "marketing"], 0);
    assert_eq!(show["description"], "HPの訴求と表記をレビューする");
    assert_eq!(
        show["runtimes"],
        serde_json::json!(["claude-code", "codex"])
    );
    assert_eq!(
        show["assets"],
        serde_json::json!([
            {"kind":"instructions","from":"self","path":"instructions/brand.md"},
            {"kind":"agents","from":"self","path":"roles/editor.yaml","name":"reviewer"},
            {"kind":"skills","from":"self","path":"skills/proofread","name":"proofread"},
            {"kind":"mcp","from":"self","path":"servers/docs.yaml","name":"internal-docs"}
        ])
    );
    assert_eq!(
        show["capabilities"],
        serde_json::json!([{"id":"review","description":"Review a draft","assets":["self/skills/proofread"]}])
    );
    let output = p
        .command()
        .env("DOCS_TOKEN", "private-test-value")
        .args(["show", "marketing"])
        .output()
        .unwrap();
    assert!(output.status.success());
    let text = String::from_utf8(output.stdout).unwrap();
    for expected in [
        "studio/marketing@1.2.0",
        "Declared capabilities:",
        "self/instructions/brand.md",
        "internal-docs",
        "Review a draft",
    ] {
        assert!(text.contains(expected), "{text}");
    }
    assert!(!text.contains("Capability verification"));
    let listing = p.command().arg("list").output().unwrap();
    assert!(listing.status.success());
    assert!(!String::from_utf8_lossy(&listing.stdout).contains("Capability verification"));
    for private in ["HAT-OK", "private-test-value", "internal-docs-server"] {
        assert!(!text.contains(private) && !show.to_string().contains(private));
    }
    assert_eq!(fs::read(p.data_dir.join("hat.sqlite3")).unwrap(), before);
    let applied = apply(&p);
    assert_eq!(show["id"], applied["selection"]["hat"]["id"]);
    assert_eq!(show["version"], applied["selection"]["hat"]["version"]);
}

#[test]
fn inspecting_an_empty_catalog_never_creates_hat_data() {
    let p = TestProject::new().unwrap();
    let home = tempfile::tempdir().unwrap();
    let run = |args: &[&str], code| run_with_home(&p, home.path(), None, args, code);
    assert_eq!(run(&["list"], 0)["hats"], serde_json::json!([]));
    run(&["show", "design"], 2);
    run(&["show"], 2);
    run(&["deprecate", "design@1.0.0"], 2);
    run(&["unregister", "design@1.0.0"], 2);
    run(&["list", "--project", "hp-site"], 2);
    assert!(!home.path().join(".hat").exists());
}

#[test]
fn local_deprecation_controls_implicit_selection_and_survives_repeat_install() {
    let p = TestProject::new().unwrap();
    let path = p.hat_dir.join("hat.yaml");
    let original = fs::read_to_string(&path).unwrap();
    fs::write(&path, original.replace("1.2.0", "1.0.0")).unwrap();
    install(&p);
    fs::write(&path, &original).unwrap();
    install(&p);
    for verb in ["deprecate", "unregister"] {
        for name in ["marketing", "marketing@latest", "marketing@2.0.0"] {
            run(&p, &[verb, name], 2);
        }
    }
    // Exercise an existing catalog before its first schema update.
    let db = Connection::open(p.data_dir.join("hat.sqlite3")).unwrap();
    db.execute("DROP TABLE deprecated_hats", []).unwrap();
    assert_eq!(
        run(&p, &["list"], 0)["hats"][0]["locally_deprecated"],
        false
    );
    assert_eq!(run(&p, &["show", "marketing"], 0)["version"], "1.2.0");
    assert!(!db.table_exists(None, "deprecated_hats").unwrap());

    let args = ["deprecate", "marketing@1.2.0"];
    let result = run(&p, &args, 0);
    assert_eq!(result["target"], "studio/marketing@1.2.0");
    assert_eq!(result["changed"], true);
    assert_eq!(run(&p, &args, 0)["changed"], false);
    install(&p);
    let row = &run(&p, &["list"], 0)["hats"][0];
    assert_eq!(row["locally_deprecated"], true);
    assert_eq!(row["lifecycle"], "ready");
    let show = run(&p, &["show", "marketing@1.2.0"], 0);
    assert_eq!(show["locally_deprecated"], true);
    assert_eq!(fs::read_to_string(&path).unwrap(), original);
    assert_eq!(run(&p, &["show", "marketing"], 0)["version"], "1.0.0");
    assert_eq!(
        layer(&p, &["fusion", "marketing"], 0)["source"],
        "studio/marketing@1.0.0"
    );
    assert_eq!(
        layer(&p, &["use", "marketing"], 0)["selection"]["hat"]["version"],
        "1.0.0"
    );
    run(&p, &["deprecate", "marketing@1.0.0"], 0);
    for verb in ["fusion", "use"] {
        let result = layer(&p, &[verb, "marketing"], 2);
        assert!(result["message"].as_str().unwrap().contains("deprecated"));
    }
    assert_eq!(apply(&p)["selection"]["hat"]["version"], "1.2.0");
    run(&p, &["unregister", "marketing@1.2.0"], 0);
    assert_eq!(run(&p, &["list"], 0)["hats"].as_array().unwrap().len(), 1);
    install(&p);
    assert_eq!(
        run(&p, &["show", "marketing"], 0)["locally_deprecated"],
        false
    );
}

#[test]
fn unregister_preserves_source_files_placements_and_restorable_material() {
    for (name, version) in [
        ("marketing", "1.2.0"),
        ("proofreader", "1.0.0"),
        ("editor", "1.0.0"),
        ("docs", "1.0.0"),
    ] {
        let p = TestProject::new().unwrap();
        let source = p.hat_dir.with_file_name(name);
        let manifest = fs::read(source.join("hat.yaml")).unwrap();
        run(&p, &["install", source.to_str().unwrap()], 0);
        layer(&p, &["use", name], 0);
        let placed = p.snapshot().unwrap();
        let before = status(&p, 0);
        let blobs = count(&p, "blobs");
        let requested = format!("{name}@{version}");
        let result = run(&p, &["unregister", &requested], 0);
        assert_eq!(result["target"], format!("studio/{requested}"));
        assert_eq!(p.snapshot().unwrap(), placed);
        assert_eq!(status(&p, 0), before);
        assert_eq!(count(&p, "history"), 1);
        assert_eq!(count(&p, "blobs"), blobs);
        assert_eq!(fs::read(source.join("hat.yaml")).unwrap(), manifest);
        assert_eq!(run(&p, &["list"], 0)["hats"], serde_json::json!([]));
        run(&p, &["show", &requested], 2);
        layer(&p, &["use", &requested], 2);
        assert_eq!(layer(&p, &["fusion", &requested], 0)["changed"], false);
        fs::remove_dir_all(source).unwrap();
        layer(&p, &["off", name], 0);
        assert_eq!(p.snapshot().unwrap(), p.initial);
        rollback(&p, 0);
        assert_eq!(p.snapshot().unwrap(), placed);
        assert_eq!(status(&p, 0)["apps"], before["apps"]);
    }
}

#[test]
fn sync_uses_each_apps_pinned_versions_and_order_after_unregister() {
    let p = setup_layers();
    apply(&p);
    layer(&p, &["fusion", "design", "--runtime", "codex"], 0);
    let stacks = status(&p, 0)["selection"]["hats"].clone();
    let path = p.hat_dir.join("hat.yaml");
    fs::write(
        &path,
        fs::read_to_string(&path).unwrap().replace("1.2.0", "2.0.0"),
    )
    .unwrap();
    install(&p);
    run(&p, &["deprecate", "marketing@1.2.0"], 0);
    run(&p, &["unregister", "design@2.0.0"], 0);
    fs::remove_dir_all(p.hat_dir.parent().unwrap()).unwrap();
    let before = fs::read(p.project_dir.join("AGENTS.override.md")).unwrap();
    let input = p.project_dir.join("AGENTS.md");
    let original_input = fs::read(&input).unwrap();
    fs::write(&input, "Updated project instructions.").unwrap();
    let initial = p.snapshot().unwrap();
    let preview = layer(&p, &["sync", "--dry-run", "--show-content"], 0);
    assert_eq!(preview["hats"], stacks);
    assert_eq!(preview["source"], "project_record");
    assert!(preview.get("hat").is_none());
    let files = preview["files"].as_array().unwrap();
    assert_eq!(files[0]["action"], "keep");
    assert_eq!(files[1]["action"], "replace");
    let expected = files[1]["content"].as_str().unwrap();
    assert!(expected.ends_with("Updated project instructions."));
    assert_eq!(p.snapshot().unwrap(), initial);
    assert_eq!(count(&p, "history"), 2);
    let result = layer(&p, &["sync", "--non-interactive"], 0);
    assert_eq!(result["changed"], true);
    assert_eq!(result["selection"]["hats"], stacks);
    assert_eq!(
        fs::read_to_string(p.project_dir.join("AGENTS.override.md")).unwrap(),
        expected
    );
    assert_eq!(layer(&p, &["sync"], 0)["changed"], false);
    assert_eq!(count(&p, "history"), 3);
    fs::write(input, &original_input).unwrap();
    rollback(&p, 0);
    assert_eq!(
        fs::read(p.project_dir.join("AGENTS.override.md")).unwrap(),
        before
    );
    assert_eq!(status(&p, 0)["selection"]["hats"], stacks);
}

#[test]
fn sync_restores_unplaced_pinned_assets_and_keeps_the_undo_target() {
    let p = TestProject::new().unwrap();
    for name in ["proofreader", "editor", "docs"] {
        run(&p, &["install", &format!("my-hats/{name}")], 0);
        layer(&p, &["fusion", name, "--runtime", "claude-code"], 0);
        run(&p, &["unregister", &format!("{name}@1.0.0")], 0);
    }
    // Model an unplaced Codex stack alongside the same stack already placed in Claude Code.
    let db = Connection::open(p.data_dir.join("hat.sqlite3")).unwrap();
    db.execute("UPDATE projects SET selection=json_set(selection,'$.hats.codex',json_extract(selection,'$.hats.claude-code'))", []).unwrap();
    align_fixture_history(&db);
    let before = p.snapshot().unwrap();
    let state = status(&p, 0);
    assert_eq!(state["apps"][1]["state"], "not_applied");
    assert_eq!(layer(&p, &["sync"], 0)["changed"], true);
    assert_eq!(status(&p, 0)["apps"][1]["state"], "applied");
    for path in [
        ".agents/skills/proofread/SKILL.md",
        ".codex/agents/reviewer.toml",
        ".codex/config.toml",
    ] {
        assert!(p.project_dir.join(path).is_file());
    }
    assert_eq!(layer(&p, &["sync"], 0)["changed"], false);
    rollback(&p, 0);
    assert_eq!(p.snapshot().unwrap(), before);
    assert_eq!(status(&p, 0)["apps"], state["apps"]);
}

#[test]
fn sync_reports_missing_selection_conflicts_and_unavailable_pins_before_writing() {
    let p = TestProject::new().unwrap();
    for args in [vec!["sync"], vec!["sync", "--dry-run"]] {
        assert!(
            layer(&p, &args, 2)["next_action"]
                .as_str()
                .unwrap()
                .contains("hat use")
        );
    }
    assert!(!p.data_dir.join("hat.sqlite3").exists());
    install(&p);
    apply(&p);
    let output = p.project_dir.join(".claude/rules/hat.md");
    let original = fs::read(&output).unwrap();
    fs::write(&output, "local edit").unwrap();
    fs::write(p.project_dir.join("AGENTS.md"), "new input").unwrap();
    let edited = p.snapshot().unwrap();
    layer(&p, &["sync"], 3);
    assert_eq!(p.snapshot().unwrap(), edited);
    fs::write(output, original).unwrap();
    let before = p.snapshot().unwrap();
    let db = Connection::open(p.data_dir.join("hat.sqlite3")).unwrap();
    db.execute(
        "UPDATE blobs SET bytes=X'FF' WHERE digest=(SELECT instruction FROM hats)",
        [],
    )
    .unwrap();
    let err = layer(&p, &["sync"], 5);
    assert!(
        err["message"]
            .as_str()
            .unwrap()
            .contains("studio/marketing@1.2.0 (instructions/brand.md)")
    );
    assert_eq!(p.snapshot().unwrap(), before);
    assert_eq!(count(&p, "history"), 1);
    assert_eq!(count(&p, "operations"), 0);
}

#[test]
fn shared_configuration_replaces_stacks_across_independent_catalogs_and_rolls_back() {
    let sender = TestProject::new().unwrap();
    let receiver = TestProject::new().unwrap();
    for name in ["marketing", "proofreader", "editor", "docs"] {
        for p in [&sender, &receiver] {
            run(p, &["install", &format!("my-hats/{name}")], 0);
        }
    }
    apply(&sender);
    for (name, runtime) in [
        ("docs", "claude-code"),
        ("proofreader", "codex"),
        ("editor", "codex"),
    ] {
        layer(&sender, &["fusion", name, "--runtime", runtime], 0);
    }
    let stacks = status(&sender, 0)["selection"]["hats"].clone();
    let before_export = sender.snapshot().unwrap();
    run(&sender, &["unregister", "marketing@1.2.0"], 0);
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("project.hat.json");
    let file = path.to_str().unwrap();
    let command = ["export", "--output", file];
    check_output(
        sender
            .command()
            .env("DOCS_TOKEN", "private-export-test-value")
            .args(command)
            .args(["--project", "hp-site", "--json"])
            .output()
            .unwrap(),
        0,
    );
    layer(&sender, &command, 3);
    assert_eq!(sender.snapshot().unwrap(), before_export);
    assert_eq!(count(&sender, "history"), 4);
    let bytes = fs::read_to_string(&path).unwrap();
    for private in [
        "AGENTS.md",
        "version_requests",
        "root",
        "parents",
        "placements",
        "history",
        "HAT-OK",
        "private-export-test-value",
        sender.project_dir.to_str().unwrap(),
    ] {
        assert!(!bytes.contains(private), "{private}");
    }
    let share: Value = serde_json::from_str(&bytes).unwrap();
    assert_eq!(
        share["environment_variables"],
        serde_json::json!(["DOCS_TOKEN"])
    );
    assert_eq!(share["lock"]["hats"].as_array().unwrap().len(), 4);

    // Import can use an archived installation, including after its removal from the list.
    Connection::open(receiver.data_dir.join("hat.sqlite3"))
        .unwrap()
        .execute("DROP TABLE local_snapshots", [])
        .unwrap();
    run(&receiver, &["unregister", "marketing@1.2.0"], 0);
    layer(&receiver, &["use", "editor", "--runtime", "claude-code"], 0);
    let previous = status(&receiver, 0)["selection"]["hats"].clone();
    fs::write(
        receiver.project_dir.join("AGENTS.md"),
        "Recipient instructions.",
    )
    .unwrap();
    let before = receiver.snapshot().unwrap();
    let args = ["sync", "--from", file];
    let preview = layer(&receiver, &[args.as_slice(), &["--dry-run"]].concat(), 0);
    assert_eq!(preview["hats"], stacks);
    assert!(
        preview["files"]
            .as_array()
            .unwrap()
            .iter()
            .any(|f| f["path"] == ".claude/agents/reviewer.md" && f["action"] == "remove")
    );
    assert_eq!(receiver.snapshot().unwrap(), before);
    assert_eq!(count(&receiver, "history"), 1);
    assert_eq!(layer(&receiver, &args, 0)["selection"]["hats"], stacks);
    let received = status(&receiver, 0);
    for app in received["apps"].as_array().unwrap() {
        for version in app["versions"].as_array().unwrap() {
            assert_eq!(version["request"], "shared");
            assert_eq!(version["applied_version"], version["locked_version"]);
        }
    }
    assert!(
        fs::read_to_string(receiver.project_dir.join("AGENTS.override.md"))
            .unwrap()
            .ends_with("Recipient instructions.")
    );
    for name in [
        ".codex/agents/reviewer.toml",
        ".agents/skills/proofread/SKILL.md",
        ".mcp.json",
    ] {
        assert!(receiver.project_dir.join(name).is_file(), "{name}");
    }
    assert_eq!(layer(&receiver, &args, 0)["changed"], false);
    assert_eq!(layer(&receiver, &["sync"], 0)["changed"], false);
    assert_eq!(count(&receiver, "history"), 2);
    rollback(&receiver, 0);
    assert_eq!(receiver.snapshot().unwrap(), before);
    assert_eq!(status(&receiver, 0)["selection"]["hats"], previous);
    assert_eq!(fs::read_to_string(path).unwrap(), bytes);
}

#[test]
fn shared_configuration_checks_the_lock_material_and_existing_outputs() {
    let sender = TestProject::new().unwrap();
    let receiver = TestProject::new().unwrap();
    run(&sender, &["install", "my-hats/docs"], 0);
    layer(&sender, &["use", "docs"], 0);
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("share.json");
    let file = path.to_str().unwrap();
    layer(&sender, &["export", "--output", file], 0);
    let share: Value = serde_json::from_slice(&fs::read(file).unwrap()).unwrap();
    let args = ["sync", "--from", file];
    let missing = layer(&receiver, &args, 4);
    assert!(
        missing["message"]
            .as_str()
            .unwrap()
            .contains("studio/docs@1.0.0")
    );
    assert!(!receiver.data_dir.join("hat.sqlite3").exists());

    let mut invalid = Vec::new();
    let mut version = share.clone();
    version["schema_version"] = 4.into();
    invalid.push(version);
    let mut missing_renderer = share.clone();
    missing_renderer["lock"]
        .as_object_mut()
        .unwrap()
        .remove("render_version");
    invalid.push(missing_renderer);
    let mut legacy_shape = share.clone();
    legacy_shape["lock"] = legacy_shape["lock"]["hats"].take();
    invalid.push(legacy_shape);
    let mut legacy_schema = share.clone();
    legacy_schema["schema_version"] = 2.into();
    invalid.push(legacy_schema);
    let mut bad_digest = share.clone();
    bad_digest["lock"]["hats"][0]["snapshot"]["manifest_sha256"] = "invalid".into();
    invalid.push(bad_digest);
    let mut mismatch = share.clone();
    mismatch["selection"]["codex"][0]["version"] = "9.0.0".into();
    invalid.push(mismatch);
    let mut extra = share.clone();
    extra["lock"]["hats"]
        .as_array_mut()
        .unwrap()
        .push(share["lock"]["hats"][0].clone());
    invalid.push(extra);
    let mut duplicate = share.clone();
    duplicate["selection"]["codex"]
        .as_array_mut()
        .unwrap()
        .push(share["selection"]["codex"][0].clone());
    invalid.push(duplicate);
    for config in invalid {
        fs::write(file, config.to_string()).unwrap();
        layer(&receiver, &args, 2);
        assert_eq!(receiver.snapshot().unwrap(), receiver.initial);
    }
    fs::write(file, share.to_string()).unwrap();
    let definition = receiver
        .hat_dir
        .with_file_name("docs")
        .join("mcp/internal-docs.yaml");
    let original = fs::read_to_string(&definition).unwrap();
    fs::write(
        &definition,
        original.replace("internal-docs-server", "other-local-server"),
    )
    .unwrap();
    run(&receiver, &["install", "my-hats/docs"], 0);
    layer(&receiver, &args, 4);
    run(&receiver, &["unregister", "docs@1.0.0"], 0);
    fs::write(&definition, original).unwrap();
    run(&receiver, &["install", "my-hats/docs"], 0);
    let conflict = receiver.project_dir.join(".mcp.json");
    fs::write(
        &conflict,
        r#"{"mcpServers":{"internal-docs":{"command":"user"}}}"#,
    )
    .unwrap();
    let before = receiver.snapshot().unwrap();
    layer(&receiver, &[args.as_slice(), &["--dry-run"]].concat(), 3);
    layer(&receiver, &args, 3);
    assert_eq!(receiver.snapshot().unwrap(), before);
    assert_eq!(count(&receiver, "projects"), 0);
    assert_eq!(count(&receiver, "history"), 0);
    fs::remove_file(conflict).unwrap();
    layer(&receiver, &args, 0);
    rollback(&receiver, 0);
    assert_eq!(receiver.snapshot().unwrap(), receiver.initial);
}

#[test]
fn render_version_round_trips_and_legacy_locks_use_the_original_renderer() {
    let p = setup_layers();
    apply(&p);
    layer(&p, &["fusion", "design"], 0);
    let placed = p.snapshot().unwrap();
    let share = p.data_dir.join("project.json");
    let file = share.to_str().unwrap();
    layer(&p, &["export", "--output", file], 0);
    let mut shared: Value = serde_json::from_slice(&fs::read(file).unwrap()).unwrap();
    assert_eq!(shared["schema_version"], 3);
    assert_eq!(shared["lock"]["render_version"], 1);
    let recipient = setup_layers();
    let args = ["sync", "--from", file];
    let imported = layer(&recipient, &args, 0);
    assert_eq!(imported["selection"]["render_version"], 1);
    assert_eq!(recipient.snapshot().unwrap(), placed);
    assert_eq!(layer(&recipient, &args, 0)["changed"], false);
    rollback(&recipient, 0);

    // A version 2 share had an array of hats and no renderer field.
    shared["schema_version"] = 2.into();
    shared["lock"] = shared["lock"]["hats"].take();
    fs::write(file, shared.to_string()).unwrap();
    assert_eq!(
        layer(&recipient, &args, 0)["selection"]["render_version"],
        1
    );
    assert_eq!(recipient.snapshot().unwrap(), placed);

    let db = Connection::open(recipient.data_dir.join("hat.sqlite3")).unwrap();
    db.execute(
        "UPDATE projects SET selection = json_remove(selection, '$.render_version')",
        [],
    )
    .unwrap();
    align_fixture_history(&db);
    assert_eq!(layer(&recipient, &["sync"], 0)["changed"], false);
    layer(&recipient, &["clean"], 0);
    let preview = layer(&recipient, &["sync", "--dry-run"], 0);
    assert_eq!(preview["render_version"], 1);
    assert_eq!(
        layer(&recipient, &["sync"], 0)["selection"]["render_version"],
        1
    );
    assert_eq!(recipient.snapshot().unwrap(), placed);
}

#[test]
fn unsupported_render_version_stops_local_and_shared_sync_before_placement() {
    let p = setup_layers();
    apply(&p);
    layer(&p, &["clean"], 0);
    let before = p.snapshot().unwrap();
    let history = count(&p, "history");
    let share = p.data_dir.join("project.json");
    let file = share.to_str().unwrap();
    layer(&p, &["export", "--output", file], 0);
    let mut shared: Value = serde_json::from_slice(&fs::read(file).unwrap()).unwrap();
    shared["lock"]["render_version"] = 99.into();
    fs::write(file, shared.to_string()).unwrap();
    let check = |args: &[&str]| {
        for extra in [&["--dry-run"][..], &[]] {
            let result = layer(&p, &[args, extra].concat(), 2);
            assert!(
                result["message"]
                    .as_str()
                    .unwrap()
                    .contains("unsupported render version 99")
            );
            assert!(
                result["next_action"]
                    .as_str()
                    .unwrap()
                    .contains("Hat release")
            );
            assert_eq!(p.snapshot().unwrap(), before);
            assert_eq!(count(&p, "history"), history);
            assert_eq!(count(&p, "operations"), 0);
        }
    };
    check(&["sync", "--from", file]);
    assert_eq!(status(&p, 0)["selection"]["render_version"], 1);
    let db = Connection::open(p.data_dir.join("hat.sqlite3")).unwrap();
    db.execute(
        "UPDATE projects SET selection = json_set(selection, '$.render_version', 99)",
        [],
    )
    .unwrap();
    align_fixture_history(&db);
    check(&["sync"]);
}

#[test]
fn sharing_reuses_a_snapshot_unregistered_before_shared_files_were_supported() {
    let p = TestProject::new().unwrap();
    install(&p);
    apply(&p);
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("legacy.json");
    let path = file.to_str().unwrap();
    layer(&p, &["export", "--output", path], 0);
    run(&p, &["unregister", "marketing@1.2.0"], 0);
    layer(&p, &["off", "marketing"], 0);
    let db = Connection::open(p.data_dir.join("hat.sqlite3")).unwrap();
    db.execute("DROP TABLE local_snapshots", []).unwrap();
    let other = tempfile::tempdir().unwrap();
    run(
        &p,
        &[
            "sync",
            "--project",
            other.path().to_str().unwrap(),
            "--from",
            path,
        ],
        0,
    );
    assert!(other.path().join("AGENTS.override.md").is_file());
}

#[test]
fn clean_preserves_each_stack_and_restores_only_owned_assets() {
    let p = setup_layers();
    apply(&p);
    for name in ["docs", "proofreader", "editor"] {
        run(&p, &["install", &format!("my-hats/{name}")], 0);
        layer(&p, &["fusion", name], 0);
    }
    layer(&p, &["fusion", "design", "--runtime", "codex"], 0);
    let initial = p.snapshot().unwrap();
    let selected = status(&p, 0)["selection"]["hats"].clone();
    let n = count(&p, "history");
    let preview = layer(&p, &["clean", "--dry-run"], 0);
    assert_eq!(preview["hats"], selected);
    assert_eq!(p.snapshot().unwrap(), initial);
    assert_eq!(layer(&p, &["clean"], 0)["changed"], true);
    assert_eq!(p.snapshot().unwrap(), p.initial);
    assert_eq!(layer(&p, &["clean"], 0)["changed"], false);
    let rows = run(&p, &["status", "--all"], 0);
    assert_eq!(rows["projects"][0]["apps"][0]["state"], "not_applied");
    assert_eq!(count(&p, "history"), n + 1);
    rollback(&p, 0);
    assert_eq!(p.snapshot().unwrap(), initial);
    layer(&p, &["clean"], 0);
    layer(&p, &["off", "design"], 0);
    assert_eq!(p.snapshot().unwrap(), p.initial);
    layer(&p, &["sync"], 0);
    assert_eq!(
        status(&p, 0)["apps"][1]["hats"].as_array().unwrap().len(),
        4
    );
    let history = layer(&p, &["history"], 0);
    assert_eq!(history["entries"][0]["operation"], "sync");
    assert_eq!(history["entries"][1]["operation"], "off");
    assert!(history["entries"][0]["committed_at"].is_string());
}

#[test]
fn clean_conflicts_do_not_change_files_or_history() {
    let p = setup_layers();
    apply(&p);
    fs::write(p.project_dir.join(".claude/rules/hat.md"), "my notes").unwrap();
    let before = p.snapshot().unwrap();
    for args in [vec!["clean", "--dry-run"], vec!["clean"]] {
        layer(&p, &args, 3);
    }
    assert_eq!(before, p.snapshot().unwrap());
    assert_eq!(count(&p, "history"), 1);
    let other = tempfile::tempdir().unwrap();
    run(
        &p,
        &[
            "use",
            "marketing",
            "--project",
            other.path().to_str().unwrap(),
        ],
        0,
    );
    assert_eq!(
        run(&p, &["status", "--all"], 0)["projects"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    run(&p, &["off", "--project", other.path().to_str().unwrap()], 0);
    let rows = run(&p, &["status", "--all"], 0);
    assert_eq!(rows["projects"].as_array().unwrap().len(), 1);
    assert_eq!(rows["projects"][0]["apps"][0]["state"], "modified");
}

#[test]
fn local_closet_is_snapshotted_and_aliases_keep_equal_paths_distinct() {
    let p = TestProject::new().unwrap();
    let d = tempfile::tempdir().unwrap();
    let shared = d.path().join("instructions");
    fs::create_dir(&shared).unwrap();
    fs::write(shared.join("brand.md"), "Original shared rule.").unwrap();
    let manifest = p.hat_dir.join("hat.yaml");
    let yaml=fs::read_to_string(&manifest).unwrap().replace("assets:", "sources:\n  studio: {type: registered, name: team}\nassets:\n  - {from: studio, kind: instructions, path: instructions/brand.md}");
    fs::write(&manifest, &yaml).unwrap();
    run(&p, &["check", p.hat_dir.to_str().unwrap()], 4);
    let args = ["source", "add", "team", d.path().to_str().unwrap()];
    run(&p, &args, 0);
    run(&p, &args, 3);
    let hat = install(&p);
    assert!(hat["sources"]["studio"]["assets"]["instructions/brand.md"].is_string());
    fs::write(shared.join("brand.md"), "Later shared rule.").unwrap();
    run(&p, &["install", p.hat_dir.to_str().unwrap()], 3);
    let preview = layer(&p, &["use", "marketing", "--dry-run", "--show-content"], 0);
    assert!(
        preview["files"][0]["content"]
            .as_str()
            .unwrap()
            .starts_with("Original shared rule.")
    );
    drop(d);
    apply(&p);
    layer(&p, &["clean"], 0);
    layer(&p, &["sync"], 0);
    assert!(
        fs::read_to_string(p.project_dir.join("AGENTS.override.md"))
            .unwrap()
            .starts_with("Original shared rule.")
    );
    assert_eq!(
        run(&p, &["show", "marketing"], 0)["assets"][0]["from"],
        "studio"
    );
}

#[test]
fn shared_skills_agents_and_mcp_have_traceable_origins() {
    let p = TestProject::new().unwrap();
    let roots = p.hat_dir.parent().unwrap();
    for (alias, dir) in [
        ("team", "proofreader"),
        ("review", "editor"),
        ("servers", "docs"),
    ] {
        run(
            &p,
            &["source", "add", alias, roots.join(dir).to_str().unwrap()],
            0,
        );
    }
    let file = p.hat_dir.join("hat.yaml");
    let yaml = fs::read_to_string(&file).unwrap()
        + "  - {from: team, kind: skills, path: skills/proofread}\n  - {from: review, kind: agents, path: agents/reviewer.yaml}\n  - {from: servers, kind: mcp, path: mcp/internal-docs.yaml}\nsources:\n  team: {type: registered, name: team}\n  review: {type: registered, name: review}\n  servers: {type: registered, name: servers}\n";
    fs::write(&file, &yaml).unwrap();
    install(&p);
    apply(&p);
    for (id, output) in [
        ("team/skills/proofread", ".agents/skills/proofread/SKILL.md"),
        ("review/agents/reviewer", ".codex/agents/reviewer.toml"),
        (
            "servers/mcp/internal-docs",
            ".codex/config.toml [internal-docs]",
        ),
    ] {
        let trace = layer(&p, &["trace", id], 0);
        assert_eq!(trace["uses"][1]["recorded_outputs"][0], output);
    }
    let graph = layer(&p, &["graph", "--format", "mermaid"], 0);
    assert!(
        graph["diagram"]
            .as_str()
            .unwrap()
            .contains("team/skills/proofread")
    );
    let result = layer(&p, &["doctor"], 2);
    assert!(
        result["issues"]
            .as_array()
            .unwrap()
            .iter()
            .any(|i| i["path"] == "codex/internal-docs")
    );
    layer(&p, &["clean"], 0);
    assert_eq!(
        layer(&p, &["trace", "team/skills/proofread"], 0)["uses"][1]["recorded_outputs"],
        serde_json::json!([])
    );
    let diagram = layer(&p, &["graph"], 0)["diagram"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(!diagram.contains(".agents/skills"));
    let local = p.hat_dir.join("skills/proofread");
    fs::create_dir_all(&local).unwrap();
    fs::write(local.join("SKILL.md"), "# local").unwrap();
    fs::write(
        file,
        yaml.replace("1.2.0", "2.0.0").replace(
            "assets:",
            "assets:\n  - {from: self, kind: skills, path: skills/proofread}",
        ),
    )
    .unwrap();
    install(&p);
    let conflict = layer(&p, &["use", "marketing@2.0.0", "--dry-run"], 3);
    let issues = conflict["issues"].to_string();
    assert!(issues.contains("self/skills/proofread") && issues.contains("team/skills/proofread"));
}

#[test]
fn importing_a_skill_or_instruction_preserves_source_files_and_existing_entries() {
    use std::os::unix::fs::PermissionsExt;
    let p = TestProject::new().unwrap();
    let skill = p
        .hat_dir
        .with_file_name("proofreader")
        .join("skills/proofread");
    let script = skill.join("check");
    fs::write(&script, "echo ok\n").unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
    let hat = p.hat_dir.to_str().unwrap();
    let manifest = p.hat_dir.join("hat.yaml");
    let original = format!(
        "# Keep this comment\n{}",
        fs::read_to_string(&manifest).unwrap()
    );
    fs::write(&manifest, &original).unwrap();
    let args = [
        "import",
        skill.to_str().unwrap(),
        "--kind",
        "skill",
        "--into",
        hat,
    ];
    assert_eq!(run(&p, &args, 0)["path"], "skills/proofread");
    assert!(
        fs::read_to_string(&manifest)
            .unwrap()
            .starts_with(&original)
    );
    assert_ne!(
        fs::metadata(p.hat_dir.join("skills/proofread/check"))
            .unwrap()
            .permissions()
            .mode()
            & 0o111,
        0
    );
    run(&p, &args, 3);
    let md = p
        .hat_dir
        .with_file_name("design")
        .join("instructions/design.md");
    run(
        &p,
        &[
            "import",
            md.to_str().unwrap(),
            "--kind",
            "instruction",
            "--into",
            hat,
        ],
        0,
    );
    assert_eq!(
        fs::read(&md).unwrap(),
        fs::read(p.hat_dir.join("instructions/design.md")).unwrap()
    );
    install(&p);
    apply(&p);
    assert!(
        p.project_dir
            .join(".agents/skills/proofread/check")
            .is_file()
    );
    assert_eq!(count(&p, "imports"), 2);
}

#[test]
fn history_keeps_older_undated_entries_readable() {
    let p = TestProject::new().unwrap();
    install(&p);
    apply(&p);
    let db = Connection::open(p.data_dir.join("hat.sqlite3")).unwrap();
    db.execute("ALTER TABLE history DROP COLUMN committed_at", [])
        .unwrap();
    assert!(layer(&p, &["history"], 0)["entries"][0]["committed_at"].is_null());
    layer(&p, &["clean"], 0);
    let h = layer(&p, &["history"], 0);
    assert!(h["entries"][0]["committed_at"].is_string());
    assert!(h["entries"][1]["committed_at"].is_null());
}

#[test]
fn import_preserves_flow_and_block_layout_comments_and_line_endings() {
    let asset = "{from: self, kind: instructions, path: instructions/brand.md}";
    let fixtures = [
        format!("# 日本語\n{{ 'assets' : [{asset}, ], nested: {{assets: []}} }} # keep"),
        format!(
            "---\r\n'assets': &local\r\n  - {asset} # そのまま\r\n# next field\r\nmore: []\r\n...\r\n"
        ),
        format!("  \"assets\":\n  - {asset}\n  label: assets\n  unrelated: [x, y]\n"),
        format!("assets:\n- {asset} # keep the missing final newline"),
        format!("defaults: &part {asset}\nassets: [*part, # shared part\n  ]\n"),
        format!("\u{feff}# header\r\nkey: &key assets\r\n*key : [\r\n  {asset}\r\n]\r\n"),
        format!("  'assets':\r  - {asset}\r  description: Keep this.\r"),
        format!("assets: [\n  {asset} # comment on original item\n]\n"),
    ];
    for original in fixtures {
        let p = TestProject::new().unwrap();
        let manifest = p.hat_dir.join("hat.yaml");
        fs::write(&manifest, &original).unwrap();
        let input = p
            .hat_dir
            .with_file_name("design")
            .join("instructions/design.md");
        run(
            &p,
            &[
                "import",
                input.to_str().unwrap(),
                "--into",
                p.hat_dir.to_str().unwrap(),
                "--kind",
                "instruction",
            ],
            0,
        );
        let edited = fs::read_to_string(manifest).unwrap();
        // Removing the one inserted span must recover every byte of the author's file.
        let left = original
            .bytes()
            .zip(edited.bytes())
            .take_while(|(a, b)| a == b)
            .count();
        let added = edited.len() - original.len();
        assert_eq!(
            &original.as_bytes()[left..],
            &edited.as_bytes()[left + added..],
            "{edited}"
        );
        assert_eq!(original.ends_with('\n'), edited.ends_with('\n'));
        if original.contains("\r\n") {
            assert!(!edited.replace("\r\n", "").contains('\n'));
        }
        let doc: yaml_serde::Value = yaml_serde::from_str(&edited).unwrap();
        assert_eq!(
            doc["assets"][1]["path"].as_str(),
            Some("instructions/design.md")
        );
    }
}

#[test]
fn import_rejects_edits_that_would_change_a_shared_yaml_list() {
    for original in [
        "assets: &list [] # keep\nother: *list\n",
        "other: &list [] # keep\nassets: *list\n",
    ] {
        let p = TestProject::new().unwrap();
        let manifest = p.hat_dir.join("hat.yaml");
        fs::write(&manifest, original).unwrap();
        let input = p
            .hat_dir
            .with_file_name("design")
            .join("instructions/design.md");
        let error = run(
            &p,
            &[
                "import",
                input.to_str().unwrap(),
                "--into",
                p.hat_dir.to_str().unwrap(),
                "--kind",
                "instruction",
            ],
            2,
        );
        assert!(error["next_action"].as_str().unwrap().contains("alias"));
        assert_eq!(fs::read_to_string(manifest).unwrap(), original);
        assert!(!p.hat_dir.join("instructions/design.md").exists());
    }
}

fn install_updated_marketing(p: &TestProject) {
    let path = p.hat_dir.join("hat.yaml");
    fs::write(
        &path,
        fs::read_to_string(&path).unwrap().replace("1.2.0", "2.0.0"),
    )
    .unwrap();
    fs::write(
        p.hat_dir.join("instructions/brand.md"),
        "Updated local rules.\n",
    )
    .unwrap();
    install(p);
}

#[test]
fn update_previews_and_switches_only_the_selected_runtimes_and_project() {
    let p = TestProject::new().unwrap();
    install(&p);
    layer(&p, &["use", "marketing", "--runtime", "codex"], 0);
    let other = tempfile::tempdir().unwrap();
    let other = other.path().to_str().unwrap();
    run(&p, &["use", "marketing", "--project", other], 0);
    let other_status = run(&p, &["status", "--project", other], 0);
    let initial = p.snapshot().unwrap();
    install_updated_marketing(&p);
    let args = ["update", "--to", "2.0.0"];
    let preview = layer(&p, &["update", "--check", "--to", "2.0.0"], 0);
    assert_eq!(preview["previous_hats"]["codex"][0]["version"], "1.2.0");
    assert_eq!(preview["hats"]["codex"][0]["version"], "2.0.0");
    assert!(
        preview["files"]
            .as_array()
            .unwrap()
            .iter()
            .all(|f| f["runtime"] == "codex")
    );
    assert_eq!(p.snapshot().unwrap(), initial);
    assert_eq!(status(&p, 0)["selection"]["hat"]["version"], "1.2.0");
    assert_eq!(count(&p, "history"), 2);
    let result = layer(&p, &args, 0);
    assert_eq!(result["changed"], true);
    assert_eq!(
        result["selection"]["hats"]["claude-code"],
        serde_json::json!([])
    );
    assert_eq!(
        status(&p, 0)["apps"][1]["versions"][0]["request"],
        "explicit"
    );
    let output = p.project_dir.join("AGENTS.override.md");
    assert!(
        fs::read_to_string(output)
            .unwrap()
            .starts_with("Updated local rules.")
    );
    assert_eq!(layer(&p, &["sync"], 0)["changed"], false);
    assert_eq!(layer(&p, &args, 0)["changed"], false);
    assert_eq!(
        layer(&p, &["history"], 0)["entries"][0]["operation"],
        "update"
    );
    assert_eq!(count(&p, "history"), 3);
    rollback(&p, 0);
    assert_eq!(p.snapshot().unwrap(), initial);
    assert_eq!(status(&p, 0)["selection"]["hat"]["version"], "1.2.0");
    assert_eq!(run(&p, &["status", "--project", other], 0), other_status);
}

#[test]
fn update_rejects_ambiguous_missing_and_conflicting_targets_before_changing_anything() {
    let p = setup_layers();
    layer(&p, &["update", "--to", "2.0.0"], 2);
    apply(&p);
    install_updated_marketing(&p);
    let initial = p.snapshot().unwrap();
    for args in [
        &["update"][..],
        &["update", "--to", "v2"],
        &["update", "--to", "3.0.0"],
    ] {
        layer(&p, args, 2);
    }
    assert_eq!(count(&p, "history"), 1);
    assert_eq!(initial, p.snapshot().unwrap());
    layer(&p, &["fusion", "design", "--runtime", "claude-code"], 0);
    let stacked = p.snapshot().unwrap();
    let ambiguous = layer(&p, &["update", "--to", "2.0.0"], 2);
    let action = ambiguous["next_action"].as_str().unwrap();
    assert!(
        action.contains("hat off") && action.contains("hat fusion") && action.contains("--runtime")
    );
    assert_eq!(stacked, p.snapshot().unwrap());
    assert_eq!(count(&p, "history"), 2);
    layer(&p, &["off", "design"], 0);
    fs::write(p.project_dir.join("AGENTS.override.md"), "my edit").unwrap();
    let edited = p.snapshot().unwrap();
    for args in [
        &["update", "--to", "2.0.0", "--check"][..],
        &["update", "--to", "2.0.0"],
    ] {
        layer(&p, args, 3);
        assert_eq!(edited, p.snapshot().unwrap());
        assert_eq!(count(&p, "history"), 3);
    }
}
