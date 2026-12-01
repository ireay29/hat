use std::{collections::BTreeSet, path::Path};

use rusqlite::{Transaction, TransactionBehavior};
use semver::Version;
use serde::Serialize;
use yaml_serde::{Mapping, Value};

use super::{
    Asset, PreparedHat, ResolvedEntry, WorkingFiles, install_prepared, prepare, resolve_entry,
};
use crate::core::{
    Error, Result,
    store::{self, Store},
};

#[derive(Serialize)]
pub(crate) struct Release {
    pub id: String,
    pub version: String,
    pub lifecycle: String,
    pub changed: bool,
}

impl Release {
    fn existing(entry: ResolvedEntry) -> Self {
        Self {
            id: entry.hat.id,
            version: entry.hat.version,
            lifecycle: entry.manifest.lifecycle,
            changed: false,
        }
    }
}

pub(super) fn definition(bytes: &[u8]) -> Result<Mapping> {
    let mut fields: Mapping = yaml_serde::from_slice(bytes)
        .map_err(|e| Error::invalid(format!("invalid hat.yaml: {e}")))?;
    fields.remove("version");
    fields.remove("lifecycle");
    Ok(fields)
}

fn same_content(
    store: &Store,
    entry: &ResolvedEntry,
    draft: &PreparedHat,
    fields: &Mapping,
) -> Result<bool> {
    let registered = &entry.hat;
    let mut comparison = draft.hat.clone();
    comparison.version.clone_from(&registered.version);
    comparison
        .manifest_sha256
        .clone_from(&registered.manifest_sha256);
    if definition(&store::blob(&store.conn, &registered.manifest_sha256)?)? != *fields {
        return Ok(false);
    }
    if !comparison.matches_requested(registered) {
        comparison
            .material_sha256
            .clone_from(&registered.material_sha256);
        comparison
            .asset_list_sha256
            .clone_from(&registered.asset_list_sha256);
        if comparison != *registered
            || draft.local_links
            || WorkingFiles::load(store, entry)?.as_ref() != Some(&draft.working_files)
        {
            return Ok(false);
        }
        // A restored copy contains regular files at the selected names. Explicit
        // selection order is in the definition; groups also freeze the expanded list.
        if let Some(hash) = &draft.hat.asset_list_sha256 {
            let assets: Vec<Asset> = serde_json::from_slice(&draft.blobs[hash])?;
            if assets != entry.manifest.assets {
                return Ok(false);
            }
        }
    }
    verify_existing_blobs(store, entry, draft)?;
    Ok(true)
}

fn verify_existing_blobs(store: &Store, entry: &ResolvedEntry, draft: &PreparedHat) -> Result<()> {
    let registered = &entry.hat;
    for hash in draft
        .blobs
        .keys()
        .filter(|hash| Some(*hash) != draft.hat.asset_list_sha256.as_ref())
        .chain(registered.asset_list_sha256.iter())
        .chain(registered.skills_sha256.iter())
        .chain(std::iter::once(&registered.instruction_sha256))
    {
        store::blob(&store.conn, hash)?;
    }
    Ok(())
}

fn reuse(
    store: &Store,
    tx: Transaction<'_>,
    entry: ResolvedEntry,
    draft: &PreparedHat,
) -> Result<Release> {
    // Re-reading an original folder can backfill link information absent from
    // an older catalog. Only save it after verifying the original material pin.
    if draft.local_links
        && draft.hat.material_digest() == entry.hat.material_digest()
        && WorkingFiles::registered(store, &entry.hat)?.as_ref() != Some(&draft.working_files)
    {
        draft.working_files.save(&tx, &entry.hat)?;
    }
    tx.commit()?;
    Ok(Release::existing(entry))
}

pub(crate) fn release(
    path: &Path,
    id: &str,
    requested: Option<&str>,
    exact: bool,
) -> Result<Release> {
    let requested = requested
        .map(Version::parse)
        .transpose()
        .map_err(|e| Error::invalid(format!("invalid release version: {e}")))?;
    let store = Store::write(&store::registration_dir()?)?;
    // A waiting publisher must inspect the current draft after acquiring the lock.
    let tx = Transaction::new_unchecked(&store.conn, TransactionBehavior::Immediate)?;
    let mut draft = prepare(path)?;
    if draft.hat.id != id {
        return Err(Error::conflict(
            "the working directory now contains a different hat",
        ));
    }
    let mut fields = definition(&draft.manifest_bytes)?;
    let mut versions = BTreeSet::new();
    let mut query = tx.prepare("SELECT version FROM hats WHERE id=?1")?;
    for row in query.query_map([id], |r| r.get::<_, String>(0))? {
        versions.insert(
            Version::parse(&row?)
                .map_err(|e| Error::new(5, format!("invalid stored version: {e}")))?,
        );
    }
    drop(query);
    let ids = BTreeSet::from([id.to_owned()]);
    let existing = |version: &Version| resolve_entry(&store, &format!("{id}@{version}"), &ids);
    let latest = versions.last();
    let requested_exists = requested
        .as_ref()
        .is_some_and(|version| versions.contains(version));
    if let Some(version) = latest.filter(|_| !exact) {
        let mut entry = existing(version)?;
        // Restore chooses the newest eligible version. A higher deprecated
        // number still reserves its place when allocating the next patch.
        if entry.locally_deprecated || entry.manifest.lifecycle == "deprecated" {
            for earlier in versions.iter().rev().skip(1) {
                let candidate = existing(earlier)?;
                if !candidate.locally_deprecated && candidate.manifest.lifecycle != "deprecated" {
                    entry = candidate;
                    break;
                }
            }
        }
        if same_content(&store, &entry, &draft, &fields)? {
            return reuse(&store, tx, entry, &draft);
        }
        // A newer registration can arrive after the private copy was restored.
        // Recognize the saved manifest and its material together, without
        // treating the author's editable version field alone as provenance.
        let original = Version::parse(&draft.hat.version)
            .map_err(|e| Error::invalid(format!("invalid draft version: {e}")))?;
        if entry.hat.version != draft.hat.version && versions.contains(&original) {
            let base = existing(&original)?;
            if base.hat.manifest_sha256 == draft.hat.manifest_sha256
                && same_content(&store, &base, &draft, &fields)?
            {
                return reuse(&store, tx, base, &draft);
            }
        }
    }
    let version = match (requested, latest) {
        (Some(version), _) => {
            if !exact && requested_exists {
                let entry = existing(&version)?;
                if same_content(&store, &entry, &draft, &fields)? {
                    return reuse(&store, tx, entry, &draft);
                }
                return Err(Error::conflict(format!(
                    "{id}@{version} is already installed with different content"
                ))
                .with_action("Choose an unused version or omit --to for the next patch version."));
            }
            version.to_string()
        }
        (None, Some(version)) => {
            let patch = version
                .patch
                .checked_add(1)
                .ok_or_else(|| Error::invalid("patch version exhausted; specify --to VERSION"))?;
            Version::new(version.major, version.minor, patch).to_string()
        }
        (None, None) => draft.hat.version.clone(),
    };
    fields.insert(Value::from("version"), Value::from(version.clone()));
    fields.insert(Value::from("lifecycle"), Value::from("ready"));
    draft.manifest_bytes = yaml_serde::to_string(&fields)
        .map_err(|e| Error::invalid(format!("cannot serialize hat.yaml: {e}")))?
        .into_bytes();
    draft.hat.manifest_sha256 = store::digest(&draft.manifest_bytes);
    draft.hat.version.clone_from(&version);
    if exact && requested_exists {
        let entry = resolve_entry(&store, &format!("{id}@{version}"), &ids)?;
        if entry.hat == draft.hat {
            verify_existing_blobs(&store, &entry, &draft)?;
        } else if entry.hat.manifest_sha256 != draft.hat.manifest_sha256
            || !same_content(&store, &entry, &draft, &definition(&draft.manifest_bytes)?)?
        {
            return Err(Error::conflict(format!(
                "{id}@{version} is already registered with different content"
            ))
            .with_action(
                "Check that this draft and its shared parts match the sender's release.",
            ));
        }
        return reuse(&store, tx, entry, &draft);
    }
    install_prepared(path, draft, &tx)?;
    tx.commit()?;
    Ok(Release {
        id: id.to_owned(),
        version,
        lifecycle: "ready".into(),
        changed: true,
    })
}
