use std::{collections::BTreeMap, ffi::OsStr, fs, io, path::Path};

use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};

use super::{Manifest, ResolvedEntry, parse_manifest, resolve_entry, selection::Rule};
use crate::core::{
    Error, Result,
    fsops::Dir,
    skills::{self, SkillFile},
    store::{self, Store},
};

#[derive(Default, Deserialize, Serialize, PartialEq, Eq)]
pub(super) struct WorkingFiles(BTreeMap<String, SkillFile>);

impl WorkingFiles {
    pub(super) fn insert(&mut self, path: String, file: SkillFile) {
        self.0.insert(path, file);
    }

    pub(super) fn add_skill(&mut self, path: &str, files: &BTreeMap<String, SkillFile>) {
        for (child, file) in files {
            self.insert(format!("{path}/{child}"), file.clone());
        }
    }

    fn load(store: &Store, entry: &ResolvedEntry) -> Result<Self> {
        let hat = &entry.hat;
        if store.conn.table_exists(None, "working_files")? {
            let digest: Option<String> = store
                .conn
                .query_row(
                    "SELECT digest FROM working_files WHERE id=?1 AND version=?2",
                    params![hat.id, hat.version],
                    |row| row.get(0),
                )
                .optional()?;
            if let Some(hash) = digest {
                return Ok(serde_json::from_slice(&store::blob(&store.conn, &hash)?)?);
            }
        }
        // Older catalogs kept only the combined text of all selected instructions.
        let assets = &entry.manifest.assets;
        let instructions = assets.iter().filter(|a| a.kind == "instructions").count();
        let index = hat
            .skills_sha256
            .as_deref()
            .map(|h| skills::load(store, h))
            .transpose()?
            .unwrap_or_default();
        let mut files = Self::default();
        for asset in assets.iter().filter(|asset| asset.from == "self") {
            let key = asset.key(entry.manifest.has_shared_assets());
            let missing = || Error::new(5, format!("missing saved file {}", asset.path));
            let hash = match asset.kind.as_str() {
                "skills" => {
                    files.add_skill(&asset.path, index.get(&key).ok_or_else(missing)?);
                    continue;
                }
                "agents" => &hat.agents.get(&key).ok_or_else(missing)?.sha256,
                "mcp" => hat.mcp.get(&key).ok_or_else(missing)?,
                _ if instructions == 1 => &hat.instruction_sha256,
                _ => return Err(Error::invalid(format!(
                    "this older registration of {}@{} only contains the combined instruction text", hat.id, hat.version
                )).with_action("Run 'hat install' once with the original hat directory to save its individual files, then retry by name.")),
            };
            files.insert(
                asset.path.clone(),
                SkillFile {
                    hash: hash.clone(),
                    executable: false,
                },
            );
        }
        Ok(files)
    }
}

pub(in crate::core) fn restore(
    store: &Store,
    id: &str,
    path: &Path,
    before_publish: impl FnOnce(&Path) -> Result<()>,
) -> Result<()> {
    let _read = store.conn.unchecked_transaction()?;
    let entry = resolve_entry(
        store,
        id,
        &std::collections::BTreeSet::from([id.to_owned()]),
    )?;
    let files = WorkingFiles::load(store, &entry)?;
    let manifest = store::blob(&store.conn, &entry.hat.manifest_sha256)?;
    let definition: Manifest<Rule> = parse_manifest(&manifest)?;
    let parent = path.parent().expect("working copy has a parent");
    let error = |e| Error::io(6, path.display(), e);
    // Walk from HOME so a link replacing .hat or my-hats cannot redirect a named import.
    let home = parent
        .parent()
        .and_then(Path::parent)
        .expect("my-hats is under HOME/.hat");
    let mut dir = Dir::open(home).map_err(error)?;
    for name in [".hat", "my-hats"] {
        let name = OsStr::new(name);
        match dir.mkdir(name, 0o700) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(error(e)),
        }
        dir = dir.branch(Path::new(name)).map_err(error)?;
    }
    let staging = tempfile::Builder::new()
        .prefix(".hat-draft-")
        .tempdir_in(parent)
        .map_err(error)?;
    let stage = staging.path();
    for group in definition.assets.iter().filter_map(Rule::local_group_dir) {
        fs::create_dir_all(stage.join(group)).map_err(error)?;
    }
    for (relative, file) in files.0 {
        let relative = Path::new(&relative);
        if !relative
            .components()
            .all(|c| matches!(c, std::path::Component::Normal(_)))
            || relative.as_os_str().is_empty()
        {
            return Err(Error::new(
                5,
                "invalid working file path in the local Hat records",
            ));
        }
        let bytes = store::blob(&store.conn, &file.hash)?;
        if relative == Path::new("hat.yaml") && bytes == manifest {
            continue;
        }
        let dest = stage.join(relative);
        let parent = dest.parent().unwrap();
        fs::create_dir_all(parent).map_err(error)?;
        Dir::open(parent)
            .map_err(error)?
            .write_new(
                dest.file_name().unwrap(),
                &bytes,
                if file.executable { 0o755 } else { 0o644 },
            )
            .map_err(error)?;
    }
    Dir::open(stage)
        .map_err(error)?
        .write_new(OsStr::new("hat.yaml"), &manifest, 0o644)
        .map_err(error)?;
    before_publish(stage)?;
    dir.rename_new(stage.file_name().unwrap(), &dir, path.file_name().unwrap())
        .map_err(|e| {
            if e.kind() == io::ErrorKind::AlreadyExists {
                Error::conflict("the working directory already exists; check it and retry")
            } else {
                error(e)
            }
        })?;
    let _ = staging.keep();
    Ok(())
}
