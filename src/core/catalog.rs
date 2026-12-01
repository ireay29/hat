mod edit;
pub(crate) use edit::{editable_files, editor_path};
mod inspect;
mod release;
pub(crate) use release::release;
mod working_copy;
pub(super) use working_copy::restore;
pub(super) mod selection;
pub use inspect::{list, show};
use selection::Rule;
use working_copy::WorkingFiles;

use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use semver::Version;
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs, io,
    path::Path,
};

use super::{
    Runtime, agents,
    error::{Error, Result},
    fsops::{Dir, Entry},
    mcp, sources,
    store::{self, Store},
};

#[derive(Debug, Serialize, Deserialize, Clone, PartialEq, Eq)]
pub struct HatVersion {
    pub id: String,
    pub version: String,
    pub manifest_sha256: String,
    pub instruction_sha256: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub asset_list_sha256: Option<String>,
    // Grouped selections already carry this evidence in asset_list_sha256.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub material_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub sources: BTreeMap<String, sources::SourceSnapshot>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skills_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub agents: agents::Pins,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub mcp: mcp::Pins,
}

impl HatVersion {
    pub(super) fn material_digest(&self) -> Option<&str> {
        self.material_sha256
            .as_deref()
            .or(self.asset_list_sha256.as_deref())
    }

    fn matches_requested(&self, requested: &Self) -> bool {
        if requested.material_digest().is_some() || self.material_sha256.is_none() {
            return self == requested;
        }
        // A legacy explicit selection can verify only the fields its writer stored.
        let mut legacy = self.clone();
        legacy.material_sha256 = None;
        legacy == *requested
    }

    pub(super) fn material_error(&self, asset: &str, error: Error) -> Error {
        Error::new(
            error.code,
            format!("{}@{} ({asset}): {}", self.id, self.version, error.message),
        )
    }
}

#[derive(Deserialize)]
struct Manifest<A = Asset> {
    schema_version: u32,
    // Older catalogs accepted arbitrary optional author metadata. Only interpret
    // its documented fields for display; it does not affect version selection.
    #[serde(default)]
    description: yaml_serde::Value,
    #[serde(default)]
    capabilities: yaml_serde::Value,
    id: String,
    version: String,
    #[serde(default = "ready")]
    lifecycle: String,
    runtimes: Vec<Runtime>,
    assets: Vec<A>,
    #[serde(default)]
    sources: yaml_serde::Value,
}

#[derive(Deserialize, Serialize, PartialEq, Eq)]
struct Asset {
    from: String,
    kind: String,
    path: String,
}

// The content hash of this list fixes membership, order and each asset's material.
// Readers only need the flattened Asset fields to place an already pinned hat.
#[derive(Serialize)]
struct FrozenAsset<'a> {
    #[serde(flatten)]
    asset: &'a Asset,
    material_sha256: String,
}

impl Manifest {
    fn has_shared_assets(&self) -> bool {
        self.assets.iter().any(|a| a.from != "self")
    }
}
impl<A> Manifest<A> {
    fn with_assets(self, assets: Vec<Asset>) -> Manifest {
        Manifest {
            schema_version: self.schema_version,
            description: self.description,
            capabilities: self.capabilities,
            id: self.id,
            version: self.version,
            lifecycle: self.lifecycle,
            runtimes: self.runtimes,
            sources: self.sources,
            assets,
        }
    }
    fn registered(&self, alias: &str) -> Result<sources::Registered> {
        let value = self
            .sources
            .get(alias)
            .ok_or_else(|| Error::invalid(format!("undefined source {alias:?}")))?;
        let source: sources::Registered = yaml_serde::from_value(value.clone())
            .map_err(|e| Error::invalid(format!("invalid source {alias:?}: {e}")))?;
        source.validate(alias)?;
        Ok(source)
    }
}
impl Asset {
    fn key(&self, qualified: bool) -> String {
        if qualified {
            format!("{}/{}", self.from, self.path)
        } else {
            self.path.clone()
        }
    }
}
impl HatVersion {
    pub(super) fn asset_label(&self, key: &str) -> String {
        if self.sources.is_empty() {
            format!("self/{key}")
        } else {
            key.to_owned()
        }
    }
}

fn ready() -> String {
    "ready".into()
}

fn parse_manifest<A: serde::de::DeserializeOwned>(bytes: &[u8]) -> Result<Manifest<A>> {
    let manifest: Manifest<A> = yaml_serde::from_slice(bytes)
        .map_err(|e| Error::invalid(format!("invalid hat.yaml: {e}")))?;
    validate_id(&manifest.id)?;
    Version::parse(&manifest.version)
        .map_err(|e| Error::invalid(format!("invalid hat version {:?}: {e}", manifest.version)))?;
    if manifest.schema_version != 1 {
        return Err(Error::invalid("hat.yaml requires schema_version: 1"));
    }
    if !matches!(
        manifest.lifecycle.as_str(),
        "ready" | "draft" | "deprecated"
    ) {
        return Err(Error::invalid(format!(
            "unknown lifecycle {:?}",
            manifest.lifecycle
        )));
    }
    if manifest.runtimes.is_empty()
        || (manifest.runtimes.len() == 2 && manifest.runtimes[0] == manifest.runtimes[1])
        || manifest.runtimes.len() > 2
    {
        return Err(Error::invalid(
            "hat.yaml runtimes must name one or both supported apps once",
        ));
    }
    if manifest.assets.is_empty() {
        return Err(Error::invalid("hat.yaml must select at least one asset"));
    }
    Ok(manifest)
}

fn validate_assets(manifest: &Manifest) -> Result<()> {
    if manifest.assets.is_empty() {
        return Err(Error::invalid(
            "hat.yaml must select at least one asset after exclusions",
        ));
    }
    for asset in &manifest.assets {
        if asset.from != "self" {
            manifest.registered(&asset.from)?;
        }
        selection::validate_kind(&asset.kind)?;
        selection::validate_path(&asset.kind, &asset.path)?;
    }
    Ok(())
}

pub(super) fn validate_id(id: &str) -> Result<()> {
    let valid_part = |part: &str| {
        let mut bytes = part.bytes();
        bytes
            .next()
            .is_some_and(|byte| byte.is_ascii_alphanumeric())
            && bytes.all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
    };
    if id
        .split_once('/')
        .is_some_and(|(owner, name)| valid_part(owner) && valid_part(name))
    {
        Ok(())
    } else {
        Err(Error::invalid(format!(
            "hat ID must be namespace/name: {id:?}"
        )))
    }
}

struct PreparedHat {
    hat: HatVersion,
    manifest_bytes: Vec<u8>,
    instruction: Vec<u8>,
    index_bytes: Vec<u8>,
    blobs: BTreeMap<String, Vec<u8>>,
    working_files: WorkingFiles,
    local_links: bool,
    instruction_files: BTreeMap<String, Vec<u8>>,
    scoped_instructions: Vec<String>,
}

fn prepare(source: &Path) -> Result<PreparedHat> {
    let root = fs::canonicalize(source).map_err(|e| Error::io(4, source.display(), e))?;
    let dir = Dir::open(&root).map_err(|e| Error::io(4, root.display(), e))?;
    let read = |root: &Path, dir: &Dir, relative: &Path| -> Result<_> {
        let path = root.join(relative);
        let actual = fs::canonicalize(&path).map_err(|e| Error::io(4, path.display(), e))?;
        let child = actual.strip_prefix(root).map_err(|_| {
            Error::invalid(format!(
                "{} points outside the hat directory",
                path.display()
            ))
        })?;
        match dir
            .entry(child)
            .map_err(|e| Error::io(4, path.display(), e))?
        {
            Some(Entry::File(file)) => Ok((file.bytes, child.to_path_buf(), file.stamp.executable)),
            _ => Err(Error::io(
                4,
                path.display(),
                io::Error::other("expected a regular file"),
            )),
        }
    };

    let manifest_bytes = read(&root, &dir, Path::new("hat.yaml"))?.0;
    let manifest: Manifest<Rule> = parse_manifest(&manifest_bytes)?;
    let grouped = manifest.assets.iter().any(Rule::is_group);
    let mut roots = BTreeMap::new();
    if manifest.assets.iter().any(|a| a.from != "self") {
        let store = Store::read(&store::data_dir()?)?;
        for alias in manifest
            .assets
            .iter()
            .map(|a| &a.from)
            .filter(|s| *s != "self")
            .collect::<BTreeSet<_>>()
        {
            let registered = manifest.registered(alias)?;
            roots.insert(
                alias.clone(),
                (registered.open(store.as_ref())?, registered.name),
            );
        }
    }
    let collect = || -> Result<_> {
        let mut instruction = Vec::new();
        let mut index = super::skills::Index::new();
        let mut agents = agents::Pins::new();
        let mut servers = mcp::Pins::new();
        let mut blobs = BTreeMap::new();
        let mut sources = BTreeMap::new();
        let mut assets = Vec::new();
        for rule in &manifest.assets {
            let source_dir = roots.get(&rule.from).map_or(&dir, |((_, d), _)| d);
            rule.expand(source_dir, &mut assets)?;
        }
        if assets.is_empty() {
            return Err(Error::invalid(
                "hat.yaml must select at least one asset after exclusions",
            ));
        }
        let qualified = assets.iter().any(|a| a.from != "self");
        let mut frozen = Vec::new();
        let mut working_files = WorkingFiles::default();
        let mut local_links = false;
        let mut instruction_files = BTreeMap::new();
        let mut scoped_instructions = Vec::new();
        for asset in &assets {
            let shared = roots.get(&asset.from);
            let (asset_root, asset_dir) = shared.map_or((&root, &dir), |((p, d), _)| (p, d));
            let key = asset.key(qualified);
            let mut record = |digest: String| {
                frozen.push(FrozenAsset {
                    asset,
                    material_sha256: digest.clone(),
                });
                if let Some((_, name)) = shared {
                    sources
                        .entry(asset.from.clone())
                        .or_insert_with(|| sources::SourceSnapshot {
                            name: name.clone(),
                            assets: BTreeMap::new(),
                        })
                        .assets
                        .insert(asset.path.clone(), digest);
                }
            };
            if asset.kind == "skills" {
                let files = super::skills::collect(asset_dir, &asset.path, &mut blobs)?;
                record(store::digest(&serde_json::to_vec(&files)?));
                if asset.from == "self" {
                    working_files.add_skill(&asset.path, &files);
                }
                index.insert(key, files);
                continue;
            }
            let (bytes, resolved_path, executable) =
                read(asset_root, asset_dir, Path::new(&asset.path))?;
            let hash = store::digest(&bytes);
            if asset.from == "self" {
                local_links |= resolved_path != Path::new(&asset.path);
                working_files.insert(
                    asset.path.clone(),
                    super::skills::SkillFile {
                        hash: hash.clone(),
                        executable,
                    },
                );
                if asset.kind == "instructions" {
                    instruction_files.insert(hash.clone(), bytes.clone());
                }
            }
            let metadata = (
                &asset.kind,
                resolved_path.as_os_str().as_encoded_bytes(),
                executable,
                &hash,
            );
            record(store::digest(&serde_json::to_vec(&metadata)?));
            match asset.kind.as_str() {
                "mcp" => {
                    mcp::Definition::parse(&asset.path, &bytes)?;
                    servers.insert(key, hash.clone());
                    blobs.entry(hash).or_insert(bytes);
                }
                "agents" => {
                    let definition = agents::Definition::parse(&asset.path, &bytes)?;
                    agents.insert(
                        key,
                        agents::AgentPin {
                            name: definition.name,
                            sha256: hash.clone(),
                        },
                    );
                    blobs.entry(hash).or_insert(bytes);
                }
                _ => {
                    let text = std::str::from_utf8(&bytes).map_err(|e| {
                        Error::invalid(format!("{} must be UTF-8: {e}", asset.path))
                    })?;
                    if text.trim().is_empty() {
                        return Err(Error::invalid(format!(
                            "{} contains no instruction",
                            asset.path
                        )));
                    }
                    if super::markdown::has_paths(text) {
                        scoped_instructions.push(key);
                    }
                    if !instruction.is_empty() {
                        super::separate_instructions(&mut instruction);
                    }
                    instruction.extend(bytes);
                }
            }
        }
        let bytes = serde_json::to_vec(&frozen)?;
        let material_digest = store::digest(&bytes);
        if grouped {
            blobs.insert(material_digest.clone(), bytes);
        }
        Ok((
            instruction,
            index,
            agents,
            servers,
            blobs,
            sources,
            material_digest,
            working_files,
            local_links,
            instruction_files,
            scoped_instructions,
        ))
    };
    let snapshot = collect()?;
    if read(&root, &dir, Path::new("hat.yaml"))?.0 != manifest_bytes || collect()? != snapshot {
        return Err(Error::conflict(
            "the manifest or assets changed while being read; retry",
        ));
    }
    let (
        instruction,
        index,
        agents,
        servers,
        blobs,
        sources,
        material_digest,
        working_files,
        local_links,
        instruction_files,
        scoped_instructions,
    ) = snapshot;
    let index_bytes = serde_json::to_vec(&index).map_err(|e| Error::new(5, e.to_string()))?;
    let hat = HatVersion {
        id: manifest.id,
        version: manifest.version,
        manifest_sha256: store::digest(&manifest_bytes),
        asset_list_sha256: grouped.then(|| material_digest.clone()),
        material_sha256: (!grouped).then_some(material_digest),
        instruction_sha256: store::digest(&instruction),
        agents,
        sources,
        mcp: servers,
        skills_sha256: (!index.is_empty()).then(|| store::digest(&index_bytes)),
    };
    Ok(PreparedHat {
        hat,
        manifest_bytes,
        instruction,
        index_bytes,
        blobs,
        working_files,
        local_links,
        instruction_files,
        scoped_instructions,
    })
}

pub fn check(source: &Path) -> Result<HatVersion> {
    prepare(source)
        .map(|prepared| prepared.hat)
        .map_err(|error| match error.code {
            2 | 4 => error.with_action(format!(
                "Check hat.yaml and the referenced files in {}, then run 'hat check' again.",
                source.display()
            )),
            _ => error,
        })
}

pub fn install(source: &Path) -> Result<HatVersion> {
    install_draft(source, None)
}

pub(crate) fn install_draft(source: &Path, expected_id: Option<&str>) -> Result<HatVersion> {
    let prepared = prepare(source)?;
    if expected_id.is_some_and(|id| id != prepared.hat.id) {
        return Err(Error::conflict(
            "the working directory now contains a different hat",
        ));
    }
    let mut store = Store::write(&store::registration_dir()?)?;
    let tx = store
        .conn
        .transaction_with_behavior(TransactionBehavior::Immediate)?;
    let hat = install_prepared(source, prepared, &tx)?;
    tx.commit()?;
    Ok(hat)
}

fn install_prepared(source: &Path, prepared: PreparedHat, tx: &Connection) -> Result<HatVersion> {
    let PreparedHat {
        hat,
        manifest_bytes,
        instruction,
        index_bytes,
        blobs,
        working_files,
        local_links: _,
        instruction_files,
        scoped_instructions,
    } = prepared;
    let previous: Option<(String, String)> = tx
        .query_row(
            "SELECT manifest, instruction FROM hats WHERE id = ?1 AND version = ?2",
            params![hat.id, hat.version],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    if let Some((manifest, instruction)) = previous {
        let different_content = |kind: &str| {
            Error::conflict(format!(
                "{}@{} is already installed with different {kind}",
                hat.id, hat.version
            ))
            .with_action(format!(
                "Set a new version in {} to register the edited hat, then run 'hat install' again.",
                source.join("hat.yaml").display()
            ))
        };
        let previous_assets = registered_assets(tx, &manifest)?;
        if manifest != hat.manifest_sha256
            || instruction != hat.instruction_sha256
            || previous_assets.list != hat.asset_list_sha256
        {
            return Err(different_content("content"));
        }
        if !hat.sources.is_empty() && registered_sources(tx, &manifest)? != hat.sources {
            return Err(different_content("source content"));
        }
        if let Some(expected) = &hat.skills_sha256 {
            let stored: Option<String> = tx
                .query_row(
                    "SELECT snapshot FROM skill_snapshots WHERE manifest = ?1",
                    [&manifest],
                    |r| r.get(0),
                )
                .optional()?;
            if stored.as_ref() != Some(expected) {
                return Err(different_content("Skill content"));
            }
            store::blob(tx, expected)?;
        }
        if !hat.agents.is_empty() && agents::registered(tx, &manifest)? != hat.agents {
            return Err(different_content("Agent content"));
        }
        if !hat.mcp.is_empty() && registered_mcp(tx, &manifest)? != hat.mcp {
            return Err(different_content("MCP content"));
        }
        // Earlier explicit-path installations have only their original pins.
        // After those match, remember the per-asset evidence for later installs.
        if previous_assets.material.is_some()
            && previous_assets.material.as_deref() != hat.material_digest()
        {
            return Err(different_content("asset content"));
        }
        for hash in blobs.keys() {
            store::blob(tx, hash)?;
        }
        store::blob(tx, &manifest)?;
        store::blob(tx, &instruction)?;
    } else {
        store::put_blob(tx, &manifest_bytes)?;
        store::put_blob(tx, &instruction)?;
        for bytes in blobs.values() {
            store::put_blob(tx, bytes)?;
        }
        if !hat.sources.is_empty() {
            tx.execute(
                "INSERT OR REPLACE INTO source_materials VALUES (?1,?2)",
                params![hat.manifest_sha256, serde_json::to_string(&hat.sources)?],
            )?;
        }
        if !hat.mcp.is_empty() {
            tx.execute("INSERT INTO mcp_assets VALUES (?1,?2) ON CONFLICT(manifest) DO UPDATE SET pins=excluded.pins",params![hat.manifest_sha256,serde_json::to_string(&hat.mcp)?])?;
        }
        tx.execute(
            "DELETE FROM agent_assets WHERE manifest=?1",
            [&hat.manifest_sha256],
        )?;
        for (path, pin) in &hat.agents {
            tx.execute(
                "INSERT INTO agent_assets VALUES (?1, ?2, ?3, ?4)",
                params![hat.manifest_sha256, path, pin.name, pin.sha256],
            )?;
        }
        if let Some(hash) = &hat.skills_sha256 {
            store::put_blob(tx, &index_bytes)?;
            tx.execute(
                "INSERT INTO skill_snapshots VALUES (?1, ?2) ON CONFLICT(manifest) DO UPDATE SET snapshot = excluded.snapshot",
                params![hat.manifest_sha256, hash],
            )?;
        }
        tx.execute(
            "INSERT INTO hats VALUES (?1, ?2, ?3, ?4)",
            params![
                hat.id,
                hat.version,
                hat.manifest_sha256,
                hat.instruction_sha256
            ],
        )?;
    }
    tx.execute(
        "INSERT OR REPLACE INTO asset_lists(manifest, digest, material_digest) VALUES (?1, ?2, ?3)",
        params![
            hat.manifest_sha256,
            hat.asset_list_sha256,
            hat.material_digest()
        ],
    )?;
    for bytes in instruction_files.values() {
        store::put_blob(tx, bytes)?;
    }
    tx.execute(
        "INSERT OR IGNORE INTO scoped_instructions (manifest, instruction, material, paths) VALUES (?1, ?2, ?3, ?4)",
        params![hat.manifest_sha256, hat.instruction_sha256, hat.material_digest(), serde_json::to_string(&scoped_instructions)?],
    )?;
    let files = store::put_blob(tx, &serde_json::to_vec(&working_files)?)?;
    tx.execute(
        "INSERT OR REPLACE INTO working_files (id, version, digest) VALUES (?1, ?2, ?3)",
        params![hat.id, hat.version, files],
    )?;
    record_snapshot(tx, &hat)?;
    Ok(hat)
}

// Preserve the binding between the hat definition and all of its asset hashes,
// including after unregister and a later installation of different content.
fn record_snapshot(conn: &Connection, hat: &HatVersion) -> Result<()> {
    conn.execute(
        "INSERT OR IGNORE INTO local_snapshots (fingerprint) VALUES (?1)",
        [super::snapshot::fingerprint(hat)?],
    )?;
    if let Some(material) = &hat.material_sha256 {
        // A v1 lock identifies a set of compatible installations. Retain a local
        // member with its full evidence, including when the registration is removed.
        let mut legacy = hat.clone();
        legacy.material_sha256 = None;
        conn.execute(
            "INSERT OR REPLACE INTO legacy_snapshot_materials (fingerprint, material_digest) VALUES (?1, ?2)",
            params![super::snapshot::fingerprint(&legacy)?, material],
        )?;
    }
    Ok(())
}

fn known_snapshot(conn: &Connection, fingerprint: &str) -> Result<bool> {
    Ok(conn.table_exists(None, "local_snapshots")?
        && conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM local_snapshots WHERE fingerprint=?1)",
            [fingerprint],
            |r| r.get::<_, bool>(0),
        )?)
}

pub(super) fn shared_snapshot(
    store: &Store,
    requested: &HatVersion,
    current: Option<&HatVersion>,
) -> Result<Option<HatVersion>> {
    let selected = current.filter(|local| local.matches_requested(requested));
    if let Some(local) = selected.filter(|h| h.material_digest().is_some()) {
        return Ok(Some(local.clone()));
    }
    let fingerprint = super::snapshot::fingerprint(requested)?;
    if requested.material_digest().is_none()
        && store.conn.table_exists(None, "legacy_snapshot_materials")?
    {
        let material = store
            .conn
            .query_row(
                "SELECT material_digest FROM legacy_snapshot_materials WHERE fingerprint=?1",
                [&fingerprint],
                |row| row.get::<_, String>(0),
            )
            .optional()?;
        if let Some(hash) = material {
            let mut local = requested.clone();
            local.material_sha256 = Some(hash);
            if known_snapshot(&store.conn, &super::snapshot::fingerprint(&local)?)? {
                return Ok(Some(local));
            }
        }
    }
    let known = known_snapshot(&store.conn, &fingerprint)?;
    if known && requested.material_digest().is_some() {
        return Ok(Some(requested.clone()));
    }
    // For an old lock prefer the matching local registration with per-asset evidence.
    let name = format!("{}@{}", requested.id, requested.version);
    match resolve(store, &name, &BTreeSet::from([requested.id.clone()])) {
        Ok(local) if local.matches_requested(requested) => return Ok(Some(local)),
        Err(e) if e.code != 2 && !known && selected.is_none() => return Err(e),
        _ => {}
    }
    if known || selected.is_some() {
        return Ok(Some(requested.clone()));
    }
    // On older installations an unregistered hat may only exist in committed history.
    let mut query = store.conn.prepare(
        "SELECT after_state FROM history WHERE instr(after_state, ?1) > 0
         ORDER BY sequence DESC",
    )?;
    let mut rows = query.query([&requested.manifest_sha256])?;
    while let Some(row) = rows.next()? {
        let record: String = row.get(0)?;
        let state: super::plan::Selection = serde_json::from_str(&record)?;
        if let Some(pin) = state
            .hats
            .into_values()
            .flatten()
            .find(|local| local.matches_requested(requested))
        {
            return Ok(Some(pin));
        }
    }
    Ok(None)
}

fn registered_sources(
    conn: &Connection,
    manifest: &str,
) -> Result<BTreeMap<String, sources::SourceSnapshot>> {
    let json: String = conn.query_row(
        "SELECT snapshots FROM source_materials WHERE manifest=?1",
        [manifest],
        |r| r.get(0),
    )?;
    Ok(serde_json::from_str(&json)?)
}

fn registered_mcp(conn: &rusqlite::Connection, manifest: &str) -> Result<mcp::Pins> {
    let json: String = conn.query_row(
        "SELECT pins FROM mcp_assets WHERE manifest=?1",
        [manifest],
        |row| row.get(0),
    )?;
    Ok(serde_json::from_str(&json)?)
}

#[derive(Default)]
pub(super) struct Assets {
    pub instructions: Vec<String>,
    pub skills: Vec<String>,
    pub agents: Vec<String>,
    pub mcp: Vec<String>,
}

pub(super) fn pinned_rules(store: &Store, hat: &HatVersion) -> Result<Vec<Rule>> {
    let bytes = store::blob(&store.conn, &hat.manifest_sha256)?;
    Ok(parse_manifest::<Rule>(&bytes)
        .map_err(|e| hat.material_error("hat.yaml", e))?
        .assets)
}

pub(super) fn pinned_assets(store: &Store, hat: &HatVersion, runtime: Runtime) -> Result<Assets> {
    let manifest = load_manifest(
        store,
        &hat.id,
        &hat.version,
        &hat.manifest_sha256,
        hat.asset_list_sha256.as_deref(),
    )
    .map_err(|e| hat.material_error("hat.yaml", e))?;
    if !manifest.runtimes.contains(&runtime) {
        return Err(Error::invalid(format!(
            "{}@{} does not support this runtime: {}",
            hat.id,
            hat.version,
            runtime.name()
        )));
    }
    let mut assets = Assets::default();
    let qualified = manifest.has_shared_assets();
    for asset in manifest.assets {
        let key = asset.key(qualified);
        match asset.kind.as_str() {
            "instructions" => assets.instructions.push(key),
            "agents" => assets.agents.push(key),
            "mcp" => assets.mcp.push(key),
            _ => assets.skills.push(key),
        }
    }
    if assets.skills.is_empty() != hat.skills_sha256.is_none() {
        return Err(Error::new(5, "missing or unexpected pinned Skill snapshot"));
    }
    if assets
        .agents
        .iter()
        .collect::<std::collections::BTreeSet<_>>()
        != hat.agents.keys().collect()
    {
        return Err(Error::new(
            5,
            "missing or unexpected pinned Agent definition",
        ));
    }
    if assets.mcp.iter().collect::<std::collections::BTreeSet<_>>() != hat.mcp.keys().collect() {
        return Err(Error::new(5, "missing or unexpected pinned MCP definition"));
    }
    Ok(assets)
}

pub fn registered_ids(conn: &Connection) -> Result<BTreeSet<String>> {
    let mut query = conn.prepare("SELECT DISTINCT id FROM hats")?;
    Ok(query
        .query_map([], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?)
}

pub(super) fn scoped_instructions(
    store: &Store,
    hat: &HatVersion,
    combined: &[u8],
    sources: &[String],
) -> Result<Vec<String>> {
    if let Some(material) = hat.material_digest()
        && store.conn.table_exists(None, "scoped_instructions")?
        && let Some(paths) = store.conn.query_row(
            "SELECT paths FROM scoped_instructions WHERE manifest = ?1 AND instruction = ?2 AND material = ?3",
            params![hat.manifest_sha256, hat.instruction_sha256, material],
            |row| row.get::<_, String>(0),
        ).optional()?
    {
        let paths: Vec<String> = serde_json::from_str(&paths)?;
        if paths.iter().any(|path| !sources.contains(path)) {
            return Err(Error::new(5, "stored instruction scope disagrees with the pinned asset list"));
        }
        return Ok(paths);
    }
    // A one-file snapshot still has its original boundary. In older multi-file
    // snapshots, a header-looking line can also be an example in the body.
    let text = std::str::from_utf8(combined)
        .map_err(|_| Error::new(5, "stored instructions are not UTF-8"))?;
    if sources.len() == 1 {
        return Ok(if super::markdown::has_paths(text) {
            sources.to_vec()
        } else {
            Vec::new()
        });
    }
    if !super::markdown::has_paths(text)
        && !text.match_indices('\n').any(|(i, _)| {
            // The original renderer always left a blank line between files.
            let prefix = &text[..i];
            (prefix.ends_with('\n') || prefix.ends_with("\n\r"))
                && super::markdown::has_paths(&text[i + 1..])
        })
    {
        return Ok(Vec::new());
    }
    // v0.1.1 kept individual local files. A later registration may reuse an
    // unregistered ID and version, so check its pinned material before using them.
    if let Some(material) = hat.material_digest()
        && registered_assets(&store.conn, &hat.manifest_sha256)?
            .material
            .as_deref()
            == Some(material)
        && let Some(files) = WorkingFiles::registered(store, hat)?
    {
        let mut joined = Vec::new();
        let mut scoped = Vec::new();
        for key in sources {
            let local = if hat.sources.is_empty() {
                Some(key.as_str())
            } else {
                key.strip_prefix("self/")
            };
            let Some(file) = local.and_then(|path| files.get(path)) else {
                // Earlier catalogs did not keep individual files from shared sources.
                return Ok(sources.to_vec());
            };
            let bytes = store::blob(&store.conn, &file.hash)?;
            let text = std::str::from_utf8(&bytes)
                .map_err(|_| Error::new(5, "stored instructions are not UTF-8"))?;
            if super::markdown::has_paths(text) {
                scoped.push(key.clone());
            }
            if !joined.is_empty() {
                super::separate_instructions(&mut joined);
            }
            joined.extend_from_slice(&bytes);
        }
        if joined == combined {
            return Ok(scoped);
        }
    }
    // The boundaries cannot be verified. Do not expand a potentially scoped rule.
    Ok(sources.to_vec())
}

pub fn short_name(id: &str) -> &str {
    id.rsplit('/').next().unwrap_or(id)
}

pub fn resolve(store: &Store, requested: &str, ids: &BTreeSet<String>) -> Result<HatVersion> {
    Ok(resolve_entry(store, requested, ids)?.hat)
}

#[derive(Default)]
struct RegisteredAssets {
    list: Option<String>,
    material: Option<String>,
}

fn registered_assets(conn: &Connection, digest: &str) -> Result<RegisteredAssets> {
    if !conn.table_exists(None, "asset_lists")? {
        return Ok(RegisteredAssets::default());
    }
    Ok(conn
        .query_row(
            "SELECT digest, material_digest FROM asset_lists WHERE manifest=?1",
            [digest],
            |r| {
                Ok(RegisteredAssets {
                    list: r.get(0)?,
                    material: r.get(1)?,
                })
            },
        )
        .optional()?
        .unwrap_or_default())
}

fn load_manifest(
    store: &Store,
    id: &str,
    version: &str,
    digest: &str,
    asset_list: Option<&str>,
) -> Result<Manifest> {
    let bytes = store::blob(&store.conn, digest)?;
    let decode_error = |e: Error| Error::new(5, e.message);
    let manifest = if let Some(list) = asset_list {
        let assets = serde_json::from_slice(&store::blob(&store.conn, list)?)?;
        parse_manifest::<serde::de::IgnoredAny>(&bytes)
            .map_err(decode_error)?
            .with_assets(assets)
    } else {
        parse_manifest(&bytes).map_err(decode_error)?
    };
    validate_assets(&manifest).map_err(decode_error)?;
    if manifest.id != id || manifest.version != version {
        return Err(Error::new(
            5,
            "stored manifest does not match its catalog entry",
        ));
    }
    Ok(manifest)
}

struct ResolvedEntry {
    hat: HatVersion,
    manifest: Manifest,
    locally_deprecated: bool,
}

struct VersionCandidate {
    version: Version,
    manifest: String,
    instruction: String,
    locally_deprecated: bool,
}

fn catalog_versions(conn: &Connection, filter_by_id: bool) -> Result<rusqlite::Statement<'_>> {
    // A read-only command must also work before an older catalog's first write.
    let fields = "SELECT h.version, h.manifest, h.instruction, h.id";
    let source = if conn.table_exists(None, "deprecated_hats")? {
        ", d.id IS NOT NULL AS locally_deprecated FROM hats h LEFT JOIN deprecated_hats d USING (id, version)"
    } else {
        ", 0 AS locally_deprecated FROM hats h"
    };
    let filter = if filter_by_id { " WHERE h.id = ?1" } else { "" };
    Ok(conn.prepare(&format!("{fields}{source}{filter}"))?)
}

pub(super) fn registered_name(name: &str, ids: &BTreeSet<String>) -> Result<String> {
    let matches: Vec<_> = ids
        .iter()
        .filter(|id| id.as_str() == name || short_name(id) == name)
        .cloned()
        .collect();
    let [id] = matches.as_slice() else {
        return Err(Error::invalid(if matches.is_empty() {
            format!("hat {name:?} is not installed")
        } else {
            format!("hat {name:?} is ambiguous: {}", matches.join(", "))
        }));
    };
    Ok(id.clone())
}

pub(super) fn version_request(requested: &str) -> Result<(&str, Option<Version>)> {
    let (name, version) = requested
        .split_once('@')
        .map_or((requested, None), |(name, version)| (name, Some(version)));
    let specified = version
        .map(Version::parse)
        .transpose()
        .map_err(|e| Error::invalid(format!("invalid requested version: {e}")))?;
    Ok((name, specified))
}

fn resolve_entry(store: &Store, requested: &str, ids: &BTreeSet<String>) -> Result<ResolvedEntry> {
    let (name, specified) = version_request(requested)?;
    let id = registered_name(name, ids)?;
    // Keep the candidate rows and their selected snapshot in the same view, also
    // for callers that did not already open a catalog transaction.
    let _snapshot = if store.conn.is_autocommit() {
        Some(store.conn.unchecked_transaction()?)
    } else {
        None
    };
    let mut query = catalog_versions(&store.conn, true)?;
    let mut rows = query.query([&id])?;
    let mut candidates = Vec::new();
    let mut excluded_deprecated = false;
    while let Some(row) = rows.next()? {
        let locally_deprecated = row.get("locally_deprecated")?;
        if specified.is_none() && locally_deprecated {
            excluded_deprecated = true;
            continue;
        }
        let version: String = row.get("version")?;
        let parsed = Version::parse(&version)
            .map_err(|e| Error::new(5, format!("stored version {version:?}: {e}")))?;
        if specified.as_ref().is_some_and(|v| v != &parsed) {
            continue;
        }
        candidates.push(VersionCandidate {
            version: parsed,
            manifest: row.get("manifest")?,
            instruction: row.get("instruction")?,
            locally_deprecated,
        });
    }
    candidates.sort_unstable_by(|left, right| right.version.cmp(&left.version));

    for candidate in candidates {
        let assets = registered_assets(&store.conn, &candidate.manifest)?;
        let mut hat = HatVersion {
            id: id.clone(),
            version: candidate.version.to_string(),
            material_sha256: if assets.list.is_none() {
                assets.material
            } else {
                None
            },
            asset_list_sha256: assets.list,
            manifest_sha256: candidate.manifest,
            instruction_sha256: candidate.instruction,
            sources: BTreeMap::new(),
            skills_sha256: None,
            agents: agents::Pins::new(),
            mcp: mcp::Pins::new(),
        };
        let manifest = load_manifest(
            store,
            &hat.id,
            &hat.version,
            &hat.manifest_sha256,
            hat.asset_list_sha256.as_deref(),
        )?;
        if specified.is_none() && manifest.lifecycle == "deprecated" {
            excluded_deprecated = true;
            continue;
        }
        if manifest.has_shared_assets() {
            hat.sources = registered_sources(&store.conn, &hat.manifest_sha256)?;
        }
        if manifest.assets.iter().any(|a| a.kind == "mcp") {
            hat.mcp = registered_mcp(&store.conn, &hat.manifest_sha256)?;
        }
        if manifest.assets.iter().any(|a| a.kind == "agents") {
            hat.agents = agents::registered(&store.conn, &hat.manifest_sha256)?;
        }
        if manifest.assets.iter().any(|a| a.kind == "skills") {
            hat.skills_sha256 = Some(store.conn.query_row(
                "SELECT snapshot FROM skill_snapshots WHERE manifest = ?1",
                [&hat.manifest_sha256],
                |row| row.get(0),
            )?);
        }
        return Ok(ResolvedEntry {
            hat,
            manifest,
            locally_deprecated: candidate.locally_deprecated,
        });
    }
    Err(if excluded_deprecated {
        Error::invalid(format!("all installed versions of {id} are deprecated")).with_action(
            format!("Specify {id}@VERSION to select an installed version explicitly."),
        )
    } else {
        Error::invalid(format!("no available installed version of {requested:?}"))
    })
}

#[derive(Clone, Copy)]
pub enum RegistrationChange {
    Deprecate,
    Unregister,
}

pub fn change_registration(change: RegistrationChange, requested: &str) -> Result<(String, bool)> {
    let (name, version) = requested
        .split_once('@')
        .ok_or_else(|| Error::invalid("specify the installed hat as NAME@VERSION"))?;
    Version::parse(version)
        .map_err(|e| Error::invalid(format!("invalid requested version: {e}")))?;
    let dir = store::data_dir()?;
    if Store::read(&dir)?.is_none() {
        return Err(Error::invalid(format!("hat {name:?} is not installed")));
    }
    let store = Store::write(&dir)?;
    let tx = rusqlite::Transaction::new_unchecked(&store.conn, TransactionBehavior::Immediate)?;
    let id = registered_name(name, &registered_ids(&tx)?)?;
    let label = format!("{id}@{version}");
    let present: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM hats WHERE id=?1 AND version=?2)",
        params![id, version],
        |row| row.get(0),
    )?;
    if !present {
        return Err(Error::invalid(format!("hat {label:?} is not installed")));
    }
    let sql = match change {
        RegistrationChange::Deprecate => {
            "INSERT INTO deprecated_hats (id,version) VALUES (?1,?2) ON CONFLICT(id,version) DO NOTHING"
        }
        RegistrationChange::Unregister => {
            // Capture pre-sharing registrations while their asset associations still exist.
            // A damaged registration can still be removed from the catalog.
            if let Ok(hat) = resolve(&store, &label, &BTreeSet::from([id.clone()])) {
                record_snapshot(&tx, &hat)?;
            }
            "DELETE FROM hats WHERE id=?1 AND version=?2"
        }
    };
    let changed = tx.execute(sql, params![id, version])? != 0;
    tx.commit()?;
    Ok((label, changed))
}
