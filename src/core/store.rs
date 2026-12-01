use std::{
    env, fs, io,
    os::unix::{
        ffi::OsStrExt,
        fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
    },
    path::{Path, PathBuf},
    time::Duration,
};

use rusqlite::{Connection, OpenFlags, OptionalExtension, TransactionBehavior, params};
use serde::{Serialize, de::DeserializeOwned};
use sha2::{Digest, Sha256};

use super::error::{Error, Result};
use super::fsops::Dir;
use super::operation::Journal;
use super::plan::Selection;

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS blobs (
    digest TEXT PRIMARY KEY, bytes BLOB NOT NULL
);
CREATE TABLE IF NOT EXISTS hats (
    id TEXT NOT NULL, version TEXT NOT NULL,
    manifest TEXT NOT NULL REFERENCES blobs(digest),
    instruction TEXT NOT NULL REFERENCES blobs(digest),
    PRIMARY KEY (id, version)
);
CREATE TABLE IF NOT EXISTS imports (destination BLOB PRIMARY KEY, source BLOB NOT NULL, relative_path TEXT NOT NULL, fingerprint TEXT NOT NULL, identity TEXT NOT NULL, complete INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS working_files (
    id TEXT NOT NULL, version TEXT NOT NULL, digest TEXT NOT NULL REFERENCES blobs(digest),
    PRIMARY KEY (id, version),
    FOREIGN KEY (id, version) REFERENCES hats(id, version) ON DELETE CASCADE
);
CREATE TABLE IF NOT EXISTS sources (name TEXT PRIMARY KEY, path BLOB NOT NULL);
CREATE TABLE IF NOT EXISTS asset_lists (
    manifest TEXT PRIMARY KEY REFERENCES blobs(digest),
    digest TEXT REFERENCES blobs(digest), material_digest TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS scoped_instructions (
    manifest TEXT NOT NULL REFERENCES blobs(digest),
    instruction TEXT NOT NULL REFERENCES blobs(digest),
    material TEXT NOT NULL, paths TEXT NOT NULL,
    PRIMARY KEY (manifest, instruction, material)
);
CREATE TABLE IF NOT EXISTS source_materials (manifest TEXT PRIMARY KEY REFERENCES blobs(digest), snapshots TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS local_snapshots (
    fingerprint TEXT PRIMARY KEY
);
CREATE TABLE IF NOT EXISTS legacy_snapshot_materials (
    fingerprint TEXT PRIMARY KEY, material_digest TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS deprecated_hats (
    id TEXT NOT NULL, version TEXT NOT NULL,
    PRIMARY KEY (id, version),
    FOREIGN KEY (id, version) REFERENCES hats(id, version) ON DELETE CASCADE
);
CREATE TABLE IF NOT EXISTS skill_snapshots (
    manifest TEXT PRIMARY KEY REFERENCES blobs(digest),
    snapshot TEXT NOT NULL REFERENCES blobs(digest)
);
CREATE TABLE IF NOT EXISTS mcp_assets (manifest TEXT PRIMARY KEY REFERENCES blobs(digest),pins TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS agent_assets (
    manifest TEXT NOT NULL REFERENCES blobs(digest), path TEXT NOT NULL,
    name TEXT NOT NULL, digest TEXT NOT NULL REFERENCES blobs(digest),
    PRIMARY KEY (manifest, path)
);
CREATE TABLE IF NOT EXISTS mcp_checks (
    path BLOB NOT NULL, runtime TEXT NOT NULL, name TEXT NOT NULL,
    fingerprint TEXT NOT NULL, checked_at INTEGER NOT NULL, observation TEXT NOT NULL,
    PRIMARY KEY (path, runtime, name)
);
CREATE TABLE IF NOT EXISTS mcp_check_key (
    id INTEGER PRIMARY KEY CHECK (id = 1), key BLOB NOT NULL
);
CREATE TABLE IF NOT EXISTS projects (
    path BLOB PRIMARY KEY, selection TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS operations (
    path BLOB PRIMARY KEY, journal TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS history (
    sequence INTEGER PRIMARY KEY, path BLOB NOT NULL, kind TEXT NOT NULL,
    before_state TEXT, after_state TEXT, committed_at INTEGER
);
CREATE INDEX IF NOT EXISTS history_by_project ON history(path, sequence);";

const DATABASE: &str = "hat.sqlite3";
const SIDECARS: [&str; 3] = ["hat.sqlite3-journal", "hat.sqlite3-wal", "hat.sqlite3-shm"];

pub fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn custom_data_dir() -> Result<Option<PathBuf>> {
    let Some(path) = env::var_os("HAT_DATA_DIR") else {
        return Ok(None);
    };
    if path.is_empty() {
        return Err(Error::invalid("HAT_DATA_DIR is empty"));
    }
    std::path::absolute(path)
        .map(Some)
        .map_err(|error| Error::io(2, "HAT_DATA_DIR", error))
}

pub(super) fn user_home() -> Result<PathBuf> {
    let home = env::var_os("HOME")
        .filter(|value| !value.is_empty())
        .ok_or_else(|| Error::invalid("HOME is needed to locate Hat data"))?;
    std::path::absolute(home).map_err(|error| Error::io(2, "HOME", error))
}

fn has_catalog(dir: &Path) -> Result<bool> {
    let path = dir.join(DATABASE);
    match fs::symlink_metadata(&path) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(Error::io(5, path.display(), error)),
    }
}

fn default_data_dir(home: &Path) -> Result<PathBuf> {
    let data = home.join(".hat/data");
    if has_catalog(&data)? {
        return Ok(data);
    }
    let legacy = home.join("Library/Application Support/Hat");
    if has_catalog(&legacy)? {
        return Ok(legacy);
    }
    Ok(data)
}

pub fn data_dir() -> Result<PathBuf> {
    match custom_data_dir()? {
        Some(dir) => Ok(dir),
        None => default_data_dir(&user_home()?),
    }
}

fn private_directory(path: &Path) -> Result<()> {
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(path)
        .map_err(|error| Error::io(5, path.display(), error))
}

pub fn registration_dir() -> Result<PathBuf> {
    if let Some(dir) = custom_data_dir()? {
        return Ok(dir);
    }
    let home = user_home()?;
    let root = home.join(".hat");
    for name in ["my-hats", "closet"] {
        private_directory(&root.join(name))?;
    }
    let selected = default_data_dir(&home)?;
    let data = root.join("data");
    if selected != data {
        // Keep the SQLite database and all of its sidecars together, even if
        // another Hat process still has the old directory open.
        match std::os::unix::fs::symlink(&selected, &data) {
            Ok(()) => return Ok(data),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                return default_data_dir(&home);
            }
            Err(error) => return Err(Error::io(5, data.display(), error)),
        }
    }
    Ok(data)
}

pub struct Change {
    pub kind: String,
    pub before: Option<Selection>,
    pub after: Option<Selection>,
}

pub struct Store {
    pub conn: Connection,
}

impl Store {
    pub fn read(dir: &Path) -> Result<Option<Self>> {
        if !has_catalog(dir)? {
            return Ok(None);
        }
        Self::open(dir, OpenFlags::SQLITE_OPEN_READ_ONLY, false).map(Some)
    }

    pub fn write(dir: &Path) -> Result<Self> {
        private_directory(dir)?;
        let store = Self::open(dir, OpenFlags::SQLITE_OPEN_READ_WRITE, true)?;
        store
            .conn
            .execute_batch("PRAGMA synchronous=FULL; PRAGMA fullfsync=ON;")?;
        let mut store = store;
        let tx = store
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute_batch(SCHEMA)?;
        if !has_history_dates(&tx)? {
            tx.execute_batch("ALTER TABLE history ADD COLUMN committed_at INTEGER")?;
        }
        tx.commit()?;
        Ok(store)
    }

    fn open(dir: &Path, flags: OpenFlags, create: bool) -> Result<Self> {
        let dir = fs::canonicalize(dir).map_err(|error| Error::io(5, dir.display(), error))?;
        let owned_mode = Dir::open(&dir)
            .and_then(|directory| directory.owned_permissions())
            .map_err(|error| Error::io(5, dir.display(), error))?;
        let Some(mode) = owned_mode.filter(|mode| mode & 0o022 == 0) else {
            return Err(unsafe_storage(
                &dir,
                "must be an owned directory without extended ACLs or group/other write access",
            ));
        };
        let database = dir.join(DATABASE);
        if create {
            // SQLite's default mode depends on the caller's umask. Reserve the
            // database before opening a connection so a wide umask cannot expose it.
            match fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&database)
            {
                Ok(_) => (),
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => (),
                Err(error) => return Err(Error::io(5, database.display(), error)),
            }
        }
        let owner = unsafe { libc::geteuid() };
        for name in std::iter::once(DATABASE).chain(SIDECARS) {
            let path = dir.join(name);
            let metadata = match fs::symlink_metadata(&path) {
                Ok(metadata) => metadata,
                Err(error) if name != DATABASE && error.kind() == io::ErrorKind::NotFound => {
                    continue;
                }
                Err(error) => return Err(Error::io(5, path.display(), error)),
            };
            if !metadata.is_file() || metadata.nlink() != 1 || metadata.uid() != owner {
                return Err(unsafe_storage(
                    &path,
                    "must be an owned regular file with one link",
                ));
            }
            #[cfg(target_os = "macos")]
            if super::fsops::has_extended_acl(&path)
                .map_err(|error| Error::io(5, path.display(), error))?
            {
                return Err(unsafe_storage(
                    &path,
                    "extended ACLs prevent verifying access",
                ));
            }
            if mode & 0o011 != 0 && metadata.mode() & 0o077 != 0 {
                return Err(unsafe_storage(
                    &path,
                    "permissions expose the file through this directory",
                ));
            }
        }
        let conn = Connection::open_with_flags(database, flags | OpenFlags::SQLITE_OPEN_NOFOLLOW)?;
        conn.busy_timeout(Duration::from_secs(5))?;
        conn.pragma_update(None, "foreign_keys", true)?;
        Ok(Self { conn })
    }

    pub fn selection(&self, project: &Path) -> Result<Option<Selection>> {
        self.record("SELECT selection FROM projects WHERE path = ?1", project)
    }

    /// Read a project selection together with the history entry that committed it.
    pub fn checked_state(&self, project: &Path) -> Result<(Option<Selection>, Option<Change>)> {
        let selection = self.selection(project)?;
        let change = self.last_change(project)?;
        if selection.as_ref() != change.as_ref().and_then(|c| c.after.as_ref()) {
            return Err(invalid_record(
                project,
                "selection disagrees with the latest history entry",
            ));
        }
        for state in selection
            .iter()
            .chain(change.as_ref().and_then(|c| c.before.as_ref()))
        {
            let renderer = super::Renderer::from_version(state.render_version)?;
            for file in &state.placements {
                if let Some(shared) = &file.mcp {
                    shared.verify_pins(self, &state.hats[&file.runtime], file.runtime, renderer)?;
                }
            }
        }
        Ok((selection, change))
    }

    pub fn last_change(&self, project: &Path) -> Result<Option<Change>> {
        let entry = self.conn.query_row(
            "SELECT kind, before_state, after_state FROM history WHERE path = ?1 ORDER BY sequence DESC LIMIT 1",
            [key(project)],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?, row.get::<_, Option<String>>(2)?))
        ).optional()?;
        entry
            .map(|(kind, before, after)| {
                let decode = |value: Option<String>| {
                    value
                        .map(|s| serde_json::from_str(&s).map_err(|e| invalid_record(project, e)))
                        .transpose()
                };
                Ok(Change {
                    kind,
                    before: decode(before)?,
                    after: decode(after)?,
                })
            })
            .transpose()
    }

    pub fn operation(&self, project: &Path) -> Result<Option<Journal>> {
        let journal: Option<Journal> =
            self.record("SELECT journal FROM operations WHERE path = ?1", project)?;
        if let Some(record) = &journal {
            super::Renderer::from_version(record.render_version)?;
            record
                .validate()
                .map_err(|reason| invalid_record(project, reason))?;
        }
        Ok(journal)
    }

    fn record<T: DeserializeOwned>(&self, sql: &str, project: &Path) -> Result<Option<T>> {
        let value: Option<String> = self
            .conn
            .query_row(sql, [key(project)], |row| row.get(0))
            .optional()?;
        value
            .map(|json| serde_json::from_str(&json).map_err(|e| invalid_record(project, e)))
            .transpose()
    }

    pub fn start<T: Serialize>(
        &mut self,
        project: &Path,
        journal: &T,
        blobs: &[&[u8]],
    ) -> Result<()> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        for bytes in blobs {
            put_blob(&tx, bytes)?;
        }
        tx.execute(
            "INSERT INTO operations VALUES (?1, ?2)",
            params![key(project), serde_json::to_string(journal)?],
        )?;
        tx.commit()?;
        Ok(())
    }

    pub fn save<T: Serialize>(&self, project: &Path, journal: &T) -> Result<()> {
        self.conn.execute(
            "UPDATE operations SET journal = ?2 WHERE path = ?1",
            params![key(project), serde_json::to_string(journal)?],
        )?;
        Ok(())
    }

    pub fn finish<T: Serialize, J: Serialize>(
        &mut self,
        project: &Path,
        kind: &str,
        before: Option<&T>,
        after: Option<&T>,
        journal: &J,
    ) -> Result<()> {
        let before = before.map(serde_json::to_string).transpose()?;
        let after = after.map(serde_json::to_string).transpose()?;
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if let Some(selection) = &after {
            tx.execute(
                "INSERT OR REPLACE INTO projects VALUES (?1, ?2)",
                params![key(project), selection],
            )?;
        } else {
            tx.execute("DELETE FROM projects WHERE path = ?1", [key(project)])?;
        }
        tx.execute(
            "INSERT INTO history (path, kind, before_state, after_state, committed_at) VALUES (?1, ?2, ?3, ?4, unixepoch())",
            params![key(project), kind, before, after],
        )?;
        tx.execute(
            "UPDATE operations SET journal = ?2 WHERE path = ?1",
            params![key(project), serde_json::to_string(journal)?],
        )?;
        tx.commit()?;
        Ok(())
    }

    pub fn clear(&self, project: &Path) -> Result<()> {
        self.conn
            .execute("DELETE FROM operations WHERE path = ?1", [key(project)])?;
        Ok(())
    }
}

fn unsafe_storage(path: &Path, reason: &str) -> Error {
    Error::new(5, format!("{}: {reason}", path.display())).with_action(
        "Use a private Hat data directory owned by your account (0700) and regular database files (0600), with no extended ACLs. Check any existing records before retrying.",
    )
}

pub fn put_blob(conn: &Connection, bytes: &[u8]) -> Result<String> {
    let hash = digest(bytes);
    let count = conn.execute(
        "INSERT OR IGNORE INTO blobs VALUES (?1, ?2)",
        params![hash, bytes],
    )?;
    if count == 0 && blob(conn, &hash)? != bytes {
        return Err(Error::new(
            5,
            format!("inconsistent content for SHA-256 {hash}"),
        ));
    }
    Ok(hash)
}

pub fn blob(conn: &Connection, hash: &str) -> Result<Vec<u8>> {
    let bytes: Vec<u8> = conn
        .query_row("SELECT bytes FROM blobs WHERE digest = ?1", [hash], |row| {
            row.get(0)
        })
        .optional()?
        .ok_or_else(|| Error::new(5, format!("missing stored material {hash}")))?;
    if digest(&bytes) != hash {
        return Err(Error::new(
            5,
            format!("SHA-256 verification failed for {hash}"),
        ));
    }
    Ok(bytes)
}

pub(super) fn has_history_dates(conn: &Connection) -> Result<bool> {
    Ok(conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('history') WHERE name='committed_at')",
        [],
        |r| r.get(0),
    )?)
}

fn key(project: &Path) -> &[u8] {
    project.as_os_str().as_bytes()
}

pub(super) fn invalid_record(project: &Path, reason: impl std::fmt::Display) -> Error {
    Error::new(
        5,
        format!(
            "Invalid Hat record for {}: {reason}. If this error persists after any pending recovery, restore the Hat database from a known-good backup",
            project.display()
        ),
    )
}
