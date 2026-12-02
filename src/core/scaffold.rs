use std::{
    ffi::OsStr,
    fs, io,
    path::{Path, PathBuf},
};

use super::{
    Error, Result, authoring, catalog,
    fsops::{Dir, Node},
    store,
};

const CLOSET_PARTS: [&str; 4] = ["instructions", "skills", "agents", "mcp"];

pub(crate) fn hat_id(name: &str) -> Result<String> {
    let id = if name.contains('/') {
        name.to_owned()
    } else {
        format!("local/{name}")
    };
    catalog::validate_id(&id)?;
    Ok(id)
}

pub fn create(name: Option<&str>, kind: &str, destination: Option<&Path>) -> Result<PathBuf> {
    let id = match (kind, name) {
        ("closet", None) => None,
        ("closet", Some(_)) => {
            return Err(Error::invalid(
                "create --kind closet takes no hat name; use --dir to choose a directory",
            ));
        }
        ("hat", Some(name)) => Some(hat_id(name)?),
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
    let entry = dir.node(leaf).map_err(io_error)?;
    if id.is_none()
        && destination.is_none()
        && let Some(Node::Directory(expected)) = entry
    {
        let closet = dir.branch(Path::new(leaf)).map_err(io_error)?;
        if closet.id().map_err(io_error)? != expected {
            return Err(conflict());
        }
        let mut missing = Vec::new();
        for part in CLOSET_PARTS {
            let part = OsStr::new(part);
            match closet.node(part).map_err(io_error)? {
                None => missing.push(part),
                Some(Node::Directory(_)) => (),
                Some(_) => {
                    return Err(Error::conflict(format!(
                        "{} is not a directory",
                        target.join(part).display()
                    ))
                    .with_action(
                        "Choose another directory with --dir or move the conflicting entry.",
                    ));
                }
            }
        }
        if missing.is_empty() {
            return Err(conflict());
        }
        // An earlier registration or an interrupted create may have left this
        // standard closet incomplete. Its existing contents belong to the user.
        for part in missing {
            match closet.mkdir(part, 0o700) {
                Ok(()) => (),
                Err(e)
                    if e.kind() == io::ErrorKind::AlreadyExists
                        && matches!(
                            closet.node(part).map_err(io_error)?,
                            Some(Node::Directory(_))
                        ) => {}
                Err(e) => return Err(io_error(e)),
            }
        }
        if !matches!(dir.node(leaf).map_err(io_error)?, Some(Node::Directory(actual)) if expected == actual)
        {
            return Err(conflict());
        }
        return Ok(parent.join(leaf));
    }
    if entry.is_some() {
        return Err(conflict());
    }
    if destination.is_none()
        && let Some(id) = &id
    {
        authoring::check_new_draft_id(&parent, id)?;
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
        for subdir in CLOSET_PARTS {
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
