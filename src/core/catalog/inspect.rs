use super::{
    ResolvedEntry, catalog_versions, load_manifest, registered_assets, registered_ids,
    resolve_entry, short_name,
};
use crate::core::{
    Runtime,
    error::{Error, Result},
    mcp,
    store::{self, Store},
};
use semver::Version;
use serde::Serialize;

#[derive(Serialize)]
pub struct HatSummary {
    pub id: String,
    pub version: String,
    pub lifecycle: String,
    pub locally_deprecated: bool,
    pub capability_verification: &'static str,
}

#[derive(Serialize)]
pub struct HatDetails {
    #[serde(flatten)]
    pub summary: HatSummary,
    pub description: Option<String>,
    pub runtimes: Vec<Runtime>,
    pub assets: Vec<SelectedAsset>,
    pub capabilities: Vec<Capability>,
}

#[derive(Serialize)]
pub struct SelectedAsset {
    pub kind: String,
    pub from: String,
    pub path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}

#[derive(Serialize)]
pub struct Capability {
    pub id: String,
    pub description: Option<String>,
    pub assets: Vec<String>,
}

pub fn list() -> Result<Vec<HatSummary>> {
    let Some(store) = Store::read(&store::data_dir()?)? else {
        return Ok(Vec::new());
    };
    let mut query = catalog_versions(&store.conn, false)?;
    let mut rows = query.query([])?;
    let mut hats = Vec::new();
    while let Some(row) = rows.next()? {
        let id: String = row.get("id")?;
        let version: String = row.get("version")?;
        let digest: String = row.get("manifest")?;
        let manifest = load_manifest(
            &store,
            &id,
            &version,
            &digest,
            registered_assets(&store.conn, &digest)?.list.as_deref(),
        )?;
        let order = Version::parse(&version).map_err(|e| Error::new(5, e.to_string()))?;
        hats.push((
            order,
            HatSummary {
                id,
                version,
                locally_deprecated: row.get("locally_deprecated")?,
                lifecycle: manifest.lifecycle,
                capability_verification: "not_verified",
            },
        ));
    }
    hats.sort_by(|(a, left), (b, right)| left.id.cmp(&right.id).then_with(|| b.cmp(a)));
    Ok(hats.into_iter().map(|(_, hat)| hat).collect())
}

pub(crate) struct AvailableHat {
    pub version: String,
    pub runtimes: Vec<Runtime>,
}

pub(crate) fn has_registered_hats() -> Result<bool> {
    let Some(store) = Store::read(&store::data_dir()?)? else {
        return Ok(false);
    };
    Ok(store
        .conn
        .query_row("SELECT EXISTS(SELECT 1 FROM hats)", [], |row| row.get(0))?)
}

pub(crate) fn use_choices() -> Result<Vec<(String, Result<AvailableHat>)>> {
    let Some(store) = Store::read(&store::data_dir()?)? else {
        return Ok(Vec::new());
    };
    let _snapshot = store.conn.unchecked_transaction()?;
    let ids = registered_ids(&store.conn)?;
    Ok(ids
        .iter()
        .map(|id| {
            let hat = resolve_entry(&store, id, &ids).map(|entry| AvailableHat {
                version: entry.hat.version,
                runtimes: entry.manifest.runtimes,
            });
            (id.clone(), hat)
        })
        .collect())
}

pub fn show(requested: &str) -> Result<HatDetails> {
    let store = Store::read(&store::data_dir()?)?
        .ok_or_else(|| Error::invalid("no hats are installed; run 'hat install PATH' first"))?;
    // Resolve names and load all pins from the same catalog snapshot.
    let _snapshot = store.conn.unchecked_transaction()?;
    let ResolvedEntry {
        hat,
        manifest,
        locally_deprecated,
    } = resolve_entry(&store, requested, &registered_ids(&store.conn)?)?;
    let mut assets = Vec::new();
    let qualified = manifest.has_shared_assets();
    for asset in manifest.assets {
        let key = asset.key(qualified);
        let name = match asset.kind.as_str() {
            "skills" => Some(short_name(&asset.path).to_owned()),
            "agents" => Some(
                hat.agents
                    .get(&key)
                    .ok_or_else(|| Error::new(5, format!("missing stored Agent {}", asset.path)))?
                    .name
                    .clone(),
            ),
            "mcp" => {
                let digest = hat.mcp.get(&key).ok_or_else(|| {
                    Error::new(5, format!("missing stored MCP definition {}", asset.path))
                })?;
                let def = mcp::Definition::parse(&asset.path, &store::blob(&store.conn, digest)?)
                    .map_err(|e| Error::new(5, e.message))?;
                Some(def.name().to_owned())
            }
            _ => None,
        };
        assets.push(SelectedAsset {
            kind: asset.kind,
            from: asset.from,
            path: asset.path,
            name,
        });
    }
    let capabilities = manifest
        .capabilities
        .as_sequence()
        .into_iter()
        .flatten()
        .filter_map(|v| {
            Some(Capability {
                id: v.get("id")?.as_str()?.to_owned(),
                description: v
                    .get("description")
                    .and_then(|d| d.as_str())
                    .map(str::to_owned),
                assets: v
                    .get("assets")
                    .and_then(|a| a.as_sequence())
                    .into_iter()
                    .flatten()
                    .filter_map(|a| a.as_str().map(str::to_owned))
                    .collect(),
            })
        })
        .collect();
    Ok(HatDetails {
        summary: HatSummary {
            id: hat.id,
            version: hat.version,
            locally_deprecated,
            lifecycle: manifest.lifecycle,
            capability_verification: "not_verified",
        },
        description: manifest.description.as_str().map(str::to_owned),
        runtimes: manifest.runtimes,
        assets,
        capabilities,
    })
}
