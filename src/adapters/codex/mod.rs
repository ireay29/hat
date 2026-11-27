use std::path::Path;

use crate::core::RenderedInstruction;

pub(crate) fn render_instruction(
    instruction: &[u8],
    existing_agents: Option<&[u8]>,
) -> RenderedInstruction {
    let mut content = instruction.to_vec();
    if let Some(existing) = existing_agents.filter(|bytes| !bytes.is_empty()) {
        crate::core::separate_instructions(&mut content);
        content.extend_from_slice(existing);
    }

    RenderedInstruction {
        path: Path::new(OUTPUT),
        content,
    }
}

use serde::Deserialize;
use std::{env, fs, io, path::PathBuf};

use crate::core::error::{Error, Result};
use crate::core::fsops::{Entry, bounded_entry};

pub(crate) const INPUT: &str = "AGENTS.md";
pub(crate) const OUTPUT: &str = "AGENTS.override.md";
const DEFAULT_LIMIT: usize = 32 * 1024;

#[derive(Default, Deserialize)]
struct Config {
    project_doc_max_bytes: Option<usize>,
    project_doc_fallback_filenames: Option<Vec<String>>,
    project_root_markers: Option<Vec<String>>,
}

pub(crate) fn instruction_budget(project: &Path, existing: Option<&[u8]>) -> Result<usize> {
    let home = env::var_os("CODEX_HOME")
        .map(PathBuf::from)
        .or_else(|| env::var_os("HOME").map(|home| PathBuf::from(home).join(".codex")));
    let global = home
        .as_ref()
        .map(|home| load_config(&home.join("config.toml"), None))
        .transpose()?
        .unwrap_or_default();
    let mut limit = global.project_doc_max_bytes.unwrap_or(DEFAULT_LIMIT);
    let mut names = global.project_doc_fallback_filenames.unwrap_or_default();

    let markers = global
        .project_root_markers
        .unwrap_or_else(|| vec![".git".into()]);
    let root = project_root(project, &markers)?;
    let layers: Vec<_> = project
        .ancestors()
        .take_while(|path| *path != root)
        .chain(std::iter::once(root))
        .collect();
    for directory in layers.iter().rev() {
        let local = load_config(&directory.join(".codex/config.toml"), Some(root))?;
        if let Some(value) = local.project_doc_max_bytes {
            // Trust can disable repository configuration. Both limits must allow the output.
            limit = limit.min(value);
        }
        if let Some(fallbacks) = local.project_doc_fallback_filenames {
            names.extend(fallbacks);
        }
    }
    names.retain(|name| !matches!(name.as_str(), "" | "AGENTS.md" | "AGENTS.override.md"));
    for name in &names {
        if !is_filename(name) {
            return Err(Error::invalid(format!(
                "unsupported Codex fallback instruction filename {name:?}"
            )));
        }
    }

    if existing.is_none()
        && first_instruction(root, project, names.iter().map(String::as_str))?
            .is_some_and(|size| size > 0)
    {
        return Err(Error::invalid(
            "a nonstandard Codex fallback instruction would be hidden; preserve it in AGENTS.md first",
        ));
    }

    let mut used = 0_usize;
    // The global instructions are loaded separately from the project instructions.
    for directory in layers.into_iter().filter(|directory| *directory != project) {
        let choices = ["AGENTS.override.md", INPUT]
            .into_iter()
            .chain(names.iter().map(String::as_str));
        if let Some(bytes) = first_instruction(root, directory, choices)? {
            used = used.saturating_add(bytes);
        }
    }
    Ok(limit.saturating_sub(used))
}

fn project_root<'a>(project: &'a Path, markers: &[String]) -> Result<&'a Path> {
    if let Some(name) = markers.iter().find(|name| !is_filename(name)) {
        return Err(Error::invalid(format!(
            "unsupported Codex project root marker {name:?}"
        )));
    }
    for directory in project.ancestors() {
        for marker in markers {
            let path = directory.join(marker);
            if path
                .try_exists()
                .map_err(|e| Error::io(2, path.display(), e))?
            {
                return Ok(directory);
            }
        }
    }
    Ok(project)
}

fn is_filename(name: &str) -> bool {
    Path::new(name).file_name().is_some_and(|part| part == name)
}

fn load_config(path: &Path, project_root: Option<&Path>) -> Result<Config> {
    let contents = if let Some(root) = project_root {
        match bounded_entry(root, path).map_err(|e| Error::io(2, path.display(), e))? {
            None => return Ok(Config::default()),
            Some(Entry::File(file)) => String::from_utf8(file.bytes)
                .map_err(|_| Error::invalid(format!("{} must contain UTF-8", path.display())))?,
            Some(_) => {
                return Err(Error::invalid(format!(
                    "expected a regular file: {}",
                    path.display()
                )));
            }
        }
    } else {
        match fs::read_to_string(path) {
            Ok(contents) => contents,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Config::default()),
            Err(e) => return Err(Error::io(2, path.display(), e)),
        }
    };
    toml::from_str(&contents).map_err(|e| {
        Error::invalid(format!(
            "cannot check Codex instruction settings in {}: {}",
            path.display(),
            e.message()
        ))
    })
}

fn first_instruction<'a>(
    root: &Path,
    directory: &Path,
    names: impl Iterator<Item = &'a str>,
) -> Result<Option<usize>> {
    for name in names {
        let path = directory.join(name);
        match bounded_entry(root, &path).map_err(|e| Error::io(2, path.display(), e))? {
            Some(Entry::File(file)) => {
                let bytes = file.bytes;
                let size = if String::from_utf8_lossy(&bytes).trim().is_empty() {
                    0
                } else {
                    bytes.len()
                };
                return Ok(Some(size));
            }
            Some(Entry::Other) => {
                return Err(Error::invalid(format!(
                    "cannot safely read instruction {}",
                    path.display()
                )));
            }
            _ => {}
        }
    }
    Ok(None)
}
