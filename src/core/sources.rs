use super::{
    Error, Result,
    fsops::Dir,
    store::{self, Store},
};
use rusqlite::OptionalExtension;
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    ffi::OsString,
    fs,
    os::unix::ffi::{OsStrExt, OsStringExt},
    path::{Path, PathBuf},
};

#[derive(Deserialize)]
pub(super) struct Registered {
    #[serde(rename = "type")]
    kind: String,
    pub name: String,
    #[serde(rename = "ref")]
    reference: Option<String>,
    subpath: Option<String>,
}

#[derive(Debug, Clone, Eq, PartialEq, Deserialize, Serialize)]
pub struct SourceSnapshot {
    pub name: String,
    pub assets: BTreeMap<String, String>,
}

pub(super) fn valid_alias(name: &str) -> bool {
    name != "self"
        && name
            .as_bytes()
            .first()
            .is_some_and(u8::is_ascii_alphanumeric)
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
}

pub fn add(name: &str, path: &Path) -> Result<PathBuf> {
    if !valid_alias(name) {
        return Err(Error::invalid("invalid source name (self is reserved)"));
    }
    let path = fs::canonicalize(path).map_err(|e| Error::io(4, path.display(), e))?;
    Dir::open(&path).map_err(|e| Error::io(4, path.display(), e))?;
    let store = Store::write(&store::registration_dir()?)?;
    if store.conn.execute(
        "INSERT INTO sources(name,path) VALUES (?1,?2) ON CONFLICT(name) DO NOTHING",
        rusqlite::params![name, path.as_os_str().as_bytes()],
    )? == 0
    {
        return Err(Error::conflict(format!("source {name:?} already exists")));
    }
    Ok(path)
}

impl Registered {
    pub(super) fn validate(&self, alias: &str) -> Result<()> {
        if self.kind != "registered" || !valid_alias(alias) || !valid_alias(&self.name) {
            return Err(Error::invalid(format!(
                "invalid registered source {alias:?}"
            )));
        }
        if self.reference.is_some() || self.subpath.is_some() {
            return Err(Error::invalid(format!(
                "source {alias:?} requires Git ref or subpath resolution; only local directory sources are supported"
            )));
        }
        Ok(())
    }

    pub(super) fn open(&self, store: Option<&Store>) -> Result<(PathBuf, Dir)> {
        let missing = || {
            Error::new(4, format!("source {:?} is not registered", self.name))
                .with_action("Register its directory with 'hat source add NAME PATH'.")
        };
        let store = store.ok_or_else(missing)?;
        if !store.conn.table_exists(None, "sources")? {
            return Err(missing());
        }
        let bytes: Vec<u8> = store
            .conn
            .query_row(
                "SELECT path FROM sources WHERE name=?1",
                [&self.name],
                |r| r.get(0),
            )
            .optional()?
            .ok_or_else(missing)?;
        let path = PathBuf::from(OsString::from_vec(bytes));
        let dir = Dir::open(&path).map_err(|e| Error::io(4, path.display(), e))?;
        Ok((path, dir))
    }
}
