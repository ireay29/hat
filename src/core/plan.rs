use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::OsStr,
    fs, io,
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};

use super::{
    Renderer, Runtime,
    catalog::HatVersion,
    error::{Error, Result},
    fsops::{Dir, Entry, FilenameRules, Id, Node, Stamp},
    mcp,
    store::{Store, blob},
};
use crate::adapters::{claude_code, codex};

mod destinations;

impl Runtime {
    pub(crate) fn output(self) -> &'static str {
        match self {
            Self::ClaudeCode => claude_code::OUTPUT,
            Self::Codex => codex::OUTPUT,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::ClaudeCode => "claude-code",
            Self::Codex => "codex",
        }
    }
}

pub const RUNTIMES: [Runtime; 2] = [Runtime::ClaudeCode, Runtime::Codex];

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct Placement {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mcp: Option<mcp::Ownership>,
    pub runtime: Runtime,
    pub path: String,
    pub file: Stamp,
    pub input: Option<Stamp>,
}

pub type Stacks = BTreeMap<Runtime, Vec<HatVersion>>;
pub type VersionRequests = BTreeMap<Runtime, BTreeMap<String, VersionRequest>>;

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum VersionRequest {
    Automatic,
    Explicit,
    Shared,
}

impl VersionRequest {
    pub fn from_name(name: &str) -> Self {
        if name.contains('@') {
            Self::Explicit
        } else {
            Self::Automatic
        }
    }

    pub fn label(self, version: &str) -> &str {
        match self {
            Self::Explicit => version,
            Self::Automatic => "automatic",
            Self::Shared => "shared file",
        }
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(try_from = "SelectionRecord", into = "SelectionRecord")]
pub struct Selection {
    pub render_version: u32,
    pub hats: Stacks,
    pub version_requests: VersionRequests,
    pub root: Id,
    pub placements: Vec<Placement>,
    pub parents: BTreeMap<String, Id>,
    pub created: Vec<String>,
}

#[derive(Serialize, Deserialize)]
struct SelectionRecord {
    #[serde(default = "Renderer::legacy_version")]
    render_version: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    hat: Option<HatVersion>,
    hats: Option<Stacks>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    version_requests: VersionRequests,
    root: Id,
    placements: Vec<Placement>,
    parents: BTreeMap<String, Id>,
    created: Vec<String>,
}

impl TryFrom<SelectionRecord> for Selection {
    type Error = String;

    fn try_from(record: SelectionRecord) -> std::result::Result<Self, String> {
        let legacy_hat = record.hat.as_ref();
        let hats = match record.hats {
            Some(hats) => hats,
            None => {
                let hat = legacy_hat.ok_or("missing selected hats")?;
                RUNTIMES
                    .into_iter()
                    .map(|runtime| {
                        let selected = record.placements.iter().any(|p| p.runtime == runtime);
                        (runtime, if selected { vec![hat.clone()] } else { vec![] })
                    })
                    .collect()
            }
        };
        let selection = Self {
            render_version: record.render_version,
            hats,
            version_requests: record.version_requests,
            root: record.root,
            placements: record.placements,
            parents: record.parents,
            created: record.created,
        };
        selection.validate()?;
        if legacy_hat.is_some() && legacy_hat != selection.single_hat() {
            return Err("legacy hat disagrees with runtime selections".into());
        }
        Ok(selection)
    }
}

impl From<Selection> for SelectionRecord {
    fn from(value: Selection) -> Self {
        Self {
            render_version: value.render_version,
            hat: value.single_hat().cloned(),
            hats: Some(value.hats),
            version_requests: value.version_requests,
            root: value.root,
            placements: value.placements,
            parents: value.parents,
            created: value.created,
        }
    }
}

impl Selection {
    pub fn version_request(&self, runtime: Runtime, id: &str) -> Option<VersionRequest> {
        self.version_requests.get(&runtime)?.get(id).copied()
    }

    pub fn single_hat(&self) -> Option<&HatVersion> {
        let mut hats = self.hats.values().flatten();
        let first = hats.next()?;
        hats.all(|hat| hat == first).then_some(first)
    }

    pub fn selected_runtimes(&self) -> impl Iterator<Item = Runtime> + '_ {
        self.hats
            .iter()
            .filter(|(_, hats)| !hats.is_empty())
            .map(|(&runtime, _)| runtime)
    }

    pub(super) fn validate(&self) -> std::result::Result<(), String> {
        let mut parents = std::collections::BTreeSet::new();
        if self.hats.len() != RUNTIMES.len() || self.selected_runtimes().next().is_none() {
            return Err("missing selected runtimes or hats".into());
        }
        let mut versions = BTreeMap::new();
        for (runtime, requests) in &self.version_requests {
            if requests
                .keys()
                .any(|id| !self.hats[runtime].iter().any(|hat| &hat.id == id))
            {
                return Err("version request for an unselected hat".into());
            }
        }
        for hats in self.hats.values() {
            let mut ids = std::collections::BTreeSet::new();
            for hat in hats {
                if !ids.insert(&hat.id)
                    || versions
                        .insert(&hat.id, hat)
                        .is_some_and(|prev| prev != hat)
                {
                    return Err(format!("duplicate hat or inconsistent version: {}", hat.id));
                }
            }
        }
        for (index, file) in self.placements.iter().enumerate() {
            if self.hats.get(&file.runtime).is_none_or(Vec::is_empty)
                || !file.runtime.allows_path(&file.path, false)
                || (file.path == file.runtime.mcp_path()) != file.mcp.is_some()
                || file.mcp.as_ref().is_some_and(|o| {
                    o.entries.is_empty() || o.entries.keys().any(|name| !mcp::valid_name(name))
                })
                || (file.path != file.runtime.output()
                    && !self.hats[&file.runtime].iter().any(|hat| {
                        if file.path == file.runtime.mcp_path() {
                            !hat.mcp.is_empty()
                        } else if file.runtime.is_agent_path(Path::new(&file.path)) {
                            hat.agents
                                .values()
                                .any(|pin| pin.output(file.runtime) == file.path)
                        } else {
                            hat.skills_sha256.is_some()
                        }
                    }))
                || (file.path != crate::adapters::codex::OUTPUT && file.input.is_some())
                || self.placements[..index].iter().any(|p| p.path == file.path)
            {
                return Err(format!("unexpected or duplicate placement {:?}", file.path));
            }
            for parent in Path::new(&file.path).ancestors().skip(1) {
                let name = parent.to_str().expect("adapter paths are UTF-8");
                if !self.parents.contains_key(name) {
                    return Err(format!("missing parent {name:?} for {}", file.path));
                }
                parents.insert(name);
            }
        }
        if self.parents.get("") != Some(&self.root) {
            return Err("invalid project root identity".into());
        }
        for dir in &self.created {
            if dir.is_empty() || !parents.contains(dir.as_str()) {
                return Err(format!("unexpected created directory {dir:?}"));
            }
        }
        Ok(())
    }
}

#[derive(Debug, Eq, PartialEq, Serialize)]
pub struct InstructionSource {
    pub hat: String,
    pub version: String,
    pub path: String,
}

#[derive(Debug, Eq, PartialEq, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum PreviousOutput {
    Absent,
    File {
        sha256: String,
        #[serde(skip)]
        id: Id,
        #[serde(skip)]
        executable: bool,
        #[serde(skip)]
        mode: u32,
        #[serde(skip)]
        content: Vec<u8>,
    },
    Other {
        kind: &'static str,
    },
    Unavailable,
}

#[derive(Debug, Eq, PartialEq, Serialize)]
pub struct PlannedFile {
    #[serde(skip)]
    pub mcp: Option<mcp::Ownership>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub servers: Vec<mcp::Change>,
    pub runtime: Runtime,
    pub path: String,
    pub action: &'static str,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub content: String,
    #[serde(skip)]
    pub attachment: Option<Vec<u8>>,
    #[serde(skip)]
    pub executable: bool,
    pub source: Option<InstructionSource>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub sources: Vec<InstructionSource>,
    pub previous: PreviousOutput,
    pub input_path: Option<&'static str>,
    #[serde(skip)]
    pub input: Option<Stamp>,
}

impl PlannedFile {
    pub fn remains_managed(&self) -> bool {
        self.action != "remove"
            && self
                .mcp
                .as_ref()
                .is_none_or(|state| !state.entries.is_empty())
    }
    pub fn bytes(&self) -> &[u8] {
        self.attachment
            .as_deref()
            .unwrap_or(self.content.as_bytes())
    }
}

#[derive(Debug, Eq, PartialEq, Serialize)]
pub struct Issue {
    pub code: u8,
    pub path: String,
    pub reason: String,
}

#[derive(Debug, Eq, PartialEq, Serialize)]
pub struct Diagnostic {
    pub path: String,
    pub reason: String,
}

#[derive(Debug, Eq, PartialEq, Serialize)]
pub struct Plan {
    #[serde(rename = "render_version")]
    pub(super) renderer: Renderer,
    #[serde(serialize_with = "super::serialize_path")]
    pub project: PathBuf,
    pub hat: Box<HatVersion>,
    pub files: Vec<PlannedFile>,
    pub hats: Stacks,
    pub previous_hats: Option<Stacks>,
    pub version_requests: VersionRequests,
    pub version_requests_changed: bool,
    pub issues: Vec<Issue>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub diagnostics: Vec<Diagnostic>,
    #[serde(skip)]
    pub parents: BTreeMap<String, Option<Id>>,
    #[serde(skip)]
    pub untouched: Vec<Placement>,
    // Confirmation also compares information absent from the CLI's public preview.
    #[serde(skip)]
    project_id: Id,
    #[serde(skip)]
    previous_selection: Option<Box<Selection>>,
}

impl Plan {
    pub(crate) fn records_changed(&self) -> bool {
        self.previous_selection.as_ref().is_none_or(|previous| {
            previous.hats != self.hats || previous.render_version != u32::from(self.renderer)
        }) || self.version_requests_changed
    }

    pub fn exit_code(&self) -> u8 {
        self.issues
            .iter()
            .map(|issue| issue.code)
            .max()
            .unwrap_or(0)
    }

    fn issue(&mut self, path: impl Into<String>, code: u8, reason: impl Into<String>) {
        self.issues.push(Issue {
            code,
            path: path.into(),
            reason: reason.into(),
        });
    }
}

pub struct Project {
    pub path: PathBuf,
    pub dir: Dir,
    pub id: Id,
    filenames: FilenameRules,
}

impl Project {
    pub fn open(path: &Path) -> Result<Self> {
        let path = fs::canonicalize(path).map_err(|e| Error::io(2, path.display(), e))?;
        let dir = Dir::open(&path).map_err(|e| Error::io(2, path.display(), e))?;
        let id = dir.id().map_err(|e| Error::io(2, path.display(), e))?;
        let filenames = dir.filename_rules();
        Ok(Self {
            path,
            dir,
            id,
            filenames,
        })
    }

    pub fn check(&self) -> io::Result<()> {
        if Dir::open(&self.path)?.id()? != self.id {
            return Err(io::Error::other("project directory identity changed"));
        }
        Ok(())
    }

    pub fn checked_dir(&self, name: &str, expected: Id) -> io::Result<Dir> {
        self.check()?;
        let dir = self.dir.branch(Path::new(name))?;
        if dir.id()? != expected || expected.device != self.id.device {
            return Err(io::Error::other(format!(
                "directory identity or volume changed: {name:?}"
            )));
        }
        Ok(dir)
    }
}

pub enum Material<'a> {
    Hat(&'a HatVersion, &'a [Runtime], VersionRequest),
    Layers {
        hat: &'a HatVersion,
        hats: &'a Stacks,
        render: &'a [Runtime],
        untouched: &'a [Runtime],
        new_request: Option<VersionRequest>,
    },
    Saved(&'a Selection),
}

impl Material<'_> {
    fn version_requests(&self, previous: Option<&Selection>) -> VersionRequests {
        match self {
            Self::Saved(saved) => saved.version_requests.clone(),
            Self::Hat(hat, targets, request) => targets
                .iter()
                .map(|runtime| (*runtime, BTreeMap::from([(hat.id.clone(), *request)])))
                .collect(),
            Self::Layers {
                hats, new_request, ..
            } => {
                let mut requests = VersionRequests::new();
                for (&runtime, stack) in *hats {
                    for hat in stack {
                        let request = match previous {
                            Some(s) if s.hats[&runtime].contains(hat) => {
                                s.version_request(runtime, &hat.id)
                            }
                            _ => *new_request,
                        };
                        if let Some(request) = request {
                            requests
                                .entry(runtime)
                                .or_default()
                                .insert(hat.id.clone(), request);
                        }
                    }
                }
                requests
            }
        }
    }
}

pub fn make(
    store: &Store,
    project: &Project,
    material: Material<'_>,
    selection: Option<&Selection>,
) -> Result<Plan> {
    let pin = match material {
        Material::Saved(saved) => Some(saved),
        _ => selection,
    };
    let renderer = match pin {
        Some(selected) => Renderer::from_version(selected.render_version)?,
        None => Renderer::CURRENT,
    };
    make_with_renderer(renderer, store, project, material, selection)
}

pub(super) fn make_with_renderer(
    renderer: Renderer,
    store: &Store,
    project: &Project,
    material: Material<'_>,
    selection: Option<&Selection>,
) -> Result<Plan> {
    let mut untouched = Vec::new();
    let (hat, hats, mut targets) = match material {
        Material::Hat(hat, targets, _) => {
            let hats = RUNTIMES
                .into_iter()
                .map(|r| {
                    (
                        r,
                        if targets.contains(&r) {
                            vec![hat.clone()]
                        } else {
                            vec![]
                        },
                    )
                })
                .collect();
            (hat.clone(), hats, targets.to_vec())
        }
        Material::Layers {
            hat,
            hats,
            render,
            untouched: unchanged,
            ..
        } => {
            untouched.extend_from_slice(unchanged);
            (hat.clone(), hats.clone(), render.to_vec())
        }
        Material::Saved(saved) => {
            if saved.root != project.id {
                return Err(Error::conflict(
                    "project identity changed since the previous application",
                ));
            }
            let hat = saved
                .hats
                .values()
                .flatten()
                .next()
                .ok_or_else(|| Error::new(5, "missing historical hat"))?;
            if let Some(current) = selection {
                for r in RUNTIMES {
                    if saved.hats[&r] == current.hats[&r]
                        && saved
                            .placements
                            .iter()
                            .filter(|p| p.runtime == r)
                            .eq(current.placements.iter().filter(|p| p.runtime == r))
                    {
                        untouched.push(r);
                    }
                }
            }
            (
                hat.clone(),
                saved.hats.clone(),
                RUNTIMES
                    .into_iter()
                    .filter(|r| saved.placements.iter().any(|p| p.runtime == *r))
                    .collect(),
            )
        }
    };
    let version_requests = material.version_requests(selection);
    targets.retain(|r| !untouched.contains(r));
    let mut plan = Plan {
        renderer,
        project: project.path.clone(),
        hat: Box::new(hat),
        hats,
        previous_hats: selection.map(|s| s.hats.clone()),
        version_requests_changed: selection.map_or(!version_requests.is_empty(), |s| {
            s.version_requests != version_requests
        }),
        version_requests,
        untouched: selection
            .into_iter()
            .flat_map(|s| &s.placements)
            .filter(|p| untouched.contains(&p.runtime))
            .cloned()
            .collect(),
        files: Vec::new(),
        issues: Vec::new(),
        diagnostics: Vec::new(),
        parents: BTreeMap::new(),
        project_id: project.id,
        previous_selection: selection.cloned().map(Box::new),
    };
    if let Err(e) = project.check() {
        plan.issue(".", 3, e.to_string());
        return Ok(plan);
    }
    if selection.is_some_and(|previous| previous.root != project.id) {
        plan.issue(
            ".",
            3,
            "the directory no longer matches the stored project identity",
        );
        return Ok(plan);
    }

    for runtime in targets.iter().copied() {
        let path = runtime.output();
        let mut sources = Vec::new();
        let mut combined = Vec::new();
        match material {
            Material::Saved(saved) => {
                for item in saved
                    .placements
                    .iter()
                    .filter(|p| p.runtime == runtime && p.path != path && p.mcp.is_none())
                {
                    let bytes = blob(&store.conn, &item.file.sha256)?;
                    if !runtime.is_agent_path(Path::new(&item.path)) {
                        let root = skill_root(runtime, &item.path);
                        check_skill_root(
                            &mut plan,
                            project,
                            selection,
                            Some(saved),
                            &root,
                            &item.path,
                        );
                    }
                    plan_output(
                        &mut plan,
                        project,
                        selection,
                        Output {
                            runtime,
                            path: &item.path,
                            bytes,
                            executable: item.file.executable,
                            sources: vec![],
                            input: None,
                        },
                    )?;
                }
                if !saved.placements.iter().any(|p| p.path == path) {
                    continue;
                }
            }
            _ => {
                (combined, sources) = plan_assets(&mut plan, store, project, selection, runtime)?;
                if sources.is_empty() {
                    continue;
                }
            }
        }
        let input_path = (runtime == Runtime::Codex).then_some(codex::INPUT);
        let input = if let Some(path) = input_path {
            match project.dir.entry(Path::new(path)) {
                Ok(None) => None,
                Ok(Some(Entry::File(input))) if std::str::from_utf8(&input.bytes).is_ok() => {
                    Some(input)
                }
                Ok(Some(_)) => {
                    plan.issue(
                        path,
                        3,
                        "expected a regular UTF-8 instruction file inside the project",
                    );
                    continue;
                }
                Err(e) => {
                    plan.issue(
                        path,
                        3,
                        format!("cannot safely read the existing instruction: {e}"),
                    );
                    continue;
                }
            }
        } else {
            None
        };
        let input_bytes = input.as_ref().map(|file| file.bytes.as_slice());
        let content = match material {
            Material::Hat(..) | Material::Layers { .. } => {
                renderer
                    .instruction(runtime, &combined, input_bytes)
                    .content
            }
            Material::Saved(saved) => {
                let output = saved
                    .placements
                    .iter()
                    .find(|p| p.path == path)
                    .expect("saved instruction placement");
                if runtime == Runtime::Codex
                    && output.input.as_ref().map(|s| &s.sha256)
                        != input.as_ref().map(|f| &f.stamp.sha256)
                {
                    let names = saved.hats[&runtime]
                        .iter()
                        .map(|hat| format!("{}@{}", hat.id, hat.version))
                        .collect::<Vec<_>>()
                        .join(", ");
                    plan.issue(codex::INPUT, 3, format!("AGENTS.md changed since {names} was applied; cannot restore the previous output"));
                }
                blob(&store.conn, &output.file.sha256)?
            }
        };
        if runtime == Runtime::Codex {
            match codex::instruction_budget(&project.path, input_bytes) {
                Ok(budget) if content.len() > budget => {
                    plan.issue(path, 2, format!("{} bytes exceed the available Codex instruction limit of {budget} bytes", content.len()));
                }
                Err(e) => plan.issue(path, e.code, e.message),
                _ => {}
            }
        }

        plan_output(
            &mut plan,
            project,
            selection,
            Output {
                runtime,
                path,
                bytes: content,
                executable: false,
                sources,
                input: input.map(|f| f.stamp),
            },
        )?;
    }
    for runtime in RUNTIMES.into_iter().filter(|r| !untouched.contains(r)) {
        let before = selection.and_then(|s| {
            s.placements
                .iter()
                .find(|p| p.runtime == runtime && p.mcp.is_some())
        });
        let apply = targets.contains(&runtime)
            && match material {
                Material::Saved(saved) => saved
                    .placements
                    .iter()
                    .any(|p| p.runtime == runtime && p.mcp.is_some()),
                _ => true,
            };
        if before.is_some() || (apply && plan.hats[&runtime].iter().any(|h| !h.mcp.is_empty())) {
            plan_mcp(&mut plan, store, project, runtime, before, apply)?;
        }
    }
    // Check declared role names as well as destination paths, including on rollback.
    for runtime in RUNTIMES {
        let agents: BTreeMap<_, _> = plan
            .files
            .iter()
            .filter(|f| f.runtime == runtime && runtime.is_agent_path(Path::new(&f.path)))
            .map(|f| {
                (
                    Path::new(&f.path)
                        .file_stem()
                        .unwrap()
                        .to_string_lossy()
                        .into_owned(),
                    f.path.clone(),
                )
            })
            .collect();
        if agents.is_empty() {
            continue;
        }
        match runtime.project_agent_names(&project.dir) {
            Ok(entries) => {
                for (name, path) in entries {
                    if let Some(target) = agents.get(&name)
                        && target != &path
                    {
                        plan.issue(
                            target,
                            3,
                            format!("Agent {name:?} is already defined in {path}"),
                        );
                    }
                }
            }
            Err(e) => plan.issue(
                runtime.agent_dir(),
                3,
                format!("cannot inspect project Agent names: {e}"),
            ),
        }
    }
    if let Some(previous) = selection {
        plan_removals(&mut plan, store, project, previous, &untouched)?;
        let changed: Vec<_> = previous
            .parents
            .iter()
            .filter(|(path, expected)| {
                plan.parents
                    .get(*path)
                    .is_some_and(|actual| *actual != Some(**expected))
            })
            .map(|(path, _)| path.clone())
            .collect();
        for path in changed {
            plan.issue(path, 3, "managed parent directory was replaced");
        }
    }
    if let Some(selection) = selection {
        for file in &plan.files {
            if let PreviousOutput::File {
                content,
                sha256,
                executable,
                ..
            } = &file.previous
                && file.path != file.runtime.mcp_path()
                && let Some(old) = selection.placements.iter().find(|p| p.path == file.path)
                && (old.file.sha256 != *sha256 || old.file.executable != *executable)
                && let Some(issue) = plan.issues.iter_mut().find(|i| i.path == file.path)
            {
                if old.file.executable != *executable {
                    issue.reason.push_str(": executable permission changed");
                }
                if old.file.sha256 == *sha256 {
                    continue;
                }
                let original = blob(&store.conn, &old.file.sha256)?;
                issue.reason.push_str(&format!(
                    ": {}",
                    super::operation::changed_lines(&original, content)
                ));
            }
        }
    }
    let paths = plan
        .files
        .iter()
        .filter(|file| matches!(file.action, "create" | "replace" | "keep"))
        .map(|file| file.path.as_str());
    plan.issues.extend(destinations::conflicts(
        paths,
        |path| project.filenames.key(path),
        |first, second| {
            plan.parents
                .get(first)
                .and_then(|id| *id)
                .is_some_and(|id| plan.parents.get(second) == Some(&Some(id)))
        },
    ));
    Ok(plan)
}

fn plan_assets(
    plan: &mut Plan,
    store: &Store,
    project: &Project,
    selection: Option<&Selection>,
    runtime: Runtime,
) -> Result<(Vec<u8>, Vec<InstructionSource>)> {
    let mut combined = Vec::new();
    let mut sources = Vec::new();
    let mut scoped = Vec::new();
    let mut owners = BTreeMap::new();
    for hat in &plan.hats[&runtime].clone() {
        let assets = match super::catalog::pinned_assets(store, hat, runtime) {
            Ok(assets) => assets,
            Err(error) if error.code == 2 => {
                plan.issue(runtime.name(), 2, error.message);
                continue;
            }
            Err(error) => return Err(error),
        };
        if !assets.instructions.is_empty() {
            let bytes = blob(&store.conn, &hat.instruction_sha256)
                .map_err(|e| hat.material_error(&assets.instructions.join(", "), e))?;
            scoped.extend(
                super::catalog::scoped_instructions(store, hat, &bytes, &assets.instructions)?
                    .iter()
                    .map(|key| hat.asset_label(key)),
            );
            plan.renderer.append_instructions(&mut combined, &bytes);
            sources.extend(assets.instructions.into_iter().map(|p| source(hat, p)));
        }
        for asset in assets.agents {
            let pin = &hat.agents[&asset];
            let path = pin.output(runtime);
            let owner = format!("{}@{} ({})", hat.id, hat.version, hat.asset_label(&asset));
            if let Some(previous) = owners.insert(project.filenames.key(&path), owner.clone()) {
                plan.issue(
                    path,
                    3,
                    format!("{previous} and {owner} select the same Agent"),
                );
                continue;
            }
            let bytes = match plan.renderer.agent(pin, &store.conn, &asset, runtime) {
                Ok(bytes) => bytes,
                Err(error) if error.code == 2 => {
                    plan.issue(
                        hat.asset_label(&asset),
                        2,
                        format!("{}: {}", runtime.name(), error.message),
                    );
                    continue;
                }
                Err(error) => return Err(hat.material_error(&asset, error)),
            };
            plan_output(
                plan,
                project,
                selection,
                Output {
                    runtime,
                    path: &path,
                    bytes,
                    executable: false,
                    sources: vec![source(hat, asset)],
                    input: None,
                },
            )?;
        }
        if let Some(hash) = &hat.skills_sha256 {
            let index = super::skills::load(store, hash)
                .map_err(|e| hat.material_error(&assets.skills.join(", "), e))?;
            for skill in assets.skills {
                let name = super::catalog::short_name(&skill);
                let root = format!("{}/{name}", runtime.skill_dir());
                let owner = format!("{}@{} ({})", hat.id, hat.version, hat.asset_label(&skill));
                if let Some(previous) = owners.insert(project.filenames.key(&root), owner.clone()) {
                    plan.issue(
                        format!("{root}/SKILL.md"),
                        3,
                        format!("{previous} and {owner} select the same Skill"),
                    );
                    continue;
                }
                check_skill_root(plan, project, selection, None, &root, &owner);
                let files = index
                    .get(&skill)
                    .ok_or_else(|| Error::new(5, format!("missing stored Skill {skill}")))?;
                match super::skills::validate_placement(store, files, runtime, &project.filenames) {
                    Ok(()) => (),
                    Err(error) if error.code == 2 => {
                        plan.issue(
                            hat.asset_label(&skill),
                            2,
                            format!("{}: {}", runtime.name(), error.message),
                        );
                        continue;
                    }
                    Err(error) => return Err(hat.material_error(&skill, error)),
                }
                for (relative, file) in files {
                    plan_output(
                        plan,
                        project,
                        selection,
                        Output {
                            runtime,
                            path: &format!("{root}/{relative}"),
                            bytes: blob(&store.conn, &file.hash).map_err(|e| {
                                hat.material_error(&format!("{skill}/{relative}"), e)
                            })?,
                            executable: file.executable,
                            sources: vec![source(hat, format!("{skill}/{relative}"))],
                            input: None,
                        },
                    )?;
                }
            }
        }
    }
    if runtime == Runtime::Codex || sources.len() > 1 {
        for path in scoped {
            plan.issue(path, 2, format!(
                "{} cannot preserve this instruction's paths scope in the generated instruction file",
                runtime.name()
            ));
        }
    }
    Ok((combined, sources))
}

fn source(hat: &HatVersion, path: String) -> InstructionSource {
    InstructionSource {
        hat: hat.id.clone(),
        version: hat.version.clone(),
        path,
    }
}

fn skill_root(runtime: Runtime, path: &str) -> String {
    let relative = path
        .strip_prefix(runtime.skill_dir())
        .expect("validated skill placement")
        .trim_start_matches('/');
    format!(
        "{}/{}",
        runtime.skill_dir(),
        relative.split('/').next().unwrap()
    )
}

fn check_skill_root(
    plan: &mut Plan,
    project: &Project,
    selection: Option<&Selection>,
    saved: Option<&Selection>,
    root: &str,
    owner: &str,
) {
    if selection.is_some_and(|s| {
        s.placements
            .iter()
            .any(|p| Path::new(&p.path).starts_with(root))
    }) {
        return;
    }
    match project
        .dir
        .parent(Path::new(root))
        .and_then(|(dir, name)| dir.node(name))
    {
        Ok(None) => {
            plan.parents.insert(root.to_owned(), None);
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            plan.parents.insert(root.to_owned(), None);
        }
        Ok(Some(Node::Directory(id))) if saved.and_then(|s| s.parents.get(root)) == Some(&id) => {
            plan.parents.insert(root.to_owned(), Some(id));
        }
        _ => plan.issue(
            root,
            3,
            format!("{owner} conflicts with an existing or inaccessible Skill directory"),
        ),
    }
}

struct Output<'a> {
    runtime: Runtime,
    path: &'a str,
    bytes: Vec<u8>,
    executable: bool,
    sources: Vec<InstructionSource>,
    input: Option<Stamp>,
}

fn plan_output(
    plan: &mut Plan,
    project: &Project,
    selection: Option<&Selection>,
    output: Output<'_>,
) -> Result<()> {
    let Output {
        runtime,
        path,
        bytes,
        executable,
        mut sources,
        input,
    } = output;
    let destination = Path::new(path);
    if runtime.is_agent_path(destination)
        && let Some(limit) = project.dir.max_filename_bytes()
        && base_name(path).len() > limit
    {
        plan.issue(path, 2, format!("generated Agent filename including its extension exceeds the destination limit of {limit} bytes"));
        return Ok(());
    }
    let before = selection.and_then(|s| s.placements.iter().find(|p| p.path == path));
    let previous = inspect_output(plan, project, path, before.is_some());
    let action = match &previous {
        PreviousOutput::Unavailable => "blocked",
        _ => match destination_action(&previous, before, &bytes, executable, input.as_ref()) {
            Ok(action) => action,
            Err(reason) => {
                plan.issue(path, 3, reason);
                "blocked"
            }
        },
    };

    let (content, attachment) = if path == runtime.output() {
        (
            String::from_utf8(bytes)
                .map_err(|_| Error::new(5, "stored instruction is not UTF-8"))?,
            None,
        )
    } else {
        (String::new(), Some(bytes))
    };
    plan.files.push(PlannedFile {
        mcp: None,
        servers: vec![],
        runtime,
        path: path.to_owned(),
        action,
        content,
        attachment,
        executable,
        source: if sources.len() == 1 {
            sources.pop()
        } else {
            None
        },
        sources,
        previous,
        input_path: (path == codex::OUTPUT).then_some(codex::INPUT),
        input,
    });
    Ok(())
}

fn inspect_output(plan: &mut Plan, project: &Project, path: &str, managed: bool) -> PreviousOutput {
    let parent = Path::new(path)
        .parent()
        .expect("adapter paths are relative files");
    let mut inspect = true;
    for dir in parent.ancestors().collect::<Vec<_>>().into_iter().rev() {
        let name = dir.to_str().expect("adapter paths use UTF-8");
        if plan.parents.contains_key(name) {
            continue;
        }
        match project.dir.branch(dir).and_then(|directory| directory.id()) {
            Ok(id) if id.device == project.id.device => {
                plan.parents.insert(name.into(), Some(id));
            }
            Ok(_) => {
                plan.issue(name, 3, "output directory is on a different volume");
                inspect = false;
                break;
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                plan.parents.insert(name.into(), None);
            }
            Err(e) => {
                plan.issue(
                    name,
                    3,
                    format!("output parent cannot be safely opened, including symbolic links: {e}"),
                );
                inspect = false;
                break;
            }
        }
    }

    if inspect {
        match previous_output(project, Path::new(path), managed) {
            Ok(previous) => previous,
            Err(e) => {
                plan.issue(path, 3, format!("cannot safely read existing output: {e}"));
                PreviousOutput::Unavailable
            }
        }
    } else {
        PreviousOutput::Unavailable
    }
}

fn plan_mcp(
    plan: &mut Plan,
    store: &Store,
    project: &Project,
    runtime: Runtime,
    before: Option<&Placement>,
    apply: bool,
) -> Result<()> {
    let path = runtime.mcp_path();
    let mut wanted = BTreeMap::new();
    let mut owners = BTreeMap::new();
    let mut sources = Vec::new();
    if apply {
        for hat in plan.hats[&runtime].clone() {
            let assets = match super::catalog::pinned_assets(store, &hat, runtime) {
                Ok(a) => a,
                Err(e) if e.code == 2 => {
                    plan.issue(path, 2, e.message);
                    return Ok(());
                }
                Err(e) => return Err(e),
            };
            for src in assets.mcp {
                let bytes =
                    blob(&store.conn, &hat.mcp[&src]).map_err(|e| hat.material_error(&src, e))?;
                let def =
                    mcp::Definition::parse(&src, &bytes).map_err(|e| Error::new(5, e.message))?;
                let owner = format!("{}@{} ({})", hat.id, hat.version, hat.asset_label(&src));
                if let Some(prev) = owners.insert(def.name().to_owned(), owner.clone()) {
                    plan.issue(
                        path,
                        3,
                        format!(
                            "{prev} and {owner} both select {}.{}",
                            runtime.mcp_group(),
                            def.name()
                        ),
                    );
                    return Ok(());
                }
                wanted.insert(def.name().to_owned(), plan.renderer.mcp(&def, runtime));
                sources.push(source(&hat, src));
            }
        }
    }
    let previous = inspect_output(plan, project, path, true);
    let (current, executable) = match &previous {
        PreviousOutput::File {
            content,
            executable,
            ..
        } => (Some(content.as_slice()), *executable),
        PreviousOutput::Absent => (None, false),
        PreviousOutput::Unavailable => return Ok(()),
        PreviousOutput::Other { kind } => {
            plan.issue(
                path,
                3,
                format!("expected a regular configuration file; found {kind}"),
            );
            return Ok(());
        }
    };
    let merged = match mcp::merge(
        runtime,
        current,
        before.and_then(|p| p.mcp.as_ref()),
        &wanted,
    ) {
        Ok(merged) => merged,
        Err(e) => {
            plan.issue(path, e.code, e.message);
            return Ok(());
        }
    };
    let action = match (&merged.bytes, current) {
        (None, _) => "remove",
        (Some(_), None) => "create",
        (Some(bytes), Some(before)) if bytes == before => "keep",
        _ => "replace",
    };
    plan.files.push(PlannedFile {
        runtime,
        path: path.to_owned(),
        action,
        content: String::new(),
        attachment: merged.bytes,
        executable,
        source: None,
        sources,
        previous,
        input_path: None,
        input: None,
        mcp: Some(merged.ownership),
        servers: merged.changes,
    });
    Ok(())
}

fn plan_removals(
    plan: &mut Plan,
    store: &Store,
    project: &Project,
    selection: &Selection,
    untouched: &[Runtime],
) -> Result<()> {
    let retained: BTreeSet<_> = plan.files.iter().map(|f| f.path.clone()).collect();
    for old in selection.placements.iter().filter(|p| {
        p.mcp.is_none() && !untouched.contains(&p.runtime) && !retained.contains(&p.path)
    }) {
        let parent = parent_dir(&old.path);
        let previous = match project.checked_dir(parent, selection.parents[parent]) {
            Ok(dir) => match inspect_entry(&dir, base_name(&old.path), true) {
                Ok(state) => state,
                Err(e) => {
                    plan.issue(&old.path, 3, format!("cannot inspect managed output: {e}"));
                    PreviousOutput::Unavailable
                }
            },
            Err(_) => {
                plan.issue(parent, 3, "managed parent directory was replaced");
                PreviousOutput::Unavailable
            }
        };
        let action = match &previous {
            PreviousOutput::File {
                sha256, executable, ..
            } if sha256 == &old.file.sha256 && *executable == old.file.executable => "remove",
            PreviousOutput::Unavailable => "blocked",
            _ => {
                plan.issue(
                    &old.path,
                    3,
                    "the managed output is missing or has been edited or replaced",
                );
                "blocked"
            }
        };
        if action == "remove" {
            // Rollback restores this generated file from the database, regardless
            // of whether the author-facing source list is still available.
            blob(&store.conn, &old.file.sha256).map_err(|e| {
                Error::new(
                    e.code,
                    format!("{}: cannot verify rollback material: {e}", old.path),
                )
            })?;
        }
        let mut sources = Vec::new();
        for hat in &selection.hats[&old.runtime] {
            let assets = match super::catalog::pinned_assets(store, hat, old.runtime) {
                Ok(assets) => assets,
                Err(error) => {
                    plan.diagnostics.push(Diagnostic {
                        path: old.path.clone(),
                        reason: format!(
                            "source information for {}@{} is unavailable: {error}",
                            hat.id, hat.version
                        ),
                    });
                    continue;
                }
            };
            if old.path == old.runtime.output() {
                sources.extend(assets.instructions.into_iter().map(|p| source(hat, p)));
            } else if old.runtime.is_agent_path(Path::new(&old.path)) {
                sources.extend(
                    assets
                        .agents
                        .into_iter()
                        .filter(|path| hat.agents[path].output(old.runtime) == old.path)
                        .map(|p| source(hat, p)),
                );
            } else {
                for skill in assets.skills {
                    let root = format!(
                        "{}/{}/",
                        old.runtime.skill_dir(),
                        super::catalog::short_name(&skill)
                    );
                    if let Some(relative) = old.path.strip_prefix(&root) {
                        sources.push(source(hat, format!("{skill}/{relative}")));
                    }
                }
            }
        }
        plan.files.push(PlannedFile {
            mcp: None,
            servers: vec![],
            runtime: old.runtime,
            path: old.path.clone(),
            action,
            content: String::new(),
            attachment: None,
            executable: false,
            source: if sources.len() == 1 {
                sources.pop()
            } else {
                None
            },
            sources,
            previous,
            input_path: None,
            input: None,
        });
    }
    Ok(())
}

impl PreviousOutput {
    pub(super) fn stamp(&self) -> Option<Stamp> {
        match self {
            Self::File {
                id,
                sha256,
                executable,
                ..
            } => Some(Stamp {
                executable: *executable,
                id: *id,
                sha256: sha256.clone(),
            }),
            _ => None,
        }
    }
}

fn previous_output(project: &Project, path: &Path, managed: bool) -> io::Result<PreviousOutput> {
    let (parent, name) = match project.dir.parent(path) {
        Ok(value) => value,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(PreviousOutput::Absent),
        Err(e) => return Err(e),
    };
    inspect_entry(&parent, name, managed)
}

fn inspect_entry(parent: &Dir, name: &OsStr, managed: bool) -> io::Result<PreviousOutput> {
    Ok(match parent.node(name)? {
        None => PreviousOutput::Absent,
        Some(Node::File(id)) => {
            // An unrelated file already blocks the plan. Bound the memory used
            // to inspect it even if another process grows it during the read.
            let file = parent.read_file(name, id, (!managed).then_some(8 * 1024 * 1024))?;
            PreviousOutput::File {
                id: file.stamp.id,
                sha256: file.stamp.sha256,
                executable: file.stamp.executable,
                mode: file.mode,
                content: file.bytes,
            }
        }
        Some(Node::Directory(_)) => PreviousOutput::Other { kind: "directory" },
        Some(Node::Other(kind)) => PreviousOutput::Other { kind },
    })
}

fn destination_action(
    previous: &PreviousOutput,
    before: Option<&Placement>,
    bytes: &[u8],
    executable: bool,
    input: Option<&Stamp>,
) -> std::result::Result<&'static str, String> {
    match (previous, before) {
        (PreviousOutput::Absent, None) => Ok("create"),
        (PreviousOutput::Other { kind }, None) => {
            Err(format!("unmanaged {kind} occupies the output path"))
        }
        (_, None) => Err("unmanaged entry occupies the output path".into()),
        (
            PreviousOutput::File {
                sha256,
                content,
                executable: actual,
                ..
            },
            Some(before),
        ) if sha256 == &before.file.sha256 && *actual == before.file.executable => {
            if content == bytes
                && *actual == executable
                && before.input.as_ref().map(|s| &s.sha256) == input.map(|s| &s.sha256)
            {
                Ok("keep")
            } else {
                Ok("replace")
            }
        }
        _ => Err("the managed output is missing or has been edited or replaced".into()),
    }
}

pub fn targets(explicit: Option<&str>, selection: Option<&Selection>) -> Result<Vec<Runtime>> {
    match explicit {
        Some("claude-code") => Ok(vec![Runtime::ClaudeCode]),
        Some("codex") => Ok(vec![Runtime::Codex]),
        Some("both") => Ok(RUNTIMES.to_vec()),
        None => Ok(selection.map_or_else(
            || RUNTIMES.to_vec(),
            |selected| selected.selected_runtimes().collect(),
        )),
        Some(value) => Err(Error::invalid(format!(
            "unknown runtime {value:?}; use claude-code, codex or both"
        ))),
    }
}

pub fn parent_dir(path: &str) -> &str {
    Path::new(path)
        .parent()
        .and_then(Path::to_str)
        .expect("managed paths are relative UTF-8")
}

pub fn base_name(path: &str) -> &OsStr {
    Path::new(path)
        .file_name()
        .expect("managed paths name a file")
}
