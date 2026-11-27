use std::{
    collections::{BTreeMap, BTreeSet},
    fs, io,
    path::{Path, PathBuf},
};

use serde::Deserialize;

use super::{
    Error, Result, catalog,
    fsops::{Dir, Entry},
    store::{self, Store},
};

/// A directory supplied explicitly, or a directory selected by its manifest ID.
pub(crate) enum Target {
    Directory {
        path: PathBuf,
        id: Option<String>,
    },
    Installed {
        path: PathBuf,
        id: String,
        store: Store,
    },
}

#[derive(Deserialize)]
struct Identity {
    id: String,
}

pub(super) fn manifest_id(bytes: &[u8]) -> Result<String> {
    let identity: Identity = serde_yaml_ng::from_slice(bytes)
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
        let explicit = || Self::directory(argument);
        let Some(name) = argument.to_str() else {
            return Ok(explicit());
        };
        let qualified = if name.contains('/') {
            name.to_owned()
        } else {
            format!("local/{name}")
        };
        if catalog::validate_id(&qualified).is_err() {
            return Ok(explicit());
        }
        let store = Store::read(&store::data_dir()?)?;
        let mut ids = match &store {
            Some(store) => catalog::registered_ids(&store.conn)?,
            None => Default::default(),
        };
        let exists = argument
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
        // The home itself can be an OS alias, such as /var -> /private/var.
        let home = match fs::canonicalize(&home) {
            Ok(path) => path,
            Err(e) if e.kind() == io::ErrorKind::NotFound => home,
            Err(e) => return Err(Error::io(4, home.display(), e)),
        };
        let root = home.join(".hat/my-hats");
        let drafts = working_directories(&root, catalog::short_name(name))?;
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
        let short = root.join(catalog::short_name(&id));
        let path = match fs::symlink_metadata(&short) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => short,
            Ok(_) => root.join(id.replace('/', "+")),
            Err(e) => return Err(Error::io(4, short.display(), e)),
        };
        Ok(Self::Installed {
            path,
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
            Self::Installed { path, id, store } => {
                catalog::restore(&store, &id, &path, before_publish)?;
                Ok((path, Some(id)))
            }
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

fn working_directories(root: &Path, short: &str) -> Result<BTreeMap<String, PathBuf>> {
    let entries = match fs::read_dir(root) {
        Ok(entries) => entries,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(BTreeMap::new()),
        Err(e) => return Err(Error::io(4, root.display(), e)),
    };
    let mut drafts = BTreeMap::new();
    for entry in entries {
        let entry = entry.map_err(|e| Error::io(4, root.display(), e))?;
        let path = entry.path();
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        if name.starts_with('.') {
            continue;
        }
        let conventional =
            name == short || name.rsplit_once('+').is_some_and(|(_, part)| part == short);
        let manifest = Dir::open(&path).and_then(|dir| dir.entry(Path::new("hat.yaml")));
        let id = match manifest {
            Ok(Some(Entry::File(f))) => match manifest_id(&f.bytes) {
                Ok(id) if catalog::short_name(&id) == short => id,
                Err(error) if conventional => return Err(error),
                _ => continue,
            },
            Err(e) if conventional => return Err(Error::io(4, path.display(), e)),
            Ok(Some(_)) if conventional => {
                return Err(Error::invalid(format!(
                    "expected a regular hat.yaml in {}",
                    path.display()
                )));
            }
            _ => continue,
        };
        if drafts.insert(id.clone(), path).is_some() {
            return Err(Error::conflict(format!(
                "multiple working directories for {id}; use an explicit path"
            )));
        }
    }
    Ok(drafts)
}
