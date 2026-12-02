use std::{
    collections::{BTreeMap, BTreeSet},
    fs, io,
    path::{Path, PathBuf},
};

use serde::Deserialize;

use super::{
    Error, Result, catalog,
    fsops::{Entry, bounded_entry},
    store::{self, Store},
};

/// A directory supplied explicitly, or a directory selected by its manifest ID.
pub(crate) enum Target {
    Directory {
        path: PathBuf,
        id: Option<String>,
    },
    Installed {
        root: PathBuf,
        id: String,
        store: Store,
    },
}

#[derive(Deserialize)]
struct Identity {
    id: String,
}

pub(super) fn manifest_id(bytes: &[u8]) -> Result<String> {
    let identity: Identity = yaml_serde::from_slice(bytes)
        .map_err(|e| Error::invalid(format!("invalid hat.yaml: {e}")))?;
    catalog::validate_id(&identity.id)?;
    Ok(identity.id)
}

impl Target {
    pub fn directory(argument: &Path) -> Self {
        Self::Directory {
            path: argument.to_owned(),
            id: None,
        }
    }

    pub fn resolve(argument: &Path) -> Result<Self> {
        Self::resolve_target(argument, true)
    }

    pub fn named(name: &str) -> Result<Self> {
        Self::resolve_target(Path::new(name), false)
    }

    fn resolve_target(argument: &Path, allow_path: bool) -> Result<Self> {
        let explicit = || Self::directory(argument);
        let Some(name) = argument.to_str() else {
            return Ok(explicit());
        };
        let qualified = if name.contains('/') {
            name.to_owned()
        } else {
            format!("local/{name}")
        };
        if let Err(error) = catalog::validate_id(&qualified) {
            return if allow_path {
                Ok(explicit())
            } else {
                Err(error)
            };
        }
        let store = Store::read(&store::data_dir()?)?;
        let mut ids = match &store {
            Some(store) => catalog::registered_ids(&store.conn)?,
            None => Default::default(),
        };
        let exists = allow_path
            && argument
                .try_exists()
                .map_err(|e| Error::io(4, argument.display(), e))?;
        let home = match store::user_home() {
            Ok(home) => home,
            Err(_)
                if exists
                    && !ids
                        .iter()
                        .any(|id| id == name || catalog::short_name(id) == name) =>
            {
                return Ok(explicit());
            }
            Err(error) => return Err(error),
        };
        let root = working_root(home)?;
        let drafts = working_directories(&working_entries(&root)?, name)?;
        ids.extend(drafts.keys().cloned());
        if !ids
            .iter()
            .any(|id| id == name || catalog::short_name(id) == name)
        {
            if exists {
                return Ok(explicit());
            }
            return Err(
                Error::invalid(format!("no editable or installed hat named {name:?}"))
                    .with_action("Use an existing hat name or an explicit directory path."),
            );
        }
        let id = catalog::registered_name(name, &ids)?;
        let existing = drafts.get(&id);
        if exists
            && existing
                != Some(
                    &fs::canonicalize(argument).map_err(|e| Error::io(4, argument.display(), e))?,
                )
        {
            return Err(Error::conflict(format!("{name:?} matches both a hat and a directory"))
                .with_action(format!("Use ./{} for the directory, or run the command by hat name from another directory.", argument.display())));
        }
        if let Some(path) = existing {
            return Ok(Self::Directory {
                path: path.clone(),
                id: Some(id),
            });
        }
        Ok(Self::Installed {
            root,
            id,
            store: store.expect("registered ID came from this store"),
        })
    }

    pub fn for_import(
        self,
        before_publish: impl FnOnce(&Path) -> Result<()>,
    ) -> Result<(PathBuf, Option<String>)> {
        match self {
            Self::Directory { path, id } => Ok((path, id)),
            Self::Installed { root, id, store } => {
                let path = restoration_path(&root, &id)?;
                catalog::restore(&store, &id, &path, before_publish)?;
                Ok((path, Some(id)))
            }
        }
    }

    pub fn personal_copy(name: &str) -> Result<(PathBuf, String)> {
        match Self::resolve(Path::new(name))? {
            Self::Directory { path, id: Some(id) } => Ok((path, id)),
            Self::Installed { root, id, store } => {
                let path = restoration_path(&root, &id)?;
                catalog::restore(&store, &id, &path, |_| Ok(()))?;
                Ok((path, id))
            }
            Self::Directory { .. } => Err(Error::invalid(
                "expected a hat name, such as design or studio/design",
            )),
        }
    }

    pub fn install(self) -> Result<catalog::HatVersion> {
        match self {
            Self::Directory { path, id } => catalog::install_draft(&path, id.as_deref()),
            Self::Installed { id, store, .. } => {
                catalog::resolve(&store, &id, &BTreeSet::from([id.clone()]))
            }
        }
    }
}

fn working_root(home: PathBuf) -> Result<PathBuf> {
    // The home itself can be an OS alias, such as /var -> /private/var.
    let home = match fs::canonicalize(&home) {
        Ok(path) => path,
        Err(e) if e.kind() == io::ErrorKind::NotFound => home,
        Err(e) => return Err(Error::io(4, home.display(), e)),
    };
    Ok(home.join(".hat/my-hats"))
}

fn restoration_path(root: &Path, id: &str) -> Result<PathBuf> {
    for path in [
        root.join(catalog::short_name(id)),
        root.join(id.replace('/', "+")),
    ] {
        match fs::symlink_metadata(&path) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(path),
            Err(e) => return Err(Error::io(4, path.display(), e)),
            Ok(_) => (),
        }
    }
    Err(Error::conflict(format!(
        "the working directories for {id} already exist"
    )))
}

type WorkingEntries = BTreeMap<PathBuf, Result<Option<String>>>;

fn working_entries(root: &Path) -> Result<WorkingEntries> {
    let entries = match fs::read_dir(root) {
        Ok(entries) => entries,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(BTreeMap::new()),
        Err(e) => return Err(Error::io(4, root.display(), e)),
    };
    let err = |e| Error::io(4, root.display(), e);
    let mut paths = BTreeMap::new();
    for entry in entries {
        let entry = entry.map_err(err)?;
        if entry
            .file_name()
            .to_str()
            .is_some_and(|name| !name.starts_with('.'))
        {
            let path = entry.path();
            let identity = working_identity(&path);
            paths.insert(path, identity);
        }
    }
    Ok(paths)
}

fn working_identity(path: &Path) -> Result<Option<String>> {
    match bounded_entry(path, &path.join("hat.yaml")) {
        Ok(Some(Entry::File(file))) => manifest_id(&file.bytes).map(Some),
        Ok(Some(_)) => Err(Error::invalid("expected a regular hat.yaml")),
        Err(error) => Err(Error::io(4, "hat.yaml", error)),
        Ok(None) => Ok(None),
    }
}

pub(crate) fn import_names() -> Result<BTreeSet<String>> {
    let root = working_root(store::user_home()?)?;
    let entries = working_entries(&root)?;
    let store = Store::read(&store::data_dir()?)?;
    let _snapshot = store
        .as_ref()
        .map(|s| s.conn.unchecked_transaction())
        .transpose()?;
    let mut ids = match &store {
        Some(store) => catalog::registered_ids(&store.conn)?,
        None => BTreeSet::new(),
    };
    ids.extend(
        entries
            .values()
            .filter_map(|entry| entry.as_ref().ok()?.clone()),
    );
    let mut available = BTreeSet::new();
    for id in ids {
        // Use the same manifest checks and destination rules as a named import.
        let Ok(drafts) = working_directories(&entries, &id) else {
            continue;
        };
        if drafts.contains_key(&id) {
            available.insert(id);
        } else if let Some(store) = &store
            && restoration_path(&root, &id).is_ok()
            && catalog::can_restore(store, &id)?
        {
            available.insert(id);
        }
    }
    Ok(available)
}

pub(super) fn check_new_draft_id(root: &Path, id: &str) -> Result<()> {
    let entries = working_entries(root)?;
    let drafts =
        working_directories(&entries, id).map_err(|error| Error::conflict(error.message))?;
    if let Some(path) = drafts.get(id) {
        return Err(
            Error::conflict(format!("{id} already exists in {}", path.display()))
                .with_action("Use the existing draft or choose a different hat name."),
        );
    }
    Ok(())
}

pub(crate) fn check_unregistered_id(id: &str) -> Result<()> {
    if let Some(store) = Store::read(&store::data_dir()?)?
        && catalog::registered_ids(&store.conn)?.contains(id)
    {
        return Err(Error::conflict(format!("{id} already exists")));
    }
    Ok(())
}

fn working_directories(
    entries: &WorkingEntries,
    requested: &str,
) -> Result<BTreeMap<String, PathBuf>> {
    let short = catalog::short_name(requested);
    let qualified = requested.contains('/');
    let conventional_id = requested.replace('/', "+");
    let matches = |id: &str| {
        if qualified {
            id == requested
        } else {
            catalog::short_name(id) == short
        }
    };
    let mut drafts = BTreeMap::new();
    let mut short_folder_error = None;
    for (path, identity) in entries {
        let name = path
            .file_name()
            .and_then(|name| name.to_str())
            .expect("checked working directory name");
        let conventional = name == short
            || if qualified {
                name == conventional_id
            } else {
                name.rsplit_once('+').is_some_and(|(_, part)| part == short)
            };
        let path_error = |error: &Error| {
            Error::new(error.code, format!("{}: {}", path.display(), error.message))
                .with_action("Correct the working directory or use an explicit directory path.")
        };
        let id = match identity {
            Ok(Some(id)) if matches(id) => id,
            Err(error) if qualified && name == short => {
                // A short folder can belong to any namespace. Prefer a verified ID.
                short_folder_error = Some(path_error(error));
                continue;
            }
            Err(error) if conventional => return Err(path_error(error)),
            _ => continue,
        };
        if drafts.insert(id.clone(), path.clone()).is_some() {
            return Err(Error::conflict(format!(
                "multiple working directories for {id}; use an explicit path"
            )));
        }
    }
    if drafts.is_empty()
        && let Some(error) = short_folder_error
    {
        return Err(error);
    }
    Ok(drafts)
}
