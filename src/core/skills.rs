use std::{collections::BTreeMap, ffi::OsStr, path::Path};

use serde::{Deserialize, Serialize};

use super::{
    Runtime,
    error::{Error, Result},
    fsops::{Dir, Node},
    store,
};

pub(super) fn relative(path: &str) -> bool {
    path.split('/')
        .all(|part| !matches!(part, "" | "." | "..") && !part.contains('\0'))
}

impl Runtime {
    pub(super) fn skill_dir(self) -> &'static str {
        match self {
            Self::ClaudeCode => ".claude/skills",
            Self::Codex => ".agents/skills",
        }
    }

    pub(super) fn allows_path(self, path: &str, directory: bool) -> bool {
        if !relative(path) {
            return false;
        }
        let path = Path::new(path);
        if directory {
            Path::new(self.output())
                .ancestors()
                .skip(1)
                .any(|p| p == path)
                || Path::new(self.agent_dir()).starts_with(path)
                || Path::new(self.skill_dir()).starts_with(path)
                || path.starts_with(self.skill_dir())
        } else {
            path == Path::new(self.mcp_path())
                || self.is_agent_path(path)
                || path == Path::new(self.output())
                || path
                    .strip_prefix(self.skill_dir())
                    .is_ok_and(|p| p.components().count() >= 2)
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub(super) struct SkillFile {
    pub hash: String,
    pub executable: bool,
}

// Keys are source paths relative to the manifest, then to the Skill directory.
pub(super) type Index = BTreeMap<String, BTreeMap<String, SkillFile>>;

pub(super) fn collect(
    root: &Dir,
    source: &str,
    bytes: &mut BTreeMap<String, Vec<u8>>,
) -> Result<BTreeMap<String, SkillFile>> {
    let dir = root
        .branch(Path::new(source))
        .map_err(|e| Error::io(4, source, e))?;
    let mut files = BTreeMap::new();
    walk(&dir, source, "", &mut files, bytes)?;
    if !files.contains_key("SKILL.md") {
        return Err(Error::invalid(format!("missing {source}/SKILL.md")));
    }
    Ok(files)
}

fn walk(
    dir: &Dir,
    source: &str,
    prefix: &str,
    files: &mut BTreeMap<String, SkillFile>,
    bytes: &mut BTreeMap<String, Vec<u8>>,
) -> Result<()> {
    for name in dir.names().map_err(|e| Error::io(4, source, e))? {
        let path = format!("{prefix}{name}");
        let at = format!("{source}/{path}");
        let name = OsStr::new(&name);
        match dir.node(name).map_err(|e| Error::io(4, &at, e))? {
            Some(Node::File(id)) => {
                let file = dir
                    .read_file(name, id, None)
                    .map_err(|e| Error::io(4, &at, e))?;
                let hash = file.stamp.sha256;
                bytes.entry(hash.clone()).or_insert(file.bytes);
                files.insert(
                    path,
                    SkillFile {
                        hash,
                        executable: file.stamp.executable,
                    },
                );
            }
            Some(Node::Directory(_)) => {
                let child = dir
                    .branch(Path::new(name))
                    .map_err(|e| Error::io(4, &at, e))?;
                walk(&child, source, &format!("{path}/"), files, bytes)?;
            }
            _ => {
                return Err(Error::invalid(format!(
                    "expected a regular file or directory at {at}"
                )));
            }
        }
    }
    Ok(())
}

pub(super) fn load(store: &store::Store, hash: &str) -> Result<Index> {
    let index: Index = serde_json::from_slice(&store::blob(&store.conn, hash)?)
        .map_err(|e| Error::new(5, format!("invalid stored Skill index: {e}")))?;
    if index.is_empty()
        || index.iter().any(|(src, files)| {
            !relative(src) || !files.contains_key("SKILL.md") || files.keys().any(|p| !relative(p))
        })
    {
        return Err(Error::new(5, "invalid paths in stored Skill index"));
    }
    Ok(index)
}
