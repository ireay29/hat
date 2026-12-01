use std::{collections::BTreeMap, ffi::OsStr, fs, io, path::Path};

use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};

use super::{HatVersion, Manifest, ResolvedEntry, parse_manifest, resolve_entry, selection::Rule};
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

    pub(super) fn registered(store: &Store, hat: &HatVersion) -> Result<Option<Self>> {
        if !store.conn.table_exists(None, "working_files")? {
            return Ok(None);
        }
        let digest: Option<String> = store
            .conn
            .query_row(
                "SELECT w.digest FROM working_files w JOIN hats h USING(id, version)
             WHERE h.id=?1 AND h.version=?2 AND h.manifest=?3 AND h.instruction=?4",
                params![
                    hat.id,
                    hat.version,
                    hat.manifest_sha256,
                    hat.instruction_sha256
                ],
                |row| row.get(0),
            )
            .optional()?;
        digest
            .map(|hash| Ok(serde_json::from_slice(&store::blob(&store.conn, &hash)?)?))
            .transpose()
    }

    pub(super) fn get(&self, path: &str) -> Option<&SkillFile> {
        self.0.get(path)
    }

    // Restore writes local assets as regular files at their selected names. Calculate
    // the material digest that exact copy would have, including order and file modes.
    pub(super) fn restored_material(
        store: &Store,
        entry: &ResolvedEntry,
    ) -> Result<Option<String>> {
        let Some(files) = Self::load(store, entry)? else {
            return Ok(None);
        };
        let hat = &entry.hat;
        let skills = hat
            .skills_sha256
            .as_deref()
            .map(|h| skills::load(store, h))
            .transpose()?
            .unwrap_or_default();
        let mut frozen = Vec::new();
        let qualified = entry.manifest.has_shared_assets();
        for asset in &entry.manifest.assets {
            let missing =
                || Error::new(5, format!("missing registered material for {}", asset.path));
            let material_sha256 = if asset.from != "self" {
                hat.sources
                    .get(&asset.from)
                    .and_then(|source| source.assets.get(&asset.path))
                    .ok_or_else(missing)?
                    .clone()
            } else if asset.kind == "skills" {
                let key = asset.key(qualified);
                store::digest(&serde_json::to_vec(skills.get(&key).ok_or_else(missing)?)?)
            } else {
                let file = files.get(&asset.path).ok_or_else(missing)?;
                super::file_material(
                    &asset.kind,
                    asset.path.as_bytes(),
                    file.executable,
                    &file.hash,
                )?
            };
            frozen.push(super::FrozenAsset {
                asset,
                material_sha256,
            });
        }
        Ok(Some(store::digest(&serde_json::to_vec(&frozen)?)))
    }

    fn load(store: &Store, entry: &ResolvedEntry) -> Result<Option<Self>> {
        let hat = &entry.hat;
        if let Some(files) = Self::registered(store, hat)? {
            return Ok(Some(files));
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
                _ => return Ok(None),
            };
            files.insert(
                asset.path.clone(),
                SkillFile {
                    hash: hash.clone(),
                    executable: false,
                },
            );
        }
        Ok(Some(files))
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
    let files = WorkingFiles::load(store, &entry)?.ok_or_else(|| Error::invalid(format!(
        "this older registration of {}@{} only contains the combined instruction text", entry.hat.id, entry.hat.version
    )).with_action("Run 'hat install' once with the original hat directory to save its individual files, then retry by name."))?;
    let mut manifest = store::blob(&store.conn, &entry.hat.manifest_sha256)?;
    // A hat may use its own manifest as an instruction. Release stamps a version
    // on the catalog copy; restore the authored bytes when they are also an asset.
    if let Some(file) = files.get("hat.yaml")
        && file.hash != entry.hat.manifest_sha256
    {
        let authored = store::blob(&store.conn, &file.hash)?;
        if super::release::definition(&authored)? != super::release::definition(&manifest)? {
            return Err(Error::new(
                5,
                "saved hat.yaml asset disagrees with the registered definition",
            ));
        }
        manifest = authored;
    }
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
    let manifest_mode = if files.get("hat.yaml").is_some_and(|file| file.executable) {
        0o755
    } else {
        0o644
    };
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
        .write_new(OsStr::new("hat.yaml"), &manifest, manifest_mode)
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
