use std::{collections::BTreeMap, ffi::OsStr, path::Path};

use serde::{Deserialize, Serialize};

use super::{
    Runtime,
    error::{Error, Result},
    fsops::{Dir, FilenameRules, Id, Node},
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

pub(super) fn validate_placement(
    store: &store::Store,
    files: &BTreeMap<String, SkillFile>,
    runtime: Runtime,
    filenames: &FilenameRules,
) -> Result<()> {
    #[derive(Default, Deserialize)]
    #[serde(default, rename_all = "kebab-case")]
    struct SkillHeader {
        name: Option<yaml_serde::Value>,
        description: Option<yaml_serde::Value>,
        disable_model_invocation: bool,
    }
    #[derive(Deserialize)]
    struct CodexMetadata {
        policy: Option<Policy>,
    }
    #[derive(Deserialize)]
    struct Policy {
        allow_implicit_invocation: Option<bool>,
    }

    let bytes = store::blob(&store.conn, &files["SKILL.md"].hash)?;
    let header = std::str::from_utf8(&bytes)
        .ok()
        .and_then(|text| super::markdown::frontmatter(text).ok())
        .map(|yaml| yaml.map(yaml_serde::from_str::<SkillHeader>).transpose());
    let header = match header {
        Some(Ok(header)) => header.unwrap_or_default(),
        _ if runtime == Runtime::ClaudeCode => SkillHeader::default(),
        _ => {
            return Err(Error::invalid(
                "SKILL.md must have readable YAML frontmatter for Codex",
            ));
        }
    };
    if runtime == Runtime::Codex {
        let name = header
            .name
            .as_ref()
            .and_then(yaml_serde::Value::as_str)
            .unwrap_or_default();
        let description = header
            .description
            .as_ref()
            .and_then(yaml_serde::Value::as_str)
            .unwrap_or_default();
        if name.trim().is_empty() || description.trim().is_empty() {
            return Err(Error::invalid(
                "SKILL.md must define a nonempty name and description for Codex",
            ));
        }
        // Codex counts Unicode characters after collapsing whitespace to single spaces.
        let name = name.split_whitespace().collect::<Vec<_>>().join(" ");
        if name.chars().count() > 64 {
            return Err(Error::invalid(
                "SKILL.md name must be at most 64 characters for Codex",
            ));
        }
    }
    let policy_path = "agents/openai.yaml";
    let policy = files.get(policy_path).or_else(|| {
        let key = filenames.key(policy_path);
        files
            .iter()
            .find(|(path, _)| filenames.key(path) == key)
            .map(|(_, file)| file)
    });
    let codex_manual = match policy {
        Some(file) => {
            let bytes = store::blob(&store.conn, &file.hash)?;
            let config: Option<CodexMetadata> = yaml_serde::from_slice(&bytes).map_err(|_| {
                Error::invalid("agents/openai.yaml must have a readable Codex invocation policy")
            })?;
            config
                .and_then(|config| config.policy)
                .and_then(|policy| policy.allow_implicit_invocation)
                == Some(false)
        }
        None => false,
    };
    match runtime {
        Runtime::ClaudeCode if codex_manual && !header.disable_model_invocation => {
            Err(Error::invalid(
                "manual-only Skill requires disable-model-invocation: true in SKILL.md for Claude Code",
            ))
        }
        Runtime::Codex if header.disable_model_invocation && !codex_manual => Err(Error::invalid(
            "manual-only Skill requires policy.allow_implicit_invocation: false in agents/openai.yaml for Codex",
        )),
        _ => Ok(()),
    }
}

pub(super) fn collect(
    root: &Dir,
    source: &str,
    bytes: &mut BTreeMap<String, Vec<u8>>,
) -> Result<BTreeMap<String, SkillFile>> {
    let mut files = BTreeMap::new();
    visit_files(root, source, &mut |dir, path, name, id| {
        let file = dir
            .read_file(name, id, None)
            .map_err(|e| Error::io(4, format!("{source}/{path}"), e))?;
        let hash = file.stamp.sha256;
        bytes.entry(hash.clone()).or_insert(file.bytes);
        files.insert(
            path.to_owned(),
            SkillFile {
                hash,
                executable: file.stamp.executable,
            },
        );
        Ok(())
    })?;
    if !files.contains_key("SKILL.md") {
        return Err(Error::invalid(format!("missing {source}/SKILL.md")));
    }
    Ok(files)
}

pub(super) fn visit_files(
    root: &Dir,
    source: &str,
    visit: &mut impl FnMut(&Dir, &str, &OsStr, Id) -> Result<()>,
) -> Result<()> {
    let dir = root
        .branch(Path::new(source))
        .map_err(|e| Error::io(4, source, e))?;
    walk(&dir, source, "", visit)
}

fn walk(
    dir: &Dir,
    source: &str,
    prefix: &str,
    visit: &mut impl FnMut(&Dir, &str, &OsStr, Id) -> Result<()>,
) -> Result<()> {
    for name in dir.names().map_err(|e| Error::io(4, source, e))? {
        let path = format!("{prefix}{name}");
        let at = format!("{source}/{path}");
        let name = OsStr::new(&name);
        match dir.node(name).map_err(|e| Error::io(4, &at, e))? {
            Some(Node::File(id)) => visit(dir, &path, name, id)?,
            Some(Node::Directory(_)) => {
                let child = dir
                    .branch(Path::new(name))
                    .map_err(|e| Error::io(4, &at, e))?;
                walk(&child, source, &format!("{path}/"), visit)?;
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
