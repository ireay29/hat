mod shared;

use std::{collections::BTreeMap, ffi::OsStr, io, path::Path};

use serde::{Deserialize, Serialize};

use super::{
    Renderer,
    catalog::HatVersion,
    error::{Error, Result},
    fsops::{Dir, Entry, Id, Node, Stamp},
    plan::{Placement, Plan, Project, Selection, base_name, parent_dir},
    store::{Store, digest},
};
use crate::adapters::codex;

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Use,
    Update,
    Sync,
    Clean,
    Fusion,
    Off,
    Rollback,
}

impl Kind {
    pub fn name(self) -> &'static str {
        match self {
            Self::Clean => "clean",
            Self::Sync => "sync",
            Self::Use => "use",
            Self::Update => "update",
            Self::Fusion => "fusion",
            Self::Off => "off",
            Self::Rollback => "rollback",
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
enum Artifact {
    File(Stamp),
    SharedFile { stamp: Stamp, mode: u32 },
    Directory(Id),
}

impl Artifact {
    fn directory(&self) -> bool {
        matches!(self, Self::Directory(_))
    }

    fn matches(&self, directory: &Dir, name: &OsStr) -> io::Result<bool> {
        match (self, directory.node(name)?) {
            (Self::File(stamp) | Self::SharedFile { stamp, .. }, Some(Node::File(id)))
                if stamp.id == id =>
            {
                let actual = directory.read_digest(name, id)?;
                Ok(actual.stamp == *stamp
                    && match self {
                        Self::SharedFile { mode, .. } => actual.mode & 0o777 == *mode,
                        _ => true,
                    })
            }
            (Self::Directory(expected), Some(Node::Directory(id))) => Ok(id == *expected),
            _ => Ok(false),
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum Action {
    Create,
    Remove,
    Replace,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
struct Step {
    path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    shared: Option<super::mcp::Ownership>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    repair: Option<shared::Repair>,
    slot: String,
    directory: bool,
    planned_sha256: Option<String>,
    // Legacy journals only recorded the identity after writing the slot.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    planned_mode: Option<u32>,
    #[serde(default)]
    executable: bool,
    expected: Option<Artifact>,
    attempted: bool,
    #[serde(default)]
    create_recovered: bool,
    #[serde(default)]
    action: Option<Action>,
    #[serde(default)]
    displaced: Option<Artifact>,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct Journal {
    #[serde(default = "Renderer::legacy_version")]
    pub(super) render_version: u32,
    pub kind: Kind,
    pub root: Id,
    pub work: String,
    pub committed: bool,
    previous: Option<Selection>,
    requested: Option<HatVersion>,
    work_id: Option<Id>,
    // New reservations remain read-only until SQLite has recorded the inode.
    // Older journals created ordinary writable private directories immediately.
    #[serde(default)]
    read_only_reservation: bool,
    parents: BTreeMap<String, Id>,
    steps: Vec<Step>,
}

fn is_mcp_path(path: &str) -> bool {
    super::plan::RUNTIMES.iter().any(|r| r.mcp_path() == path)
}

impl Journal {
    pub(super) fn validate(&self) -> std::result::Result<(), String> {
        let valid_name = self
            .work
            .strip_prefix(".hat-operation-")
            .is_some_and(|nonce| nonce.len() == 32 && nonce.bytes().all(|b| b.is_ascii_hexdigit()));
        if !valid_name {
            return Err("invalid staging directory name".into());
        }
        if self.kind == Kind::Rollback && self.previous.is_none() {
            // Restoring the last hat removed by off starts with no selection.
            if self.requested.is_none()
                || self.steps.iter().any(|s| {
                    s.action != Some(Action::Create)
                        && !(s.action == Some(Action::Replace) && is_mcp_path(&s.path))
                })
            {
                return Err("invalid rollback from an empty selection".into());
            }
        }
        for (index, step) in self.steps.iter().enumerate() {
            let valid_path = super::plan::RUNTIMES
                .iter()
                .any(|runtime| runtime.allows_path(&step.path, step.directory));
            if self.action(step) == Action::Replace
                && (step.directory
                    || !matches!(
                        step.displaced,
                        Some(Artifact::File(_) | Artifact::SharedFile { .. })
                    )
                    || (self.previous.is_none() && !is_mcp_path(&step.path)))
            {
                return Err(format!("invalid replacement record for {:?}", step.path));
            }
            if (step.shared.is_some() && (step.directory || !is_mcp_path(&step.path)))
                || (step.repair.is_some() && step.shared.is_none())
            {
                return Err("invalid shared configuration recovery record".into());
            }
            if let Some(mode) = step.planned_mode {
                let contents_valid = if step.directory {
                    mode == 0o755 && step.planned_sha256.is_none()
                } else {
                    step.planned_sha256.as_ref().is_some_and(|hash| {
                        hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit())
                    })
                };
                if mode & !0o777 != 0 || self.action(step) == Action::Remove || !contents_valid {
                    return Err(format!("invalid staged entry recipe for {:?}", step.path));
                }
            }
            if step.create_recovered
                && (self.committed
                    || self.action(step) != Action::Create
                    || !step.attempted
                    || step.planned_mode.is_none())
            {
                return Err(format!(
                    "invalid create recovery record for {:?}",
                    step.path
                ));
            }
            if !valid_path || step.slot != format!("entry-{index}") {
                return Err(format!("invalid operation step for {:?}", step.path));
            }
        }
        Ok(())
    }

    fn new(
        kind: Kind,
        project: &Project,
        parents: BTreeMap<String, Id>,
        render_version: u32,
    ) -> Result<Self> {
        let mut bytes = [0_u8; 16];
        getrandom::fill(&mut bytes).map_err(|e| {
            Error::new(
                6,
                format!("cannot name the operation's staging directory: {e}"),
            )
        })?;
        let work = format!(".hat-operation-{}", &digest(&bytes)[..32]);
        if project
            .dir
            .node(OsStr::new(&work))
            .map_err(|e| Error::io(6, &work, e))?
            .is_some()
        {
            return Err(Error::conflict(format!(
                "staging path is already occupied: {work}"
            )));
        }
        Ok(Self {
            kind,
            render_version,
            root: project.id,
            work,
            committed: false,
            previous: None,
            requested: None,
            work_id: None,
            read_only_reservation: true,
            parents,
            steps: Vec::new(),
        })
    }

    fn add(&mut self, path: &str, directory: bool, expected: Option<Artifact>, action: Action) {
        self.steps.push(Step {
            path: path.to_owned(),
            shared: None,
            repair: None,
            slot: format!("entry-{}", self.steps.len()),
            directory,
            planned_sha256: None,
            planned_mode: None,
            executable: false,
            expected,
            attempted: false,
            create_recovered: false,
            action: Some(action),
            displaced: None,
        });
    }

    fn action(&self, step: &Step) -> Action {
        step.action.unwrap_or(match self.kind {
            Kind::Use | Kind::Update | Kind::Fusion | Kind::Off | Kind::Sync | Kind::Clean => {
                Action::Create
            }
            Kind::Rollback => Action::Remove,
        })
    }

    fn parent(&self, project: &Project, path: &str) -> io::Result<Dir> {
        let parent = parent_dir(path);
        let id = self
            .parents
            .get(parent)
            .copied()
            .or_else(|| {
                self.steps.iter().find_map(|step| match &step.expected {
                    Some(Artifact::Directory(id)) if step.path == parent => Some(*id),
                    _ => None,
                })
            })
            .ok_or_else(|| {
                io::Error::other(format!("no directory identity recorded for {parent:?}"))
            })?;
        project.checked_dir(parent, id)
    }

    fn work_dir(&self, project: &Project) -> io::Result<Option<Dir>> {
        project.check()?;
        if project.id != self.root {
            return Err(io::Error::other(
                "project directory identity changed since the operation began",
            ));
        }
        match project.dir.node(OsStr::new(&self.work))? {
            None => Ok(None),
            Some(Node::Directory(id)) if Some(id) == self.work_id => {
                let dir = project.checked_dir(&self.work, id)?;
                if !matches!(dir.owned_permissions()?, Some(0o500 | 0o700)) {
                    return Err(io::Error::other("staging directory is not private"));
                }
                Ok(Some(dir))
            }
            _ => Err(io::Error::other(
                "cannot verify the identity of the staging directory",
            )),
        }
    }

    fn working(&self, project: &Project) -> io::Result<Dir> {
        self.work_dir(project)?
            .ok_or_else(|| io::Error::other("the staging directory disappeared"))
    }

    fn create_work(&mut self, store: &Store, project: &Project) -> Result<()> {
        project
            .check()
            .map_err(|e| Error::io(3, project.path.display(), e))?;
        let name = OsStr::new(&self.work);
        project
            .dir
            .mkdir(name, 0o500)
            .map_err(|e| Error::io(6, &self.work, e))?;
        checkpoint("after-work-mkdir")?;
        let dir = self
            .unpublished_work(project)
            .map_err(|e| self.recovery_error(project, e))?
            .ok_or_else(|| self.recovery_error(project, "the staging reservation disappeared"))?;
        self.work_id = Some(dir.id().map_err(|e| Error::io(6, &self.work, e))?);
        store.save(&project.path, self)?;
        dir.enable_staging_writes()
            .map_err(|e| Error::io(6, &self.work, e))
    }

    fn unpublished_work(&self, project: &Project) -> io::Result<Option<Dir>> {
        project.check()?;
        if project.id != self.root {
            return Err(io::Error::other("project directory identity changed"));
        }
        let Some(node) = project.dir.node(OsStr::new(&self.work))? else {
            return Ok(None);
        };
        if let Node::Directory(id) = node {
            let dir = project.checked_dir(&self.work, id)?;
            let mode = if self.read_only_reservation {
                0o500
            } else {
                0o700
            };
            if dir.is_private_reservation(mode)? && dir.empty()? {
                return Ok(Some(dir));
            }
        }
        Err(io::Error::other(
            "unrecognized staging directory; its contents were preserved",
        ))
    }

    fn recovery_error(&self, project: &Project, message: impl std::fmt::Display) -> Error {
        Error::new(
            7,
            format!(
                "recovery required in {}: {message}. Staging/backup location: {}. Run 'hat recover' after inspecting the affected paths",
                project.path.display(),
                project.path.join(&self.work).display(),
            ),
        )
    }
}

pub fn apply(
    store: &mut Store,
    project: &Project,
    plan: &Plan,
    previous: Option<&Selection>,
    kind: Kind,
    restoring: Option<&Selection>,
) -> Result<Option<Selection>> {
    let mut parents: BTreeMap<_, _> = plan
        .parents
        .iter()
        .filter_map(|(path, id)| id.map(|id| (path.clone(), id)))
        .collect();
    if let Some(old) = previous {
        for (dir, id) in &old.parents {
            parents.entry(dir.clone()).or_insert(*id);
        }
    }
    let mut journal = Journal::new(kind, project, parents, u32::from(plan.renderer))?;
    journal.previous = previous.cloned();
    journal.requested = Some(plan.hat.as_ref().clone());
    for (path, expected) in &plan.parents {
        if expected.is_none() {
            journal.add(path, true, None, Action::Create);
            journal.steps.last_mut().unwrap().planned_mode = Some(0o755);
        }
    }
    for output in &plan.files {
        let old = output.previous.stamp().map(|stamp| match &output.previous {
            super::plan::PreviousOutput::File { mode, .. } if output.mcp.is_some() => {
                Artifact::SharedFile { stamp, mode: *mode }
            }
            _ => Artifact::File(stamp),
        });
        match output.action {
            "create" | "replace" => {
                let action = if output.action == "create" {
                    Action::Create
                } else {
                    Action::Replace
                };
                journal.add(&output.path, false, None, action);
                let step = journal.steps.last_mut().unwrap();
                step.shared = output.mcp.clone();
                step.planned_sha256 = Some(digest(output.bytes()));
                step.executable = output.executable;
                step.planned_mode = Some(match &output.previous {
                    super::plan::PreviousOutput::File { mode, .. } if output.mcp.is_some() => *mode,
                    _ if step.executable => 0o700,
                    _ => 0o600,
                });
                step.displaced = old;
            }
            "remove" => {
                journal.add(&output.path, false, old, Action::Remove);
                journal.steps.last_mut().unwrap().shared = output.mcp.clone();
            }
            "keep" => {}
            _ => return Err(Error::conflict("blocked output in placement plan")),
        }
    }
    if let Some(old) = previous {
        for dir in old
            .created
            .iter()
            .rev()
            .filter(|dir| !retains_parent(plan, dir))
        {
            journal.add(
                dir,
                true,
                Some(Artifact::Directory(old.parents[dir])),
                Action::Remove,
            );
        }
    }
    if journal
        .steps
        .iter()
        .any(|s| journal.action(s) == Action::Replace)
    {
        project
            .dir
            .require_rename_support(true)
            .map_err(|e| Error::io(2, project.path.display(), e))?;
    }
    let blobs: Vec<_> = plan
        .files
        .iter()
        .filter(|f| f.mcp.is_none())
        .map(|output| output.bytes())
        .collect();
    store.start(&project.path, &journal, &blobs)?;
    let result = (|| {
        verify_plan(project, plan)?;
        if !journal.steps.is_empty() {
            journal.create_work(store, project)?;
        }
        for index in 0..journal.steps.len() {
            if journal.action(&journal.steps[index]) == Action::Remove {
                detach(store, project, &mut journal, index)?;
            } else {
                prepare_use_step(store, project, &mut journal, index, plan)?;
                publish_use_step(store, project, &mut journal, index, plan)?;
            }
        }
        checkpoint("before-commit")?;
        verify_input(project, plan)?;
        if !journal.steps.is_empty() {
            verify_detached(project, &journal)?;
        }
        let selection = if plan.hats.values().all(Vec::is_empty) {
            None
        } else {
            Some(selection(project, plan, &journal, previous, restoring)?)
        };
        commit(store, project, &mut journal, previous, selection.as_ref())?;
        Ok(selection)
    })();
    conclude(store, project, result, || store.selection(&project.path))
}

fn verify_plan(project: &Project, plan: &Plan) -> Result<()> {
    verify_input(project, plan)?;
    for (parent, expected) in &plan.parents {
        let actual = project
            .dir
            .branch(Path::new(parent))
            .and_then(|dir| dir.id());
        let stable = match actual {
            Ok(id) => Some(id) == *expected,
            Err(e) if e.kind() == io::ErrorKind::NotFound => expected.is_none(),
            Err(e) => return Err(Error::io(3, parent, e)),
        };
        if !stable {
            return Err(Error::conflict(format!(
                "output parent changed: {parent:?}"
            )));
        }
    }
    for file in plan.files.iter().filter(|f| f.action == "create") {
        match project.dir.parent(Path::new(&file.path)) {
            Ok((dir, name))
                if dir
                    .node(name)
                    .map_err(|e| Error::io(3, &file.path, e))?
                    .is_none() => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(Error::io(3, &file.path, e)),
            _ => {
                return Err(Error::conflict(format!(
                    "output appeared after planning: {}",
                    file.path
                )));
            }
        }
    }
    Ok(())
}

fn verify_input(project: &Project, plan: &Plan) -> Result<()> {
    project
        .check()
        .map_err(|e| Error::io(3, project.path.display(), e))?;
    if let Some(file) = plan.files.iter().find(|file| file.input_path.is_some()) {
        let entry = project
            .dir
            .entry(Path::new(codex::INPUT))
            .map_err(|e| Error::io(3, codex::INPUT, e))?;
        let bytes = match &entry {
            None if file.input.is_none() => None,
            Some(Entry::File(input)) if Some(&input.stamp) == file.input.as_ref() => {
                Some(input.bytes.as_slice())
            }
            _ => {
                return Err(Error::conflict(
                    "AGENTS.md changed after planning; retry the original command",
                ));
            }
        };
        let budget = codex::instruction_budget(&project.path, bytes)?;
        if file.content.len() > budget {
            return Err(Error::conflict(
                "Codex instruction limit changed after planning; retry the original command",
            ));
        }
    }
    Ok(())
}

fn prepare_use_step(
    store: &Store,
    project: &Project,
    journal: &mut Journal,
    index: usize,
    plan: &Plan,
) -> Result<()> {
    let work = journal
        .working(project)
        .map_err(|e| Error::io(6, &journal.work, e))?;
    let step = &mut journal.steps[index];
    let slot = OsStr::new(&step.slot);
    let mode = step
        .planned_mode
        .expect("new stage has recorded permissions");
    let artifact = if step.directory {
        work.mkdir(slot, mode as libc::mode_t)
            .map_err(|e| Error::io(6, &step.path, e))?;
        let id = work
            .branch(Path::new(slot))
            .and_then(|dir| dir.id())
            .map_err(|e| Error::io(6, &step.path, e))?;
        Artifact::Directory(id)
    } else {
        let output = plan
            .files
            .iter()
            .find(|f| f.path == step.path)
            .expect("planned output");
        let stamp = work
            .write_new(slot, output.bytes(), mode)
            .map_err(|e| Error::io(6, &step.path, e))?;
        if step.shared.is_some() {
            Artifact::SharedFile { stamp, mode }
        } else {
            Artifact::File(stamp)
        }
    };
    checkpoint(&format!("after-stage-write:{}", step.path))?;
    step.expected = Some(artifact);
    store.save(&project.path, journal)
}

fn publish_use_step(
    store: &Store,
    project: &Project,
    journal: &mut Journal,
    index: usize,
    plan: &Plan,
) -> Result<()> {
    let step = &journal.steps[index];
    verify_input(project, plan)?;
    let path = step.path.clone();
    checkpoint(&format!("before-publish:{path}"))?;
    let parent = journal
        .parent(project, &path)
        .map_err(|e| Error::io(3, &path, e))?;
    let work = journal
        .working(project)
        .map_err(|e| Error::io(6, &journal.work, e))?;
    let artifact = step
        .expected
        .as_ref()
        .expect("publication follows preparation");
    if !artifact
        .matches(&work, OsStr::new(&step.slot))
        .map_err(|e| Error::io(3, &path, e))?
    {
        return Err(Error::conflict(format!("staged entry changed: {path}")));
    }
    journal.steps[index].attempted = true;
    store.save(&project.path, journal)?;
    let step = &journal.steps[index];
    journal
        .parent(project, &path)
        .map_err(|e| Error::io(3, &path, e))?;
    journal
        .working(project)
        .map_err(|e| Error::io(3, &journal.work, e))?;
    let slot = OsStr::new(&step.slot);
    if let Some(old) = &step.displaced {
        work.exchange(slot, &parent, base_name(&path))
            .map_err(|e| rename_error(&path, e))?;
        checkpoint(&format!("after-exchange:{path}"))?;
        if !old
            .matches(&work, slot)
            .map_err(|e| Error::io(3, &path, e))?
        {
            return Err(Error::conflict(format!(
                "managed output changed during replacement: {path}"
            )));
        }
    } else {
        work.rename_new(slot, &parent, base_name(&path))
            .map_err(|e| rename_error(&path, e))?;
    }
    journal
        .parent(project, &path)
        .map_err(|e| Error::io(3, &path, e))?;
    checkpoint(&format!("after-publish:{path}"))?;
    Ok(())
}

fn retains_parent(plan: &Plan, path: &str) -> bool {
    plan.files.iter().any(|f| {
        f.remains_managed()
            && Path::new(&f.path)
                .parent()
                .is_some_and(|p| p.starts_with(path))
    }) || plan.untouched.iter().any(|p| {
        Path::new(&p.path)
            .parent()
            .is_some_and(|dir| dir.starts_with(path))
    })
}

fn selection(
    project: &Project,
    plan: &Plan,
    journal: &Journal,
    previous: Option<&Selection>,
    restoring: Option<&Selection>,
) -> Result<Selection> {
    let mut parents: BTreeMap<_, _> = plan
        .parents
        .iter()
        .filter_map(|(p, id)| id.map(|id| (p.clone(), id)))
        .collect();
    if let Some(old) = previous {
        for (dir, id) in &old.parents {
            if retains_parent(plan, dir) {
                parents.entry(dir.clone()).or_insert(*id);
            }
        }
    }
    parents.insert(String::new(), project.id);
    let mut created: Vec<_> = previous
        .into_iter()
        .flat_map(|s| &s.created)
        .filter(|p| retains_parent(plan, p))
        .cloned()
        .collect();
    if let Some(saved) = restoring {
        for dir in &saved.created {
            if parents
                .get(dir)
                .is_some_and(|id| Some(id) == saved.parents.get(dir))
                && !created.contains(dir)
            {
                created.push(dir.clone());
            }
        }
    }
    for step in journal
        .steps
        .iter()
        .filter(|s| s.directory && journal.action(s) == Action::Create)
    {
        let Some(Artifact::Directory(id)) = step.expected else {
            unreachable!("verified staged directory")
        };
        project
            .checked_dir(&step.path, id)
            .map_err(|e| Error::io(3, &step.path, e))?;
        parents.insert(step.path.clone(), id);
        created.push(step.path.clone());
    }
    parents.retain(|dir, _| dir.is_empty() || retains_parent(plan, dir));
    created.retain(|dir| retains_parent(plan, dir));
    let mut placements = plan.untouched.clone();
    for file in plan.files.iter().filter(|file| file.action != "remove") {
        if file.action == "keep" {
            let parent = journal
                .parent(project, &file.path)
                .map_err(|e| Error::io(3, &file.path, e))?;
            let current = parent
                .entry(Path::new(base_name(&file.path)))
                .map_err(|e| Error::io(3, &file.path, e))?;
            let Some(Entry::File(current)) = current else {
                return Err(Error::conflict(format!(
                    "managed output changed before commit: {}",
                    file.path
                )));
            };
            if current.bytes != file.bytes() || current.stamp.executable != file.executable {
                return Err(Error::conflict(format!(
                    "managed output changed before commit: {}",
                    file.path
                )));
            }
            if !file.remains_managed() {
                continue;
            }
            placements.push(Placement {
                mcp: file.mcp.clone(),
                runtime: file.runtime,
                path: file.path.clone(),
                file: current.stamp,
                input: file.input.clone(),
            });
            continue;
        }
        let step = journal
            .steps
            .iter()
            .find(|step| step.path == file.path)
            .expect("every output has a step");
        let Some(artifact @ (Artifact::File(stamp) | Artifact::SharedFile { stamp, .. })) =
            step.expected.as_ref()
        else {
            unreachable!("verified staged output")
        };
        let parent = journal
            .parent(project, &file.path)
            .map_err(|e| Error::io(3, &file.path, e))?;
        if !artifact
            .matches(&parent, base_name(&file.path))
            .map_err(|e| Error::io(3, &file.path, e))?
        {
            return Err(Error::conflict(format!(
                "published output changed before commit: {}",
                file.path
            )));
        }
        if !file.remains_managed() {
            continue;
        }
        placements.push(Placement {
            mcp: file.mcp.clone(),
            runtime: file.runtime,
            path: file.path.clone(),
            file: stamp.clone(),
            input: file.input.clone(),
        });
    }
    placements.sort_by_key(|p| p.runtime);
    Ok(Selection {
        render_version: u32::from(plan.renderer),
        hats: plan.hats.clone(),
        version_requests: plan.version_requests.clone(),
        root: project.id,
        placements,
        parents,
        created,
    })
}

pub fn rollback(
    store: &mut Store,
    project: &Project,
    previous: Option<&Selection>,
    restore: Option<&Selection>,
) -> Result<()> {
    if previous.is_some_and(|s| project.id != s.root) {
        return Err(Error::conflict(
            "project directory identity changed since application",
        ));
    }
    let has_shared = previous.is_some_and(|s| s.placements.iter().any(|f| f.mcp.is_some()));
    if restore.is_some() || has_shared {
        let empty = super::plan::RUNTIMES
            .into_iter()
            .map(|r| (r, Vec::new()))
            .collect();
        let material = match restore {
            Some(target) => super::plan::Material::Saved(target),
            None => super::plan::Material::Layers {
                hats: &empty,
                hat: previous
                    .and_then(|s| s.hats.values().flatten().next())
                    .expect("current MCP selection"),
                render: &[],
                new_request: None,
                untouched: &[],
            },
        };
        let plan = super::plan::make(store, project, material, previous)?;
        if let Some(issue) = plan.issues.iter().max_by_key(|i| i.code) {
            return Err(Error::new(
                issue.code,
                format!("{}: {}", issue.path, issue.reason),
            ));
        }
        apply(store, project, &plan, previous, Kind::Rollback, restore)?;
        return Ok(());
    }
    let previous = previous.ok_or_else(|| Error::new(5, "missing state to roll back"))?;
    let mut journal = Journal::new(
        Kind::Rollback,
        project,
        previous.parents.clone(),
        previous.render_version,
    )?;
    journal.previous = Some(previous.clone());
    for file in &previous.placements {
        let parent = journal
            .parent(project, &file.path)
            .map_err(|e| Error::io(3, &file.path, e))?;
        let entry = parent
            .entry(Path::new(base_name(&file.path)))
            .map_err(|e| Error::io(3, &file.path, e))?;
        let current = match entry {
            Some(Entry::File(current))
                if current.stamp.sha256 == file.file.sha256
                    && current.stamp.executable == file.file.executable =>
            {
                current
            }
            Some(Entry::File(current)) => {
                let original = super::store::blob(&store.conn, &file.file.sha256)?;
                let kind = if current.stamp.id == file.file.id {
                    "edited"
                } else {
                    "replaced"
                };
                let lines = if original == current.bytes
                    && current.stamp.executable != file.file.executable
                {
                    "executable permission changed".to_owned()
                } else {
                    changed_lines(&original, &current.bytes)
                };
                return Err(Error::conflict(format!(
                    "{} was {kind}; {lines}. Save your edits, then restore the generated contents before retrying",
                    file.path
                )));
            }
            None => {
                return Err(Error::conflict(format!(
                    "managed output was removed: {}",
                    file.path
                )));
            }
            Some(_) => {
                return Err(Error::conflict(format!(
                    "managed output was replaced by a non-regular file: {}",
                    file.path
                )));
            }
        };
        // The content may have been restored by an editor's atomic save. Pin
        // today's identity for every check from preflight through detachment.
        journal.add(
            &file.path,
            false,
            Some(Artifact::File(current.stamp)),
            Action::Remove,
        );
    }
    for path in previous.created.iter().rev() {
        let expected = *previous.parents.get(path).ok_or_else(|| {
            super::store::invalid_record(&project.path, format!("missing identity for {path}"))
        })?;
        journal.add(
            path,
            true,
            Some(Artifact::Directory(expected)),
            Action::Remove,
        );
    }
    store.start(&project.path, &journal, &[])?;
    let result = (|| {
        journal.create_work(store, project)?;
        for index in 0..journal.steps.len() {
            detach(store, project, &mut journal, index)?;
        }
        checkpoint("before-commit")?;
        verify_detached(project, &journal)?;
        commit(store, project, &mut journal, Some(previous), None)
    })();
    conclude(store, project, result, || Ok(()))
}

/// Report affected line numbers without copying private instructions into diagnostics.
pub(super) fn changed_lines(before: &[u8], after: &[u8]) -> String {
    if std::str::from_utf8(before).is_err() || std::str::from_utf8(after).is_err() {
        return format!(
            "binary contents changed ({} bytes to {} bytes)",
            before.len(),
            after.len()
        );
    }
    let before: Vec<_> = before.split_inclusive(|b| *b == b'\n').collect();
    let after: Vec<_> = after.split_inclusive(|b| *b == b'\n').collect();
    let prefix = before
        .iter()
        .zip(&after)
        .take_while(|(a, b)| a == b)
        .count();
    let suffix = before[prefix..]
        .iter()
        .rev()
        .zip(after[prefix..].iter().rev())
        .take_while(|(a, b)| a == b)
        .count();
    let first = prefix + 1;
    let range = |end| {
        if end == prefix {
            if prefix == 0 {
                "empty range at start of file".into()
            } else {
                format!("empty range after line {prefix}")
            }
        } else if first == end {
            format!("line {first}")
        } else {
            format!("lines {first}-{end}")
        }
    };
    let old_end = before.len() - suffix;
    let new_end = after.len() - suffix;
    format!("original {}, current {}", range(old_end), range(new_end))
}

fn detach(store: &Store, project: &Project, journal: &mut Journal, index: usize) -> Result<()> {
    let step = &journal.steps[index];
    let path = step.path.clone();
    checkpoint(&format!("before-detach:{path}"))?;
    let parent = journal
        .parent(project, &path)
        .map_err(|e| Error::io(3, &path, e))?;
    let name = base_name(&path);
    let expected = step
        .expected
        .clone()
        .expect("rollback records original artifacts");
    if !expected
        .matches(&parent, name)
        .map_err(|e| Error::io(3, &path, e))?
    {
        return Err(Error::conflict(format!(
            "managed entry changed before removal: {path}"
        )));
    }
    if expected.directory()
        && !parent
            .branch(Path::new(name))
            .and_then(|dir| dir.empty())
            .map_err(|e| Error::io(3, &path, e))?
    {
        return Ok(());
    }

    let work = journal
        .working(project)
        .map_err(|e| Error::io(6, &journal.work, e))?;
    journal.steps[index].attempted = true;
    store.save(&project.path, journal)?;
    let slot = OsStr::new(&journal.steps[index].slot);
    checkpoint(&format!("before-detach-rename:{path}"))?;
    journal
        .parent(project, &path)
        .map_err(|e| Error::io(3, &path, e))?;
    journal
        .working(project)
        .map_err(|e| Error::io(3, &journal.work, e))?;
    parent
        .rename_new(name, &work, slot)
        .map_err(|e| rename_error(&path, e))?;
    journal
        .parent(project, &path)
        .map_err(|e| Error::io(3, &path, e))?;
    checkpoint(&format!("after-detach:{path}"))?;
    if !expected
        .matches(&work, slot)
        .map_err(|e| Error::io(3, &path, e))?
        || (expected.directory()
            && !work
                .branch(Path::new(slot))
                .and_then(|dir| dir.empty())
                .map_err(|e| Error::io(3, &path, e))?)
    {
        return Err(Error::conflict(format!(
            "managed entry was edited during removal: {path}"
        )));
    }
    Ok(())
}

fn verify_detached(project: &Project, journal: &Journal) -> Result<()> {
    let work = journal
        .working(project)
        .map_err(|e| Error::io(3, &journal.work, e))?;
    for step in journal
        .steps
        .iter()
        .filter(|step| step.attempted && journal.action(step) != Action::Create)
    {
        let slot = OsStr::new(&step.slot);
        let expected = step
            .displaced
            .as_ref()
            .or(step.expected.as_ref())
            .expect("displaced entries have an expected identity");
        let retained = expected
            .matches(&work, slot)
            .map_err(|e| Error::io(3, &step.path, e))?;
        let empty = !step.directory
            || work
                .branch(Path::new(slot))
                .and_then(|dir| dir.empty())
                .map_err(|e| Error::io(3, &step.path, e))?;
        if !retained || !empty {
            return Err(Error::conflict(format!(
                "backup changed before commit: {}",
                step.path
            )));
        }
        if journal.action(step) == Action::Replace {
            continue;
        }
        match journal.parent(project, &step.path) {
            Ok(parent)
                if parent
                    .node(base_name(&step.path))
                    .map_err(|e| Error::io(3, &step.path, e))?
                    .is_none() => {}
            Err(e)
                if e.kind() == io::ErrorKind::NotFound
                    && journal.steps.iter().any(|dir| {
                        dir.attempted
                            && dir.directory
                            && step.path != dir.path
                            && Path::new(&step.path).starts_with(&dir.path)
                    }) => {}
            _ => {
                return Err(Error::conflict(format!(
                    "path changed after detaching: {}",
                    step.path
                )));
            }
        }
    }
    Ok(())
}

fn commit(
    store: &mut Store,
    project: &Project,
    journal: &mut Journal,
    before: Option<&Selection>,
    after: Option<&Selection>,
) -> Result<()> {
    project
        .check()
        .map_err(|e| Error::io(3, project.path.display(), e))?;
    if journal.work_id.is_some() {
        journal
            .working(project)
            .map_err(|e| Error::io(3, &journal.work, e))?;
    }
    journal.committed = true;
    store.finish(&project.path, journal.kind.name(), before, after, journal)?;
    checkpoint("after-commit")
}

fn conclude<T>(
    store: &Store,
    project: &Project,
    result: Result<T>,
    committed_value: impl FnOnce() -> Result<T>,
) -> Result<T> {
    let mut journal = store
        .operation(&project.path)
        .map_err(|e| {
            Error::new(
                7,
                format!("cannot read the operation record, run 'hat recover': {e}"),
            )
        })?
        .ok_or_else(|| Error::new(7, "operation record disappeared before cleanup"))?;
    match (result, journal.committed) {
        (Ok(value), true) => {
            settle(store, project, &mut journal)?;
            Ok(value)
        }
        (Err(error), false) => {
            settle(store, project, &mut journal)?;
            let code = if matches!(error.code, 2 | 3) { 3 } else { 6 };
            Err(Error::new(
                code,
                format!(
                    "{}; operation was restored to its starting state",
                    error.message
                ),
            ))
        }
        (Err(_), true) => {
            // SQLite committed the selection and the journal in one transaction.
            let value = committed_value().map_err(|e| journal.recovery_error(project, e))?;
            settle(store, project, &mut journal)?;
            Ok(value)
        }
        (Ok(_), false) => Err(journal.recovery_error(project, "operation was not committed")),
    }
}

pub fn settle(store: &Store, project: &Project, journal: &mut Journal) -> Result<()> {
    if journal.work_id.is_none() && !journal.committed && !journal.steps.iter().any(|s| s.attempted)
    {
        // mkdir and the SQLite commit cannot be one transaction. A reservation
        // may be reclaimed only before publication, while private and still empty.
        if let Some(dir) = journal
            .unpublished_work(project)
            .map_err(|e| journal.recovery_error(project, e))?
        {
            journal.work_id = Some(dir.id().map_err(|e| journal.recovery_error(project, e))?);
            store
                .save(&project.path, journal)
                .map_err(|e| journal.recovery_error(project, e))?;
        }
    }
    let work = journal
        .work_dir(project)
        .map_err(|e| journal.recovery_error(project, e))?;
    let mut problems: Vec<(String, String)> = Vec::new();
    for index in (0..journal.steps.len()).rev() {
        if journal.steps[index].create_recovered {
            continue;
        }
        if work.is_some() {
            journal
                .working(project)
                .map_err(|e| journal.recovery_error(project, e))?;
        }
        if !journal.committed
            && let Some(work) = &work
        {
            match shared::undo(store, project, journal, index, work) {
                Ok(true) => continue,
                Ok(false) => {}
                Err(error) => {
                    let step = &journal.steps[index];
                    problems.push((step.path.clone(), format!("({}): {error}", step.slot)));
                    continue;
                }
            }
        }
        let step = &journal.steps[index];
        let undoing_create = !journal.committed && journal.action(step) == Action::Create;
        // An unresolved child may still need this directory, and a repaired
        // shared config can leave user-owned settings here.
        if undoing_create
            && step.directory
            && (problems
                .iter()
                .any(|(path, _)| Path::new(path).starts_with(&step.path))
                || journal.steps.iter().any(|s| {
                    s.repair.as_ref().is_some_and(|r| r.finished)
                        && Path::new(&s.path).starts_with(&step.path)
                }))
        {
            continue;
        }
        let result = if journal.committed {
            clean_artifact(
                work.as_ref(),
                &step.slot,
                step.displaced.as_ref().or(step.expected.as_ref()),
            )
        } else {
            match journal.action(step) {
                Action::Create => undo_use(project, journal, work.as_ref(), step),
                Action::Remove => undo_rollback(project, journal, work.as_ref(), step),
                Action::Replace => undo_replace(project, journal, work.as_ref(), step),
            }
        };
        if let Err(e) = result {
            problems.push((step.path.clone(), format!("({}): {e}", step.slot)));
        } else if undoing_create && step.attempted && step.planned_mode.is_some() {
            // Record the completed undo before a later step may remove its parent.
            let path = step.path.clone();
            journal.steps[index].create_recovered = true;
            store
                .save(&project.path, journal)
                .map_err(|e| journal.recovery_error(project, e))?;
            checkpoint(&format!("after-recover-create:{path}"))
                .map_err(|e| journal.recovery_error(project, e))?;
        }
    }
    if !problems.is_empty() {
        let details = problems
            .into_iter()
            .map(|(path, error)| format!("{path} {error}"))
            .collect::<Vec<_>>();
        return Err(journal.recovery_error(project, details.join("; ")));
    }
    if let Some(work) = work {
        let empty = work
            .empty()
            .map_err(|e| journal.recovery_error(project, e))?;
        if !empty {
            return Err(
                journal.recovery_error(project, "staging directory contains unrecognized entries")
            );
        }
        journal
            .working(project)
            .map_err(|e| journal.recovery_error(project, e))?;
        project
            .dir
            .unlink(OsStr::new(&journal.work), true)
            .map_err(|e| journal.recovery_error(project, e))?;
    }
    store
        .clear(&project.path)
        .map_err(|e| journal.recovery_error(project, e))
}

fn cleanup_slot(work: Option<&Dir>, step: &Step) -> io::Result<()> {
    if let (Some(work), Some(mode)) = (work, step.planned_mode)
        && step.expected.is_none()
        && !step.attempted
    {
        let slot = OsStr::new(&step.slot);
        let Some(entry) = work.node(slot)? else {
            return Ok(());
        };
        if work.is_private_reservation(0o700)? {
            match (entry, step.directory) {
                (Node::File(id), false) => {
                    let actual = work.read_digest(slot, id)?;
                    if actual.privately_owned
                        && actual.mode == mode
                        && step.planned_sha256.as_ref() == Some(&actual.stamp.sha256)
                    {
                        return work.unlink(slot, false);
                    }
                }
                (Node::Directory(id), true) => {
                    let directory = work.branch(Path::new(slot))?;
                    // mkdir applies the writer's umask. A recognized empty slot
                    // can have fewer permissions than the requested mode.
                    if directory.id()? == id
                        && directory
                            .owned_permissions()?
                            .is_some_and(|actual| actual & !mode == 0)
                        && directory.empty()?
                    {
                        return clean_artifact(
                            Some(work),
                            &step.slot,
                            Some(&Artifact::Directory(id)),
                        );
                    }
                }
                _ => {}
            }
        }
        return Err(io::Error::other(
            "staged entry no longer matches the recorded plan; kept it",
        ));
    }
    clean_artifact(work, &step.slot, step.expected.as_ref())
}

fn clean_artifact(work: Option<&Dir>, slot: &str, artifact: Option<&Artifact>) -> io::Result<()> {
    let Some(work) = work else {
        return Ok(());
    };
    let slot = OsStr::new(slot);
    if work.node(slot)?.is_none() {
        return Ok(());
    }
    let artifact =
        artifact.ok_or_else(|| io::Error::other("staged entry identity was not recorded"))?;
    if !artifact.matches(work, slot)? {
        return Err(io::Error::other("staged entry was edited or replaced"));
    }
    work.unlink(slot, artifact.directory())
}

fn undo_use(
    project: &Project,
    journal: &Journal,
    work: Option<&Dir>,
    step: &Step,
) -> io::Result<()> {
    let slot = OsStr::new(&step.slot);
    if let Some(work) = work
        && work.node(slot)?.is_some()
    {
        return cleanup_slot(Some(work), step);
    }
    if !step.attempted {
        return Ok(());
    }
    let Some(expected) = &step.expected else {
        return Err(io::Error::other("missing staged entry identity"));
    };
    let parent = match journal.parent(project, &step.path) {
        Ok(parent) => parent,
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            // A pre-existing ancestor must still be at its recorded path.
            for (directory, id) in &journal.parents {
                if Path::new(&step.path).starts_with(directory) {
                    project.checked_dir(directory, *id).map_err(|error| {
                        io::Error::other(format!(
                            "pre-existing parent {directory:?} changed: {error}"
                        ))
                    })?;
                }
            }
            // Older recovery attempts could already have removed a created
            // parent. New journals record each completed undo before that move.
            return if step.planned_mode.is_none() {
                Ok(())
            } else {
                Err(io::Error::other(format!(
                    "created parent {:?} is missing",
                    parent_dir(&step.path)
                )))
            };
        }
        Err(e) => return Err(e),
    };
    let name = base_name(&step.path);
    if parent.node(name)?.is_none() {
        return Ok(());
    }
    if !expected.matches(&parent, name)? {
        return Err(io::Error::other(
            "published entry was edited or replaced; kept the current entry",
        ));
    }
    let work = work.ok_or_else(|| io::Error::other("staging directory is missing"))?;
    if expected.directory() && !parent.branch(Path::new(name))?.empty()? {
        return Err(io::Error::other(
            "created directory has additional files; kept it",
        ));
    }
    journal.working(project)?;
    parent.rename_new(name, work, slot)?;
    journal.parent(project, &step.path)?;
    if !expected.matches(work, slot)?
        || (expected.directory() && !work.branch(Path::new(slot))?.empty()?)
    {
        work.rename_new(slot, &parent, name)?;
        return Err(io::Error::other(
            "the current entry changed during recovery; restored it to its original path",
        ));
    }
    cleanup_slot(Some(work), step)
}

/// An exchange leaves the actual displaced file in the staging slot. Retire
/// only our published file, then restore the displaced entry without overwrite.
/// The separate retirement slot makes both moves restartable after a crash.
fn undo_replace(
    project: &Project,
    journal: &Journal,
    work: Option<&Dir>,
    step: &Step,
) -> io::Result<()> {
    if !step.attempted {
        return cleanup_slot(work, step);
    }
    let published = step
        .expected
        .as_ref()
        .ok_or_else(|| io::Error::other("missing replacement identity"))?;
    let parent = journal.parent(project, &step.path)?;
    let name = base_name(&step.path);
    let slot = OsStr::new(&step.slot);
    let backup_exists = match work {
        Some(work) => work.node(slot)?.is_some(),
        None => false,
    };
    if let Some(work) = work
        && backup_exists
    {
        if published.matches(work, slot)? {
            // The exchange did not take place.
            return cleanup_slot(Some(work), step);
        }
        let mut retired = step.clone();
        retired.slot = format!("retired-{}", step.slot);
        if work.node(OsStr::new(&retired.slot))?.is_some() || parent.node(name)?.is_some() {
            undo_use(project, journal, Some(work), &retired)?;
        }
    } else if published.matches(&parent, name)? {
        return Err(io::Error::other("missing backup for the exchanged output"));
    }
    let mut displaced = step.clone();
    displaced.expected = step.displaced.clone();
    undo_rollback(project, journal, work, &displaced)
}

fn undo_rollback(
    project: &Project,
    journal: &Journal,
    work: Option<&Dir>,
    step: &Step,
) -> io::Result<()> {
    if !step.attempted {
        return cleanup_slot(work, step);
    }
    let parent = journal.parent(project, &step.path)?;
    let name = base_name(&step.path);
    let slot = OsStr::new(&step.slot);
    if let Some(work) = work
        && work.node(slot)?.is_some()
    {
        journal.working(project)?;
        check_restore_input(project, journal, step)?;
        work.rename_new(slot, &parent, name)?;
        journal.parent(project, &step.path)?;
        if step.path == codex::OUTPUT {
            checkpoint("after-restore:AGENTS.override.md").map_err(io::Error::other)?;
        }
    } else if parent.node(name)?.is_none() {
        return Err(io::Error::other(
            "both the original and backup entries are missing",
        ));
    }
    if let Err(error) = check_restore_input(project, journal, step) {
        // The input can change during the rename, or after a previously interrupted
        // recovery published the override. Move only the recorded output back into
        // its backup slot so that Codex can read the user's current AGENTS.md.
        if let (Some(work), Some(expected)) = (work, &step.expected)
            && work.node(slot)?.is_none()
            && expected.matches(&parent, name)?
        {
            journal.working(project)?;
            journal.parent(project, &step.path)?;
            parent.rename_new(name, work, slot)?;
            if !expected.matches(work, slot)? {
                work.rename_new(slot, &parent, name)?;
            }
        }
        return Err(error);
    }
    Ok(())
}

fn check_restore_input(project: &Project, journal: &Journal, step: &Step) -> io::Result<()> {
    if step.path != codex::OUTPUT {
        return Ok(());
    }
    let placement = journal
        .previous
        .as_ref()
        .and_then(|s| s.placements.iter().find(|p| p.path == codex::OUTPUT))
        .ok_or_else(|| io::Error::other("missing recorded Codex input for rollback"))?;
    let matches = match (
        project.dir.entry(Path::new(codex::INPUT))?,
        &placement.input,
    ) {
        (None, None) => true,
        (Some(Entry::File(current)), Some(expected)) => current.stamp.sha256 == expected.sha256,
        _ => false,
    };
    if matches {
        Ok(())
    } else {
        Err(io::Error::other(
            "AGENTS.md changed since AGENTS.override.md was generated; preserve the edits and restore the original input before retrying recovery",
        ))
    }
}

fn rename_error(path: &str, error: io::Error) -> Error {
    let code = if matches!(
        error.kind(),
        io::ErrorKind::AlreadyExists | io::ErrorKind::NotFound
    ) {
        3
    } else {
        6
    };
    Error::io(code, path, error)
}

fn checkpoint(name: &str) -> Result<()> {
    #[cfg(feature = "verification-faults")]
    {
        if std::env::var("HAT_VERIFY_PAUSE").as_deref() == Ok(name) {
            let marker = std::env::var_os("HAT_VERIFY_MARKER")
                .ok_or_else(|| Error::new(6, "verification marker path missing"))?;
            let marker = std::path::PathBuf::from(marker);
            let marker_tmp = marker.with_extension("marker-tmp");
            std::fs::write(&marker_tmp, name)
                .and_then(|()| std::fs::rename(&marker_tmp, &marker))
                .map_err(|e| Error::io(6, marker.display(), e))?;
            let release = marker.with_extension("release");
            while !release.exists() {
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
        }
        if std::env::var("HAT_VERIFY_FAIL").as_deref() == Ok(name) {
            return Err(Error::io(
                6,
                name,
                io::Error::other("injected write failure"),
            ));
        }
    }
    let _ = name;
    Ok(())
}
