use super::{
    Error, Result, Runtime,
    catalog::{self, HatVersion},
    mcp,
    plan::{Project, Selection},
    skills,
    store::{self, Store},
    workflow::{check_pending, data_outside_project, lock_preview},
};
use serde::Serialize;
use std::{collections::BTreeMap, path::Path};

#[derive(Serialize)]
pub struct AssetUse {
    pub runtime: Runtime,
    pub hat: String,
    pub asset: String,
    pub source_path: String,
    pub selection_reason: String,
    pub recorded_outputs: Vec<String>,
}

pub fn asset_uses(path: &Path) -> Result<Vec<AssetUse>> {
    let project = Project::open(path)?;
    lock_preview(&project)?;
    let Some(store) = Store::read(&data_outside_project(&project)?)? else {
        return Ok(vec![]);
    };
    let _snapshot = store.conn.unchecked_transaction()?;
    check_pending(&store, &project)?;
    let Some(selected) = store.checked_state(&project.path)?.0 else {
        return Ok(vec![]);
    };
    if selected.root != project.id {
        return Err(Error::conflict(
            "project directory identity changed since application",
        ));
    }
    let mut uses = Vec::new();
    for (&runtime, hats) in &selected.hats {
        for hat in hats {
            uses.extend(hat_uses(&store, &selected, hat, runtime)?);
        }
    }
    Ok(uses)
}

fn hat_uses(
    store: &Store,
    selected: &Selection,
    hat: &HatVersion,
    runtime: Runtime,
) -> Result<Vec<AssetUse>> {
    let assets = catalog::pinned_assets(store, hat, runtime)?;
    let rules = catalog::pinned_rules(store, hat)?;
    let mut uses = Vec::new();
    let mut add = |kind: &str, key: &str, outputs: Vec<String>| {
        let qualified = hat.asset_label(key);
        let (source, path) = qualified
            .split_once('/')
            .expect("source-qualified asset path");
        let name = if kind == "skills" {
            catalog::short_name(path)
        } else {
            Path::new(path)
                .file_stem()
                .and_then(|n| n.to_str())
                .unwrap_or(path)
        };
        let reasons: std::collections::BTreeSet<_> = rules
            .iter()
            .filter_map(|rule| rule.reason(source, kind, path))
            .collect();
        if reasons.is_empty() {
            return Err(Error::new(
                5,
                format!("no selection rule for {qualified} in the pinned hat.yaml"),
            ));
        }
        uses.push(AssetUse {
            runtime,
            hat: format!("{}@{}", hat.id, hat.version),
            asset: format!("{source}/{kind}/{name}"),
            source_path: qualified,
            selection_reason: reasons.into_iter().collect::<Vec<_>>().join(" and "),
            recorded_outputs: outputs,
        });
        Ok(())
    };
    let recorded = |output: &str| {
        selected
            .placements
            .iter()
            .any(|p| p.runtime == runtime && p.path == output)
    };
    for key in assets.instructions {
        let out = runtime.output();
        add(
            "instructions",
            &key,
            recorded(out).then(|| out.to_owned()).into_iter().collect(),
        )?;
    }
    if let Some(hash) = &hat.skills_sha256 {
        let index = skills::load(store, hash)?;
        for key in assets.skills {
            let files = index
                .get(&key)
                .ok_or_else(|| Error::new(5, format!("missing Skill {key}")))?;
            let root = format!("{}/{}", runtime.skill_dir(), catalog::short_name(&key));
            let outputs = files
                .keys()
                .map(|f| format!("{root}/{f}"))
                .filter(|p| recorded(p))
                .collect();
            add("skills", &key, outputs)?;
        }
    }
    for key in assets.agents {
        let out = hat.agents[&key].output(runtime);
        let outputs = recorded(&out).then_some(out).into_iter().collect();
        add("agents", &key, outputs)?;
    }
    for key in assets.mcp {
        let definition = mcp::Definition::parse(&key, &store::blob(&store.conn, &hat.mcp[&key])?)?;
        let out = runtime.mcp_path();
        let outputs = selected
            .placements
            .iter()
            .find(|p| p.runtime == runtime && p.path == out)
            .and_then(|p| p.mcp.as_ref())
            .filter(|o| o.entries.contains_key(definition.name()))
            .map(|_| format!("{out} [{}]", definition.name()))
            .into_iter()
            .collect();
        add("mcp", &key, outputs)?;
    }
    Ok(uses)
}

pub fn mermaid(rows: &[AssetUse]) -> String {
    let mut text = String::from("flowchart LR\n");
    let mut nodes = BTreeMap::new();
    let mut edges = std::collections::BTreeSet::new();
    for row in rows {
        let mut node = |kind: &str, scope: &str, label: &str| {
            let next = nodes.len();
            *nodes
                .entry((kind.to_owned(), scope.to_owned(), label.to_owned()))
                .or_insert_with(|| {
                    let mut escaped = String::new();
                    for c in label.chars() {
                        if c.is_alphanumeric() || " /._-@".contains(c) {
                            escaped.push(c);
                        } else {
                            escaped.push_str(&format!("#{};", u32::from(c)));
                        }
                    }
                    text.push_str(&format!("    n{next}[\"{escaped}\"]\n"));
                    next
                })
        };
        let app = node("runtime", "", row.runtime.name());
        let hat = node("hat", row.runtime.name(), &row.hat);
        let asset = node(
            "asset",
            &format!("{}/{}", row.runtime.name(), row.hat),
            &row.source_path,
        );
        edges.insert((app, hat));
        edges.insert((hat, asset));
        for path in &row.recorded_outputs {
            edges.insert((asset, node("output", row.runtime.name(), path)));
        }
    }
    for (from, to) in edges {
        text.push_str(&format!("    n{from} --> n{to}\n"));
    }
    text
}
