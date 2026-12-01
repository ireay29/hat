use super::{Definition, Document, probe};
use crate::core::{
    Renderer, Runtime,
    error::{Error, Result},
    fsops::Entry,
    plan::{self, Project, Selection},
    store::{self, Store},
    workflow,
};
use hmac::{Hmac, Mac};
use rusqlite::{OptionalExtension, params};
use serde::Serialize;
use sha2::Sha256;
use std::{
    fs,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
};

const VALID_FOR_SECONDS: i64 = 24 * 60 * 60;

#[derive(Serialize)]
pub struct CheckRecord {
    pub checked_at: String,
    pub stale: bool,
    #[serde(flatten)]
    pub observation: probe::Observation,
}

#[derive(Serialize)]
pub struct ServerStatus {
    pub runtime: Runtime,
    pub name: String,
    pub source: String,
    pub enabled: bool,
    pub placement: &'static str,
    pub last_check: Option<CheckRecord>,
}

struct Target {
    status: ServerStatus,
    definition: Definition,
    pin: String,
}

fn placement(
    document: &Result<Option<Document>>,
    def: &Definition,
    runtime: Runtime,
    renderer: Renderer,
) -> &'static str {
    let doc = match document {
        Ok(Some(doc)) => doc,
        Ok(None) => return "missing",
        Err(_) => return "unreadable",
    };
    match doc.entry(def.name()) {
        Ok(Some(value)) if value == renderer.mcp(def, runtime) => "applied",
        Ok(Some(_)) => "modified",
        Ok(None) => "missing",
        Err(_) => "unreadable",
    }
}

fn targets(
    project: &Project,
    store: &Store,
    selection: &Selection,
    runtimes: &[Runtime],
    name: Option<&str>,
) -> Result<Vec<Target>> {
    let mut result = Vec::new();
    let renderer = Renderer::from_version(selection.render_version)?;
    for &runtime in runtimes {
        let recorded = selection
            .placements
            .iter()
            .find(|p| p.runtime == runtime && p.mcp.is_some());
        let ownership = recorded.and_then(|p| p.mcp.as_ref());
        let entries = if let Some(recorded) = recorded {
            match super::placed_config(project, selection, recorded) {
                Ok(Some(Entry::File(file))) => {
                    Document::parse(runtime, Some(&file.bytes)).map(Some)
                }
                Ok(None) => Ok(None),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
                _ => Err(Error::conflict("cannot safely read MCP configuration")),
            }
        } else {
            Ok(None)
        };
        for hat in &selection.hats[&runtime] {
            for (path, pin) in &hat.mcp {
                let def = Definition::parse(path, &store::blob(&store.conn, pin)?)
                    .map_err(|e| Error::new(5, e.message))?;
                if name.is_some_and(|name| name != def.name()) {
                    continue;
                }
                let placement = if !ownership.is_some_and(|o| o.entries.contains_key(def.name())) {
                    "not_placed"
                } else {
                    placement(&entries, &def, runtime, renderer)
                };
                result.push(Target {
                    status: ServerStatus {
                        runtime,
                        name: def.name().to_owned(),
                        source: format!("{}@{} ({})", hat.id, hat.version, hat.asset_label(path)),
                        enabled: true,
                        placement,
                        last_check: None,
                    },
                    definition: def,
                    pin: pin.clone(),
                });
            }
        }
    }
    Ok(result)
}

// Include both resolution through PATH and the identity of the actual executable.
// Use a local keyed fingerprint so no environment values are saved in the result.
fn executable(project: &Path, command: &str, env: &probe::Environment) -> Option<PathBuf> {
    if command.contains('/') {
        return fs::canonicalize(project.join(command)).ok();
    }
    std::env::split_paths(env.get("PATH")?)
        .map(|dir| project.join(dir).join(command))
        .find(|p| fs::metadata(p).is_ok_and(|m| m.is_file() && m.mode() & 0o111 != 0))
}

fn fingerprint(key: &[u8], project: &Project, target: &Target, env: &probe::Environment) -> String {
    let mut mac = Hmac::<Sha256>::new_from_slice(key).expect("HMAC accepts any key length");
    let mut add = |bytes: &[u8]| {
        mac.update(&(bytes.len() as u64).to_be_bytes());
        mac.update(bytes);
    };
    add(target.pin.as_bytes());
    add(target.status.runtime.name().as_bytes());
    add(&project.id.device.to_be_bytes());
    add(&project.id.inode.to_be_bytes());
    if let Some(stdio) = target.definition.stdio()
        && let Some(p) = executable(&project.path, &stdio.command, env)
        && let Ok(m) = fs::metadata(&p)
    {
        add(p.as_os_str().as_encoded_bytes());
        for field in [
            m.dev(),
            m.ino(),
            m.size(),
            m.ctime() as u64,
            m.ctime_nsec() as u64,
        ] {
            add(&field.to_be_bytes());
        }
    }
    for (name, value) in env {
        add(name.as_bytes());
        add(value.as_encoded_bytes());
    }
    format!("{:x}", mac.finalize().into_bytes())
}

fn checked_selection(store: &Store, project: &Project) -> Result<Option<Selection>> {
    workflow::check_pending(store, project)?;
    let (selection, _) = store.checked_state(&project.path)?;
    if selection.as_ref().is_some_and(|s| s.root != project.id) {
        return Err(Error::conflict(
            "project directory identity changed since application",
        ));
    }
    Ok(selection)
}

fn last_check(
    store: &Store,
    project: &Project,
    target: &Target,
    fingerprint: &str,
) -> Result<Option<CheckRecord>> {
    let row = store
        .conn
        .query_row(
            "SELECT strftime('%Y-%m-%dT%H:%M:%SZ', checked_at, 'unixepoch'), observation,
         fingerprint != ?4 OR unixepoch() - checked_at NOT BETWEEN 0 AND ?5
         FROM mcp_checks WHERE path=?1 AND runtime=?2 AND name=?3",
            params![
                project.path.as_os_str().as_encoded_bytes(),
                target.status.runtime.name(),
                target.status.name,
                fingerprint,
                VALID_FOR_SECONDS - 1
            ],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, bool>(2)?,
                ))
            },
        )
        .optional()?;
    row.map(|(checked_at, raw, expired)| {
        Ok(CheckRecord {
            checked_at,
            stale: expired || target.status.placement != "applied",
            observation: serde_json::from_str(&raw)?,
        })
    })
    .transpose()
}

pub(crate) fn inspect_settings(
    project: &Project,
    store: &Store,
    selected: &Selection,
) -> Result<Vec<plan::Issue>> {
    let mut issues = Vec::new();
    for target in targets(project, store, selected, &plan::RUNTIMES, None)? {
        let Some(def) = target.definition.stdio() else {
            continue;
        };
        let path = format!("{}/{}", target.status.runtime.name(), def.name);
        let env = probe::environment(&target.definition);
        if !executable(&project.path, &def.command, &env)
            .and_then(|p| fs::metadata(p).ok())
            .is_some_and(|m| m.is_file() && m.mode() & 0o111 != 0)
        {
            issues.push(plan::Issue {
                code: 2,
                path: path.clone(),
                reason: "The configured MCP executable is unavailable.".into(),
            });
        }
        for name in &def.env_vars {
            if !env.contains_key(name) {
                issues.push(plan::Issue {
                    code: 2,
                    path: path.clone(),
                    reason: format!("Missing environment variable {name}."),
                });
            }
        }
    }
    Ok(issues)
}

pub fn mcp_list(path: &Path, runtime: Option<&str>) -> Result<Vec<ServerStatus>> {
    let project = Project::open(path)?;
    let runtimes = plan::targets(runtime, None)?;
    workflow::lock_preview(&project)?;
    let Some(store) = Store::read(&workflow::data_outside_project(&project)?)? else {
        return Ok(vec![]);
    };
    let Some(selection) = checked_selection(&store, &project)? else {
        return Ok(vec![]);
    };
    // Read-only listing also works with catalogs created before connection checks existed.
    let key: Option<Vec<u8>> = if store.conn.table_exists(None, "mcp_check_key")? {
        store
            .conn
            .query_row("SELECT key FROM mcp_check_key WHERE id=1", [], |r| r.get(0))
            .optional()?
    } else {
        None
    };
    let mut rows = Vec::new();
    for mut target in targets(&project, &store, &selection, &runtimes, None)? {
        if let Some(key) = &key {
            let env = probe::environment(&target.definition);
            target.status.last_check = last_check(
                &store,
                &project,
                &target,
                &fingerprint(key, &project, &target, &env),
            )?;
        }
        rows.push(target.status);
    }
    Ok(rows)
}

pub fn mcp_check(path: &Path, name: &str, runtime: Option<&str>) -> Result<Vec<ServerStatus>> {
    let project = Project::open(path)?;
    let dir = workflow::data_outside_project(&project)?;
    let runtimes = plan::targets(runtime, None)?;
    workflow::lock_project(&project)?;
    let unknown = || {
        Error::invalid(format!(
            "no selected MCP server named {name:?} for the requested runtime"
        ))
    };
    let reader = Store::read(&dir)?.ok_or_else(unknown)?;
    let selection = checked_selection(&reader, &project)?.ok_or_else(unknown)?;
    let selected = targets(&project, &reader, &selection, &runtimes, Some(name))?;
    let first = selected.first().ok_or_else(unknown)?;
    let renderer = Renderer::from_version(selection.render_version)?;
    let connection = renderer.mcp(&first.definition, Runtime::Codex);
    if selected.iter().any(|t| {
        renderer.mcp(&t.definition, Runtime::Codex) != connection
            || t.status.placement != first.status.placement
    }) {
        return Err(Error::invalid("connection conditions differ between apps")
            .with_action("Choose '--runtime claude-code' or '--runtime codex'."));
    }
    if first.status.placement != "applied" {
        return Err(Error::conflict(format!(
            "{name}: MCP configuration is {}",
            first.status.placement
        )));
    }
    drop(reader);
    let mut store = Store::write(&dir)?;
    store.conn.execute(
        "INSERT OR IGNORE INTO mcp_check_key VALUES (1,randomblob(32))",
        [],
    )?;
    let key: Vec<u8> =
        store
            .conn
            .query_row("SELECT key FROM mcp_check_key WHERE id=1", [], |r| r.get(0))?;
    let env = probe::environment(&first.definition);
    let fingerprints: Vec<_> = selected
        .iter()
        .map(|t| fingerprint(&key, &project, t, &env))
        .collect();
    project
        .check()
        .map_err(|e| Error::io(3, project.path.display(), e))?;
    let result = probe::run(&project.path, &first.definition, &env);
    let raw = serde_json::to_string(&result)?;
    let tx = store.conn.transaction()?;
    for (target, fingerprint) in selected.iter().zip(&fingerprints) {
        tx.execute("INSERT OR REPLACE INTO mcp_checks(path,runtime,name,fingerprint,checked_at,observation) VALUES (?1,?2,?3,?4,unixepoch(),?5)",
          params![project.path.as_os_str().as_encoded_bytes(),target.status.runtime.name(),name,fingerprint,raw])?;
    }
    tx.commit()?;
    // A server or editor can change a shared configuration while the probe is running.
    // Report the new placement and compare it with the conditions actually checked.
    let mut rows = Vec::new();
    for mut target in targets(&project, &store, &selection, &runtimes, Some(name))? {
        let current = fingerprint(&key, &project, &target, &env);
        target.status.last_check = last_check(&store, &project, &target, &current)?;
        rows.push(target.status);
    }
    Ok(rows)
}
