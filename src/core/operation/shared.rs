// A process may stop after publishing a shared file. If someone then edits an
// unrelated server, reverse the owned changes against the live document. Keep
// both the displaced file and the user's edit until the exchange is confirmed.
use super::*;
use crate::core::{mcp, plan::RUNTIMES};

#[derive(Clone, Debug, Deserialize, Serialize)]
pub(super) struct Repair {
    observed: Stamp,
    mode: u32,
    replacement: Stamp,
    pub(super) finished: bool,
}

pub(super) fn undo(
    store: &Store,
    project: &Project,
    journal: &mut Journal,
    index: usize,
    work: &Dir,
) -> Result<bool> {
    let step = journal.steps[index].clone();
    let Some(after) = &step.shared else {
        return Ok(false);
    };
    if !step.attempted {
        return Ok(false);
    }
    let runtime = RUNTIMES
        .into_iter()
        .find(|r| r.mcp_path() == step.path)
        .ok_or_else(|| Error::new(5, "invalid MCP journal path"))?;
    let saved = OsStr::new(&step.slot);
    let repair_name = format!("merge-{}", step.slot);
    let repair_slot = OsStr::new(&repair_name);
    let action = journal.action(&step);
    let backup = match action {
        Action::Create => None,
        Action::Replace => step.displaced.as_ref(),
        Action::Remove => step.expected.as_ref(),
    };
    let check = |error: io::Error| Error::io(7, &step.path, error);

    let repair = if let Some(repair) = step.repair {
        repair
    } else {
        if let Some(backup) = backup {
            if !backup.matches(work, saved).map_err(check)? {
                return Ok(false);
            }
        } else if work.node(saved).map_err(check)?.is_some() {
            return Ok(false);
        }
        let parent = journal.parent(project, &step.path).map_err(check)?;
        let Some(Entry::File(current)) = parent
            .entry(Path::new(base_name(&step.path)))
            .map_err(check)?
        else {
            return Ok(false);
        };
        if action != Action::Remove
            && step.expected.as_ref().is_some_and(|a|matches!(a,Artifact::SharedFile{stamp,mode} if stamp==&current.stamp && *mode==current.mode))
        {
            return Ok(false);
        }
        let before = journal
            .previous
            .as_ref()
            .and_then(|s| s.placements.iter().find(|p| p.path == step.path))
            .and_then(|p| p.mcp.as_ref());
        let wanted = if let Some(before) = before {
            let Some(Entry::File(original)) = work.entry(Path::new(saved)).map_err(check)? else {
                return Err(Error::new(7, "missing original shared configuration"));
            };
            before.values(runtime, &original.bytes)?
        } else {
            BTreeMap::new()
        };
        let merged = mcp::merge(runtime, Some(&current.bytes), Some(after), &wanted)?;
        let Some(bytes) = merged.bytes else {
            return Ok(false);
        };
        let hash = digest(&bytes);
        // A crash between creating the private staging file and saving its inode
        // can leave the exact intended bytes here. Never reclaim anything else.
        let replacement = match work.entry(Path::new(repair_slot)).map_err(check)? {
            None => work
                .write_new(repair_slot, &bytes, current.mode)
                .map_err(check)?,
            Some(Entry::File(file)) if file.stamp.sha256 == hash && file.mode == current.mode => {
                file.stamp
            }
            _ => return Err(Error::new(7, "MCP recovery staging file changed")),
        };
        let repair = Repair {
            observed: current.stamp,
            mode: current.mode,
            replacement,
            finished: false,
        };
        journal.steps[index].repair = Some(repair.clone());
        store.save(&project.path, journal)?;
        repair
    };
    if !repair.finished {
        let edited = Artifact::SharedFile {
            stamp: repair.observed.clone(),
            mode: repair.mode,
        };
        let replacement = Artifact::SharedFile {
            stamp: repair.replacement.clone(),
            mode: repair.mode,
        };
        if !edited.matches(work, repair_slot).map_err(check)? {
            let parent = journal.parent(project, &step.path).map_err(check)?;
            let name = base_name(&step.path);
            if !replacement.matches(work, repair_slot).map_err(check)?
                || !edited.matches(&parent, name).map_err(check)?
            {
                return Err(Error::new(
                    7,
                    "shared configuration changed again during recovery; kept both files",
                ));
            }
            journal.working(project).map_err(check)?;
            work.exchange(repair_slot, &parent, name).map_err(check)?;
            checkpoint(&format!("after-mcp-recovery-exchange:{}", step.path))?;
            journal.parent(project, &step.path).map_err(check)?;
            if !edited.matches(work, repair_slot).map_err(check)? {
                return Err(Error::new(
                    7,
                    "shared configuration changed during the recovery exchange; kept the displaced file",
                ));
            }
        }
        journal.steps[index]
            .repair
            .as_mut()
            .expect("recorded recovery")
            .finished = true;
        store.save(&project.path, journal)?;
    }
    clean_artifact(
        Some(work),
        &repair_name,
        Some(&Artifact::SharedFile {
            stamp: repair.observed,
            mode: repair.mode,
        }),
    )
    .map_err(check)?;
    clean_artifact(Some(work), &step.slot, backup).map_err(check)?;
    Ok(true)
}
