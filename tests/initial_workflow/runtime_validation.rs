use super::{
    CLAUDE_SKILL, CODEX_INSTRUCTION_NOTICE, CODEX_SKILL, EDITOR, PROOFREADER, TOML_CONFIG,
    TestProject, apply, check_output, count, diagnostic, diagnostic_project, fs, install, layer,
    run, run_text, status,
};
use rusqlite::Connection;
use serde_json::{Value, json};
use std::os::{fd::AsRawFd, unix::fs::PermissionsExt};

const SKILL_HEADER: &str = "---\nname: proofread\ndescription: Check the draft.\n";
const SCOPED: &str =
    "---\npaths:\n  - 'src/**'\n  - 'tests/**'\n---\nReview names in these folders.\n";
const ARCHIVED_LOCK: &str = include_str!("../fixtures/sharing/archived-v0.1.1.json");
const ARCHIVED_CATALOG: &str = include_str!("../fixtures/sharing/archived-v0.1.1.sql");

#[test]
fn restricted_instructions_only_apply_where_their_scope_can_be_preserved() {
    for (order, imported, legacy, individual_files) in [
        ("first", false, false, true),
        ("last", true, false, true),
        ("last", false, true, true),
        ("last", false, true, false),
    ] {
        let p = TestProject::new().unwrap();
        let manifest = p.hat_dir.join("hat.yaml");
        if imported {
            fs::write(p.project_dir.with_file_name("scoped.md"), SCOPED).unwrap();
            run(
                &p,
                &["import", "scoped.md", "--into", "./my-hats/marketing"],
                0,
            );
        } else {
            fs::write(p.hat_dir.join("instructions/scoped.md"), SCOPED).unwrap();
            let current = fs::read_to_string(&manifest).unwrap();
            let entry = "  - { from: self, kind: instructions, path: instructions/scoped.md }\n";
            let content = if order == "first" {
                current.replace("assets:\n", &format!("assets:\n{entry}"))
            } else {
                current + entry
            };
            fs::write(&manifest, content).unwrap();
        }
        install(&p);
        if legacy {
            let db = Connection::open(p.data_dir.join("hat.sqlite3")).unwrap();
            db.execute("DROP TABLE scoped_instructions", []).unwrap();
            if !individual_files {
                db.execute("DROP TABLE working_files", []).unwrap();
            }
        }
        for args in [
            &["use", "marketing", "--runtime", "claude-code", "--dry-run"][..],
            &["use", "marketing", "--runtime", "codex"][..],
        ] {
            let result = layer(&p, args, 2);
            let issues = result["issues"].as_array().unwrap();
            assert!(issues.iter().any(
                |issue| issue["path"].as_str().unwrap().contains("scoped.md")
                    && issue["reason"].as_str().unwrap().contains("paths scope")
            ));
            if individual_files {
                assert!(
                    !issues
                        .iter()
                        .any(|issue| issue["path"].as_str().unwrap().ends_with("brand.md"))
                );
            }
        }
        assert_eq!(p.snapshot().unwrap(), p.initial);
        assert_eq!(count(&p, "history"), 0);
    }
    let p = TestProject::new().unwrap();
    fs::write(p.hat_dir.join("instructions/brand.md"), SCOPED).unwrap();
    install(&p);
    layer(&p, &["use", "marketing", "--runtime", "claude-code"], 0);
    assert_eq!(
        fs::read_to_string(p.project_dir.join(".claude/rules/hat.md")).unwrap(),
        SCOPED
    );
    layer(&p, &["fusion", "marketing@1.2.0", "--runtime", "codex"], 2);
}

fn write_skill(p: &TestProject, markdown: &str, codex: Option<&str>) {
    let root = p
        .hat_dir
        .with_file_name("proofreader")
        .join("skills/proofread");
    fs::write(root.join("SKILL.md"), markdown).unwrap();
    if let Some(contents) = codex {
        fs::create_dir(root.join("agents")).unwrap();
        fs::write(root.join("agents/openai.yaml"), contents).unwrap();
    }
    run(p, &["install", PROOFREADER], 0);
}

#[test]
fn legacy_multi_file_instructions_keep_yaml_examples_in_the_body() {
    let p = TestProject::new().unwrap();
    // The blank line before the example looks exactly like a join between two files.
    let example = "A sample header:\n\n```yaml\n\n---\npaths: ['src/**']\n---\n```\n";
    fs::write(p.hat_dir.join("instructions/brand.md"), example).unwrap();
    fs::write(
        p.hat_dir.join("instructions/other.md"),
        "Explain your changes.\n",
    )
    .unwrap();
    let manifest = p.hat_dir.join("hat.yaml");
    let entry = "  - { from: self, kind: instructions, path: instructions/other.md }\n";
    fs::write(&manifest, fs::read_to_string(&manifest).unwrap() + entry).unwrap();
    install(&p);
    // v0.1.1 saved the individual files but had no scope table.
    Connection::open(p.data_dir.join("hat.sqlite3"))
        .unwrap()
        .execute("DROP TABLE scoped_instructions", [])
        .unwrap();
    fs::remove_dir_all(&p.hat_dir).unwrap();
    layer(&p, &["use", "marketing", "--dry-run"], 0);
    layer(&p, &["use", "marketing"], 0);
    assert_eq!(
        fs::read_to_string(p.project_dir.join(".claude/rules/hat.md")).unwrap(),
        format!("{example}\nExplain your changes.\n")
    );
}

#[test]
fn policy_filename_aliases_follow_the_destination_volume() {
    let p = TestProject::new().unwrap();
    let root = p
        .hat_dir
        .with_file_name("proofreader")
        .join("skills/proofread");
    let metadata = root.join("Agents");
    fs::create_dir(&metadata).unwrap();
    fs::write(
        metadata.join("OpenAI.yaml"),
        "policy: {allow_implicit_invocation: false}\n",
    )
    .unwrap();
    let probe = p.project_dir.join("OpenAI.yaml");
    fs::write(&probe, "").unwrap();
    let insensitive = p.project_dir.join("openai.yaml").exists();
    fs::remove_file(probe).unwrap();
    run(&p, &["install", PROOFREADER], 0);
    layer(&p, &["use", "proofreader", "--runtime", "codex"], 0);
    let before = p.snapshot().unwrap();
    let code = if insensitive { 2 } else { 0 };
    for dry in [true, false] {
        let mut args = vec!["fusion", "proofreader", "--runtime", "claude-code"];
        if dry {
            args.push("--dry-run");
        }
        let result = layer(&p, &args, code);
        if insensitive {
            assert!(
                result["failure_reason"]
                    .as_str()
                    .unwrap()
                    .contains("disable-model-invocation")
            );
            assert_eq!(p.snapshot().unwrap(), before);
        }
    }
}

#[test]
fn codex_checks_the_skill_name_limit_after_normalizing_whitespace() {
    for (name, code) in [
        ("a".repeat(64), 0),
        ("a".repeat(65), 2),
        (format!("   {}    b   ", "é".repeat(62)), 0),
        ("é".repeat(65), 2),
    ] {
        let p = TestProject::new().unwrap();
        write_skill(
            &p,
            &format!("---\nname: '{name}'\ndescription: Review the draft.\n---\nBody\n"),
            None,
        );
        for args in [
            &["use", "proofreader", "--runtime", "codex", "--dry-run"][..],
            &["use", "proofreader", "--runtime", "codex"][..],
        ] {
            let result = layer(&p, args, code);
            if code != 0 {
                assert!(
                    result["failure_reason"]
                        .as_str()
                        .unwrap()
                        .contains("64 characters")
                );
                assert_eq!(p.snapshot().unwrap(), p.initial);
            }
        }
    }
}

#[test]
fn manual_only_skills_require_the_target_apps_invocation_policy() {
    let claude_only = format!("{SKILL_HEADER}disable-model-invocation: true\n---\nBody\n");
    let ordinary = format!("{SKILL_HEADER}---\nBody\n");
    let codex_only = "policy:\n  allow_implicit_invocation: false\n";
    for (markdown, metadata, accepted, refused, diagnostic) in [
        (
            claude_only.as_str(),
            None,
            "claude-code",
            "codex",
            "allow_implicit_invocation",
        ),
        (
            claude_only.as_str(),
            Some("policy: { allow_implicit_invocation: true }\n"),
            "claude-code",
            "codex",
            "allow_implicit_invocation",
        ),
        (
            ordinary.as_str(),
            Some(codex_only),
            "codex",
            "claude-code",
            "disable-model-invocation",
        ),
    ] {
        let p = TestProject::new().unwrap();
        write_skill(&p, markdown, metadata);
        for runtime in [refused, "both"] {
            for dry in [true, false] {
                let mut args = vec!["use", "proofreader", "--runtime", runtime];
                if dry {
                    args.push("--dry-run");
                }
                let failure = layer(&p, &args, 2);
                assert!(
                    failure["failure_reason"]
                        .as_str()
                        .unwrap()
                        .contains(diagnostic)
                );
                assert!(
                    failure["issues"][0]["path"]
                        .as_str()
                        .unwrap()
                        .contains("skills/proofread")
                );
                assert_eq!(p.snapshot().unwrap(), p.initial);
            }
        }
        layer(&p, &["use", "proofreader", "--runtime", accepted], 0);
        let author_file = p
            .hat_dir
            .with_file_name("proofreader")
            .join("skills/proofread/SKILL.md");
        assert_eq!(fs::read_to_string(author_file).unwrap(), markdown);
    }
    for (markdown, metadata) in [
        (claude_only.as_str(), Some(codex_only)),
        (ordinary.as_str(), None),
    ] {
        let p = TestProject::new().unwrap();
        write_skill(&p, markdown, metadata);
        layer(&p, &["use", "proofreader", "--runtime", "both"], 0);
        for path in [CODEX_SKILL, CLAUDE_SKILL] {
            assert_eq!(
                fs::read_to_string(p.project_dir.join(path)).unwrap(),
                markdown
            );
        }
    }
}

#[test]
fn codex_skill_validation_uses_typed_required_metadata_in_preview_and_apply() {
    for markdown in [
        "# Claude Code can use this without metadata.",
        "---\nname: proofread\n---\nBody",
        "---\nname: [proofread\n---\nBody",
        "---\nname: 42\ndescription: Helps with notes.\n---\nBody",
    ] {
        let p = TestProject::new().unwrap();
        write_skill(&p, markdown, None);
        for (runtime, dry) in [
            ("codex", true),
            ("codex", false),
            ("both", true),
            ("both", false),
        ] {
            let mut args = vec!["use", "proofreader", "--runtime", runtime];
            if dry {
                args.push("--dry-run");
            }
            let failure = layer(&p, &args, 2);
            assert!(
                failure["failure_reason"]
                    .as_str()
                    .unwrap()
                    .contains("SKILL.md")
            );
            assert_eq!(p.snapshot().unwrap(), p.initial);
        }
        layer(&p, &["use", "proofreader", "--runtime", "claude-code"], 0);
    }
}

#[test]
fn generated_agent_filenames_include_the_extension_in_the_volume_limit() {
    for (runtime, extension) in [("claude-code", ".md"), ("codex", ".toml")] {
        for (extra, code) in [(0, 0), (1, 2)] {
            let p = TestProject::new().unwrap();
            let project = fs::File::open(&p.project_dir).unwrap();
            let limit = unsafe { libc::fpathconf(project.as_raw_fd(), libc::_PC_NAME_MAX) };
            let Ok(limit) = usize::try_from(limit) else {
                continue;
            };
            if limit > 256 {
                continue;
            }
            let path = p
                .hat_dir
                .with_file_name("editor")
                .join("agents/reviewer.yaml");
            let name = "a".repeat(limit - extension.len() + extra);
            fs::write(
                &path,
                fs::read_to_string(&path)
                    .unwrap()
                    .replace("name: reviewer", &format!("name: {name}")),
            )
            .unwrap();
            run(&p, &["install", EDITOR], 0);
            for dry in [true, false] {
                let mut args = vec!["use", "editor", "--runtime", runtime];
                if dry {
                    args.push("--dry-run");
                }
                let result = layer(&p, &args, code);
                if code != 0 {
                    assert!(
                        result["failure_reason"]
                            .as_str()
                            .unwrap()
                            .contains("including its extension")
                    );
                    assert_eq!(p.snapshot().unwrap(), p.initial);
                }
            }
        }
    }
}

#[test]
fn claude_rejects_invalid_generated_names_and_ignores_unloadable_existing_agents() {
    let p = TestProject::new().unwrap();
    let path = p
        .hat_dir
        .with_file_name("editor")
        .join("agents/reviewer.yaml");
    let original = fs::read_to_string(&path).unwrap();
    for name in ["-reviewer".to_owned(), "l".repeat(257)] {
        let version = if name.starts_with('-') {
            "1.0.0"
        } else {
            "1.0.1"
        };
        fs::write(
            &path,
            original.replace("name: reviewer", &format!("name: {name}")),
        )
        .unwrap();
        if version == "1.0.1" {
            let manifest = p.hat_dir.with_file_name("editor").join("hat.yaml");
            let contents = fs::read_to_string(&manifest)
                .unwrap()
                .replace("1.0.0", version);
            fs::write(manifest, contents).unwrap();
        }
        run(&p, &["install", EDITOR], 0);
        layer(
            &p,
            &["use", "editor", "--runtime", "claude-code", "--dry-run"],
            2,
        );
    }

    let p = TestProject::new().unwrap();
    run(&p, &["install", EDITOR], 0);
    let dir = p.project_dir.join(".claude/agents");
    fs::create_dir_all(&dir).unwrap();
    let draft = dir.join("draft.md");
    fs::write(&draft, "---\nname: reviewer\n---\nDraft").unwrap();
    layer(
        &p,
        &["use", "editor", "--runtime", "claude-code", "--dry-run"],
        0,
    );
    fs::write(
        &draft,
        "---\nname: reviewer\ndescription: Review the draft.\n---\nDraft",
    )
    .unwrap();
    layer(
        &p,
        &["use", "editor", "--runtime", "claude-code", "--dry-run"],
        3,
    );
}

#[test]
fn shared_lock_errors_reject_nested_fields_and_duplicate_keys_without_echoing_values() {
    let p = TestProject::new().unwrap();
    let file = p.project_dir.with_file_name("shared.json");
    const PRIVATE: &str = "dummy-sensitive-text";
    let hashes: Value = serde_json::from_str(ARCHIVED_LOCK).unwrap();
    let mut incorrect_hash = hashes.clone();
    incorrect_hash["lock"]["hats"][0]["snapshot"]["sources"]["desk"]["assets"]["instructions/notes.md"] =
        json!(PRIVATE);
    let mut incorrect_type = hashes.clone();
    incorrect_type["lock"]["render_version"] = json!(PRIVATE);
    let mut unknown = hashes.clone();
    unknown["lock"]["hats"][0]["snapshot"]["sources"]["desk"][PRIVATE] = json!(true);
    let duplicate = ARCHIVED_LOCK.replace(
        "\"desk\": {",
        &format!("\"desk\": {{\"name\": \"{PRIVATE}\","),
    );
    let duplicate_asset = ARCHIVED_LOCK.replace(
        "\"instructions/notes.md\":",
        &format!("\"instructions/notes.md\": \"{PRIVATE}\", \"instructions/notes.md\":"),
    );
    for (contents, reason) in [
        (incorrect_hash.to_string(), "sources.*.assets"),
        (incorrect_type.to_string(), "invalid field type"),
        (unknown.to_string(), "unknown field"),
        (duplicate, "duplicate key"),
        (duplicate_asset, "duplicate key"),
    ] {
        fs::write(&file, contents).unwrap();
        let output = p
            .command()
            .args([
                "sync",
                "--project",
                "hp-site",
                "--from",
                "shared.json",
                "--json",
            ])
            .output()
            .unwrap();
        for bytes in [&output.stdout, &output.stderr] {
            let text = String::from_utf8_lossy(bytes);
            assert!(
                !text.contains(PRIVATE) && text.contains("shared.json") && text.contains(reason),
                "{text}"
            );
            if !reason.contains("assets") {
                assert!(text.contains("line ") && text.contains("column "), "{text}");
            }
        }
        check_output(output, 2);
        assert_eq!(p.snapshot().unwrap(), p.initial);
    }
}

#[test]
fn legacy_fingerprints_match_only_the_archived_original_material() {
    let canonical: Value = serde_json::from_str(ARCHIVED_LOCK).unwrap();
    for version in [1, 2, 3] {
        let p = TestProject::new().unwrap();
        let path = p.data_dir.join("hat.sqlite3");
        Connection::open(&path)
            .unwrap()
            .execute_batch(ARCHIVED_CATALOG)
            .unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        assert_eq!(count(&p, "history"), 0);
        assert_eq!(count(&p, "hats"), 0);
        let file = p.project_dir.with_file_name("shared.json");
        let mut share = canonical.clone();
        if version < 3 {
            share["schema_version"] = json!(version);
            share["lock"] = share["lock"]["hats"].take();
        }
        let snapshot = if version < 3 {
            "/lock/0/snapshot"
        } else {
            "/lock/hats/0/snapshot"
        };
        if version == 1 {
            share
                .pointer_mut(snapshot)
                .unwrap()
                .as_object_mut()
                .unwrap()
                .remove("material_sha256");
        }
        let mut mismatch = share.clone();
        mismatch.pointer_mut(snapshot).unwrap()["sources"]["desk"]["assets"]["instructions/notes.md"] =
            json!("f".repeat(64));
        fs::write(&file, mismatch.to_string()).unwrap();
        layer(&p, &["sync", "--from", "shared.json"], 4);
        assert_eq!(count(&p, "history"), 0);
        fs::write(&file, share.to_string()).unwrap();
        layer(&p, &["sync", "--from", "shared.json"], 0);
        assert_eq!(
            fs::read_to_string(p.project_dir.join(".claude/rules/hat.md")).unwrap(),
            "Read the sample notes.\n"
        );
        assert!(
            p.project_dir
                .join(".agents/skills/sample/SKILL.md")
                .exists()
        );
        assert_eq!(count(&p, "hats"), 0);
    }
}

#[test]
fn mcp_diagnostics_refuse_a_replaced_configuration_directory() {
    let p = diagnostic_project("success");
    let config = p.project_dir.join(TOML_CONFIG);
    let original = fs::read_to_string(&config).unwrap();
    fs::write(
        &config,
        format!("{original}\n[mcp_servers.personal]\ncommand = 'another'\n"),
    )
    .unwrap();
    assert_eq!(status(&p, 0)["apps"][1]["state"], "applied");
    assert_eq!(
        diagnostic(&p, &["list", "--runtime", "codex"], "dummy-token", 0)["servers"][0]["placement"],
        "applied"
    );
    fs::write(&config, original.replace("python3", "changed-command")).unwrap();
    assert_eq!(status(&p, 0)["apps"][1]["state"], "modified");
    assert_eq!(
        diagnostic(&p, &["list", "--runtime", "codex"], "dummy-token", 0)["servers"][0]["placement"],
        "modified"
    );
    diagnostic(
        &p,
        &["check", "internal-docs", "--runtime", "codex"],
        "dummy-token",
        3,
    );
    fs::write(&config, original).unwrap();
    let parent = config.parent().unwrap();
    let relocated = parent.with_file_name("saved-codex");
    fs::rename(parent, &relocated).unwrap();
    fs::create_dir(parent).unwrap();
    fs::copy(relocated.join(config.file_name().unwrap()), &config).unwrap();
    assert_eq!(status(&p, 0)["apps"][1]["state"], "unsafe_path");
    let list = diagnostic(&p, &["list", "--runtime", "codex"], "dummy-token", 0);
    assert_eq!(list["servers"][0]["placement"], "unreadable");
    let check = diagnostic(
        &p,
        &["check", "internal-docs", "--runtime", "codex"],
        "dummy-token",
        3,
    );
    assert!(check["message"].as_str().unwrap().contains("unreadable"));
    assert_eq!(count(&p, "mcp_checks"), 0);
}

#[test]
fn json_session_changes_match_the_text_for_regenerated_codex_instructions() {
    let expected = json!({"claude-code": false, "codex": true, "codex_instructions": true});
    for as_json in [false, true] {
        let p = TestProject::new().unwrap();
        install(&p);
        apply(&p);
        let before = status(&p, 0)["selection"]["hats"].clone();
        fs::write(
            p.project_dir.join("AGENTS.md"),
            "Edited Codex project instructions.\n",
        )
        .unwrap();
        if as_json {
            let first = layer(&p, &["sync"], 0);
            assert_eq!(first["session_changes"], expected);
            assert_eq!(first["selection"]["hats"], before);
            let repeat = layer(&p, &["sync"], 0);
            assert_eq!(
                repeat["session_changes"],
                json!({"claude-code": false, "codex": false, "codex_instructions": false})
            );
            assert_eq!(repeat["changed"], false);
        } else {
            assert!(run_text(&p, &["sync"]).contains(CODEX_INSTRUCTION_NOTICE));
            assert!(!run_text(&p, &["sync"]).contains(CODEX_INSTRUCTION_NOTICE));
        }
    }
}
