use super::{TestProject, run_with_home};
use rusqlite::Connection;
use std::fs;

#[test]
fn names_work_for_new_hats_and_import_infers_instructions_and_skills() {
    let project = TestProject::new().unwrap();
    let home = tempfile::tempdir().unwrap();
    let run = |args: &[&str], code| run_with_home(&project, home.path(), None, args, code);
    let draft = home.path().join(".hat/my-hats/design");
    run(&["create", "design"], 0);
    run(&["import", "hp-site/AGENTS.md", "--into", "design"], 0);
    run(
        &[
            "import",
            "my-hats/proofreader/skills/proofread",
            "--into",
            "local/design",
        ],
        0,
    );
    assert!(draft.join("instructions/AGENTS.md").is_file());
    assert!(draft.join("skills/proofread/SKILL.md").is_file());
    assert_eq!(run(&["install", "design"], 0)["id"], "local/design");
    run(&["import", "hp-site/AGENTS.md", "--into", "design"], 3);
    run(
        &["import", "my-hats/design/hat.yaml", "--into", "design"],
        2,
    );
    run(&["import", "hp-site", "--into", "design"], 2);
}

#[test]
fn importing_by_installed_name_uses_a_private_copy_and_keeps_pinned_versions() {
    let project = TestProject::new().unwrap();
    let home = tempfile::tempdir().unwrap();
    let run = |args: &[&str], code| run_with_home(&project, home.path(), None, args, code);
    let root = project.hat_dir.parent().unwrap();
    let source = root.join("design");
    let manifest = source.join("hat.yaml");
    fs::rename(
        source.join("instructions/design.md"),
        source.join("instructions/layout.md"),
    )
    .unwrap();
    let original = fs::read_to_string(&manifest)
        .unwrap()
        .replace("instructions/design.md", "instructions/layout.md");
    fs::write(
        &manifest,
        format!("{original}  - {{from: self, kind: instructions, path: instructions/second.md}}\n"),
    )
    .unwrap();
    fs::write(
        source.join("instructions/second.md"),
        "second instruction\n",
    )
    .unwrap();
    let installed = run(&["install", "./my-hats/design"], 0);
    run(&["use", "design", "--project", "hp-site"], 0);
    let before = fs::read(project.project_dir.join("AGENTS.override.md")).unwrap();
    fs::rename(&source, root.join("company-backup")).unwrap();
    let draft = home.path().join(".hat/my-hats/design");
    assert_eq!(
        run(&["install", "design"], 0)["manifest_sha256"],
        installed["manifest_sha256"]
    );
    assert!(!draft.exists());
    run(
        &[
            "import",
            "my-hats/company-backup/instructions/layout.md",
            "--into",
            "design",
        ],
        3,
    );
    assert!(!draft.exists());
    let input = project.project_dir.join("DESIGN.md");
    fs::write(input, "Use the company colors.\n").unwrap();
    run(
        &["import", "hp-site/DESIGN.md", "--into", "studio/design"],
        0,
    );
    for path in ["instructions/layout.md", "instructions/second.md"] {
        assert_eq!(
            fs::read(draft.join(path)).unwrap(),
            fs::read(root.join("company-backup").join(path)).unwrap()
        );
    }
    assert!(!root.join("company-backup/instructions/DESIGN.md").exists());
    run(&["install", "design"], 3);
    let edited = fs::read_to_string(draft.join("hat.yaml"))
        .unwrap()
        .replace("2.0.0", "2.1.0");
    fs::write(draft.join("hat.yaml"), edited).unwrap();
    assert_eq!(run(&["install", "design"], 0)["version"], "2.1.0");
    run(&["sync", "--project", "hp-site"], 0);
    assert_eq!(
        fs::read(project.project_dir.join("AGENTS.override.md")).unwrap(),
        before
    );
    run(&["use", "design@2.1.0", "--project", "hp-site"], 0);
    assert!(
        fs::read_to_string(project.project_dir.join("AGENTS.override.md"))
            .unwrap()
            .contains("Use the company colors.")
    );
}

#[test]
fn ambiguous_names_and_relative_directories_require_an_explicit_choice() {
    let project = TestProject::new().unwrap();
    let home = tempfile::tempdir().unwrap();
    let run = |args: &[&str], code| run_with_home(&project, home.path(), None, args, code);
    let hats = home.path().join(".hat/my-hats");
    run(&["create", "design"], 0);
    run(&["install", "./my-hats/design"], 0);
    run(&["import", "hp-site/AGENTS.md", "--into", "design"], 2);
    run(
        &["import", "hp-site/AGENTS.md", "--into", "studio/design"],
        0,
    );
    assert!(hats.join("studio+design/instructions/AGENTS.md").is_file());
    assert!(!hats.join("design/instructions/AGENTS.md").exists());
    let local = project.project_dir.parent().unwrap().join("design");
    fs::create_dir_all(local.join("instructions")).unwrap();
    run(&["import", "hp-site/AGENTS.md", "--into", "./design"], 0);
    run(
        &["import", "hp-site/AGENTS.md", "--into", "local/design"],
        0,
    );
    let simple = project.project_dir.parent().unwrap().join("unique");
    fs::create_dir(&simple).unwrap();
    run(&["create", "unique"], 0);
    run(&["import", "hp-site/AGENTS.md", "--into", "unique"], 3);
    assert!(!hats.join("unique/instructions/AGENTS.md").exists());
}

#[test]
fn older_registrations_can_restore_or_backfill_individual_instructions() {
    let project = TestProject::new().unwrap();
    let home = tempfile::tempdir().unwrap();
    let run = |args: &[&str], code| run_with_home(&project, home.path(), None, args, code);
    let hats = home.path().join(".hat/my-hats");
    let source = project.hat_dir.with_file_name("design");
    let manifest = source.join("hat.yaml");
    let original = fs::read_to_string(&manifest).unwrap();
    fs::write(
        &manifest,
        format!("{original}  - {{from: self, kind: instructions, path: instructions/second.md}}\n"),
    )
    .unwrap();
    fs::write(source.join("instructions/second.md"), "keep separate").unwrap();
    run(&["install", "./my-hats/marketing"], 0);
    run(&["install", "./my-hats/design"], 0);
    Connection::open(home.path().join(".hat/data/hat.sqlite3"))
        .unwrap()
        .execute("DROP TABLE working_files", [])
        .unwrap();
    run(&["import", "hp-site/AGENTS.md", "--into", "marketing"], 0);
    let legacy = run(&["import", "hp-site/AGENTS.md", "--into", "design"], 2);
    assert!(
        legacy["next_action"]
            .as_str()
            .unwrap()
            .contains("original hat directory")
    );
    assert!(!hats.join("design").exists());
    run(&["install", "./my-hats/design"], 0);
    run(&["import", "hp-site/AGENTS.md", "--into", "design"], 0);
    assert_eq!(
        fs::read(hats.join("design/instructions/second.md")).unwrap(),
        b"keep separate"
    );
}

#[test]
fn installed_skills_agents_and_mcp_are_available_in_the_editable_copy() {
    use std::os::unix::fs::PermissionsExt;
    let project = TestProject::new().unwrap();
    let home = tempfile::tempdir().unwrap();
    let run = |args: &[&str], code| run_with_home(&project, home.path(), None, args, code);
    let root = project.hat_dir.parent().unwrap();
    let script = root.join("proofreader/skills/proofread/check");
    fs::write(&script, "#!/bin/sh\nexit 0\n").unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
    for (name, asset) in [
        ("proofreader", "skills/proofread/check"),
        ("editor", "agents/reviewer.yaml"),
        ("docs", "mcp/internal-docs.yaml"),
    ] {
        let content = fs::read(root.join(name).join(asset)).unwrap();
        run(&["install", &format!("./my-hats/{name}")], 0);
        fs::remove_dir_all(root.join(name)).unwrap();
        run(&["import", "hp-site/AGENTS.md", "--into", name], 0);
        let copy = home.path().join(".hat/my-hats").join(name);
        assert_eq!(fs::read(copy.join(asset)).unwrap(), content);
        run(&["check", copy.to_str().unwrap()], 0);
        if name == "proofreader" {
            assert_ne!(
                fs::metadata(copy.join(asset)).unwrap().permissions().mode() & 0o111,
                0
            );
        }
    }
}

#[test]
fn named_import_cannot_follow_a_draft_symlink_back_to_the_original_project() {
    let project = TestProject::new().unwrap();
    let home = tempfile::tempdir().unwrap();
    let run = |args: &[&str], code| run_with_home(&project, home.path(), None, args, code);
    run(&["install", "./my-hats/marketing"], 0);
    let drafts = home.path().join(".hat/my-hats");
    std::os::unix::fs::symlink(&project.hat_dir, drafts.join("marketing")).unwrap();
    run(&["import", "hp-site/AGENTS.md", "--into", "marketing"], 4);
    assert!(!project.hat_dir.join("instructions/AGENTS.md").exists());
}

#[test]
fn release_numbers_only_changed_drafts_and_keeps_projects_pinned() {
    let p = TestProject::new().unwrap();
    let home = tempfile::tempdir().unwrap();
    let run = |args: &[&str], code| run_with_home(&p, home.path(), None, args, code);
    run(&["create", "design"], 0);
    let draft = home.path().join(".hat/my-hats/design");
    let manifest = draft.join("hat.yaml");
    let original = fs::read_to_string(&manifest).unwrap();
    let release = run(&["release", "design"], 0);
    assert_eq!(release["version"], "0.1.0");
    assert_eq!(release["changed"], true);
    assert_eq!(run(&["show", "design"], 0)["lifecycle"], "ready");
    assert_eq!(fs::read_to_string(&manifest).unwrap(), original);
    run(&["use", "design", "--project", "hp-site"], 0);
    let output = p.project_dir.join("AGENTS.override.md");
    let first = fs::read(&output).unwrap();
    fs::write(
        &manifest,
        original.replace("0.1.0", "9.8.7").replace("draft", "ready"),
    )
    .unwrap();
    let unchanged = run(&["release", "design", "--to", "7.0.0"], 0);
    assert_eq!(unchanged["version"], "0.1.0");
    assert_eq!(unchanged["changed"], false);
    let file = draft.join("instructions/main.md");
    fs::write(&file, "Edited instruction.").unwrap();
    run(&["release", "local/design", "--to", "0.1.0"], 3);
    run(&["release", "design", "--to", "oops"], 2);
    assert_eq!(run(&["list"], 0)["hats"].as_array().unwrap().len(), 1);
    assert_eq!(fs::read_to_string(&file).unwrap(), "Edited instruction.");
    assert_eq!(run(&["release", "design"], 0)["version"], "0.1.1");
    assert_eq!(run(&["release", "design"], 0)["changed"], false);
    run(&["sync", "--project", "hp-site"], 0);
    assert_eq!(fs::read(&output).unwrap(), first);
    run(&["use", "design@0.1.1", "--project", "hp-site"], 0);
    assert!(
        fs::read_to_string(&output)
            .unwrap()
            .contains("Edited instruction.")
    );
    fs::write(&file, "New major version.").unwrap();
    assert_eq!(
        run(&["release", "design", "--to", "2.0.0"], 0)["version"],
        "2.0.0"
    );
    fs::write(&file, " ").unwrap();
    run(&["release", "design"], 2);
    assert_eq!(run(&["list"], 0)["hats"].as_array().unwrap().len(), 3);
}

#[test]
fn exact_release_reproduces_the_shared_number_even_with_an_identical_local_release() {
    let sender = TestProject::new().unwrap();
    let receiver = TestProject::new().unwrap();
    let sender_home = tempfile::tempdir().unwrap();
    let receiver_home = tempfile::tempdir().unwrap();
    let send = |args: &[&str], code| run_with_home(&sender, sender_home.path(), None, args, code);
    let receive =
        |args: &[&str], code| run_with_home(&receiver, receiver_home.path(), None, args, code);
    send(&["create", "design"], 0);
    receive(&["create", "design"], 0);
    send(&["release", "design", "--to", "2.0.0"], 0);
    receive(&["release", "design", "--to", "1.0.0"], 0);
    send(&["use", "design", "--project", "hp-site"], 0);
    let share = sender_home.path().join("share.json");
    let share = share.to_str().unwrap();
    send(&["export", "--project", "hp-site", "--output", share], 0);
    let exact = ["release", "design", "--to", "2.0.0", "--exact"];
    receive(&["release", "design", "--exact"], 2);
    assert_eq!(receive(&exact, 0)["changed"], true);
    assert_eq!(receive(&exact, 0)["changed"], false);
    receive(&["sync", "--from", share, "--project", "hp-site"], 0);
    for path in [".claude/rules/hat.md", "AGENTS.override.md"] {
        assert_eq!(
            fs::read(sender.project_dir.join(path)).unwrap(),
            fs::read(receiver.project_dir.join(path)).unwrap()
        );
    }
    let file = receiver_home
        .path()
        .join(".hat/my-hats/design/instructions/main.md");
    fs::write(file, "A different draft").unwrap();
    receive(&["release", "design", "--to", "3.0.0"], 0);
    receive(&exact, 3);
    receive(&["sync", "--from", share, "--project", "hp-site"], 0);
}

#[test]
fn restored_release_keeps_the_eligible_version_until_the_draft_changes() {
    let p = TestProject::new().unwrap();
    let home = tempfile::tempdir().unwrap();
    let run = |args: &[&str], code| run_with_home(&p, home.path(), None, args, code);
    run(&["create", "design"], 0);
    let draft = home.path().join(".hat/my-hats/design");
    let file = draft.join("instructions/main.md");
    fs::write(&file, "Original").unwrap();
    run(&["release", "design", "--to", "1.0.0"], 0);
    fs::write(&file, "Deprecated revision").unwrap();
    run(&["release", "design", "--to", "2.0.0"], 0);
    run(&["deprecate", "design@2.0.0"], 0);
    fs::remove_dir_all(&draft).unwrap();
    for _ in 0..2 {
        let restored = run(&["release", "design"], 0);
        assert_eq!(restored["changed"], false);
        assert_eq!(restored["version"], "1.0.0");
    }
    assert_eq!(fs::read_to_string(&file).unwrap(), "Original");
    let other = home.path().join("incoming");
    fs::create_dir_all(other.join("instructions")).unwrap();
    let manifest = fs::read_to_string(draft.join("hat.yaml")).unwrap();
    fs::write(other.join("hat.yaml"), manifest.replace("1.0.0", "1.5.0")).unwrap();
    fs::write(other.join("instructions/main.md"), "Another release").unwrap();
    run(&["install", other.to_str().unwrap()], 0);
    assert_eq!(run(&["release", "design"], 0)["version"], "1.0.0");
    fs::write(file, "New revision").unwrap();
    assert_eq!(run(&["release", "design"], 0)["version"], "2.0.1");
}

#[test]
fn restored_internal_file_and_directory_links_can_reproduce_a_shared_release() {
    use std::os::unix::fs::symlink;
    let sender = TestProject::new().unwrap();
    let receiver = TestProject::new().unwrap();
    let sender_home = tempfile::tempdir().unwrap();
    let receiver_home = tempfile::tempdir().unwrap();
    let send = |args: &[&str], code| run_with_home(&sender, sender_home.path(), None, args, code);
    let receive =
        |args: &[&str], code| run_with_home(&receiver, receiver_home.path(), None, args, code);
    send(&["create", "design"], 0);
    let draft = sender_home.path().join(".hat/my-hats/design");
    fs::rename(draft.join("instructions"), draft.join("text")).unwrap();
    symlink("text", draft.join("instructions")).unwrap();
    fs::rename(draft.join("text/main.md"), draft.join("original.md")).unwrap();
    symlink("../original.md", draft.join("text/main.md")).unwrap();
    let exact = ["release", "design", "--to", "1.0.0", "--exact"];
    send(&exact, 0);
    send(&["use", "design", "--project", "hp-site"], 0);
    let share = sender_home.path().join("share.json");
    send(
        &[
            "export",
            "--project",
            "hp-site",
            "--output",
            share.to_str().unwrap(),
        ],
        0,
    );
    fs::remove_dir_all(&draft).unwrap();
    assert_eq!(send(&exact, 0)["changed"], false);
    assert!(draft.join("instructions").is_symlink());
    assert!(draft.join("text/main.md").is_symlink());
    let other = receiver_home.path().join(".hat/my-hats/design");
    fs::create_dir_all(other.parent().unwrap()).unwrap();
    fs::rename(draft, other).unwrap();
    receive(&exact, 0);
    receive(
        &[
            "sync",
            "--project",
            "hp-site",
            "--from",
            share.to_str().unwrap(),
        ],
        0,
    );
    for path in [".claude/rules/hat.md", "AGENTS.override.md"] {
        assert_eq!(
            fs::read(sender.project_dir.join(path)).unwrap(),
            fs::read(receiver.project_dir.join(path)).unwrap()
        );
    }
}

#[test]
fn restoring_an_internal_link_only_releases_a_new_version_after_an_edit() {
    for grouped in [false, true] {
        let p = TestProject::new().unwrap();
        let home = tempfile::tempdir().unwrap();
        let run = |args: &[&str], code| run_with_home(&p, home.path(), None, args, code);
        let source = p.hat_dir.with_file_name("design");
        let selected = source.join("instructions/design.md");
        fs::rename(&selected, source.join("original.md")).unwrap();
        std::os::unix::fs::symlink("../original.md", &selected).unwrap();
        let manifest = source.join("hat.yaml");
        let selector = if grouped {
            "all: true"
        } else {
            "path: instructions//design.md"
        };
        fs::write(
            &manifest,
            fs::read_to_string(&manifest)
                .unwrap()
                .replace("path: instructions/design.md", selector),
        )
        .unwrap();
        run(&["install", "./my-hats/design"], 0);
        fs::remove_dir_all(&source).unwrap();
        let release = run(&["release", "design"], 0);
        assert_eq!(release["changed"], false);
        assert_eq!(release["version"], "2.0.0");
        fs::write(
            home.path()
                .join(".hat/my-hats/design/instructions/design.md"),
            "Revised",
        )
        .unwrap();
        assert_eq!(run(&["release", "design"], 0)["version"], "2.0.1");
    }
}

#[test]
fn edit_restores_private_files_and_opens_only_the_selected_file() {
    use std::{io::Write, os::unix::fs::PermissionsExt, process::Stdio};
    let p = TestProject::new().unwrap();
    let home = tempfile::tempdir().unwrap();
    let run = |args: &[&str], code| run_with_home(&p, home.path(), None, args, code);
    run(&["install", "./my-hats/design"], 0);
    let source = p
        .hat_dir
        .parent()
        .unwrap()
        .join("design/instructions/design.md");
    let original = fs::read(&source).unwrap();
    let editor = home.path().join("test editor");
    fs::write(&editor, "#!/bin/sh\ntest \"$1\" = --wait || exit 1\nprintf 'edited draft' > \"$2\"\necho editor-output\n").unwrap();
    fs::set_permissions(&editor, fs::Permissions::from_mode(0o755)).unwrap();
    let edit = |name: &str, input: &str, code| {
        let mut child = p
            .command()
            .env("HOME", home.path())
            .env_remove("HAT_DATA_DIR")
            .env("VISUAL", format!("'{}' --wait", editor.display()))
            .env("EDITOR", "false")
            .args(["edit", name, "--json"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        if !input.is_empty() {
            child
                .stdin
                .take()
                .unwrap()
                .write_all(input.as_bytes())
                .unwrap();
        }
        super::check_output(child.wait_with_output().unwrap(), code)
    };
    assert_eq!(
        edit("studio/design", "", 0)["file"],
        "instructions/design.md"
    );
    assert_eq!(fs::read(&source).unwrap(), original);
    let draft = home.path().join(".hat/my-hats/design");
    assert_eq!(
        fs::read_to_string(draft.join("instructions/design.md")).unwrap(),
        "edited draft"
    );
    run(
        &[
            "import",
            "my-hats/proofreader/skills/proofread",
            "--into",
            "design",
        ],
        0,
    );
    assert!(edit("design", "\n", 0)["file"].is_null());
    edit("design", "999\n", 2);
    assert_eq!(
        edit("design", "2\n", 0)["file"],
        "skills/proofread/SKILL.md"
    );
    assert_eq!(
        fs::read_to_string(draft.join("skills/proofread/SKILL.md")).unwrap(),
        "edited draft"
    );
    edit("./my-hats/design", "", 2);
    assert_eq!(run(&["list"], 0)["hats"].as_array().unwrap().len(), 1);
}

#[test]
fn simultaneous_releases_choose_one_version_and_include_skill_support_files() {
    let p = TestProject::new().unwrap();
    let home = tempfile::tempdir().unwrap();
    let run = |args: &[&str], code| run_with_home(&p, home.path(), None, args, code);
    run(&["create", "proof"], 0);
    run(
        &[
            "import",
            "my-hats/proofreader/skills/proofread",
            "--into",
            "proof",
        ],
        0,
    );
    assert_eq!(
        run(&["release", "proof", "--to", "2.3.9"], 0)["version"],
        "2.3.9"
    );
    fs::write(
        home.path()
            .join(".hat/my-hats/proof/skills/proofread/example.txt"),
        "new example",
    )
    .unwrap();
    std::thread::scope(|scope| {
        let first = scope.spawn(|| run(&["release", "proof"], 0));
        let other = run(&["release", "proof"], 0);
        let first = first.join().unwrap();
        assert_eq!(first["version"], "2.3.10");
        assert_eq!(other["version"], first["version"]);
        assert_ne!(other["changed"], first["changed"]);
    });
    assert_eq!(run(&["list"], 0)["hats"].as_array().unwrap().len(), 2);
}

#[test]
fn release_keeps_a_manifest_selected_as_an_instruction_editable_after_restore() {
    let p = TestProject::new().unwrap();
    let home = tempfile::tempdir().unwrap();
    let run = |args: &[&str], code| run_with_home(&p, home.path(), None, args, code);
    run(&["create", "design"], 0);
    let draft = home.path().join(".hat/my-hats/design");
    let file = draft.join("hat.yaml");
    let authored = fs::read_to_string(&file)
        .unwrap()
        .replace("instructions/main.md", "hat.yaml");
    fs::write(&file, &authored).unwrap();
    run(&["release", "design", "--to", "2.0.0"], 0);
    fs::rename(&draft, home.path().join("previous")).unwrap();
    let restored = run(&["release", "design"], 0);
    assert_eq!(restored["changed"], false);
    assert_eq!(restored["version"], "2.0.0");
    assert_eq!(fs::read_to_string(file).unwrap(), authored);
}

#[test]
fn release_tracks_shared_content_while_edit_is_limited_to_personal_files() {
    let p = TestProject::new().unwrap();
    let home = tempfile::tempdir().unwrap();
    let run = |args: &[&str], code| run_with_home(&p, home.path(), None, args, code);
    run(&["create", "design"], 0);
    let draft = home.path().join(".hat/my-hats/design");
    let manifest = draft.join("hat.yaml");
    let template = fs::read_to_string(&manifest).unwrap();
    let (header, _) = template.split_once("assets:").unwrap();
    fs::write(&manifest, format!("{header}assets:\n  - {{from: team, kind: instructions, all: true}}\nsources:\n  team: {{type: registered, name: team}}\n")).unwrap();
    run(&["source", "add", "team", "./my-hats/marketing"], 0);
    run(&["edit", "design"], 2);
    run(&["release", "design"], 0);
    fs::write(
        p.hat_dir.join("instructions/brand.md"),
        "New shared instruction.",
    )
    .unwrap();
    assert_eq!(run(&["release", "design"], 0)["version"], "0.1.1");
    fs::write(
        &manifest,
        fs::read_to_string(&manifest).unwrap() + "author: team\n",
    )
    .unwrap();
    assert_eq!(run(&["release", "design"], 0)["version"], "0.1.2");
}
