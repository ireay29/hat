use super::{
    Result, catalog,
    plan::{Project, Selection, Stacks},
    store::{self, Store},
    workflow::{
        AppStatus, app_statuses, data_outside_project, known_ids, lock_preview, pending_recovery,
    },
};
use serde::Serialize;
use std::{
    ffi::OsString,
    os::unix::ffi::{OsStrExt, OsStringExt},
    path::{Path, PathBuf},
};

#[derive(Serialize)]
pub struct HistoryEntry {
    pub sequence: i64,
    pub operation: String,
    pub committed_at: Option<String>,
    pub before: Option<Stacks>,
    pub after: Option<Stacks>,
}

pub fn history(path: &Path) -> Result<Vec<HistoryEntry>> {
    let project = Project::open(path)?;
    lock_preview(&project)?;
    let Some(store) = Store::read(&data_outside_project(&project)?)? else {
        return Ok(vec![]);
    };
    let _snapshot = store.conn.unchecked_transaction()?;
    let date = if store::has_history_dates(&store.conn)? {
        "strftime('%Y-%m-%dT%H:%M:%SZ',committed_at,'unixepoch')"
    } else {
        "NULL"
    };
    let mut stmt = store.conn.prepare(&format!("SELECT sequence,kind,{date},before_state,after_state FROM history WHERE path=?1 ORDER BY sequence DESC"))?;
    let mut rows = stmt.query([project.path.as_os_str().as_bytes()])?;
    let decode = |raw: Option<String>| -> Result<Option<Stacks>> {
        raw.map(|s| {
            serde_json::from_str::<Selection>(&s)
                .map(|s| s.hats)
                .map_err(|e| store::invalid_record(&project.path, e))
        })
        .transpose()
    };
    let mut result = Vec::new();
    while let Some(row) = rows.next()? {
        result.push(HistoryEntry {
            sequence: row.get(0)?,
            operation: row.get(1)?,
            committed_at: row.get(2)?,
            before: decode(row.get(3)?)?,
            after: decode(row.get(4)?)?,
        });
    }
    Ok(result)
}

#[derive(Serialize)]
pub struct ProjectOverview {
    #[serde(serialize_with = "super::serialize_path")]
    pub project: PathBuf,
    pub state: &'static str,
    pub apps: Vec<AppStatus>,
    pub hats: Option<Stacks>,
    pub diagnostic: Option<String>,
}

pub fn status_all() -> Result<Vec<ProjectOverview>> {
    let Some(store) = Store::read(&store::data_dir()?)? else {
        return Ok(vec![]);
    };
    let paths = store
        .conn
        .prepare("SELECT path FROM projects ORDER BY path")?
        .query_map([], |r| r.get::<_, Vec<u8>>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut result = Vec::new();
    for raw in paths {
        let path = PathBuf::from(OsString::from_vec(raw));
        match inspect_project(&store, &path) {
            Ok(Some(row)) => result.push(row),
            Ok(None) => {}
            Err(e) => result.push(ProjectOverview {
                project: path,
                state: "record_error",
                apps: vec![],
                hats: None,
                diagnostic: Some(e.message),
            }),
        }
    }
    Ok(result)
}

fn inspect_project(store: &Store, path: &Path) -> Result<Option<ProjectOverview>> {
    let project = Project::open(path);
    let locked = match &project {
        Ok(p) if p.path == path => p
            .dir
            .try_read_lock()
            .map_err(|e| super::Error::io(3, path.display(), e))?,
        _ => false,
    };
    let _snapshot = store.conn.unchecked_transaction()?;
    let Some(selected) = store.selection(path)? else {
        return Ok(None);
    };
    let pending = store.operation(path)?;
    let mut apps = Vec::new();
    let mut diagnostic = None;
    let state = match project {
        Err(e) => {
            diagnostic = Some(e.message);
            "unavailable"
        }
        Ok(p) if p.path != path || p.id != selected.root => "project_replaced",
        Ok(_) if !locked => "in_progress",
        Ok(p) => {
            let inspect = || {
                store.checked_state(path)?;
                let ids = known_ids(catalog::registered_ids(&store.conn)?, Some(&selected));
                app_statuses(&p, Some(&selected), &ids)
            };
            match inspect() {
                Ok(result) => apps = result,
                Err(e) if pending.is_some() => diagnostic = Some(e.message),
                Err(e) => return Err(e),
            }
            "selected"
        }
    };
    let state = if let Some(journal) = pending.as_ref().filter(|_| state != "in_progress") {
        let recovery = pending_recovery(path, journal).message;
        diagnostic = Some(match diagnostic {
            Some(error) => format!("{recovery}\n{error}"),
            None => recovery,
        });
        "recovery_required"
    } else {
        state
    };
    Ok(Some(ProjectOverview {
        project: path.into(),
        state,
        hats: Some(selected.hats),
        apps,
        diagnostic,
    }))
}
