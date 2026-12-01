use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
};

use super::{Manifest, Rule, parse_manifest};
use crate::core::{
    Error, Result,
    fsops::{Dir, Entry, Node, bounded_entry},
    skills,
};

pub(crate) fn editable_files(path: &Path, id: &str) -> Result<Vec<String>> {
    let dir = Dir::open(path).map_err(|e| Error::io(4, path.display(), e))?;
    let Some(Entry::File(file)) =
        bounded_entry(path, &path.join("hat.yaml")).map_err(|e| Error::io(4, "hat.yaml", e))?
    else {
        return Err(Error::invalid("expected a regular hat.yaml"));
    };
    let manifest: Manifest<Rule> = parse_manifest(&file.bytes)?;
    if manifest.id != id {
        return Err(Error::conflict(
            "the working directory now contains a different hat",
        ));
    }
    let mut assets = Vec::new();
    for rule in manifest.assets {
        if rule.from == "self" && matches!(rule.kind.as_str(), "instructions" | "skills") {
            rule.expand(&dir, &mut assets)?;
        }
    }
    let mut files = BTreeSet::new();
    for asset in assets {
        if asset.kind == "skills" {
            skills::visit_files(&dir, &asset.path, &mut |_, child, _, _| {
                files.insert(format!("{}/{child}", asset.path));
                Ok(())
            })?;
        } else {
            files.insert(asset.path);
        }
    }
    if files.is_empty() {
        return Err(Error::invalid(
            "this hat has no local instructions or Skill files to edit",
        ));
    }
    Ok(files.into_iter().collect())
}

pub(crate) fn editor_path(root: &Path, relative: &str) -> Result<PathBuf> {
    let dir = Dir::open(root).map_err(|e| Error::io(4, root.display(), e))?;
    let actual =
        std::fs::canonicalize(root.join(relative)).map_err(|e| Error::io(4, relative, e))?;
    let child = actual
        .strip_prefix(root)
        .map_err(|_| Error::invalid(format!("{relative} points outside the hat directory")))?;
    let (parent, name) = dir.parent(child).map_err(|e| Error::io(4, relative, e))?;
    if let Some(Node::File(id)) = parent.node(name).map_err(|e| Error::io(4, relative, e))?
        && parent
            .read_digest(name, id)
            .map_err(|e| Error::io(4, relative, e))?
            .privately_owned
    {
        return Ok(actual);
    }
    Err(Error::invalid(format!(
        "{relative} must be a regular file owned by you with no other hard links"
    )))
}
