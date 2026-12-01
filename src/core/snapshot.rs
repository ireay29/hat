use std::{collections::BTreeMap, fmt, marker::PhantomData};

use serde::{
    Deserialize, Deserializer, Serialize,
    de::{self, MapAccess, Visitor},
};

use super::{Result, agents::AgentPin, catalog::HatVersion, sources::SourceSnapshot, store};

// Existing catalog keys hash these exact JSON fields in this order. The sharing
// formats V1–V3 use the same representation. Keep it independent of HatVersion.
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Snapshot {
    pub id: String,
    pub version: String,
    pub manifest_sha256: String,
    pub instruction_sha256: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub asset_list_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub material_sha256: Option<String>,
    #[serde(
        default,
        skip_serializing_if = "BTreeMap::is_empty",
        deserialize_with = "unique_map"
    )]
    pub sources: BTreeMap<String, Source>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skills_sha256: Option<String>,
    #[serde(
        default,
        skip_serializing_if = "BTreeMap::is_empty",
        deserialize_with = "unique_map"
    )]
    pub agents: BTreeMap<String, Agent>,
    #[serde(
        default,
        skip_serializing_if = "BTreeMap::is_empty",
        deserialize_with = "unique_map"
    )]
    pub mcp: BTreeMap<String, String>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Source {
    name: String,
    #[serde(deserialize_with = "unique_map")]
    pub assets: BTreeMap<String, String>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Agent {
    name: String,
    pub sha256: String,
}

impl From<&HatVersion> for Snapshot {
    fn from(hat: &HatVersion) -> Self {
        Self {
            id: hat.id.clone(),
            version: hat.version.clone(),
            manifest_sha256: hat.manifest_sha256.clone(),
            instruction_sha256: hat.instruction_sha256.clone(),
            asset_list_sha256: hat.asset_list_sha256.clone(),
            material_sha256: hat.material_sha256.clone(),
            sources: hat
                .sources
                .iter()
                .map(|(key, source)| {
                    (
                        key.clone(),
                        Source {
                            name: source.name.clone(),
                            assets: source.assets.clone(),
                        },
                    )
                })
                .collect(),
            skills_sha256: hat.skills_sha256.clone(),
            agents: hat
                .agents
                .iter()
                .map(|(key, agent)| {
                    (
                        key.clone(),
                        Agent {
                            name: agent.name.clone(),
                            sha256: agent.sha256.clone(),
                        },
                    )
                })
                .collect(),
            mcp: hat.mcp.clone(),
        }
    }
}

impl From<Snapshot> for HatVersion {
    fn from(snapshot: Snapshot) -> Self {
        Self {
            id: snapshot.id,
            version: snapshot.version,
            manifest_sha256: snapshot.manifest_sha256,
            instruction_sha256: snapshot.instruction_sha256,
            asset_list_sha256: snapshot.asset_list_sha256,
            material_sha256: snapshot.material_sha256,
            sources: snapshot
                .sources
                .into_iter()
                .map(|(key, source)| {
                    (
                        key,
                        SourceSnapshot {
                            name: source.name,
                            assets: source.assets,
                        },
                    )
                })
                .collect(),
            skills_sha256: snapshot.skills_sha256,
            agents: snapshot
                .agents
                .into_iter()
                .map(|(key, agent)| {
                    (
                        key,
                        AgentPin {
                            name: agent.name,
                            sha256: agent.sha256,
                        },
                    )
                })
                .collect(),
            mcp: snapshot.mcp,
        }
    }
}

pub(super) fn fingerprint(hat: &HatVersion) -> Result<String> {
    Ok(store::digest(&serde_json::to_vec(&Snapshot::from(hat))?))
}

fn unique_map<'de, D, T>(decoder: D) -> std::result::Result<BTreeMap<String, T>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    struct Unique<T>(PhantomData<T>);
    impl<'de, T: Deserialize<'de>> Visitor<'de> for Unique<T> {
        type Value = BTreeMap<String, T>;

        fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
            formatter.write_str("an object with unique keys")
        }

        fn visit_map<M: MapAccess<'de>>(
            self,
            mut map: M,
        ) -> std::result::Result<Self::Value, M::Error> {
            let mut values = BTreeMap::new();
            while let Some((key, value)) = map.next_entry()? {
                if values.insert(key, value).is_some() {
                    return Err(de::Error::custom("duplicate object key"));
                }
            }
            Ok(values)
        }
    }
    decoder.deserialize_map(Unique(PhantomData))
}
