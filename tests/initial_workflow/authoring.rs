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
