use std::{
    collections::BTreeMap,
    ffi::OsStr,
    fs, io,
    os::unix::ffi::OsStrExt,
    path::{Component, Path, PathBuf},
};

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
pub(super) struct WorkingFiles(BTreeMap<String, WorkingFile>);

#[derive(Deserialize, Serialize, PartialEq, Eq)]
struct WorkingFile {
    #[serde(flatten)]
    file: SkillFile,
    // Older catalogs stored only hash and executable. New entries also record
    // each linked path component relative to the hat root, including directories.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    links: Vec<SavedLink>,
}

#[derive(Deserialize, Serialize, PartialEq, Eq)]
struct SavedLink {
    path: Vec<u8>,
    target: Vec<u8>,
}

impl WorkingFiles {
    pub(super) fn save(&self, conn: &rusqlite::Connection, hat: &HatVersion) -> Result<()> {
        let digest = store::put_blob(conn, &serde_json::to_vec(self)?)?;
        conn.execute(
            "INSERT OR REPLACE INTO working_files (id, version, digest) VALUES (?1, ?2, ?3)",
            params![hat.id, hat.version, digest],
        )?;
        Ok(())
    }

    pub(super) fn insert(&mut self, path: String, file: SkillFile) {
        self.0.insert(
            path,
            WorkingFile {
                file,
                links: Vec::new(),
            },
        );
    }

    pub(super) fn insert_local(
        &mut self,
        root: &Path,
        selected: &str,
        resolved: &Path,
        file: SkillFile,
    ) -> Result<()> {
        let mut links = Vec::new();
        if resolved != Path::new(selected) {
            let mut current = root.to_owned();
            for part in Path::new(selected).components() {
                current.push(part);
                let meta = fs::symlink_metadata(&current)
                    .map_err(|e| Error::io(4, current.display(), e))?;
                if meta.is_symlink() {
                    let actual = fs::canonicalize(&current)
                        .map_err(|e| Error::io(4, current.display(), e))?;
                    let target = actual.strip_prefix(root).map_err(|_| {
                        Error::invalid(format!("{selected} points outside the hat directory"))
                    })?;
                    links.push(SavedLink {
                        path: current
                            .strip_prefix(root)
                            .expect("inside hat")
                            .as_os_str()
                            .as_bytes()
                            .to_vec(),
                        target: target.as_os_str().as_bytes().to_vec(),
                    });
                    current = actual;
                }
            }
            if current != root.join(resolved) {
                return Err(Error::conflict(
                    "the asset link changed while being read; retry",
                ));
            }
        }
        self.0
            .insert(selected.to_owned(), WorkingFile { file, links });
        Ok(())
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
        self.0.get(path).map(|saved| &saved.file)
    }

    fn layout(self) -> Result<(BTreeMap<PathBuf, SkillFile>, BTreeMap<PathBuf, PathBuf>)> {
        let mut files = BTreeMap::new();
        let mut links = BTreeMap::new();
        let invalid = || Error::new(5, "invalid working file layout in the local Hat records");
        let safe = |p: &Path| {
            p.components()
                .all(|part| matches!(part, Component::Normal(_)))
        };
        for (selected, saved) in self.0 {
            let selected = Path::new(&selected);
            if selected.as_os_str().is_empty() || !safe(selected) {
                return Err(invalid());
            }
            let mut physical = PathBuf::new();
            let mut chain = saved.links.iter().peekable();
            for part in selected.components() {
                physical.push(part);
                if let Some(link) =
                    chain.next_if(|link| Path::new(OsStr::from_bytes(&link.path)) == physical)
                {
                    let target = Path::new(OsStr::from_bytes(&link.target));
                    if !safe(target) {
                        return Err(invalid());
                    }
                    if links
                        .insert(physical, target.to_owned())
                        .is_some_and(|old| old != target)
                    {
                        return Err(invalid());
                    }
                    physical = target.to_owned();
                }
            }
            if physical.as_os_str().is_empty() || chain.next().is_some() {
                return Err(invalid());
            }
            if let Some(previous) = files.get(&physical) {
                if previous != &saved.file {
                    return Err(invalid());
                }
            } else {
                files.insert(physical, saved.file);
            }
        }
        Ok((files, links))
    }

    pub(super) fn load(store: &Store, entry: &ResolvedEntry) -> Result<Option<Self>> {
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

fn restore_source(store: &Store, id: &str) -> Result<(ResolvedEntry, WorkingFiles)> {
    let entry = resolve_entry(
        store,
        id,
        &std::collections::BTreeSet::from([id.to_owned()]),
    )?;
    let files = WorkingFiles::load(store, &entry)?.ok_or_else(|| Error::invalid(format!(
        "this older registration of {}@{} only contains the combined instruction text", entry.hat.id, entry.hat.version
    )).with_action("Run 'hat install' once with the original hat directory to save its individual files, then retry by name."))?;
    Ok((entry, files))
}

pub(in crate::core) fn can_restore(store: &Store, id: &str) -> Result<bool> {
    match restore_source(store, id) {
        Ok(_) => Ok(true),
        // No eligible version or individual files for this registration.
        Err(error) if error.code == 2 => Ok(false),
        Err(error) => Err(error),
    }
}

pub(in crate::core) fn restore(
    store: &Store,
    id: &str,
    path: &Path,
    before_publish: impl FnOnce(&Path) -> Result<()>,
) -> Result<()> {
    let _read = store.conn.unchecked_transaction()?;
    let (entry, files) = restore_source(store, id)?;
    let (files, links) = files.layout()?;
    let manifest_name = Path::new("hat.yaml");
    let manifest_path = links
        .get(manifest_name)
        .map_or(manifest_name, PathBuf::as_path);
    let mut manifest = store::blob(&store.conn, &entry.hat.manifest_sha256)?;
    // A hat may use its own manifest as an instruction. Release stamps a version
    // on the catalog copy; restore the authored bytes when they are also an asset.
    if let Some(file) = files.get(manifest_path)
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
    let manifest_mode = if files.get(manifest_path).is_some_and(|file| file.executable) {
        0o755
    } else {
        0o644
    };
    for (relative, file) in files {
        if relative == manifest_path {
            continue;
        }
        let bytes = store::blob(&store.conn, &file.hash)?;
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
    let dest = stage.join(manifest_path);
    let parent = dest.parent().unwrap();
    fs::create_dir_all(parent).map_err(error)?;
    Dir::open(parent)
        .map_err(error)?
        .write_new(dest.file_name().unwrap(), &manifest, manifest_mode)
        .map_err(error)?;
    // Finish all directory and regular-file writes before creating any links.
    for path in links.keys() {
        fs::create_dir_all(stage.join(path.parent().unwrap())).map_err(error)?;
    }
    for (path, target) in links {
        let parent = path.parent().unwrap();
        let mut relative = PathBuf::from(".");
        for _ in parent.components() {
            relative.push("..");
        }
        relative.push(target);
        Dir::open(stage)
            .and_then(|dir| dir.branch(parent))
            .and_then(|dir| dir.symlink_new(path.file_name().unwrap(), &relative))
            .map_err(error)?;
    }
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
