use std::collections::BTreeMap;

use super::*;

#[test]
fn a_registered_skill_with_case_aliases_is_blocked_before_any_placement() {
    let project = TestProject::new().unwrap();
    fs::write(project.data_dir.join("Probe"), b"").unwrap();
    if project.data_dir.join("probe").exists() {
        assert_no_placement(&project, ["Data/note.md", "data"]);
    }
}

#[test]
fn a_registered_skill_with_unicode_aliases_is_blocked_on_apfs() {
    for names in [
        ["ガイド.md", "カ\u{3099}イド.md"],
        ["straße.md", "strasse.md"],
    ] {
        let project = TestProject::new().unwrap();
        fs::write(project.project_dir.join(names[0]), b"").unwrap();
        let aliases = project.project_dir.join(names[1]).exists();
        fs::remove_file(project.project_dir.join(names[0])).unwrap();
        if aliases {
            assert_no_placement(&project, names);
        }
    }
}

fn assert_no_placement(project: &TestProject, aliases: [&str; 2]) {
    run(project, &["install", PROOFREADER], 0);
    let db = Connection::open(project.data_dir.join("hat.sqlite3")).unwrap();
    // Model a snapshot made on a case-sensitive source volume.
    let bytes: Vec<u8> = db
        .query_row(
            "SELECT b.bytes FROM skill_snapshots s JOIN blobs b ON s.snapshot = b.digest",
            [],
            |row| row.get(0),
        )
        .unwrap();
    let mut index: BTreeMap<String, BTreeMap<String, Value>> =
        serde_json::from_slice(&bytes).unwrap();
    let files = index.values_mut().next().unwrap();
    let asset = files["SKILL.md"].clone();
    files.insert(aliases[0].into(), asset.clone());
    files.insert(aliases[1].into(), asset);
    let bytes = serde_json::to_vec(&index).unwrap();
    let hash = format!("{:x}", Sha256::digest(&bytes));
    db.execute(
        "INSERT INTO blobs (digest, bytes) VALUES (?1, ?2)",
        rusqlite::params![hash, bytes],
    )
    .unwrap();
    db.execute("UPDATE skill_snapshots SET snapshot = ?1", [&hash])
        .unwrap();
    drop(db);

    for args in [
        &["use", "proofreader", "--dry-run"][..],
        &["use", "proofreader"][..],
    ] {
        let plan = layer(project, args, 3);
        let issues = plan["issues"].as_array().unwrap();
        assert_eq!(issues.len(), 2);
        for issue in issues {
            let reason = issue["reason"].as_str().unwrap();
            for name in aliases {
                // Diagnostics escape control and combining characters in path names.
                let path = format!("proofread/{name}");
                let suffix = format!("{path:?}");
                assert!(reason.contains(&suffix[1..]), "{reason}");
            }
        }
        assert_eq!(project.snapshot().unwrap(), project.initial);
        assert_eq!(count(project, "history"), 0);
        assert_eq!(count(project, "operations"), 0);
    }
}
