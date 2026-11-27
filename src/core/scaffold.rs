use std::{
    fs, io,
    path::{Path, PathBuf},
};

use super::{Error, Result, catalog, fsops::Dir, store};

pub fn create(name: Option<&str>, kind: &str, destination: Option<&Path>) -> Result<PathBuf> {
    let id = match (kind, name) {
        ("closet", None) => None,
        ("closet", Some(_)) => {
            return Err(Error::invalid(
                "create --kind closet takes no hat name; use --dir to choose a directory",
            ));
        }
        ("hat", Some(name)) => {
            let id = if name.contains('/') {
                name.to_owned()
            } else {
                format!("local/{name}")
            };
            catalog::validate_id(&id)?;
            Some(id)
        }
        ("hat", None) => return Err(Error::invalid("create requires a hat name")),
        _ => return Err(Error::invalid("--kind must be hat or closet")),
    };
    let target = match destination {
        Some(path) => std::path::absolute(path).map_err(|e| Error::io(2, path.display(), e))?,
        None => {
            let home = store::user_home()?.join(".hat");
            match &id {
                Some(id) => home.join("my-hats").join(catalog::short_name(id)),
                None => home.join("closet"),
            }
        }
    };
    let (Some(parent), Some(leaf)) = (target.parent(), target.file_name()) else {
        return Err(Error::invalid("--dir requires a new directory path"));
    };
    let io_error = |e| Error::io(6, target.display(), e);
    let conflict = || {
        Error::conflict(format!("{} already exists", target.display()))
            .with_action("Choose another directory with --dir.")
    };
    fs::create_dir_all(parent).map_err(io_error)?;
    let parent = fs::canonicalize(parent).map_err(io_error)?;
    let dir = Dir::open(&parent).map_err(io_error)?;
    if dir.node(leaf).map_err(io_error)?.is_some() {
        return Err(conflict());
    }
    // Publish a complete directory in one exclusive rename, including when two
    // creators race for the same name. A failed write only affects the staging directory.
    let staging = tempfile::Builder::new()
        .prefix(".hat-create-")
        .tempdir_in(&parent)
        .map_err(io_error)?;
    if let Some(id) = id {
        fs::create_dir(staging.path().join("instructions")).map_err(io_error)?;
        fs::write(
            staging.path().join("instructions/main.md"),
            "Explain the reasoning behind your recommendations.\n",
        )
        .map_err(io_error)?;
        let manifest = format!(
            r#"schema_version: 1
id: {id}
version: "0.1.0"
lifecycle: draft
runtimes: [claude-code, codex]
assets:
  - {{ from: self, kind: instructions, path: instructions/main.md }}
"#
        );
        fs::write(staging.path().join("hat.yaml"), manifest).map_err(io_error)?;
    } else {
        for subdir in ["instructions", "skills", "agents", "mcp"] {
            fs::create_dir(staging.path().join(subdir)).map_err(io_error)?;
        }
    }
    let staged_name = staging.path().file_name().expect("named staging directory");
    dir.rename_new(staged_name, &dir, leaf).map_err(|e| {
        if e.kind() == io::ErrorKind::AlreadyExists {
            conflict()
        } else {
            io_error(e)
        }
    })?;
    let _ = staging.keep();
    Ok(parent.join(leaf))
}
