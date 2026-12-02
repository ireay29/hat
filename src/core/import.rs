use rusqlite::{OptionalExtension, params};
mod manifest;
use std::{
    collections::BTreeMap,
    ffi::OsStr,
    fs, io,
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
};

use super::{
    Error, Result,
    fsops::{Dir, Entry, FileContent, Id, Node},
    skills,
    store::{self, Store},
};

struct Material {
    // Markdown uses a single empty relative path. A Skill uses paths below its root.
    files: BTreeMap<String, skills::SkillFile>,
    blobs: BTreeMap<String, Vec<u8>>,
}

fn collect(dir: &Dir, name: &str, skill: bool) -> Result<Material> {
    let mut blobs = BTreeMap::new();
    let files = if skill {
        skills::collect(dir, name, &mut blobs)?
    } else {
        let Some(Entry::File(file)) = dir
            .entry(Path::new(name))
            .map_err(|e| Error::io(4, name, e))?
        else {
            return Err(Error::invalid("expected a regular Markdown file"));
        };
        if !Path::new(name)
            .extension()
            .is_some_and(|s| s.eq_ignore_ascii_case("md"))
            || std::str::from_utf8(&file.bytes).map_or(true, |s| s.trim().is_empty())
        {
            return Err(Error::invalid("expected a non-empty UTF-8 Markdown file"));
        }
        let hash = file.stamp.sha256;
        blobs.insert(hash.clone(), file.bytes);
        BTreeMap::from([(
            String::new(),
            skills::SkillFile {
                hash,
                executable: file.stamp.executable,
            },
        )])
    };
    Ok(Material { files, blobs })
}

fn imported_id(dir: &Dir, name: &OsStr, skill: bool) -> io::Result<Option<Id>> {
    Ok(match dir.node(name)? {
        Some(Node::Directory(id)) if skill => Some(id),
        Some(Node::File(id)) if !skill => Some(id),
        _ => None,
    })
}

pub(crate) fn infer_kind(input: &Path) -> Result<&'static str> {
    let entry = fs::symlink_metadata(input).map_err(|e| Error::io(4, input.display(), e))?;
    if entry.is_file()
        && input
            .extension()
            .is_some_and(|s| s.eq_ignore_ascii_case("md"))
    {
        return Ok("instruction");
    }
    if entry.is_dir() {
        let skill = input.join("SKILL.md");
        match fs::symlink_metadata(&skill) {
            Ok(file) if file.is_file() => return Ok("skill"),
            Err(e) if e.kind() != io::ErrorKind::NotFound => {
                return Err(Error::io(4, skill.display(), e));
            }
            _ => {}
        }
    }
    Err(Error::invalid(format!(
        "cannot infer the import kind for {}: expected a Markdown file or a Skill directory containing SKILL.md",
        input.display()
    )))
}

pub fn import(input: &Path, into: &Path, kind: &str) -> Result<String> {
    import_into(input, into, kind, false).map(|(path, _)| path)
}

pub(crate) fn import_into(
    input: &Path,
    into: &Path,
    kind: &str,
    resolve_name: bool,
) -> Result<(String, PathBuf)> {
    import_with_target(input, kind, || {
        if resolve_name {
            super::authoring::Target::resolve(into)
        } else {
            Ok(super::authoring::Target::directory(into))
        }
    })
}

pub(crate) fn import_for_hat(
    input: &Path,
    id: &str,
    kind: &str,
    directory: Option<&Path>,
) -> Result<(String, PathBuf)> {
    use super::authoring::Target;
    import_with_target(input, kind, || match directory {
        Some(path) => Ok(Target::Directory {
            path: path.to_owned(),
            id: Some(id.to_owned()),
        }),
        None => Target::named(id),
    })
}

pub(crate) fn validate_import_source(input: &Path) -> Result<&'static str> {
    let kind = infer_kind(input)?;
    read_source(input, kind == "skill")?;
    Ok(kind)
}

fn read_source(input: &Path, skill: bool) -> Result<(PathBuf, &str, Material)> {
    let name = input
        .file_name()
        .and_then(OsStr::to_str)
        .ok_or_else(|| Error::invalid("import requires a named UTF-8 file or directory"))?;
    let source = std::path::absolute(input).map_err(|e| Error::io(4, input.display(), e))?;
    let parent =
        fs::canonicalize(source.parent().unwrap()).map_err(|e| Error::io(4, input.display(), e))?;
    let source = parent.join(name);
    let source_dir = Dir::open(&parent).map_err(|e| Error::io(4, parent.display(), e))?;
    Ok((source, name, collect(&source_dir, name, skill)?))
}

fn import_with_target(
    input: &Path,
    kind: &str,
    target: impl FnOnce() -> Result<super::authoring::Target>,
) -> Result<(String, PathBuf)> {
    let (folder, skill) = match kind {
        "skill" => ("skills", true),
        "instruction" | "instructions" => ("instructions", false),
        _ => return Err(Error::invalid("--kind must be skill or instruction")),
    };
    let (source, name, material) = read_source(input, skill)?;
    let digest = store::digest(&serde_json::to_vec(&material.files)?);
    let relative = format!("{folder}/{name}");
    let (destination, expected_id) = target()?.for_import(|draft| {
        let raw = fs::read(draft.join("hat.yaml")).map_err(|e| Error::io(4, "hat.yaml", e))?;
        let edit = manifest::append_asset(&raw, folder, &relative)?;
        if matches!(edit, manifest::ManifestEdit::Explicit)
            || draft
                .join(&relative)
                .try_exists()
                .map_err(|e| Error::io(4, &relative, e))?
        {
            return Err(Error::conflict(format!(
                "import destination already exists: {relative}"
            )));
        }
        Ok(())
    })?;
    let root = if expected_id.is_some() {
        destination.clone()
    } else {
        fs::canonicalize(&destination).map_err(|e| Error::io(2, destination.display(), e))?
    };
    if skill && root.starts_with(&source) {
        return Err(Error::invalid(
            "the import destination is inside the source Skill",
        ));
    }
    let dest = root.join(&relative);
    let io_error = |e| Error::io(6, dest.display(), e);
    let conflict = || {
        Error::conflict(format!(
            "import destination already exists: {}",
            dest.display()
        ))
    };
    let dir = Dir::open(&root).map_err(io_error)?;
    dir.lock().map_err(|e| Error::io(3, root.display(), e))?;
    let manifest = match dir.entry(Path::new("hat.yaml")).map_err(io_error)? {
        Some(Entry::File(f)) => Some(f),
        None => None,
        _ => return Err(Error::invalid("hat.yaml must be a regular file")),
    };
    if let Some(expected) = expected_id.as_deref() {
        let actual = manifest
            .as_ref()
            .map(|f| super::authoring::manifest_id(&f.bytes))
            .transpose()?;
        if actual.as_deref() != Some(expected) {
            return Err(Error::conflict(
                "the working directory now contains a different hat",
            ));
        }
    }
    let updated = manifest
        .as_ref()
        .map(|f| manifest::append_asset(&f.bytes, folder, &relative))
        .transpose()?;
    let store = Store::write(&store::data_dir()?)?;
    let key = dest.as_os_str().as_bytes();
    let pending:Option<String>=store.conn.query_row("SELECT identity FROM imports WHERE destination=?1 AND source=?2 AND fingerprint=?3 AND complete=0", params![key,source.as_os_str().as_bytes(),digest],|r|r.get(0)).optional()?;
    if matches!(updated, Some(manifest::ManifestEdit::Explicit)) && pending.is_none() {
        return Err(conflict());
    }
    match dir.node(OsStr::new(folder)).map_err(io_error)? {
        None if manifest.is_some() => dir.mkdir(OsStr::new(folder), 0o755).map_err(io_error)?,
        Some(Node::Directory(_)) => {}
        _ => {
            return Err(Error::invalid(format!(
                "destination requires a {folder} directory or hat.yaml"
            )));
        }
    }
    let target = dir.branch(Path::new(folder)).map_err(io_error)?;
    let staging = tempfile::Builder::new()
        .prefix(".hat-import-")
        .tempdir_in(&root)
        .map_err(io_error)?;
    let stage = Dir::open(staging.path()).map_err(io_error)?;
    if target.node(OsStr::new(name)).map_err(io_error)?.is_some() {
        let id = imported_id(&target, OsStr::new(name), skill).map_err(io_error)?;
        if pending.is_none()
            || pending != id.map(|i| serde_json::to_string(&i)).transpose()?
            || collect(&target, name, skill)?.files != material.files
        {
            return Err(conflict());
        }
    } else {
        let item = staging.path().join("asset");
        if skill {
            fs::create_dir(&item).map_err(io_error)?;
        }
        for (rel, file) in &material.files {
            let path = if skill { item.join(rel) } else { item.clone() };
            fs::create_dir_all(path.parent().unwrap()).map_err(io_error)?;
            let parent = Dir::open(path.parent().unwrap()).map_err(io_error)?;
            parent
                .write_new(
                    path.file_name().unwrap(),
                    &material.blobs[&file.hash],
                    if file.executable { 0o755 } else { 0o644 },
                )
                .map_err(io_error)?;
        }
        let id = imported_id(&stage, OsStr::new("asset"), skill)
            .map_err(io_error)?
            .ok_or_else(|| Error::new(6, "missing staged asset"))?;
        store.conn.execute("INSERT OR REPLACE INTO imports(destination,source,relative_path,fingerprint,identity,complete) VALUES (?1,?2,?3,?4,?5,0)",params![key,source.as_os_str().as_bytes(),relative,digest,serde_json::to_string(&id)?])?;
        target_lock_check(&root, &dir, folder, &target)?;
        stage
            .rename_new(OsStr::new("asset"), &target, OsStr::new(name))
            .map_err(io_error)?;
    }
    target_lock_check(&root, &dir, folder, &target)?;
    if collect(&target, name, skill)?.files != material.files {
        return Err(Error::conflict(
            "imported material changed before updating the manifest",
        ));
    }
    if let (Some(old), Some(edit)) = (manifest, updated) {
        match edit {
            manifest::ManifestEdit::Append(bytes) => {
                publish_manifest(&dir, &stage, staging, old, &bytes)?
            }
            _ if !matches!(dir.entry(Path::new("hat.yaml")).map_err(io_error)?, Some(Entry::File(f)) if f.stamp == old.stamp) =>
            {
                return Err(Error::conflict("hat.yaml changed; retry the import"));
            }
            _ => {}
        }
    }
    store
        .conn
        .execute("UPDATE imports SET complete=1 WHERE destination=?1", [key])?;
    Ok((relative, destination))
}

fn target_lock_check(root: &Path, dir: &Dir, folder: &str, target: &Dir) -> Result<()> {
    let same = || -> io::Result<bool> {
        Ok(Dir::open(root)?.id()? == dir.id()?
            && dir.branch(Path::new(folder))?.id()? == target.id()?)
    };
    if !same().unwrap_or(false) {
        return Err(Error::conflict("import directory changed; retry"));
    }
    Ok(())
}

fn publish_manifest(
    dir: &Dir,
    stage: &Dir,
    staging: tempfile::TempDir,
    old: FileContent,
    bytes: &[u8],
) -> Result<()> {
    let err = |e| Error::io(6, "hat.yaml", e);
    let name = OsStr::new("hat.yaml");
    let new = stage.write_new(name, bytes, old.mode).map_err(err)?;
    if !matches!(dir.entry(Path::new(name)).map_err(err)?,Some(Entry::File(f)) if f.stamp==old.stamp)
    {
        return Err(Error::conflict("hat.yaml changed; retry the import"));
    }
    if let Err(e) = stage.exchange(name, dir, name) {
        // The swap may have succeeded even if the subsequent directory sync failed.
        let backup = staging.keep();
        return Err(Error::new(
            6,
            format!(
                "could not finish publishing hat.yaml: {e}; inspect {}",
                backup.display()
            ),
        ));
    }
    if matches!(stage.entry(Path::new(name)),Ok(Some(Entry::File(f))) if f.stamp==old.stamp && f.mode==old.mode)
    {
        return Ok(());
    }
    let backup = staging.keep();
    if matches!(dir.entry(Path::new(name)),Ok(Some(Entry::File(f))) if f.stamp==new) {
        stage.exchange(name, dir, name).map_err(err)?;
    }
    Err(Error::conflict(format!(
        "hat.yaml changed during import; inspect {} and retry",
        backup.display()
    )))
}
