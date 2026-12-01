use super::{TestProject, apply, check_output, fs, install, layer, rollback, run, run_with_home};
use rusqlite::Connection;
use serde_json::json;
use std::{io, os::unix::fs::PermissionsExt, path::Path, process::Stdio};

#[test]
fn catalog_files_are_private_in_new_and_preexisting_locations() {
    let p = TestProject::new().unwrap();
    for (kind, layout) in [
        ("standard", ".hat/data"),
        ("custom", "custom"),
        ("legacy", "Library/Application Support/Hat"),
    ] {
        let test_home = tempfile::tempdir().unwrap();
        let storage = test_home.path().join(layout);
        let with_data = |data: Option<&Path>, args: &[&str], code| {
            run_with_home(&p, test_home.path(), data, args, code)
        };
        let args = &["install", "./my-hats/marketing"];
        if kind == "legacy" {
            with_data(Some(&storage), args, 0);
        } else {
            fs::create_dir_all(&storage).unwrap();
            fs::set_permissions(&storage, fs::Permissions::from_mode(0o755)).unwrap();
            with_data((kind == "custom").then_some(storage.as_path()), args, 0);
            assert_eq!(
                fs::metadata(&storage).unwrap().permissions().mode() & 0o777,
                0o755
            );
        }
        let database = storage.join("hat.sqlite3");
        assert_eq!(
            fs::metadata(&database).unwrap().permissions().mode() & 0o777,
            0o600
        );
        if kind == "legacy" {
            assert_eq!(
                fs::metadata(&storage).unwrap().permissions().mode() & 0o777,
                0o700
            );
        }
        fs::set_permissions(&database, fs::Permissions::from_mode(0o644)).unwrap();
        let data = (kind == "custom").then_some(storage.as_path());
        let code = if kind == "legacy" { 0 } else { 5 };
        let output = with_data(data, &["list"], code);
        if code == 5 {
            assert!(
                output["message"]
                    .as_str()
                    .unwrap()
                    .contains("permissions expose")
            );
            assert!(output["next_action"].as_str().unwrap().contains("0600"));
        }
        assert_eq!(
            fs::metadata(database).unwrap().permissions().mode() & 0o777,
            0o644
        );
    }
}

#[cfg(target_os = "macos")]
#[test]
fn catalog_refuses_an_extended_acl_even_with_private_file_mode() {
    use std::process::Command;

    let p = TestProject::new().unwrap();
    install(&p);
    let path = p.data_dir.join("hat.sqlite3");
    let changed = Command::new("chmod")
        .args(["+a", "everyone allow read"])
        .arg(&path)
        .output()
        .unwrap();
    assert!(changed.status.success(), "{changed:?}");
    assert_eq!(
        fs::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o600
    );
    let result = run(&p, &["list"], 5);
    assert!(
        result["message"]
            .as_str()
            .unwrap()
            .contains("extended ACLs")
    );
}

#[test]
fn explicit_fusion_reuses_the_project_pin_even_after_unregistering() {
    let p = TestProject::new().unwrap();
    install(&p);
    layer(&p, &["use", "marketing", "--runtime", "claude-code"], 0);
    run(&p, &["unregister", "marketing@1.2.0"], 0);
    let before = p.snapshot().unwrap();
    let history = layer(&p, &["history"], 0);
    let outcome = layer(
        &p,
        &["fusion", "marketing@1.2.0", "--runtime", "claude-code"],
        0,
    );
    assert_eq!(outcome["changed"], false);
    assert_eq!(p.snapshot().unwrap(), before);
    assert_eq!(layer(&p, &["history"], 0), history);
    layer(&p, &["fusion", "marketing", "--runtime", "codex"], 2);
    let outcome = layer(
        &p,
        &["fusion", "studio/marketing@1.2.0", "--runtime", "codex"],
        0,
    );
    assert_eq!(outcome["changed"], true);
    assert_eq!(
        outcome["session_changes"],
        json!({"claude-code": false, "codex": true, "codex_instructions": true})
    );
    assert_eq!(
        p.snapshot().unwrap().get(Path::new(".claude/rules/hat.md")),
        before.get(Path::new(".claude/rules/hat.md"))
    );
}

#[test]
fn qualified_authorship_only_resolves_the_named_draft() {
    let p = TestProject::new().unwrap();
    let draft = p.project_dir.with_file_name(".hat/my-hats");
    run(&p, &["create", "studio/design"], 0);
    for folder in ["sales+design", "extra"] {
        let target = draft.join(folder);
        run(
            &p,
            &["create", "sales/design", "--dir", target.to_str().unwrap()],
            0,
        );
    }
    run(&p, &["install", "design"], 3);
    run(&p, &["install", "studio/design"], 0);
    fs::write(draft.join("sales+design/hat.yaml"), "id: [broken").unwrap();
    let instruction = p.project_dir.with_file_name("example.md");
    fs::write(&instruction, "Proofread the introduction.").unwrap();
    run(&p, &["import", "example.md", "--into", "studio/design"], 0);
    run(&p, &["install", "design"], 2);
    let failed = run(&p, &["install", "sales/design"], 2);
    assert!(failed["message"].as_str().unwrap().contains("sales+design"));
    let duplicate = draft.join("duplicate");
    run(
        &p,
        &[
            "create",
            "studio/design",
            "--dir",
            duplicate.to_str().unwrap(),
        ],
        0,
    );
    run(&p, &["install", "studio/design"], 3);
}

#[test]
fn a_broken_short_folder_does_not_hide_a_healthy_qualified_draft() {
    let p = TestProject::new().unwrap();
    let drafts = p.project_dir.with_file_name(".hat/my-hats");
    run(&p, &["create", "sales/design"], 0);
    let target = drafts.join("studio+design");
    run(
        &p,
        &["create", "studio/design", "--dir", target.to_str().unwrap()],
        0,
    );
    let broken = drafts.join("design/hat.yaml");
    fs::write(&broken, "id: sales/design\nversion: [\n").unwrap();
    run(&p, &["install", "studio/design"], 0);
    fs::write(
        p.project_dir.with_file_name("example.md"),
        "Review the draft.\n",
    )
    .unwrap();
    run(&p, &["import", "example.md", "--into", "studio/design"], 0);
    assert!(target.join("instructions/example.md").is_file());
    assert_eq!(
        fs::read_to_string(broken).unwrap(),
        "id: sales/design\nversion: [\n"
    );
    run(&p, &["install", "design"], 2);
    run(&p, &["install", "sales/design"], 2);
}

#[test]
fn empty_standard_closet_can_be_initialized_after_install() {
    let p = TestProject::new().unwrap();
    let home = tempfile::tempdir().unwrap();
    let closet = home.path().join(".hat/closet");
    let run = |args: &[&str], code| run_with_home(&p, home.path(), None, args, code);
    run(&["install", "./my-hats/marketing"], 0);
    assert!(fs::read_dir(&closet).unwrap().next().is_none());
    run(
        &[
            "create",
            "--kind",
            "closet",
            "--dir",
            closet.to_str().unwrap(),
        ],
        3,
    );
    run(&["create", "--kind", "closet"], 0);
    for part in ["instructions", "skills", "agents", "mcp"] {
        assert!(closet.join(part).is_dir());
    }
    let note = closet.join("instructions/example.md");
    fs::write(&note, "Contents owned by the user").unwrap();
    run(&["create", "--kind", "closet"], 3);
    fs::remove_dir(closet.join("mcp")).unwrap();
    run(&["create", "--kind", "closet"], 0);
    assert!(closet.join("mcp").is_dir());
    fs::remove_dir(closet.join("mcp")).unwrap();
    fs::remove_dir(closet.join("skills")).unwrap();
    fs::write(closet.join("skills"), "Personal notes").unwrap();
    run(&["create", "--kind", "closet"], 3);
    assert!(!closet.join("mcp").exists());
    assert_eq!(
        fs::read_to_string(closet.join("skills")).unwrap(),
        "Personal notes"
    );
    assert_eq!(
        fs::read_to_string(note).unwrap(),
        "Contents owned by the user"
    );
}

#[test]
fn all_projects_json_preserves_stdout_and_reports_each_invalid_record_on_stderr() {
    let p = TestProject::new().unwrap();
    install(&p);
    apply(&p);
    for code in [0, 5] {
        if code == 5 {
            Connection::open(p.data_dir.join("hat.sqlite3"))
                .unwrap()
                .execute("UPDATE projects SET selection = 'broken'", [])
                .unwrap();
        }
        let text = p.command().args(["status", "--all"]).output().unwrap();
        let json = p
            .command()
            .args(["status", "--all", "--json"])
            .output()
            .unwrap();
        assert_eq!(text.status.code(), Some(code));
        let result = check_output(json.clone(), code);
        assert_eq!(result["projects"].as_array().unwrap().len(), 1);
        if code == 0 {
            assert!(text.stderr.is_empty() && json.stderr.is_empty());
        } else {
            let diagnostic = result["projects"][0]["diagnostic"].as_str().unwrap();
            for output in [text, json] {
                assert!(
                    String::from_utf8(output.stderr)
                        .unwrap()
                        .lines()
                        .any(|line| line == diagnostic)
                );
            }
        }
    }
}

#[test]
fn no_op_workflows_do_not_migrate_an_old_read_only_catalog() {
    let p = TestProject::new().unwrap();
    install(&p);
    layer(&p, &["use", "marketing", "--runtime", "claude-code"], 0);
    let db_path = p.data_dir.join("hat.sqlite3");
    let make_legacy = || {
        Connection::open(&db_path)
            .unwrap()
            .execute_batch(
                "DROP INDEX history_by_project; ALTER TABLE history DROP COLUMN committed_at;",
            )
            .unwrap();
        fs::set_permissions(&db_path, fs::Permissions::from_mode(0o400)).unwrap();
        (fs::read(&db_path).unwrap(), p.snapshot().unwrap())
    };
    let (db, project) = make_legacy();
    assert_eq!(
        layer(&p, &["fusion", "marketing", "--runtime", "claude-code"], 0)["changed"],
        false
    );
    assert_eq!(
        layer(&p, &["off", "--runtime", "codex"], 0)["changed"],
        false
    );
    layer(&p, &["recover"], 0);
    assert_eq!(fs::read(&db_path).unwrap(), db);
    assert_eq!(p.snapshot().unwrap(), project);

    fs::set_permissions(&db_path, fs::Permissions::from_mode(0o600)).unwrap();
    rollback(&p, 0);
    let (db, project) = make_legacy();
    rollback(&p, 0);
    assert_eq!(fs::read(db_path).unwrap(), db);
    assert_eq!(p.snapshot().unwrap(), project);
}

#[test]
fn history_index_serves_lists_and_the_latest_entry_without_changing_old_rows() {
    let p = TestProject::new().unwrap();
    install(&p);
    let other = p.project_dir.with_file_name("other");
    fs::create_dir(&other).unwrap();
    apply(&p);
    run(&p, &["use", "marketing", "--project", "other"], 0);
    layer(&p, &["clean"], 0);
    let index = "history_by_project";
    let db = Connection::open(p.data_dir.join("hat.sqlite3")).unwrap();
    let old: Vec<_> = db
        .prepare("SELECT sequence, kind FROM history ORDER BY sequence")
        .unwrap()
        .query_map([], |row| {
            Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
        })
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap();
    db.execute_batch("DROP INDEX history_by_project;").unwrap();
    let before = layer(&p, &["history"], 0);
    assert_eq!(
        run(&p, &["status", "--all"], 0)["projects"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    drop(db);
    install(&p);
    assert_eq!(layer(&p, &["history"], 0), before);
    let db = Connection::open(p.data_dir.join("hat.sqlite3")).unwrap();
    for query in [
        "EXPLAIN QUERY PLAN SELECT kind, before_state, after_state FROM history WHERE path = ?1 ORDER BY sequence DESC LIMIT 1",
        "EXPLAIN QUERY PLAN SELECT sequence, kind, committed_at, before_state, after_state FROM history WHERE path = ?1 ORDER BY sequence DESC",
    ] {
        let plan: String = db
            .query_row(query, [&b"dummy"[..]], |row| row.get(3))
            .unwrap();
        assert!(plan.contains(index), "{plan}");
    }
    assert_eq!(
        old,
        vec![(1, "use".into()), (2, "use".into()), (3, "clean".into())]
    );
    assert_eq!(
        db.query_row("SELECT count(*) FROM history", [], |row| row
            .get::<_, u32>(0))
            .unwrap(),
        3
    );
}

#[test]
fn removal_requires_rollback_bytes_and_ownership_but_not_display_metadata() {
    for (command, damage, code) in [
        ("clean", "manifest", 0),
        ("off", "manifest", 0),
        ("clean", "placement", 5),
        ("off", "edited", 3),
    ] {
        let p = TestProject::new().unwrap();
        install(&p);
        apply(&p);
        let db = Connection::open(p.data_dir.join("hat.sqlite3")).unwrap();
        db.pragma_update(None, "foreign_keys", false).unwrap();
        match damage {
            "manifest" => {
                db.execute(
                    "DELETE FROM blobs WHERE digest IN (SELECT manifest FROM hats)",
                    [],
                )
                .unwrap();
            }
            "placement" => {
                let generated = fs::read(p.project_dir.join("AGENTS.override.md")).unwrap();
                assert_eq!(
                    db.execute("DELETE FROM blobs WHERE bytes = ?1", [generated])
                        .unwrap(),
                    1
                );
            }
            "edited" => fs::write(p.project_dir.join("AGENTS.override.md"), "User edit").unwrap(),
            _ => unreachable!(),
        }
        let before = p.snapshot().unwrap();
        let output = p
            .command()
            .args([command, "--project", "hp-site", "--json"])
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr).to_string();
        check_output(output, code);
        if code == 0 {
            assert!(stderr.contains("source information"), "{stderr}");
            assert_eq!(p.snapshot().unwrap(), p.initial);
            rollback(&p, 0);
        }
        assert_eq!(p.snapshot().unwrap(), before);
    }
}

#[test]
fn closed_stdout_preserves_the_decision_and_does_not_panic() {
    let p = TestProject::new().unwrap();
    install(&p);
    for (args, code) in [
        (&["use", "marketing", "--project", "hp-site"][..], 9),
        (&["rollback", "--project", "hp-site", "--json"][..], 9),
        (&["history", "--project", "hp-site", "--json"][..], 9),
        (&["use", "missing", "--project", "hp-site", "--json"][..], 2),
    ] {
        let (reader, writer) = io::pipe().unwrap();
        drop(reader);
        let output = p
            .command()
            .args(args)
            .stdout(Stdio::from(writer))
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(code), "{output:?}");
        let stderr = String::from_utf8(output.stderr).unwrap();
        assert!(
            !stderr.contains("panicked") && stderr.contains("standard output"),
            "{stderr}"
        );
        let history = layer(&p, &["history"], 0);
        let count = if args[0] == "use" && args[1] == "marketing" {
            1
        } else {
            2
        };
        assert_eq!(history["entries"].as_array().unwrap().len(), count);
        assert_eq!(p.snapshot().unwrap() == p.initial, count == 2);
    }
}
