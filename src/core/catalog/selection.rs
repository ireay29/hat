use std::{collections::BTreeSet, ffi::OsStr, path::Path};

use serde::{Deserialize, Deserializer};

use super::Asset;
use crate::core::{
    Error, Result,
    fsops::{Dir, Node},
    skills,
};

#[derive(Deserialize)]
#[serde(try_from = "RawRule")]
pub(in crate::core) struct Rule {
    pub(super) from: String,
    pub(super) kind: String,
    selection: Selection,
}

enum Selection {
    Path(String),
    All { exclude: BTreeSet<String> },
}

#[derive(Deserialize)]
struct RawRule {
    from: String,
    kind: String,
    #[serde(default, deserialize_with = "present")]
    path: Option<String>,
    #[serde(default, deserialize_with = "present")]
    all: Option<bool>,
    #[serde(default, deserialize_with = "present")]
    exclude: Option<Vec<String>>,
}

// An omitted field is optional. An explicitly supplied null is an invalid selector.
fn present<'de, D: Deserializer<'de>, T: Deserialize<'de>>(
    d: D,
) -> std::result::Result<Option<T>, D::Error> {
    T::deserialize(d).map(Some)
}

pub(super) fn validate_kind(kind: &str) -> Result<()> {
    if matches!(kind, "instructions" | "skills" | "agents" | "mcp") {
        Ok(())
    } else {
        Err(Error::invalid(
            "expected an instructions, skills, agents or mcp asset",
        ))
    }
}

pub(super) fn validate_path(kind: &str, path: &str) -> Result<()> {
    let valid = if kind == "instructions" {
        !path.is_empty()
            && Path::new(path)
                .components()
                .all(|c| matches!(c, std::path::Component::Normal(_)))
    } else {
        skills::relative(path)
    };
    if !valid {
        return Err(Error::invalid(format!(
            "asset must be a relative path inside the hat: {path}"
        )));
    }
    Ok(())
}

fn group_path(kind: &str, path: &str) -> bool {
    let Some((folder, relative)) = path.split_once('/') else {
        return false;
    };
    if folder != kind || !skills::relative(relative) {
        return false;
    }
    if kind == "skills" {
        return !relative.contains('/');
    }
    Path::new(relative)
        .extension()
        .is_some_and(|ext| match kind {
            "instructions" => ext.eq_ignore_ascii_case("md"),
            "agents" | "mcp" => ext.eq_ignore_ascii_case("yaml") || ext.eq_ignore_ascii_case("yml"),
            _ => false,
        })
}

impl TryFrom<RawRule> for Rule {
    type Error = Error;

    fn try_from(raw: RawRule) -> Result<Self> {
        validate_kind(&raw.kind)?;
        let selection = match (raw.path, raw.all, raw.exclude) {
            (Some(path), None, None) => {
                validate_path(&raw.kind, &path)?;
                Selection::Path(path)
            }
            (None, Some(true), paths) => {
                let paths = paths.unwrap_or_default();
                for path in &paths {
                    if !group_path(&raw.kind, path) {
                        return Err(Error::invalid(format!(
                            "exclude must name a relative asset path under {}/: {path}",
                            raw.kind
                        )));
                    }
                }
                Selection::All {
                    exclude: paths.into_iter().collect(),
                }
            }
            _ => {
                return Err(Error::invalid(
                    "select one path or use all: true with an optional exclude list",
                ));
            }
        };
        Ok(Self {
            from: raw.from,
            kind: raw.kind,
            selection,
        })
    }
}

impl Rule {
    pub(super) fn local_group_dir(&self) -> Option<&str> {
        (self.from == "self" && self.is_group()).then_some(&self.kind)
    }

    pub(super) fn is_group(&self) -> bool {
        matches!(self.selection, Selection::All { .. })
    }

    pub(in crate::core) fn includes_import(&self, kind: &str, path: &str) -> bool {
        self.from == "self"
            && self.kind == kind
            && group_path(kind, path)
            && matches!(&self.selection, Selection::All { exclude } if !exclude.contains(path))
    }

    pub(in crate::core) fn reason(
        &self,
        source: &str,
        kind: &str,
        path: &str,
    ) -> Option<&'static str> {
        if self.from != source || self.kind != kind {
            return None;
        }
        match &self.selection {
            Selection::Path(selected) if selected == path => Some("Listed by path in hat.yaml"),
            Selection::All { exclude } if group_path(kind, path) && !exclude.contains(path) => {
                Some("Included by all: true in hat.yaml")
            }
            _ => None,
        }
    }

    pub(super) fn expand(&self, root: &Dir, assets: &mut Vec<Asset>) -> Result<()> {
        let paths = match &self.selection {
            Selection::Path(path) => vec![path.clone()],
            Selection::All { exclude } => {
                let dir = root
                    .branch(Path::new(&self.kind))
                    .map_err(|e| Error::io(4, format!("{}/{}", self.from, self.kind), e))?;
                let mut paths = Vec::new();
                self.discover(&dir, &self.kind, exclude, &mut paths)?;
                paths.sort();
                paths
            }
        };
        assets.extend(paths.into_iter().map(|path| Asset {
            from: self.from.clone(),
            kind: self.kind.clone(),
            path,
        }));
        Ok(())
    }

    fn discover(
        &self,
        dir: &Dir,
        prefix: &str,
        exclude: &BTreeSet<String>,
        paths: &mut Vec<String>,
    ) -> Result<()> {
        for name in dir.names().map_err(|e| Error::io(4, prefix, e))? {
            let path = format!("{prefix}/{name}");
            let node = dir
                .node(OsStr::new(&name))
                .map_err(|e| Error::io(4, &path, e))?;
            match node {
                Some(Node::Directory(_)) if self.kind != "skills" => {
                    let child = dir
                        .branch(Path::new(&name))
                        .map_err(|e| Error::io(4, &path, e))?;
                    self.discover(&child, &path, exclude, paths)?;
                }
                Some(_) if exclude.contains(&path) => {}
                Some(Node::Directory(_)) => paths.push(path),
                Some(Node::Other(_)) if self.kind == "skills" => {
                    return Err(Error::invalid(format!(
                        "expected a regular Skill directory at {path}"
                    )));
                }
                Some(_) if self.kind != "skills" && group_path(&self.kind, &path) => {
                    paths.push(path)
                }
                Some(_) => {}
                None => {
                    return Err(Error::conflict(format!(
                        "{path} changed while being read; retry"
                    )));
                }
            }
        }
        Ok(())
    }
}
