use super::{TestProject, install, run};
use rusqlite::Connection;
use std::fs;

fn install_versions(project: &TestProject, versions: &[&str]) {
    let path = project.hat_dir.join("hat.yaml");
    let original = fs::read_to_string(&path).unwrap();
    for version in versions {
        fs::write(&path, original.replace("1.2.0", version)).unwrap();
        install(project);
    }
}

fn damage_manifest(project: &TestProject, version: &str) {
    let catalog = Connection::open(project.data_dir.join("hat.sqlite3")).unwrap();
    assert_eq!(
        catalog
            .execute(
                "UPDATE blobs SET bytes = X'00' WHERE digest = (
                    SELECT manifest FROM hats WHERE id = 'studio/marketing' AND version = ?1
                )",
                [version],
            )
            .unwrap(),
        1
    );
}

#[test]
fn healthy_newest_version_does_not_load_an_older_damaged_manifest() {
    let project = TestProject::new().unwrap();
    install_versions(&project, &["1.10.0", "1.9.0"]);
    damage_manifest(&project, "1.9.0");

    assert_eq!(
        run(&project, &["show", "marketing"], 0)["version"],
        "1.10.0"
    );
    let preview = run(
        &project,
        &["use", "marketing", "--project", "hp-site", "--dry-run"],
        0,
    );
    assert_eq!(preview["hat"]["version"], "1.10.0");
    run(&project, &["show", "marketing@1.9.0"], 5);
}

#[test]
fn local_deprecation_excludes_a_damaged_version_from_default_lookup() {
    let project = TestProject::new().unwrap();
    install_versions(&project, &["1.9.0", "1.10.0"]);
    run(&project, &["deprecate", "marketing@1.10.0"], 0);
    let explicit = run(&project, &["show", "marketing@1.10.0"], 0);
    assert_eq!(explicit["locally_deprecated"], true);
    damage_manifest(&project, "1.10.0");

    assert_eq!(run(&project, &["show", "marketing"], 0)["version"], "1.9.0");
    run(&project, &["show", "marketing@1.10.0"], 5);
    run(&project, &["deprecate", "marketing@1.9.0"], 0);
    let error = run(&project, &["show", "marketing"], 2);
    assert_eq!(
        error["message"],
        "all installed versions of studio/marketing are deprecated"
    );
}

#[test]
fn damaged_newest_candidate_stops_before_placement_instead_of_downgrading() {
    let project = TestProject::new().unwrap();
    install_versions(&project, &["1.9.0", "1.10.0"]);
    damage_manifest(&project, "1.10.0");

    let error = run(&project, &["use", "marketing", "--project", "hp-site"], 5);
    assert!(error["message"].as_str().unwrap().contains("SHA-256"));
    assert_eq!(project.snapshot().unwrap(), project.initial);
    assert_eq!(
        run(&project, &["show", "marketing@1.9.0"], 0)["version"],
        "1.9.0"
    );
}
