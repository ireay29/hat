use std::{
    collections::{BTreeMap, BTreeSet},
    fmt, fs,
    io::{self, Write},
    os::unix::fs::OpenOptionsExt,
    path::Path,
};

use semver::Version;
use serde::{
    Deserialize, Deserializer, Serialize,
    de::{MapAccess, SeqAccess, Visitor, value},
};

use super::{
    Error, Renderer, Result, Runtime,
    catalog::{self, HatVersion},
    fsops::Id,
    mcp,
    plan::{Project, Selection, Stacks},
    snapshot::Snapshot,
    store::{self, Store},
    workflow::{check_pending, data_outside_project, lock_preview, missing_selection},
};

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct HatRef {
    id: String,
    version: String,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Apps {
    #[serde(rename = "claude-code")]
    claude_code: Vec<HatRef>,
    codex: Vec<HatRef>,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum Source {
    Local,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct LockedHat {
    source: Source,
    snapshot: Snapshot,
}

#[derive(Serialize)]
#[serde(untagged)]
enum SharedLock {
    Versioned(VersionedLock),
    Legacy(Vec<LockedHat>),
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct VersionedLock {
    render_version: u32,
    hats: Vec<LockedHat>,
}

impl<'de> Deserialize<'de> for SharedLock {
    fn deserialize<D: Deserializer<'de>>(decoder: D) -> std::result::Result<Self, D::Error> {
        struct LockVisitor;
        impl<'de> Visitor<'de> for LockVisitor {
            type Value = SharedLock;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("an array or a versioned lock object")
            }

            fn visit_seq<S: SeqAccess<'de>>(
                self,
                seq: S,
            ) -> std::result::Result<Self::Value, S::Error> {
                Vec::deserialize(value::SeqAccessDeserializer::new(seq)).map(SharedLock::Legacy)
            }

            fn visit_map<M: MapAccess<'de>>(
                self,
                map: M,
            ) -> std::result::Result<Self::Value, M::Error> {
                VersionedLock::deserialize(value::MapAccessDeserializer::new(map))
                    .map(SharedLock::Versioned)
            }
        }
        decoder.deserialize_any(LockVisitor)
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct SharedFile {
    schema_version: u32,
    selection: Apps,
    lock: SharedLock,
    environment_variables: BTreeSet<String>,
}

pub(super) struct SharedSelection {
    pub hats: Stacks,
    pub renderer: Renderer,
    pub file_id: Id,
    environment_variables: BTreeSet<String>,
}

fn environment_variables(store: &Store, hats: &Stacks) -> Result<BTreeSet<String>> {
    let mut names = BTreeSet::new();
    let mut seen = BTreeSet::new();
    for hat in hats.values().flatten() {
        if !seen.insert(&hat.id) {
            continue;
        }
        for (path, hash) in &hat.mcp {
            let bytes = store::blob(&store.conn, hash).map_err(|e| hat.material_error(path, e))?;
            let definition = mcp::Definition::parse(path, &bytes)
                .map_err(|e| hat.material_error(path, Error::new(5, e.message)))?;
            if let mcp::Definition::Stdio(stdio) = definition {
                names.extend(stdio.env_vars);
            }
        }
    }
    Ok(names)
}

impl SharedFile {
    fn from_selection(store: &Store, selected: &Selection) -> Result<Self> {
        let hats = &selected.hats;
        let refs = |runtime| {
            hats[&runtime]
                .iter()
                .map(|h| HatRef {
                    id: h.id.clone(),
                    version: h.version.clone(),
                })
                .collect()
        };
        let unique: BTreeMap<_, _> = hats.values().flatten().map(|h| (&h.id, h)).collect();
        if let Some(hat) = unique.values().find(|hat| hat.material_digest().is_none()) {
            return Err(Error::new(
                4,
                format!(
                    "the selection of {}@{} has no per-asset material record",
                    hat.id, hat.version
                ),
            )
            .with_action(
                "Install the original hat and select that registration again before exporting.",
            ));
        }
        Ok(Self {
            environment_variables: environment_variables(store, hats)?,
            schema_version: 3,
            selection: Apps {
                claude_code: refs(Runtime::ClaudeCode),
                codex: refs(Runtime::Codex),
            },
            lock: SharedLock::Versioned(VersionedLock {
                render_version: selected.render_version,
                hats: unique
                    .into_values()
                    .map(|h| LockedHat {
                        source: Source::Local,
                        snapshot: Snapshot::from(h),
                    })
                    .collect(),
            }),
        })
    }

    fn into_selection(self, file_id: Id) -> Result<SharedSelection> {
        let (renderer, entries) = match (self.schema_version, self.lock) {
            (1 | 2, SharedLock::Legacy(entries)) => (Renderer::V1, entries),
            (
                3,
                SharedLock::Versioned(VersionedLock {
                    render_version,
                    hats,
                }),
            ) => (Renderer::from_version(render_version)?, hats),
            (1..=3, _) => {
                return Err(Error::invalid(format!(
                    "invalid lock format for shared configuration version {}",
                    self.schema_version
                )));
            }
            (version, _) => {
                return Err(Error::invalid(format!(
                    "unsupported shared configuration version {version}"
                )));
            }
        };
        let mut lock = BTreeMap::new();
        for (index, entry) in entries.into_iter().enumerate() {
            let fail = |reason| Error::invalid(format!("lock snapshot #{}: {reason}", index + 1));
            let h = entry.snapshot;
            catalog::validate_id(&h.id)
                .map_err(|_| fail("invalid hat ID; expected namespace/name"))?;
            Version::parse(&h.version).map_err(|_| fail("invalid locked semantic version"))?;
            if self.schema_version >= 2
                && h.material_sha256.is_none()
                && h.asset_list_sha256.is_none()
            {
                return Err(fail("missing locked asset digest"));
            }
            let hashes = [&h.manifest_sha256, &h.instruction_sha256]
                .into_iter()
                .chain(h.asset_list_sha256.iter())
                .chain(h.material_sha256.iter())
                .chain(h.skills_sha256.iter())
                .chain(h.agents.values().map(|agent| &agent.sha256))
                .chain(h.mcp.values());
            if hashes.into_iter().any(|hash| !sha256(hash)) {
                return Err(fail("invalid locked SHA-256"));
            }
            if h.sources
                .values()
                .any(|source| source.assets.values().any(|hash| !sha256(hash)))
            {
                return Err(fail("invalid locked SHA-256 in sources.*.assets"));
            }
            if lock.insert(h.id.clone(), HatVersion::from(h)).is_some() {
                return Err(fail("a hat appears more than once in the lock"));
            }
        }
        let mut used = BTreeSet::new();
        let mut stacks = Stacks::new();
        for (runtime, refs) in [
            (Runtime::ClaudeCode, self.selection.claude_code),
            (Runtime::Codex, self.selection.codex),
        ] {
            let mut seen = BTreeSet::new();
            let mut stack = Vec::new();
            for (index, hat) in refs.into_iter().enumerate() {
                let pin = lock
                    .get(&hat.id)
                    .filter(|h| h.version == hat.version)
                    .ok_or_else(|| {
                        Error::invalid(format!(
                            "selection for {} at #{} disagrees with the lock",
                            runtime.name(),
                            index + 1
                        ))
                    })?;
                if !seen.insert(&pin.id) {
                    return Err(Error::invalid(format!(
                        "duplicate hat in {} selection at #{}",
                        runtime.name(),
                        index + 1
                    )));
                }
                used.insert(&pin.id);
                stack.push(pin.clone());
            }
            stacks.insert(runtime, stack);
        }
        if used.is_empty() || used.len() != lock.len() {
            return Err(Error::invalid(
                "the lock must contain exactly the selected hats",
            ));
        }
        Ok(SharedSelection {
            hats: stacks,
            renderer,
            file_id,
            environment_variables: self.environment_variables,
        })
    }
}

fn sha256(hash: &str) -> bool {
    hash.len() == 64
        && hash
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

pub(super) fn read(path: &Path) -> Result<SharedSelection> {
    let err = |e| Error::io(4, path.display(), e);
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(path)
        .map_err(err)?;
    let metadata = file.metadata().map_err(err)?;
    if !metadata.is_file() {
        return Err(Error::invalid(format!(
            "{} is not a regular file",
            path.display()
        )));
    }
    let invalid = |reason: &str| {
        Error::invalid(format!(
            "invalid shared configuration {}: {reason}",
            path.display()
        ))
    };
    let shared: SharedFile =
        serde_json::from_reader(io::BufReader::new(file)).map_err(|error| {
            let detail = error.to_string();
            let kind = match error.classify() {
                serde_json::error::Category::Io => "file read failed",
                serde_json::error::Category::Syntax => "invalid JSON syntax",
                serde_json::error::Category::Eof => "incomplete JSON",
                serde_json::error::Category::Data if detail.starts_with("duplicate ") => {
                    "duplicate key"
                }
                serde_json::error::Category::Data if detail.starts_with("unknown field ") => {
                    "unknown field"
                }
                serde_json::error::Category::Data if detail.starts_with("missing field ") => {
                    "missing required field"
                }
                serde_json::error::Category::Data => "invalid field type or value",
            };
            if error.line() > 0 {
                invalid(&format!(
                    "{kind} at line {}, column {}",
                    error.line(),
                    error.column()
                ))
            } else {
                invalid(kind)
            }
        })?;
    shared
        .into_selection(Id::from_metadata(&metadata))
        .map_err(|error| invalid(&error.message).with_action(error.next_action()))
}

pub(super) fn missing_material(hat: &HatVersion) -> Error {
    Error::new(
        4,
        format!(
            "the exact local material for {}@{} is unavailable",
            hat.id, hat.version
        ),
    )
    .with_action("Install the matching local hat with 'hat install PATH', then retry.")
}

pub(super) fn resolve_material(
    store: &Store,
    shared: &SharedSelection,
    current: Option<&Stacks>,
) -> Result<Stacks> {
    let mut hats = shared.hats.clone();
    let mut resolved = BTreeMap::<String, HatVersion>::new();
    for hat in hats.values_mut().flatten() {
        if let Some(local) = resolved.get(&hat.id) {
            *hat = local.clone();
            continue;
        }
        let selected = current.and_then(|s| s.values().flatten().find(|h| h.id == hat.id));
        *hat =
            catalog::shared_snapshot(store, hat, selected)?.ok_or_else(|| missing_material(hat))?;
        resolved.insert(hat.id.clone(), hat.clone());
    }
    if environment_variables(store, &hats)? != shared.environment_variables {
        return Err(Error::invalid(
            "environment variable references disagree with the locked material",
        ));
    }
    Ok(hats)
}

pub fn export(path: &Path, output: &Path) -> Result<()> {
    let project = Project::open(path)?;
    lock_preview(&project)?;
    let dir = data_outside_project(&project)?;
    let store = Store::read(&dir)?.ok_or_else(missing_selection)?;
    let _snapshot = store.conn.unchecked_transaction()?;
    check_pending(&store, &project)?;
    let selected = store
        .checked_state(&project.path)?
        .0
        .ok_or_else(missing_selection)?;
    if selected.root != project.id {
        return Err(Error::conflict(
            "project directory identity changed since application",
        ));
    }
    let parent = output
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let err = |e| Error::io(6, output.display(), e);
    let mut temp = tempfile::NamedTempFile::new_in(parent).map_err(err)?;
    let mut bytes = serde_json::to_vec_pretty(&SharedFile::from_selection(&store, &selected)?)?;
    bytes.push(b'\n');
    temp.write_all(&bytes).map_err(err)?;
    temp.as_file().sync_all().map_err(err)?;
    temp.persist_noclobber(output).map_err(|e| {
        if e.error.kind() == io::ErrorKind::AlreadyExists {
            Error::conflict(format!("{} already exists", output.display()))
                .with_action("Choose a new file with --output.")
        } else {
            err(e.error)
        }
    })?;
    Ok(())
}
