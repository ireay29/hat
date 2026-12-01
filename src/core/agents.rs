use std::{collections::BTreeMap, io, path::Path};

use rusqlite::Connection;
use serde::{Deserialize, Serialize};

use super::{
    Runtime,
    error::{Error, Result},
    fsops::{Dir, Node},
    store,
};

/// The original source is immutable. Its public name also identifies the output on removal.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
pub struct AgentPin {
    pub name: String,
    pub sha256: String,
}

pub(super) type Pins = BTreeMap<String, AgentPin>;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Definition {
    #[serde(default)]
    pub name: String,
    description: String,
    instructions: String,
}

fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

impl Definition {
    pub fn parse(path: &str, bytes: &[u8]) -> Result<Self> {
        let mut value: Self = yaml_serde::from_slice(bytes)
            .map_err(|e| Error::invalid(format!("{path}: invalid Agent definition: {e}")))?;
        if value.name.is_empty() {
            value.name = Path::new(path)
                .file_stem()
                .and_then(|p| p.to_str())
                .unwrap_or_default()
                .to_owned();
        }
        if !valid_name(&value.name) {
            return Err(Error::invalid(format!(
                "{path}: Agent names must use lowercase letters, digits or hyphens"
            )));
        }
        if value.description.trim().is_empty() || value.instructions.trim().is_empty() {
            return Err(Error::invalid(format!(
                "{path}: an Agent requires a description and instructions"
            )));
        }
        Ok(value)
    }
}

fn claude_name(name: &str) -> bool {
    valid_name(name) && !name.starts_with('-') && name.len() <= 256
}

impl AgentPin {
    pub fn output(&self, runtime: Runtime) -> String {
        format!(
            "{}/{}.{}",
            runtime.agent_dir(),
            self.name,
            runtime.agent_extension()
        )
    }

    pub fn render_v1(&self, conn: &Connection, source: &str, runtime: Runtime) -> Result<Vec<u8>> {
        let agent = Definition::parse(source, &store::blob(conn, &self.sha256)?)
            .map_err(|e| Error::new(5, e.message))?;
        if agent.name != self.name {
            return Err(Error::new(
                5,
                format!("inconsistent pinned Agent name for {source}"),
            ));
        }
        let mut fields = BTreeMap::from([
            ("name", agent.name.as_str()),
            ("description", agent.description.as_str()),
        ]);
        let text = match runtime {
            Runtime::ClaudeCode => {
                if !claude_name(&agent.name) {
                    return Err(Error::invalid(format!(
                        "{source}: Claude Code Agent name must not start with a hyphen or exceed 256 characters"
                    )));
                }
                let header =
                    yaml_serde::to_string(&fields).map_err(|e| Error::new(5, e.to_string()))?;
                format!("---\n{header}---\n{}", agent.instructions)
            }
            Runtime::Codex => {
                fields.insert("developer_instructions", &agent.instructions);
                toml::to_string(&fields).map_err(|e| Error::new(5, e.to_string()))?
            }
        };
        Ok(text.into_bytes())
    }
}

impl Runtime {
    pub(super) fn agent_dir(self) -> &'static str {
        match self {
            Self::ClaudeCode => ".claude/agents",
            Self::Codex => ".codex/agents",
        }
    }

    /// Other filenames can declare the same public role in their metadata.
    pub(super) fn project_agent_names(self, project: &Dir) -> io::Result<Vec<(String, String)>> {
        let dir = match project.branch(Path::new(self.agent_dir())) {
            Ok(dir) => dir,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(e),
        };
        let mut found = Vec::new();
        self.read_names(&dir, self.agent_dir(), &mut found)?;
        Ok(found)
    }

    fn read_names(
        self,
        dir: &Dir,
        prefix: &str,
        found: &mut Vec<(String, String)>,
    ) -> io::Result<()> {
        #[derive(Deserialize)]
        struct Header {
            name: String,
        }
        #[derive(Deserialize)]
        struct ClaudeHeader {
            name: String,
            description: String,
        }
        for file in dir.names()? {
            let path = Path::new(&file);
            let node = dir.node(path.as_os_str())?;
            let relative = format!("{prefix}/{file}");
            if self == Self::ClaudeCode && matches!(node, Some(Node::Directory(_))) {
                self.read_names(&dir.branch(path)?, &relative, found)?;
                continue;
            }
            if path.extension().and_then(|e| e.to_str()) != Some(self.agent_extension()) {
                continue;
            }
            let Some(Node::File(id)) = node else {
                return Err(io::Error::other(format!(
                    "cannot verify Agent definition {relative}"
                )));
            };
            let content = dir.read_file(path.as_os_str(), id, Some(8 * 1024 * 1024))?;
            let Ok(text) = std::str::from_utf8(&content.bytes) else {
                continue;
            };
            let name = match self {
                Self::Codex => toml::from_str::<Header>(text)
                    .ok()
                    .map(|header| header.name),
                Self::ClaudeCode => super::markdown::frontmatter(text)
                    .ok()
                    .flatten()
                    .and_then(|yaml| yaml_serde::from_str::<ClaudeHeader>(yaml).ok())
                    .filter(|header| {
                        claude_name(&header.name) && !header.description.trim().is_empty()
                    })
                    .map(|header| header.name),
            };
            if let Some(name) = name {
                found.push((name, relative));
            }
        }
        Ok(())
    }

    fn agent_extension(self) -> &'static str {
        match self {
            Self::ClaudeCode => "md",
            Self::Codex => "toml",
        }
    }

    pub(super) fn is_agent_path(self, path: &Path) -> bool {
        path.parent() == Some(Path::new(self.agent_dir()))
            && path.extension().and_then(|s| s.to_str()) == Some(self.agent_extension())
            && path
                .file_stem()
                .and_then(|s| s.to_str())
                .is_some_and(valid_name)
    }
}

pub(super) fn registered(conn: &Connection, manifest: &str) -> Result<Pins> {
    let mut query =
        conn.prepare("SELECT path, name, digest FROM agent_assets WHERE manifest = ?1")?;
    Ok(query
        .query_map([manifest], |row| {
            Ok((
                row.get(0)?,
                AgentPin {
                    name: row.get(1)?,
                    sha256: row.get(2)?,
                },
            ))
        })?
        .collect::<rusqlite::Result<_>>()?)
}
