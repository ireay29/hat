use super::{TestProject, apply, install, layer, run};
use std::{fs, path::Path};

fn set_assets(p: &TestProject, body: &str) {
    let header = include_str!("../fixtures/my-hats/marketing/hat.yaml")
        .split_once("assets:")
        .unwrap()
        .0;
    fs::write(
        p.hat_dir.join("hat.yaml"),
        format!("{header}assets:\n{body}\n"),
    )
    .unwrap();
}

fn put(root: &Path, relative: &str, bytes: &[u8]) {
    let path = root.join(relative);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, bytes).unwrap();
}

#[test]
fn groups_select_assets_in_place_and_freeze_the_shared_closet() {
    let p = TestProject::new().unwrap();
    let team = tempfile::tempdir().unwrap();
    let root = team.path();
    for (path, bytes) in [
        ("instructions/z.md", &b"last in group"[..]),
        ("instructions/a/note.MD", b"nested"),
        ("instructions/a-first.md", b"first in group"),
        ("instructions/bad.md", b""),
        ("instructions/notes.txt", b"ignored"),
        (
            "skills/proofread/SKILL.md",
            b"---\nname: proofread\ndescription: Proofread release notes.\n---\nOriginal Skill",
        ),
        ("skills/proofread/examples/sample.txt", b"example"),
        ("skills/publish/invalid", b"unselected"),
        ("skills/README.md", b"loose file"),
        (
            "agents/roles/reviewer.yml",
            include_bytes!("../fixtures/my-hats/editor/agents/reviewer.yaml").as_slice(),
        ),
        ("agents/README.md", b"ignored"),
        (
            "mcp/tools/internal-docs.yaml",
            include_bytes!("../fixtures/my-hats/docs/mcp/internal-docs.yaml").as_slice(),
        ),
    ] {
        put(root, path, bytes);
    }
    put(&p.hat_dir, "end.md", b"end");
    set_assets(
        &p,
        "  - {from: self, kind: instructions, path: instructions/brand.md}
  - {from: team, kind: instructions, all: true, exclude: [instructions/bad.md]}
  - {from: self, kind: instructions, path: end.md}
  - {from: team, kind: skills, all: true, exclude: [skills/publish]}
  - {from: team, kind: agents, all: true}
  - {from: team, kind: mcp, all: true}
sources:
  team: {type: registered, name: team}",
    );
    run(&p, &["source", "add", "team", root.to_str().unwrap()], 0);
    let check = run(&p, &["check", "my-hats/marketing"], 0);
    let registered = install(&p);
    assert!(registered["asset_list_sha256"].is_string());
    assert_eq!(check["asset_list_sha256"], registered["asset_list_sha256"]);
    let show = run(&p, &["show", "marketing"], 0);
    let paths: Vec<_> = show["assets"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a["path"].as_str().unwrap())
        .collect();
    assert_eq!(
        paths,
        [
            "instructions/brand.md",
            "instructions/a-first.md",
            "instructions/a/note.MD",
            "instructions/z.md",
            "end.md",
            "skills/proofread",
            "agents/roles/reviewer.yml",
            "mcp/tools/internal-docs.yaml"
        ]
    );
    apply(&p);
    let placed = p.snapshot().unwrap();
    let content = fs::read_to_string(p.project_dir.join(".claude/rules/hat.md")).unwrap();
    assert!(
        content.ends_with("first in group\n\nnested\n\nlast in group\n\nend"),
        "{content}"
    );
    for relative in [
        ".agents/skills/proofread/examples/sample.txt",
        ".claude/skills/proofread/SKILL.md",
        ".codex/agents/reviewer.toml",
        ".mcp.json",
    ] {
        assert!(p.project_dir.join(relative).is_file(), "{relative}");
    }
    assert!(!p.project_dir.join(".agents/skills/publish").exists());
    put(root, "skills/proofread/SKILL.md", b"New Skill content");
    put(root, "skills/translate/SKILL.md", b"Added after install");
    run(&p, &["install", "my-hats/marketing"], 3);
    drop(team);
    layer(&p, &["clean"], 0);
    layer(&p, &["sync"], 0);
    assert_eq!(p.snapshot().unwrap(), placed);
    assert_eq!(run(&p, &["show", "marketing"], 0), show);
    for (asset, reason) in [
        ("team/skills/proofread", "Included by all: true in hat.yaml"),
        ("self/instructions/brand", "Listed by path in hat.yaml"),
    ] {
        let trace = layer(&p, &["trace", asset], 0);
        let uses = trace["uses"].as_array().unwrap();
        assert_eq!(uses.len(), 2);
        assert!(uses.iter().all(|row| row["selection_reason"] == reason));
    }
}

#[test]
fn file_renames_affect_registration_and_sharing_even_with_identical_content() {
    let sender = TestProject::new().unwrap();
    let receiver = TestProject::new().unwrap();
    for p in [&sender, &receiver] {
        set_assets(p, "  - {from: self, kind: instructions, all: true}");
    }
    let old = install(&sender);
    apply(&sender);
    let export = sender.data_dir.join("share.json");
    let file = export.to_str().unwrap();
    layer(&sender, &["export", "--output", file], 0);
    for p in [&sender, &receiver] {
        fs::rename(
            p.hat_dir.join("instructions/brand.md"),
            p.hat_dir.join("instructions/renamed.md"),
        )
        .unwrap();
    }
    let new = install(&receiver);
    assert_eq!(old["manifest_sha256"], new["manifest_sha256"]);
    assert_eq!(old["instruction_sha256"], new["instruction_sha256"]);
    assert_ne!(old["asset_list_sha256"], new["asset_list_sha256"]);
    layer(&receiver, &["sync", "--from", file], 4);
    assert_eq!(receiver.snapshot().unwrap(), receiver.initial);
    run(&sender, &["install", "my-hats/marketing"], 3);
    run(&sender, &["unregister", "marketing@1.2.0"], 0);
    install(&sender);
    assert_eq!(
        run(&sender, &["show", "marketing"], 0)["assets"][0]["path"],
        "instructions/renamed.md"
    );
    layer(&sender, &["clean"], 0);
    layer(&sender, &["sync"], 0);
    assert_eq!(
        layer(&sender, &["trace", "self/instructions/brand"], 0)["uses"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    layer(&sender, &["off"], 0);
    layer(&sender, &["sync", "--from", file], 0);
    assert_eq!(
        layer(&sender, &["trace", "self/instructions/brand"], 0)["uses"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
}

#[test]
fn check_and_install_reject_invalid_selectors_before_registration() {
    let p = TestProject::new().unwrap();
    for rule in [
        "kind: instructions, path: instructions/brand.md, all: true",
        "kind: instructions, all: false",
        "kind: instructions, path: instructions/brand.md, exclude: []",
        "kind: instructions, all: true, exclude: instructions/brand.md",
        "kind: instructions, all: true, exclude: null",
        "kind: instructions, all: true, exclude: [instructions/../brand.md]",
        "kind: instructions, all: true, exclude: [skills/proofread]",
        "kind: skills, all: true, exclude: [skills/proofread/SKILL.md]",
        "kind: instructions, all: true, exclude: [instructions/brand.md]",
        "kind: instructions",
        "kind: ../outside, all: true",
    ] {
        set_assets(&p, &format!("  - {{from: self, {rule}}}"));
        let check = run(&p, &["check", "my-hats/marketing"], 2);
        let install = run(&p, &["install", "my-hats/marketing"], 2);
        assert_eq!(check["message"], install["message"], "{rule}");
    }
    assert!(fs::read_dir(&p.data_dir).unwrap().next().is_none());
    assert_eq!(p.snapshot().unwrap(), p.initial);
}

#[test]
fn group_exclusions_apply_before_reading_candidates() {
    let p = TestProject::new().unwrap();
    std::os::unix::fs::symlink(
        p.project_dir.join("AGENTS.md"),
        p.hat_dir.join("instructions/link.md"),
    )
    .unwrap();
    set_assets(&p, "  - {from: self, kind: instructions, all: true}");
    assert!(
        run(&p, &["check", "my-hats/marketing"], 2)["message"]
            .as_str()
            .unwrap()
            .contains("outside")
    );
    set_assets(
        &p,
        "  - {from: self, kind: instructions, all: true, exclude: [instructions/link.md]}",
    );
    install(&p);
    assert_eq!(
        run(&p, &["show", "marketing"], 0)["assets"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
}

#[test]
fn import_into_a_self_group_selects_the_new_file_once() {
    for excluded in [false, true] {
        let p = TestProject::new().unwrap();
        let rule = if excluded {
            ", exclude: [instructions/design.md]"
        } else {
            ""
        };
        set_assets(
            &p,
            &format!("  - {{from: self, kind: instructions, all: true{rule}}}"),
        );
        let manifest = p.hat_dir.join("hat.yaml");
        let before = fs::read(&manifest).unwrap();
        let args = [
            "import",
            "my-hats/design/instructions/design.md",
            "--kind",
            "instruction",
            "--into",
            "my-hats/marketing",
        ];
        run(&p, &args, 0);
        assert_eq!(fs::read(&manifest).unwrap() != before, excluded);
        run(&p, &args, 3);
        install(&p);
        let show = run(&p, &["show", "marketing"], 0);
        assert_eq!(
            show["assets"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|a| a["path"] == "instructions/design.md")
                .count(),
            1
        );
    }
}

#[test]
fn a_group_and_an_individual_selection_report_a_skill_collision_before_writing() {
    let p = TestProject::new().unwrap();
    let shared = p.hat_dir.with_file_name("proofreader");
    run(&p, &["source", "add", "team", shared.to_str().unwrap()], 0);
    put(&p.hat_dir, "skills/proofread/SKILL.md", b"local");
    set_assets(
        &p,
        "  - {from: team, kind: skills, all: true}
  - {from: self, kind: skills, path: skills/proofread}
sources:
  team: {type: registered, name: team}",
    );
    install(&p);
    let issues = layer(&p, &["use", "marketing"], 3)["issues"].to_string();
    assert!(issues.contains("team/skills/proofread") && issues.contains("self/skills/proofread"));
    assert_eq!(p.snapshot().unwrap(), p.initial);
}

#[test]
fn reinstalling_a_smaller_agent_group_keeps_old_and_new_selections_independent() {
    let p = TestProject::new().unwrap();
    let agent = b"description: Reviews work\ninstructions: Look for mistakes\n";
    put(&p.hat_dir, "agents/review.yaml", agent);
    put(&p.hat_dir, "agents/write.yaml", agent);
    set_assets(&p, "  - {from: self, kind: agents, all: true}");
    install(&p);
    apply(&p);
    let before = p.snapshot().unwrap();
    run(&p, &["unregister", "marketing@1.2.0"], 0);
    fs::remove_file(p.hat_dir.join("agents/write.yaml")).unwrap();
    install(&p);
    layer(&p, &["clean"], 0);
    layer(&p, &["sync"], 0);
    assert_eq!(p.snapshot().unwrap(), before);
    layer(&p, &["off"], 0);
    apply(&p);
    assert!(p.project_dir.join(".codex/agents/review.toml").is_file());
    assert!(!p.project_dir.join(".codex/agents/write.toml").exists());
}

#[test]
fn existing_catalogs_open_with_no_asset_list_table() {
    let p = TestProject::new().unwrap();
    let pin = install(&p);
    assert!(pin.get("asset_list_sha256").is_none());
    let db = rusqlite::Connection::open(p.data_dir.join("hat.sqlite3")).unwrap();
    db.execute("DROP TABLE asset_lists", []).unwrap();
    assert_eq!(
        run(&p, &["show", "marketing"], 0)["assets"][0]["path"],
        "instructions/brand.md"
    );
    assert!(!db.table_exists(None, "asset_lists").unwrap());
    assert_eq!(install(&p), pin);
    apply(&p);
    assert!(p.project_dir.join(".claude/rules/hat.md").is_file());
}

#[test]
fn registration_checks_each_instruction_even_when_combined_text_matches() {
    for (grouped, rules) in [
        (true, "  - {from: self, kind: instructions, all: true}"),
        (
            false,
            "  - {from: self, kind: instructions, path: instructions/brand.md}\n  - {from: self, kind: instructions, path: instructions/end.md}",
        ),
    ] {
        let p = TestProject::new().unwrap();
        set_assets(&p, rules);
        put(&p.hat_dir, "instructions/brand.md", b"intro");
        put(&p.hat_dir, "instructions/end.md", b"middle\n\nend");
        let before = install(&p);
        put(&p.hat_dir, "instructions/brand.md", b"intro\n\nmiddle");
        put(&p.hat_dir, "instructions/end.md", b"end");
        let after = run(&p, &["check", "my-hats/marketing"], 0);
        assert_eq!(before["instruction_sha256"], after["instruction_sha256"]);
        if grouped {
            assert_ne!(before["asset_list_sha256"], after["asset_list_sha256"]);
        }
        run(&p, &["install", "my-hats/marketing"], 3);
    }
}

#[test]
fn sharing_individual_instructions_checks_each_file_before_placement() {
    let sender = TestProject::new().unwrap();
    let receiver = TestProject::new().unwrap();
    for p in [&sender, &receiver] {
        set_assets(
            p,
            "  - {from: self, kind: instructions, path: instructions/brand.md}
  - {from: self, kind: instructions, path: instructions/end.md}",
        );
    }
    put(&sender.hat_dir, "instructions/brand.md", b"intro");
    put(&sender.hat_dir, "instructions/end.md", b"middle\n\nend");
    put(
        &receiver.hat_dir,
        "instructions/brand.md",
        b"intro\n\nmiddle",
    );
    put(&receiver.hat_dir, "instructions/end.md", b"end");
    let sent = install(&sender);
    let local = install(&receiver);
    assert_eq!(sent["instruction_sha256"], local["instruction_sha256"]);
    apply(&sender);
    let output = sender.data_dir.join("share.json");
    let file = output.to_str().unwrap();
    layer(&sender, &["export", "--output", file], 0);
    for already_selected in [false, true] {
        if already_selected {
            apply(&receiver);
        }
        let before = receiver.snapshot().unwrap();
        let history = super::count(&receiver, "history");
        for dry_run in [true, false] {
            let mut args = vec!["sync", "--from", file];
            if dry_run {
                args.push("--dry-run");
            }
            let error = layer(&receiver, &args, 4);
            assert!(
                error["message"]
                    .as_str()
                    .unwrap()
                    .contains("studio/marketing@1.2.0")
            );
            assert_eq!(receiver.snapshot().unwrap(), before);
            assert_eq!(super::count(&receiver, "history"), history);
            assert_eq!(super::count(&receiver, "operations"), 0);
        }
    }
    run(&receiver, &["unregister", "marketing@1.2.0"], 0);
    put(&receiver.hat_dir, "instructions/brand.md", b"intro");
    put(&receiver.hat_dir, "instructions/end.md", b"middle\n\nend");
    install(&receiver);
    let previous_output = receiver.data_dir.join("previous.json");
    let previous_file = previous_output.to_str().unwrap();
    layer(&receiver, &["export", "--output", previous_file], 0);
    let pinned: serde_json::Value =
        serde_json::from_slice(&fs::read(previous_file).unwrap()).unwrap();
    assert_eq!(
        pinned["lock"]["hats"][0]["snapshot"]["material_sha256"],
        local["material_sha256"]
    );
    assert_ne!(local["material_sha256"], sent["material_sha256"]);
    layer(&receiver, &["sync", "--from", file], 0);
    assert_eq!(receiver.snapshot().unwrap(), sender.snapshot().unwrap());
    assert_eq!(
        layer(&receiver, &["sync", "--from", file], 0)["changed"],
        false
    );
    // Reuse the old local installation after it has been replaced in the catalog.
    let restored = layer(&receiver, &["sync", "--from", previous_file], 0);
    assert_eq!(
        restored["selection"]["hat"]["material_sha256"],
        local["material_sha256"]
    );
}

#[test]
fn previous_release_shared_file_uses_local_material_and_can_be_shared_again() {
    let p = TestProject::new().unwrap();
    let registered = install(&p);
    let legacy = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/sharing/marketing-v1.json"
    );
    // Even an archived installation can satisfy a v1 file without dropping
    // the per-asset evidence when the receiving project exports again.
    run(&p, &["unregister", "marketing@1.2.0"], 0);
    let args = ["sync", "--from", legacy];
    let imported = layer(&p, &args, 0);
    for runtime in ["claude-code", "codex"] {
        assert_eq!(
            imported["selection"]["hats"][runtime][0]["material_sha256"],
            registered["material_sha256"]
        );
    }
    assert_eq!(layer(&p, &args, 0)["changed"], false);
    let path = p.data_dir.join("export.json");
    layer(&p, &["export", "--output", path.to_str().unwrap()], 0);
    let share: serde_json::Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
    assert_eq!(share["schema_version"], 3);
    assert_eq!(share["lock"]["render_version"], 1);
    assert_eq!(
        share["lock"]["hats"][0]["snapshot"]["material_sha256"],
        registered["material_sha256"]
    );
    assert!(registered["material_sha256"].is_string());
}

#[test]
fn sharing_older_projects_never_guesses_the_material_of_a_past_selection() {
    let p = TestProject::new().unwrap();
    install(&p);
    let db = rusqlite::Connection::open(p.data_dir.join("hat.sqlite3")).unwrap();
    db.execute("DELETE FROM asset_lists", []).unwrap();
    apply(&p);
    // A later install adds per-file evidence to the catalog, but the project's
    // older selection could predate an unregister and replacement of that version.
    install(&p);
    let path = p.data_dir.join("export.json");
    let args = ["export", "--output", path.to_str().unwrap()];
    let before = p.snapshot().unwrap();
    let error = layer(&p, &args, 4);
    assert!(
        error["message"]
            .as_str()
            .unwrap()
            .contains("studio/marketing@1.2.0")
    );
    assert!(!path.exists());
    assert_eq!(p.snapshot().unwrap(), before);
    apply(&p);
    layer(&p, &args, 0);
}

#[test]
fn new_shared_files_require_valid_per_asset_evidence() {
    let p = TestProject::new().unwrap();
    install(&p);
    apply(&p);
    let path = p.data_dir.join("share.json");
    let file = path.to_str().unwrap();
    layer(&p, &["export", "--output", file], 0);
    let original: serde_json::Value = serde_json::from_slice(&fs::read(file).unwrap()).unwrap();
    let before = p.snapshot().unwrap();
    let history = super::count(&p, "history");
    for (digest, code) in [
        (None, 2),
        (Some("invalid".to_owned()), 2),
        (Some("0".repeat(64)), 4),
    ] {
        let mut shared = original.clone();
        let pin = shared["lock"]["hats"][0]["snapshot"]
            .as_object_mut()
            .unwrap();
        match digest {
            Some(hash) => {
                pin.insert("material_sha256".into(), hash.into());
            }
            None => {
                pin.remove("material_sha256");
            }
        }
        fs::write(file, serde_json::to_vec(&shared).unwrap()).unwrap();
        layer(&p, &["sync", "--from", file], code);
        assert_eq!(p.snapshot().unwrap(), before);
        assert_eq!(super::count(&p, "history"), history);
    }
}
