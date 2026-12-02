use std::{
    collections::BTreeSet,
    ffi::OsStr,
    fs, io,
    path::{Component, Path, PathBuf},
};

use serde::Serialize;

use super::{
    Runtime, catalog,
    error::{Error, Result},
    fsops::Entry,
    operation,
    plan::{
        self, Diagnostic, Plan, Project, RUNTIMES, Selection, VersionRequest, base_name, parent_dir,
    },
    sharing,
    store::{self, Store},
};

#[derive(Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum UseOutcome {
    Plan(Plan),
    Applied {
        selection: Selection,
        changed: bool,
        session_changes: SessionChanges,
        #[serde(skip_serializing_if = "Vec::is_empty")]
        diagnostics: Vec<Diagnostic>,
    },
}

#[derive(Default, Serialize)]
pub struct SessionChanges {
    #[serde(rename = "claude-code")]
    pub claude_code: bool,
    pub codex: bool,
    pub codex_instructions: bool,
}

impl SessionChanges {
    fn from_plan(plan: &Plan) -> Self {
        let mut changes = Self::default();
        for file in plan.files.iter().filter(|file| file.action != "keep") {
            match file.runtime {
                Runtime::ClaudeCode => changes.claude_code = true,
                Runtime::Codex => {
                    changes.codex = true;
                    changes.codex_instructions |= file.path == Runtime::Codex.output();
                }
            }
        }
        changes
    }
}

pub fn use_hat(
    path: &Path,
    name: &str,
    runtime: Option<&str>,
    dry_run: bool,
) -> Result<UseOutcome> {
    use_with_mode(path, name, runtime, dry_run.into()).map_err(PlacementError::into_error)
}

pub(crate) enum PlacementError {
    BeforeApply(Error),
    Apply(Error),
}

impl From<Error> for PlacementError {
    fn from(error: Error) -> Self {
        Self::BeforeApply(error)
    }
}

impl PlacementError {
    fn into_error(self) -> Error {
        match self {
            Self::BeforeApply(error) | Self::Apply(error) => error,
        }
    }
}

pub(crate) fn apply_reviewed_use(
    path: &Path,
    name: &str,
    runtime: &str,
    reviewed: &Plan,
) -> std::result::Result<UseOutcome, PlacementError> {
    use_with_mode(path, name, Some(runtime), PlacementMode::Review(reviewed))
}

fn use_with_mode(
    path: &Path,
    name: &str,
    runtime: Option<&str>,
    mode: PlacementMode<'_>,
) -> std::result::Result<UseOutcome, PlacementError> {
    place_selection(
        path,
        mode,
        operation::Kind::Use,
        || Error::invalid("no hats are installed; run 'hat install PATH' first"),
        |store, project, selection| {
            let targets = plan::targets(runtime, selection)?;
            let ids = known_ids(catalog::registered_ids(&store.conn)?, selection);
            let installed = catalog::resolve(store, name, &ids)?;
            plan::make(
                store,
                project,
                plan::Material::Hat(&installed, &targets, VersionRequest::from_name(name)),
                selection,
            )
        },
    )
}

pub(super) fn missing_selection() -> Error {
    Error::invalid("no pinned hats for this project")
        .with_action("Select a hat with 'hat use NAME' or 'hat fusion NAME', or apply a shared configuration with 'hat sync --from FILE'.")
}

pub fn update(path: &Path, version: &str, check: bool) -> Result<UseOutcome> {
    let version = semver::Version::parse(version)
        .map_err(|e| Error::invalid(format!("invalid --to version: {e}")))?;
    place_selection(
        path,
        check.into(),
        operation::Kind::Update,
        missing_selection,
        |store, project, previous| {
            let selected = previous.ok_or_else(missing_selection)?;
            let Some(current) = selected.single_hat() else {
                let path = shell_path(&project.path);
                let action = format!(
                    "Check hat status --project {path} for the hat and its runtimes. \
                     Run hat off NAME --project {path}, then \
                     hat fusion NAME@{version} --runtime TARGET --project {path}."
                );
                return Err(
                    Error::invalid("multiple hats are selected; update requires one hat")
                        .with_action(action),
                );
            };
            let requested = format!("{}@{version}", current.id);
            let hat = catalog::resolve(store, &requested, &BTreeSet::from([current.id.clone()]))?;
            let targets = selected.selected_runtimes().collect::<Vec<_>>();
            plan::make(
                store,
                project,
                plan::Material::Hat(&hat, &targets, VersionRequest::Explicit),
                previous,
            )
        },
    )
    .map_err(PlacementError::into_error)
}

pub fn clean(path: &Path, dry_run: bool) -> Result<UseOutcome> {
    place_selection(
        path,
        dry_run.into(),
        operation::Kind::Clean,
        missing_selection,
        |store, project, previous| {
            let selected = previous.ok_or_else(missing_selection)?;
            let first = selected
                .hats
                .values()
                .flatten()
                .next()
                .ok_or_else(missing_selection)?;
            plan::make(
                store,
                project,
                plan::Material::Layers {
                    hat: first,
                    hats: &selected.hats,
                    new_request: None,
                    render: &[],
                    untouched: &[],
                },
                previous,
            )
        },
    )
    .map_err(PlacementError::into_error)
}

pub fn sync(path: &Path, dry_run: bool) -> Result<UseOutcome> {
    sync_selection(path, dry_run, None)
}

pub fn sync_from(path: &Path, dry_run: bool, source: &Path) -> Result<UseOutcome> {
    let shared = sharing::read(source)?;
    sync_selection(path, dry_run, Some(&shared))
}

fn sync_selection(
    path: &Path,
    dry_run: bool,
    shared: Option<&sharing::SharedSelection>,
) -> Result<UseOutcome> {
    place_selection(
        path,
        dry_run.into(),
        operation::Kind::Sync,
        || {
            shared
                .and_then(|s| s.hats.values().flatten().next())
                .map_or_else(missing_selection, sharing::missing_material)
        },
        |store, project, selection| {
            let resolved;
            let hats = match shared {
                Some(shared) => {
                    resolved =
                        sharing::resolve_material(store, shared, selection.map(|s| &s.hats))?;
                    &resolved
                }
                None => &selection.ok_or_else(missing_selection)?.hats,
            };
            let first = hats
                .values()
                .flatten()
                .next()
                .ok_or_else(missing_selection)?;
            let targets: Vec<_> = hats
                .iter()
                .filter(|(_, hats)| !hats.is_empty())
                .map(|(&r, _)| r)
                .collect();
            let material = plan::Material::Layers {
                hat: first,
                hats,
                render: &targets,
                new_request: shared.map(|_| VersionRequest::Shared),
                untouched: &[],
            };
            let plan = match shared {
                Some(shared) => {
                    plan::make_with_renderer(shared.renderer, store, project, material, selection)
                }
                None => plan::make(store, project, material, selection),
            }?;
            if let Some(shared) = shared
                && plan.files.iter().any(|f| {
                    f.action != "keep" && f.previous.stamp().is_some_and(|s| s.id == shared.file_id)
                })
            {
                return Err(
                    Error::conflict("the shared configuration is in a placement path")
                        .with_action("Move the shared file to another path and retry."),
                );
            }
            Ok(plan)
        },
    )
    .map_err(PlacementError::into_error)
}

enum PlacementMode<'a> {
    Preview,
    Apply,
    Review(&'a Plan),
}

impl From<bool> for PlacementMode<'_> {
    fn from(dry_run: bool) -> Self {
        if dry_run { Self::Preview } else { Self::Apply }
    }
}

fn place_selection(
    path: &Path,
    mode: PlacementMode<'_>,
    kind: operation::Kind,
    no_store: impl FnOnce() -> Error,
    build_plan: impl FnOnce(&Store, &Project, Option<&Selection>) -> Result<Plan>,
) -> std::result::Result<UseOutcome, PlacementError> {
    let project = Project::open(path)?;
    let directory = data_outside_project(&project)?;
    if matches!(mode, PlacementMode::Preview) {
        lock_preview(&project)?;
    } else {
        lock_project(&project)?;
    }
    let read = Store::read(&directory)?.ok_or_else(no_store)?;
    let snapshot = read.conn.unchecked_transaction().map_err(Error::from)?;
    check_pending(&read, &project)?;
    let (previous, _) = read.checked_state(&project.path)?;
    let plan = build_plan(&read, &project, previous.as_ref())?;
    if matches!(mode, PlacementMode::Preview)
        || plan.exit_code() != 0
        || matches!(mode, PlacementMode::Review(shown) if shown != &plan)
    {
        return Ok(UseOutcome::Plan(plan));
    }
    if plan.files.iter().all(|file| file.action == "keep")
        && let Some(selection) = previous.as_ref()
        && !plan.records_changed()
    {
        return Ok(UseOutcome::Applied {
            selection: selection.clone(),
            changed: false,
            session_changes: SessionChanges::default(),
            diagnostics: Vec::new(),
        });
    }
    ensure_write_support(&project).map_err(PlacementError::Apply)?;
    snapshot
        .commit()
        .map_err(|error| PlacementError::Apply(error.into()))?;
    drop(read);
    let mut store = Store::write(&directory).map_err(PlacementError::Apply)?;
    let selection = operation::apply(&mut store, &project, &plan, previous.as_ref(), kind, None)
        .map_err(PlacementError::Apply)?;
    Ok(UseOutcome::Applied {
        selection: selection.expect("the placement plan selects at least one hat"),
        changed: true,
        session_changes: SessionChanges::from_plan(&plan),
        diagnostics: plan.diagnostics,
    })
}

pub enum LayerChange<'a> {
    Fusion(&'a str),
    Off(Option<&'a str>),
}

pub enum LayerOutcome {
    Plan(Plan),
    Result {
        selection: Option<Selection>,
        source: Option<String>,
        apps: Vec<AppStatus>,
        changed: bool,
        session_changes: SessionChanges,
        diagnostics: Vec<Diagnostic>,
        message: String,
    },
}

pub fn change_layers(
    project_arg: Option<&Path>,
    change: LayerChange<'_>,
    runtime: Option<&str>,
    dry_run: bool,
) -> Result<LayerOutcome> {
    let project = Project::open(project_arg.unwrap_or(Path::new(".")))?;
    let directory = data_outside_project(&project)?;
    if dry_run {
        lock_preview(&project)?;
    } else {
        lock_project(&project)?;
    }
    let Some(read) = Store::read(&directory)? else {
        plan::targets(runtime, None)?;
        return match change {
            LayerChange::Off(None) => layer_result(
                &project,
                None,
                None,
                BTreeSet::new(),
                None,
                "No hat applied".into(),
            ),
            LayerChange::Off(Some(name)) => {
                Err(Error::invalid(format!("hat {name:?} is not selected")))
            }
            LayerChange::Fusion(_) => Err(Error::invalid(
                "no hats are installed; run 'hat install PATH' first",
            )),
        };
    };
    let snapshot = read.conn.unchecked_transaction()?;
    check_pending(&read, &project)?;
    let (previous, _) = read.checked_state(&project.path)?;
    if previous.as_ref().is_some_and(|s| s.root != project.id) {
        return Err(Error::conflict(
            "project directory identity changed since application",
        ));
    }
    let registered = catalog::registered_ids(&read.conn)?;
    let mut hats = previous
        .as_ref()
        .map(|s| s.hats.clone())
        .unwrap_or_else(|| RUNTIMES.map(|r| (r, Vec::new())).into_iter().collect());
    let mut render = Vec::new();
    let (kind, hat, targets) = match change {
        LayerChange::Fusion(name) => {
            let targets = plan::targets(runtime, previous.as_ref())?;
            let ids = known_ids(registered.clone(), previous.as_ref());
            let (base_name, version) = catalog::version_request(name)?;
            let id = catalog::registered_name(base_name, &ids)?;
            let version = version.map(|v| v.to_string());
            let pinned = version.as_ref().and_then(|v| {
                hats.values()
                    .flatten()
                    .find(|h| h.id == id && h.version == *v)
            });
            let requested = match pinned {
                Some(hat) => hat.clone(),
                None => catalog::resolve(&read, name, &ids)?,
            };
            let hat = fusion_hat(requested, &hats, &targets, project_arg)?;
            (operation::Kind::Fusion, hat, targets)
        }
        LayerChange::Off(name) => {
            let targets = plan::targets(runtime, None)?;
            let Some(hat) =
                selected_for_removal(&hats, &targets, name, runtime, project_arg, dry_run)?
            else {
                return layer_result(
                    &project,
                    previous,
                    None,
                    registered,
                    None,
                    "No hat applied".into(),
                );
            };
            (operation::Kind::Off, hat, targets)
        }
    };
    let mut untouched = RUNTIMES.to_vec();
    for runtime in targets {
        let stack = hats.get_mut(&runtime).expect("both runtimes exist");
        if kind == operation::Kind::Fusion {
            if stack.contains(&hat) {
                continue;
            }
            stack.push(hat.clone());
            render.push(runtime);
        } else {
            let Some(position) = stack.iter().position(|h| h == &hat) else {
                continue;
            };
            stack.remove(position);
            if !stack.is_empty()
                && previous
                    .as_ref()
                    .is_some_and(|s| s.placements.iter().any(|p| p.runtime == runtime))
            {
                render.push(runtime);
            }
        }
        untouched.retain(|other| *other != runtime);
    }
    if untouched.len() == RUNTIMES.len() {
        return layer_result(
            &project,
            previous,
            Some(&hat),
            registered,
            None,
            "Already in use".into(),
        );
    }
    let plan = plan::make(
        &read,
        &project,
        plan::Material::Layers {
            hat: &hat,
            hats: &hats,
            render: &render,
            untouched: &untouched,
            new_request: match change {
                LayerChange::Fusion(name) => Some(VersionRequest::from_name(name)),
                LayerChange::Off(_) => None,
            },
        },
        previous.as_ref(),
    )?;
    if dry_run || plan.exit_code() != 0 {
        return Ok(LayerOutcome::Plan(plan));
    }
    ensure_write_support(&project)?;
    snapshot.commit()?;
    drop(read);
    let mut store = Store::write(&directory)?;
    let selection = operation::apply(&mut store, &project, &plan, previous.as_ref(), kind, None)?;
    let verb = if kind == operation::Kind::Fusion {
        "Added"
    } else {
        "Removed"
    };
    layer_result(
        &project,
        selection,
        Some(&hat),
        registered,
        Some(plan),
        format!("{verb} {}@{}", hat.id, hat.version),
    )
}

fn fusion_hat(
    requested: catalog::HatVersion,
    hats: &plan::Stacks,
    targets: &[Runtime],
    project_arg: Option<&Path>,
) -> Result<catalog::HatVersion> {
    let Some(old) = hats.values().flatten().find(|h| h.id == requested.id) else {
        return Ok(requested);
    };
    if old.version == requested.version {
        return Ok(old.clone());
    }
    let target = if targets.len() == 1 {
        targets[0].name()
    } else {
        "both"
    };
    let suffix = project_arg
        .map(|p| format!(" --project {}", shell_path(p)))
        .unwrap_or_default();
    Err(
        Error::conflict(format!("{}@{} is already selected", old.id, old.version)).with_action(
            format!(
                "Run hat off {}{suffix}, then hat fusion {}@{} --runtime {target}{suffix}.",
                old.id, requested.id, requested.version
            ),
        ),
    )
}

fn selected_for_removal(
    hats: &plan::Stacks,
    targets: &[Runtime],
    name: Option<&str>,
    runtime: Option<&str>,
    project: Option<&Path>,
    dry_run: bool,
) -> Result<Option<catalog::HatVersion>> {
    let candidates: std::collections::BTreeMap<_, _> = targets
        .iter()
        .flat_map(|r| &hats[r])
        .filter(|h| name.is_none_or(|n| h.id == n || catalog::short_name(&h.id) == n))
        .map(|h| (&h.id, h))
        .collect();
    if candidates.len() > 1 {
        let preview = if dry_run { " --dry-run" } else { "" };
        let names = candidates
            .keys()
            .map(|id| id.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        let runtime = runtime
            .map(|r| format!(" --runtime {r}"))
            .unwrap_or_default();
        let project = project
            .map(|p| format!(" --project {}", shell_path(p)))
            .unwrap_or_default();
        return Err(
            Error::invalid(format!("multiple hats match: {names}")).with_action(format!(
                "Run hat off <name>{runtime}{project}{preview} using a full hat ID."
            )),
        );
    }
    let found = candidates.into_values().next().cloned();
    if let Some(name) = name
        && found.is_none()
    {
        return Err(Error::invalid(format!(
            "hat {name:?} is not selected for these runtimes"
        )));
    }
    Ok(found)
}

fn layer_result(
    project: &Project,
    selection: Option<Selection>,
    hat: Option<&catalog::HatVersion>,
    registered: BTreeSet<String>,
    applied_plan: Option<Plan>,
    message: String,
) -> Result<LayerOutcome> {
    let ids = known_ids(registered, selection.as_ref());
    let apps = app_statuses(project, selection.as_ref(), &ids)?;
    Ok(LayerOutcome::Result {
        source: hat.map(|h| format!("{}@{}", h.id, h.version)),
        apps,
        selection,
        changed: applied_plan.is_some(),
        session_changes: applied_plan
            .as_ref()
            .map(SessionChanges::from_plan)
            .unwrap_or_default(),
        diagnostics: applied_plan
            .map(|plan| plan.diagnostics)
            .unwrap_or_default(),
        message,
    })
}

fn shell_path(path: &Path) -> String {
    let text = path.to_string_lossy();
    if !text.is_empty()
        && text
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"/._-".contains(&b))
    {
        text.into_owned()
    } else {
        format!("'{}'", text.replace(char::from(39), "'\"'\"'"))
    }
}

#[derive(Serialize)]
pub struct AppStatus {
    pub runtime: Runtime,
    pub path: Option<String>,
    pub state: &'static str,
    pub hats: Vec<catalog::HatVersion>,
    pub versions: Vec<VersionStatus>,
    #[serde(skip)]
    pub display_names: Vec<String>,
}

#[derive(Serialize)]
pub struct VersionStatus {
    pub hat: String,
    pub request: Option<VersionRequest>,
    pub locked_version: String,
    pub applied_version: Option<String>,
}

#[derive(Serialize)]
pub struct Status {
    #[serde(serialize_with = "super::serialize_path")]
    pub project: PathBuf,
    pub storage_directory: Option<String>,
    pub in_progress: bool,
    pub selection: Option<Selection>,
    pub apps: Vec<AppStatus>,
    pub pending: Option<Pending>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub record_error: Option<String>,
}

#[derive(Serialize)]
pub struct Pending {
    pub operation: &'static str,
    #[serde(serialize_with = "super::serialize_path")]
    pub backup: PathBuf,
    pub committed: bool,
}

pub fn status(path: &Path) -> Result<Status> {
    let project = Project::open(path)?;
    let mut status = Status {
        project: project.path.clone(),
        storage_directory: None,
        in_progress: false,
        selection: None,
        apps: Vec::new(),
        pending: None,
        record_error: None,
    };
    if !project
        .dir
        .try_read_lock()
        .map_err(|e| Error::io(3, project.path.display(), e))?
    {
        status.in_progress = true;
        return Ok(status);
    }
    let storage = data_outside_project(&project)?;
    status.storage_directory = Some(storage.display().to_string());
    if let Some(store) = Store::read(&storage)? {
        status.pending = store.operation(&project.path)?.map(|journal| Pending {
            operation: journal.kind.name(),
            backup: project.path.join(journal.work),
            committed: journal.committed,
        });
        let snapshot = (|| -> Result<_> {
            let (selection, _) = store.checked_state(&project.path)?;
            let ids = known_ids(catalog::registered_ids(&store.conn)?, selection.as_ref());
            let apps = app_statuses(&project, selection.as_ref(), &ids)?;
            Ok((selection, apps))
        })();
        match snapshot {
            Ok((selection, apps)) => {
                status.selection = selection;
                status.apps = apps;
            }
            Err(error) if status.pending.is_some() => {
                // Report the verified journal even if the usual status is unavailable.
                status.record_error = Some(error.message);
            }
            Err(error) => return Err(error),
        }
    } else {
        status.apps = app_statuses(&project, None, &BTreeSet::new())?;
    }
    Ok(status)
}

#[derive(Serialize)]
pub struct Diagnosis {
    pub apps: Vec<AppStatus>,
    pub issues: Vec<plan::Issue>,
}

pub fn doctor(path: &Path) -> Result<Diagnosis> {
    let project = Project::open(path)?;
    lock_preview(&project)?;
    let directory = data_outside_project(&project)?;
    let empty = || Diagnosis {
        apps: vec![],
        issues: vec![],
    };
    let Some(store) = Store::read(&directory)? else {
        return Ok(empty());
    };
    let _snapshot = store.conn.unchecked_transaction()?;
    check_pending(&store, &project)?;
    let Some(selected) = store.checked_state(&project.path)?.0 else {
        return Ok(empty());
    };
    if selected.root != project.id {
        return Err(Error::conflict(
            "project directory identity changed since application",
        ));
    }
    let ids = known_ids(catalog::registered_ids(&store.conn)?, Some(&selected));
    let apps = app_statuses(&project, Some(&selected), &ids)?;
    let hat = selected
        .hats
        .values()
        .flatten()
        .next()
        .ok_or_else(missing_selection)?;
    let render: Vec<_> = selected.selected_runtimes().collect();
    let material = plan::Material::Layers {
        hat,
        hats: &selected.hats,
        new_request: None,
        render: &render,
        untouched: &[],
    };
    let mut issues = plan::make(&store, &project, material, Some(&selected))?.issues;
    for app in &apps {
        if app.state == "needs_regeneration" {
            issues.push(plan::Issue {
                code: 3,
                path: app.path.clone().unwrap_or_default(),
                reason: "AGENTS.md changed. Run 'hat sync' to regenerate the instructions.".into(),
            });
        }
    }
    issues.extend(super::mcp::diagnostics::inspect_settings(
        &project, &store, &selected,
    )?);
    Ok(Diagnosis { apps, issues })
}

pub(super) fn known_ids(
    mut registered: BTreeSet<String>,
    selection: Option<&Selection>,
) -> BTreeSet<String> {
    registered.extend(
        selection
            .into_iter()
            .flat_map(|s| s.hats.values().flatten())
            .map(|h| h.id.clone()),
    );
    registered
}

pub(super) fn app_statuses(
    project: &Project,
    selection: Option<&Selection>,
    ids: &BTreeSet<String>,
) -> Result<Vec<AppStatus>> {
    let mut apps = Vec::new();
    let mut unique = BTreeSet::new();
    let mut ambiguous = BTreeSet::new();
    for id in ids {
        let short = catalog::short_name(id);
        if !unique.insert(short) {
            ambiguous.insert(short);
        }
    }
    for runtime in RUNTIMES {
        let hats = selection
            .and_then(|s| s.hats.get(&runtime))
            .cloned()
            .unwrap_or_default();
        let mut path = None;
        let mut state = if hats.is_empty() {
            "not_selected"
        } else {
            "not_applied"
        };
        if let Some(selection) = selection {
            for item in selection.placements.iter().filter(|p| p.runtime == runtime) {
                let parent = parent_dir(&item.path);
                let file_state = if project.id != selection.root {
                    "project_replaced"
                } else {
                    let parent_id = selection.parents.get(parent).ok_or_else(|| {
                        store::invalid_record(
                            &project.path,
                            format!("missing parent {parent:?} for {}", item.path),
                        )
                    })?;
                    if let Some(ownership) = &item.mcp {
                        match super::mcp::placed_config(project, selection, item) {
                            Ok(Some(Entry::File(file)))
                                if ownership.matches(runtime, &file.bytes) =>
                            {
                                "applied"
                            }
                            Ok(None) => "missing",
                            Ok(_) => "modified",
                            Err(e) if e.kind() == io::ErrorKind::NotFound => "missing",
                            Err(_) => "unsafe_path",
                        }
                    } else {
                        match project
                            .checked_dir(parent, *parent_id)
                            .and_then(|dir| dir.entry_digest(base_name(&item.path)))
                        {
                            Ok(Some(Entry::File(stamp)))
                                if stamp.sha256 == item.file.sha256
                                    && stamp.executable == item.file.executable =>
                            {
                                if item.path == crate::adapters::codex::OUTPUT {
                                    codex_input_state(project, item.input.as_ref())
                                } else {
                                    "applied"
                                }
                            }
                            Ok(None) => "missing",
                            Ok(_) => "modified",
                            Err(e) if e.kind() == io::ErrorKind::NotFound => "missing",
                            Err(_) => "unsafe_path",
                        }
                    }
                };
                if path.is_none() || file_state != "applied" || item.path == runtime.output() {
                    path = Some(item.path.clone());
                    state = file_state;
                }
                if file_state != "applied" {
                    break;
                }
            }
        }
        let display_names = hats
            .iter()
            .map(|h| {
                let short = catalog::short_name(&h.id);
                let name = if ambiguous.contains(short) {
                    &h.id
                } else {
                    short
                };
                format!("{name}@{}", h.version)
            })
            .collect();
        let versions = hats
            .iter()
            .map(|hat| VersionStatus {
                hat: hat.id.clone(),
                request: selection.and_then(|s| s.version_request(runtime, &hat.id)),
                locked_version: hat.version.clone(),
                applied_version: (state == "applied").then(|| hat.version.clone()),
            })
            .collect();
        apps.push(AppStatus {
            display_names,
            runtime,
            path,
            state,
            versions,
            hats,
        });
    }
    Ok(apps)
}

fn codex_input_state(project: &Project, expected: Option<&super::fsops::Stamp>) -> &'static str {
    match project
        .dir
        .entry_digest(OsStr::new(crate::adapters::codex::INPUT))
    {
        Ok(None) if expected.is_none() => "applied",
        Ok(Some(Entry::File(hash)))
            if expected.is_some_and(|saved| saved.sha256 == hash.sha256) =>
        {
            "applied"
        }
        Ok(None | Some(Entry::File(_))) => "needs_regeneration",
        Ok(Some(_)) | Err(_) => "unsafe_path",
    }
}

pub fn rollback(path: &Path) -> Result<bool> {
    let project = Project::open(path)?;
    let directory = data_outside_project(&project)?;
    let Some(read) = Store::read(&directory)? else {
        return Ok(false);
    };
    lock_project(&project)?;
    let snapshot = read.conn.unchecked_transaction()?;
    check_pending(&read, &project)?;
    let (selection, change) = read.checked_state(&project.path)?;
    let Some(change) = change else {
        return Ok(false);
    };
    match change.kind.as_str() {
        "rollback" => return Ok(false),
        "use" | "update" | "fusion" | "off" | "sync" | "clean" => {}
        other => {
            return Err(store::invalid_record(
                &project.path,
                format!("unknown operation in history: {other}"),
            ));
        }
    }
    ensure_write_support(&project)?;
    snapshot.commit()?;
    drop(read);
    let mut store = Store::write(&directory)?;
    operation::rollback(
        &mut store,
        &project,
        selection.as_ref(),
        change.before.as_ref(),
    )?;
    Ok(true)
}

pub fn recover(path: &Path) -> Result<Option<&'static str>> {
    let project = Project::open(path)?;
    let directory = data_outside_project(&project)?;
    let Some(read) = Store::read(&directory)? else {
        return Ok(None);
    };
    lock_project(&project)?;
    let Some(mut journal) = read.operation(&project.path)? else {
        return Ok(None);
    };
    project
        .dir
        .require_exclusive_rename()
        .map_err(|e| Error::io(7, project.path.display(), e))?;
    drop(read);
    let store = Store::write(&directory)?;
    operation::settle(&store, &project, &mut journal)?;
    Ok(Some(journal.kind.name()))
}

pub(super) fn check_pending(store: &Store, project: &Project) -> Result<()> {
    if let Some(journal) = store.operation(&project.path)? {
        return Err(pending_recovery(&project.path, &journal));
    }
    Ok(())
}

pub(super) fn pending_recovery(path: &Path, journal: &operation::Journal) -> Error {
    Error::new(
        7,
        format!(
            "{} needs recovery in {}; staging/backup: {}. Run 'hat recover'",
            journal.kind.name(),
            path.display(),
            path.join(&journal.work).display(),
        ),
    )
}

pub(super) fn lock_preview(project: &Project) -> Result<()> {
    if project
        .dir
        .try_read_lock()
        .map_err(|e| Error::io(3, project.path.display(), e))?
    {
        Ok(())
    } else {
        Err(Error::conflict(format!(
            "another Hat operation is running in {}",
            project.path.display()
        )))
    }
}

pub(super) fn lock_project(project: &Project) -> Result<()> {
    project
        .check()
        .map_err(|e| Error::io(3, project.path.display(), e))?;
    project.dir.lock().map_err(|error| {
        if error.kind() == io::ErrorKind::WouldBlock {
            Error::conflict(format!(
                "another Hat operation is running in {}",
                project.path.display()
            ))
        } else {
            Error::io(6, project.path.display(), error)
        }
    })
}

fn ensure_write_support(project: &Project) -> Result<()> {
    project
        .dir
        .require_exclusive_rename()
        .map_err(|e| Error::io(2, project.path.display(), e))
}

pub(super) fn data_outside_project(project: &Project) -> Result<PathBuf> {
    let path = store::data_dir()?;
    for ancestor in path.ancestors() {
        match fs::canonicalize(ancestor) {
            Ok(base) => {
                let rest = path.strip_prefix(ancestor).expect("ancestor is a prefix");
                if !rest
                    .components()
                    .all(|part| matches!(part, Component::Normal(_)))
                {
                    return Err(Error::invalid("cannot resolve Hat storage directory"));
                }
                let actual = base.join(rest);
                if actual.starts_with(&project.path) {
                    return Err(Error::invalid(format!(
                        "Hat storage directory {} must be outside the target project",
                        actual.display()
                    )));
                }
                return Ok(actual);
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(Error::io(5, ancestor.display(), e)),
        }
    }
    Err(Error::invalid("cannot resolve Hat storage directory"))
}
