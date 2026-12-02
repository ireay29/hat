mod edit;
mod wizard;

use std::{
    cell::RefCell,
    ffi::{OsStr, OsString},
    fmt,
    io::{self, Write},
    path::PathBuf,
    process::ExitCode,
};

use serde::Serialize;
use serde_json::json;

use crate::core::{self, Error, Result, UseOutcome};

thread_local! {
    static OUTPUT_ERROR: RefCell<Option<io::Error>> = const { RefCell::new(None) };
}

fn write_output(args: fmt::Arguments<'_>) {
    OUTPUT_ERROR.with_borrow_mut(|failure| {
        if failure.is_none() {
            *failure = io::stdout().lock().write_fmt(args).err();
        }
    });
}

macro_rules! output {
    ($($arg:tt)*) => { write_output(format_args!("{}\n", format_args!($($arg)*))) };
}

macro_rules! diagnostic {
    ($($arg:tt)*) => {{ let _ = writeln!(io::stderr().lock(), $($arg)*); }};
}

const HELP: &str = "\
Hat CLI for Claude Code and Codex project instructions, Skills, Agents and MCP settings (stdio or Streamable HTTP).

Usage: hat <COMMAND> [OPTIONS]

Run hat without arguments in a terminal to choose what to do.

Commands:
  create [NAME]          Create a hat template (omit NAME to enter it interactively)
  edit <NAME>            Open an instruction or Skill file in your editor
  release <NAME> [--to VERSION [--exact]]  Register a ready version. Use --exact to reproduce a shared release
  check <PATH>           Check a local hat definition and its assets
  import <PATH> --into <NAME|DIR> [--kind KIND]  Add a Markdown instruction or Skill
  source add <NAME> <DIR>  Register a local shared asset directory
  install <NAME|DIR>     Register a local hat by name or directory
  deprecate <NAME>@VERSION   Mark an installed version as locally deprecated
  unregister <NAME>@VERSION  Remove a version from the local catalog
  list                   List all installed hats and versions
  show <NAME>[@VERSION]  Show an installed hat's declared purposes, supported apps and assets
  use <NAME>[@VERSION]   Apply or switch to a hat
  update --to VERSION [--check]  Update the selected hat to an installed version, or preview changes
  clean                  Remove placements and keep the pinned hats
  doctor                 Check project placements and MCP requirements
  trace <ASSET>          Show why an asset was selected and its recorded outputs
  graph --format mermaid  Show the selected hats, assets and recorded placements
  history                Show committed changes for this project
  export --output FILE   Write the project's pinned configuration for sharing
  sync [--from FILE]     Apply a shared configuration or reapply the project's pinned hats
  fusion <NAME>[@VERSION] Add a hat after the current hats
  off [NAME]             Remove a selected hat
  mcp list               Show selected servers and their last connection checks
  mcp check <SERVER>     Connect to one MCP server and list its tools
  status [--all]         Show requested, locked and applied versions for one project or all projects
  rollback               Undo the last hat change
  recover                Resume recovery after an interrupted operation

Options:
  --dir <PATH>                   Exact destination directory (create)
  --kind <KIND>                  hat or closet (create); skill or instruction (import)
  --project <PATH>               Project directory (default: current directory)
  --runtime <TARGET>             claude-code, codex, or both (use, fusion, off, mcp)
  --dry-run                      Preview changes (use, fusion, off, clean, sync)
  --show-content                 Include instructions in a conflict-free --dry-run
  --non-interactive              Run without prompting (sync)
  --json                         Print a versioned JSON result
  -h, --help                     Print help
  -V, --version                  Print version

Project MCP settings:
  Claude Code may ask you to approve project MCP servers.
  Codex loads project MCP settings in trusted projects.

User directories:
  ~/.hat/my-hats/    Your hat definitions
  ~/.hat/closet/     Reusable parts
  ~/.hat/data/       Local Hat records (override with HAT_DATA_DIR)";

#[derive(Clone, Copy)]
enum Command {
    List,
    Show,
    Registration(core::RegistrationChange),
    Create,
    Edit,
    Release,
    Check,
    Install,
    SourceAdd,
    Import,
    Use,
    Update,
    Sync,
    Clean,
    History,
    Trace,
    Doctor,
    Graph,
    Export,
    Fusion,
    Off,
    McpList,
    McpCheck,
    Status,
    Rollback,
    Recover,
}

#[derive(Default)]
struct Options {
    positional: Option<OsString>,
    source_dir: Option<PathBuf>,
    into: Option<PathBuf>,
    dir: Option<PathBuf>,
    from: Option<PathBuf>,
    output: Option<PathBuf>,
    kind: Option<OsString>,
    project: Option<PathBuf>,
    runtime: Option<OsString>,
    format: Option<OsString>,
    to: Option<OsString>,
    exact: bool,
    all: bool,
    dry_run: bool,
    show_content: bool,
}

#[derive(Default)]
struct Report {
    target: Option<String>,
    source: Option<String>,
}

impl Report {
    fn print(&self, kind: &str, data: &impl Serialize, failure: Option<(&str, &str)>) {
        let mut result = serde_json::to_value(data).expect("CLI result is serializable");
        result["target"] = json!(self.target);
        result["source"] = json!(self.source);
        result["failure_reason"] = json!(failure.map(|(reason, _)| reason));
        result["next_action"] = json!(failure.map(|(_, action)| action));
        output!(
            "{}",
            json!({ "schema_version": 1, "kind": kind, "result": result })
        );
    }
}

pub fn run(args: impl IntoIterator<Item = OsString>) -> ExitCode {
    let args: Vec<_> = args.into_iter().collect();
    let json = args.iter().any(|arg| arg == "--json");
    let mut report = Report::default();
    let code = match run_inner(&args, json, &mut report) {
        Ok(code) => code,
        Err(error) => {
            if json {
                report.print("error", &error, Some((&error.message, error.next_action())));
            }
            diagnostic!("hat: {}. {}", error.message, error.next_action());
            error.code
        }
    };
    let delivery_error = OUTPUT_ERROR.take().or_else(|| io::stdout().flush().err());
    if let Some(error) = delivery_error {
        diagnostic!("hat: could not write the result to standard output: {error}");
        if code == 0 {
            return ExitCode::from(9);
        }
    }
    ExitCode::from(code)
}

fn run_inner(args: &[OsString], as_json: bool, report: &mut Report) -> Result<u8> {
    let [first, rest @ ..] = args else {
        if wizard::interactive() {
            return wizard::run();
        }
        output!("{HELP}");
        return Ok(0);
    };
    let mut rest = rest;
    let command = match first.to_str() {
        Some("import") => Command::Import,
        Some("source") => {
            let Some((verb, args)) = rest.split_first() else {
                return Err(Error::invalid("source requires add NAME DIR"));
            };
            if verb != "add" {
                return Err(unexpected(verb));
            }
            rest = args;
            Command::SourceAdd
        }
        Some("mcp") => {
            let Some((subcommand, args)) = rest.split_first() else {
                return Err(Error::invalid("mcp requires list or check"));
            };
            rest = args;
            match subcommand.to_str() {
                Some("list") => Command::McpList,
                Some("check") => Command::McpCheck,
                Some("--help" | "-h") if rest.is_empty() => {
                    output!("{HELP}");
                    return Ok(0);
                }
                _ => return Err(unexpected(subcommand)),
            }
        }
        Some("--help" | "-h") if rest.is_empty() => {
            output!("{HELP}");
            return Ok(0);
        }
        Some("--version" | "-V") if rest.is_empty() => {
            output!("hat {}", env!("CARGO_PKG_VERSION"));
            return Ok(0);
        }
        Some("edit") => Command::Edit,
        Some("release") => Command::Release,
        Some("create") => Command::Create,
        Some("check") => Command::Check,
        Some("list") => Command::List,
        Some("deprecate") => Command::Registration(core::RegistrationChange::Deprecate),
        Some("unregister") => Command::Registration(core::RegistrationChange::Unregister),
        Some("show") => Command::Show,
        Some("install") => Command::Install,
        Some("export") => Command::Export,
        Some("clean") => Command::Clean,
        Some("doctor") => Command::Doctor,
        Some("trace") => Command::Trace,
        Some("graph") => Command::Graph,
        Some("history") => Command::History,
        Some("sync") => Command::Sync,
        Some("use") => Command::Use,
        Some("update") => Command::Update,
        Some("fusion") => Command::Fusion,
        Some("off") => Command::Off,
        Some("status") => Command::Status,
        Some("rollback") => Command::Rollback,
        Some("recover") => Command::Recover,
        _ => return Err(unexpected(first)),
    };
    if rest == ["--help"] || rest == ["-h"] {
        output!("{HELP}");
        return Ok(0);
    }
    let mut options = Options::default();
    let parsed = parse(command, rest, &mut options);
    let source = options
        .positional
        .as_deref()
        .map(|p| p.to_string_lossy().into_owned());
    report.source = source;
    if !matches!(
        command,
        Command::Install
            | Command::SourceAdd
            | Command::Import
            | Command::Create
            | Command::Edit
            | Command::Release
            | Command::Check
            | Command::List
            | Command::Show
            | Command::Registration(_)
    ) {
        report.target = Some(
            options
                .project
                .as_deref()
                .unwrap_or(std::path::Path::new("."))
                .display()
                .to_string(),
        );
    }
    parsed?;
    let project = options
        .project
        .as_deref()
        .unwrap_or(std::path::Path::new("."));
    let exit = match command {
        Command::Import => {
            let input = options
                .positional
                .as_deref()
                .map(std::path::Path::new)
                .ok_or_else(|| Error::invalid("import requires PATH"))?;
            let dir = options
                .into
                .as_deref()
                .ok_or_else(|| Error::invalid("import requires --into NAME or DIR"))?;
            report.target = Some(dir.display().to_string());
            let kind = match options.kind.as_deref() {
                Some(kind) => kind
                    .to_str()
                    .ok_or_else(|| Error::invalid("--kind must be skill or instruction"))?,
                None => core::infer_kind(input)?,
            };
            let (path, dir) = core::import_into(input, dir, kind, true)?;
            report.target = Some(dir.display().to_string());
            if as_json {
                report.print("import", &json!({"path":path}), None);
            } else {
                output!("Imported {path} into {}", dir.display());
            }
            0
        }
        Command::SourceAdd => {
            let name = options
                .positional
                .as_deref()
                .and_then(OsStr::to_str)
                .ok_or_else(|| Error::invalid("source add requires NAME DIR"))?;
            let path = options
                .source_dir
                .as_deref()
                .ok_or_else(|| Error::invalid("source add requires NAME DIR"))?;
            let path = core::add_source(name, path)?;
            report.target = Some(name.into());
            report.source = Some(path.display().to_string());
            if as_json {
                report.print("source_add", &json!({"name":name}), None);
            } else {
                output!("Registered source {name}: {}", path.display());
            }
            0
        }
        Command::Registration(change) => {
            let requested = options
                .positional
                .as_deref()
                .and_then(OsStr::to_str)
                .ok_or_else(|| Error::invalid("specify the installed hat as NAME@VERSION"))?;
            let (label, changed) = core::change_registration(change, requested)?;
            let (kind, message) = match change {
                core::RegistrationChange::Deprecate if changed => {
                    ("deprecate", "Deprecated locally")
                }
                core::RegistrationChange::Deprecate => ("deprecate", "Already deprecated locally"),
                core::RegistrationChange::Unregister => ("unregister", "Unregistered"),
            };
            if as_json {
                report.target = Some(label);
                report.print(kind, &json!({"changed": changed}), None);
            } else {
                output!("{message}: {label}");
            }
            0
        }
        Command::List => {
            let hats = core::list()?;
            if as_json {
                report.print("list", &json!({"hats": hats}), None);
            } else if hats.is_empty() {
                output!("No hats installed");
            } else {
                let width = hats
                    .iter()
                    .map(|hat| hat.id.len() + 1 + hat.version.len())
                    .max()
                    .unwrap_or(3);
                output!("{:<width$}  {:<10}  Locally deprecated", "Hat", "Lifecycle");
                for hat in hats {
                    output!(
                        "{:<width$}  {:<10}  {}",
                        format!("{}@{}", hat.id, hat.version),
                        hat.lifecycle,
                        if hat.locally_deprecated { "yes" } else { "no" }
                    );
                }
            }
            0
        }
        Command::Show => {
            let requested = options
                .positional
                .as_deref()
                .and_then(OsStr::to_str)
                .ok_or_else(|| {
                    Error::invalid(
                        "show requires a UTF-8 hat name, optionally followed by @VERSION",
                    )
                })?;
            let hat = core::show(requested)?;
            let label = format!("{}@{}", hat.summary.id, hat.summary.version);
            if as_json {
                report.target = Some(label);
                report.print("show", &hat, None);
            } else {
                output!("{label}");
                output!("Lifecycle: {}", hat.summary.lifecycle);
                output!(
                    "Locally deprecated: {}",
                    if hat.summary.locally_deprecated {
                        "yes"
                    } else {
                        "no"
                    }
                );
                if let Some(description) = &hat.description {
                    output!("{description}");
                }
                let runtimes: Vec<_> = hat.runtimes.iter().map(|r| r.name()).collect();
                output!("Runtimes: {}", runtimes.join(", "));
                output!("Assets:");
                for asset in hat.assets {
                    let name = asset.name.map(|n| format!(" ({n})")).unwrap_or_default();
                    output!("  {}  {}/{}{name}", asset.kind, asset.from, asset.path);
                }
                if !hat.capabilities.is_empty() {
                    output!("Declared capabilities:");
                    for capability in hat.capabilities {
                        let description = capability
                            .description
                            .map(|d| format!(": {d}"))
                            .unwrap_or_default();
                        output!("  {}{description}", capability.id);
                        if !capability.assets.is_empty() {
                            output!("    Assets: {}", capability.assets.join(", "));
                        }
                    }
                }
            }
            0
        }
        Command::Create => {
            if rest.is_empty() && wizard::interactive() {
                return wizard::run_create();
            }
            let name = options
                .positional
                .as_deref()
                .map(|n| {
                    n.to_str()
                        .ok_or_else(|| Error::invalid("hat name must be UTF-8"))
                })
                .transpose()?;
            let kind = options
                .kind
                .as_deref()
                .unwrap_or(OsStr::new("hat"))
                .to_str()
                .ok_or_else(|| Error::invalid("--kind must be hat or closet"))?;
            report.target = options.dir.as_ref().map(|p| p.display().to_string());
            let path = core::create(name, kind, options.dir.as_deref())?;
            report.target = Some(path.display().to_string());
            if as_json {
                report.print("create", &json!({"kind":kind}), None);
            } else {
                output!("Created {kind} in {}", path.display());
            }
            0
        }
        Command::Edit | Command::Release => {
            let name = options
                .positional
                .as_deref()
                .and_then(OsStr::to_str)
                .ok_or_else(|| Error::invalid("a hat name is required"))?;
            let version = options
                .to
                .as_deref()
                .map(|v| {
                    v.to_str()
                        .ok_or_else(|| Error::invalid("--to requires a UTF-8 version"))
                })
                .transpose()?;
            let (dir, id) = core::authoring::Target::personal_copy(name)?;
            report.target = Some(dir.display().to_string());
            if matches!(command, Command::Edit) {
                let file = edit::edit(&dir, &id, as_json)?;
                if as_json {
                    report.print("edit", &json!({"id":id, "file":file}), None);
                } else if let Some(file) = file {
                    output!(
                        "Closed {}. Run 'hat release {id}' when your draft is ready.",
                        dir.join(file).display()
                    );
                } else {
                    output!("Edit cancelled.");
                }
            } else {
                let release = core::release(&dir, &id, version, options.exact)?;
                if as_json {
                    report.print("release", &release, None);
                } else {
                    let action = if release.changed {
                        "Released"
                    } else {
                        "Already registered"
                    };
                    output!(
                        "{action} {}@{} ({})",
                        release.id,
                        release.version,
                        release.lifecycle
                    );
                }
            }
            0
        }
        Command::Check | Command::Install => {
            let checking = matches!(command, Command::Check);
            let verb = if checking { "check" } else { "install" };
            let source = options
                .positional
                .as_deref()
                .map(std::path::Path::new)
                .ok_or_else(|| {
                    Error::invalid(if checking {
                        "check requires a hat directory"
                    } else {
                        "install requires a hat name or directory"
                    })
                })?;
            let hat = if checking {
                core::check(source)?
            } else {
                core::authoring::Target::resolve(source)?.install()?
            };
            if as_json {
                report.target = Some(format!("{}@{}", hat.id, hat.version));
                report.print(verb, &hat, None);
            } else {
                let action = if checking { "Checked" } else { "Installed" };
                output!("{action} {}@{}", hat.id, hat.version);
            }
            0
        }
        Command::Use | Command::Update => {
            let updating = matches!(command, Command::Update);
            let outcome = if updating {
                let version = options
                    .to
                    .as_deref()
                    .and_then(OsStr::to_str)
                    .ok_or_else(|| Error::invalid("update requires --to VERSION"))?;
                report.source = Some(version.to_owned());
                core::update(project, version, options.dry_run)?
            } else {
                let name = options
                    .positional
                    .as_deref()
                    .and_then(OsStr::to_str)
                    .ok_or_else(|| {
                        Error::invalid("use requires a UTF-8 hat name")
                            .with_action("Run 'hat use NAME[@VERSION]' with a registered hat.")
                    })?;
                let runtime = options
                    .runtime
                    .as_deref()
                    .map(|value| {
                        value
                            .to_str()
                            .ok_or_else(|| Error::invalid("runtime must be UTF-8"))
                    })
                    .transpose()?;
                core::use_hat(project, name, runtime, options.dry_run)?
            };
            match outcome {
                UseOutcome::Plan(plan) => print_plan(
                    plan,
                    command,
                    options.dry_run,
                    options.show_content,
                    as_json,
                    report,
                ),
                UseOutcome::Applied {
                    selection,
                    changed,
                    session_changes,
                    diagnostics,
                } => {
                    let hat = selection.single_hat().expect("operation selects one hat");
                    if as_json {
                        report.source = Some(format!("{}@{}", hat.id, hat.version));
                        report.print(
                            if updating { "update" } else { "use" },
                            &json!({ "selection": selection, "changed": changed, "session_changes": session_changes }),
                            None,
                        );
                    } else {
                        let action = match (updating, changed) {
                            (true, true) => "Updated to",
                            (true, false) => "Already at",
                            (false, true) => "Applied",
                            (false, false) => "Already applied",
                        };
                        output!("{action} {}@{}", hat.id, hat.version);
                        for placement in &selection.placements {
                            output!("{}: {}", placement.runtime.name(), placement.path);
                        }
                        print_session_changes(&session_changes);
                    }
                    print_diagnostics(&diagnostics);
                    0
                }
            }
        }
        Command::Export => {
            let output = options
                .output
                .as_deref()
                .ok_or_else(|| Error::invalid("export requires --output FILE"))?;
            report.source = report.target.take();
            report.target = Some(output.display().to_string());
            core::export(project, output)?;
            if as_json {
                report.print("export", &json!({"output": output.to_string_lossy()}), None);
            } else {
                output!("Exported pinned hats to {}", output.display());
            }
            0
        }
        Command::Clean | Command::Sync => {
            let cleaning = matches!(command, Command::Clean);
            let result = if cleaning {
                report.source = Some("project_record".into());
                core::clean(project, options.dry_run)?
            } else if let Some(source) = options.from.as_deref() {
                report.source = Some(source.display().to_string());
                core::sync_from(project, options.dry_run, source)?
            } else {
                report.source = Some("project_record".into());
                core::sync(project, options.dry_run)?
            };
            match result {
                UseOutcome::Plan(plan) => print_plan(
                    plan,
                    command,
                    options.dry_run,
                    options.show_content,
                    as_json,
                    report,
                ),
                UseOutcome::Applied {
                    selection,
                    changed,
                    session_changes,
                    diagnostics,
                } => {
                    if as_json {
                        report.print(
                            if cleaning { "clean" } else { "sync" },
                            &json!({ "selection": selection, "changed": changed, "session_changes": session_changes }),
                            None,
                        );
                    } else {
                        output!(
                            "{}",
                            if cleaning && changed {
                                "Removed placements; pinned hats retained"
                            } else if cleaning {
                                "Already clean"
                            } else if changed {
                                "Synced pinned hats"
                            } else {
                                "Already in sync"
                            }
                        );
                        print_pinned_hats(&selection.hats);
                        print_session_changes(&session_changes);
                    }
                    print_diagnostics(&diagnostics);
                    0
                }
            }
        }
        Command::Fusion | Command::Off => {
            let name = options
                .positional
                .as_deref()
                .map(|v| {
                    v.to_str()
                        .ok_or_else(|| Error::invalid("hat name must be UTF-8"))
                })
                .transpose()?;
            let runtime = options
                .runtime
                .as_deref()
                .map(|v| {
                    v.to_str()
                        .ok_or_else(|| Error::invalid("runtime must be UTF-8"))
                })
                .transpose()?;
            let (verb, change) = match command {
                Command::Fusion => (
                    "fusion",
                    core::LayerChange::Fusion(
                        name.ok_or_else(|| Error::invalid("fusion requires a hat name"))?,
                    ),
                ),
                _ => ("off", core::LayerChange::Off(name)),
            };
            match core::change_layers(options.project.as_deref(), change, runtime, options.dry_run)?
            {
                core::LayerOutcome::Plan(plan) => print_plan(
                    plan,
                    command,
                    options.dry_run,
                    options.show_content,
                    as_json,
                    report,
                ),
                core::LayerOutcome::Result {
                    source,
                    apps,
                    selection,
                    changed,
                    session_changes,
                    diagnostics,
                    message,
                } => {
                    if as_json {
                        report.source = source;
                        report.print(verb, &json!({ "selection": selection, "apps": apps, "changed": changed, "message": message, "session_changes": session_changes }), None);
                    } else {
                        output!("{message}");
                        if changed {
                            print_hats(&apps);
                            print_placements(&apps);
                            print_session_changes(&session_changes);
                        }
                    }
                    print_diagnostics(&diagnostics);
                    0
                }
            }
        }
        Command::McpList | Command::McpCheck => {
            let runtime = options
                .runtime
                .as_deref()
                .map(|r| {
                    r.to_str()
                        .ok_or_else(|| Error::invalid("runtime must be UTF-8"))
                })
                .transpose()?;
            let (kind, rows) = if matches!(command, Command::McpCheck) {
                let name = options
                    .positional
                    .as_deref()
                    .and_then(OsStr::to_str)
                    .ok_or_else(|| Error::invalid("mcp check requires a UTF-8 server name"))?;
                ("mcp_check", core::mcp_check(project, name, runtime)?)
            } else {
                ("mcp_list", core::mcp_list(project, runtime)?)
            };
            let failure = if matches!(command, Command::McpCheck) {
                rows.iter()
                    .filter_map(|row| row.last_check.as_ref())
                    .map(|check| check.observation.outcome.as_str())
                    .find(|outcome| *outcome != "success")
                    .map(|reason| (reason, Error::default_action(8)))
            } else {
                None
            };
            if as_json {
                report.print(kind, &json!({"servers":rows}), failure);
            } else {
                if rows.is_empty() {
                    output!("No MCP servers selected");
                }
                for row in &rows {
                    output!(
                        "{}: {} ({}; {}; {})",
                        row.runtime.name(),
                        row.name,
                        row.source,
                        if row.enabled {
                            "enabled by hat"
                        } else {
                            "disabled by hat"
                        },
                        row.placement
                    );
                    match &row.last_check {
                        None => output!("  Not checked"),
                        Some(check) => {
                            let freshness = if check.stale { " (past result)" } else { "" };
                            output!(
                                "  {}: {}{freshness}",
                                check.checked_at,
                                check.observation.outcome.replace('_', " ")
                            );
                            output!(
                                "  Authentication observation: {}",
                                check.observation.authentication.replace('_', " ")
                            );
                            if check.observation.outcome == "success" {
                                output!(
                                    "  Tools ({}): {}",
                                    check.observation.tools.len(),
                                    check.observation.tools.join(", ")
                                );
                            }
                        }
                    }
                }
            }
            if let Some((reason, action)) = failure {
                diagnostic!("hat: {reason}. {action}");
                8
            } else {
                0
            }
        }
        Command::Doctor => {
            let result = core::doctor(project)?;
            let issue = result.issues.iter().max_by_key(|i| i.code);
            let code = issue.map_or(0, |i| i.code);
            if as_json {
                report.print(
                    "doctor",
                    &result,
                    issue.map(|i| {
                        (
                            i.reason.as_str(),
                            "Address the reported findings, then run 'hat doctor' again.",
                        )
                    }),
                );
            } else {
                print_placements(&result.apps);
                if result.apps.is_empty() {
                    output!("No hats selected");
                } else if result.issues.is_empty() {
                    output!("No static configuration issues found");
                }
            }
            for issue in &result.issues {
                diagnostic!("{}: {}", issue.path, issue.reason);
            }
            code
        }
        Command::Trace => {
            let asset = options
                .positional
                .as_deref()
                .and_then(OsStr::to_str)
                .ok_or_else(|| Error::invalid("trace requires a source-qualified asset ID"))?;
            let uses = core::asset_uses(project)?
                .into_iter()
                .filter(|r| r.asset == asset || r.source_path == asset)
                .collect::<Vec<_>>();
            if uses.is_empty() {
                return Err(Error::invalid(format!("no selected hat uses {asset:?}")));
            }
            if as_json {
                report.print("trace", &json!({"uses":uses}), None);
            } else {
                for r in uses {
                    output!("{}: {} selects {}", r.runtime.name(), r.hat, r.source_path);
                    output!("  {}", r.selection_reason);
                    if r.recorded_outputs.is_empty() {
                        output!("  Selected, not placed");
                    }
                    for path in r.recorded_outputs {
                        output!("  {path}");
                    }
                }
            }
            0
        }
        Command::Graph => {
            if options.format.as_deref().is_some_and(|f| f != "mermaid") {
                return Err(Error::invalid("graph supports --format mermaid"));
            }
            let diagram = core::mermaid(&core::asset_uses(project)?);
            if as_json {
                report.print(
                    "graph",
                    &json!({"format":"mermaid","diagram":diagram}),
                    None,
                );
            } else {
                print!("{diagram}");
            }
            0
        }
        Command::History => {
            let entries = core::history(project)?;
            if as_json {
                report.print("history", &json!({"entries":entries}), None);
            } else if entries.is_empty() {
                output!("No recorded changes");
            } else {
                for entry in entries {
                    output!(
                        "#{}  {}  {}",
                        entry.sequence,
                        entry.committed_at.as_deref().unwrap_or("Time not recorded"),
                        entry.operation
                    );
                    if let Some(hats) = entry.after {
                        print_pinned_hats(&hats);
                    } else {
                        output!("No hats selected");
                    }
                }
            }
            0
        }
        Command::Status if options.all => {
            let projects = core::status_all()?;
            report.target = Some("all".into());
            let code = if projects.iter().any(|p| p.state == "recovery_required") {
                7
            } else if projects.iter().any(|p| p.state == "record_error") {
                5
            } else {
                0
            };
            if as_json {
                report.print(
                    "status_all",
                    &json!({"projects":projects}),
                    (code != 0)
                        .then(|| ("Some projects need attention.", Error::default_action(code))),
                );
            } else if projects.is_empty() {
                output!("No projects with selected hats");
            } else {
                for row in &projects {
                    output!("{}  {}", row.project.display(), row.state);
                    if row.apps.is_empty() {
                        if let Some(hats) = &row.hats {
                            print_pinned_hats(hats);
                        }
                    } else {
                        print_hats(&row.apps);
                        print_placements(&row.apps);
                        print_versions(&row.apps);
                    }
                }
            }
            for row in &projects {
                if let Some(message) = &row.diagnostic {
                    diagnostic!("{message}");
                }
            }
            code
        }
        Command::Status => {
            let status = core::status(project)?;
            if as_json {
                report.source = status
                    .selection
                    .as_ref()
                    .and_then(|s| s.single_hat())
                    .map(|hat| format!("{}@{}", hat.id, hat.version));
                let failure = status.pending.as_ref().map(|_| {
                    (
                        status.record_error.as_deref().unwrap_or("An interrupted operation requires recovery."),
                        if status.record_error.is_some() {
                            "Run 'hat recover' for this project first, then check the records with 'hat status'."
                        } else { Error::default_action(7) },
                    )
                });
                report.print("status", &status, failure);
            } else if status.in_progress {
                output!("Hat operation in progress in {}", status.project.display());
            } else {
                print_hats(&status.apps);
                output!("Project: {}", status.project.display());
                if let Some(dir) = &status.storage_directory {
                    output!("Hat data directory: {dir}");
                }
                print_placements(&status.apps);
                print_versions(&status.apps);
            }
            if let Some(pending) = &status.pending {
                diagnostic!(
                    "Recovery required for {}. Staging/backup: {}. Run 'hat recover'",
                    pending.operation,
                    pending.backup.display()
                );
                if let Some(reason) = &status.record_error {
                    diagnostic!(
                        "After recovery, check the project records with 'hat status'. {reason}"
                    );
                }
                7
            } else {
                0
            }
        }
        Command::Rollback => {
            let changed = core::rollback(project)?;
            if as_json {
                report.print("rollback", &json!({ "changed": changed }), None);
            } else {
                output!(
                    "{}",
                    if changed {
                        "Restored the previous selection"
                    } else {
                        "No application to roll back"
                    }
                );
            }
            0
        }
        Command::Recover => {
            let recovered = core::recover(project)?;
            if as_json {
                report.print("recover", &json!({ "operation": recovered }), None);
            } else {
                match recovered {
                    Some(operation) => output!("Recovery completed for {operation}"),
                    None => output!("No recovery required"),
                }
            }
            0
        }
    };
    Ok(exit)
}

fn print_session_changes(changes: &core::SessionChanges) {
    if changes.claude_code {
        output!("Start a new Claude Code session to pick up this change.");
    }
    if changes.codex_instructions {
        output!(
            "To pick up this change, start a new Codex chat. To keep this chat, fully quit Codex, reopen it, and resume the chat."
        );
    } else if changes.codex {
        output!("Start a new Codex chat to pick up this change.");
    }
}

fn print_diagnostics(diagnostics: &[core::Diagnostic]) {
    for entry in diagnostics {
        diagnostic!("{}: {}", entry.path, entry.reason);
    }
}

fn print_hats(apps: &[core::AppStatus]) {
    for app in apps {
        let names = if app.display_names.is_empty() {
            "No hat applied".to_owned()
        } else {
            app.display_names.join(" → ")
        };
        let runtime = match app.runtime {
            core::Runtime::ClaudeCode => "Claude Code",
            core::Runtime::Codex => "Codex",
        };
        output!("{runtime}   {names}");
    }
}

fn print_placements(apps: &[core::AppStatus]) {
    for app in apps {
        output!(
            "{}: {}{}",
            app.runtime.name(),
            match app.state {
                "needs_regeneration" => "needs regeneration (AGENTS.md changed)",
                "not_applied" => "selected, not applied",
                other => other,
            },
            app.path
                .as_ref()
                .map_or_else(String::new, |path| format!(" ({path})"))
        );
    }
}

fn print_versions(apps: &[core::AppStatus]) {
    for app in apps {
        for version in &app.versions {
            let requested = version
                .request
                .map_or("unknown", |r| r.label(&version.locked_version));
            let applied =
                version
                    .applied_version
                    .as_deref()
                    .unwrap_or(if app.state == "not_applied" {
                        "not applied"
                    } else {
                        "unconfirmed"
                    });
            output!(
                "{}  {}  requested: {requested}, locked: {}, applied: {applied}",
                app.runtime.name(),
                version.hat,
                version.locked_version
            );
        }
    }
}

fn print_pinned_hats(hats: &core::Stacks) {
    for (runtime, stack) in hats {
        let labels: Vec<_> = stack
            .iter()
            .map(|hat| format!("{}@{}", hat.id, hat.version))
            .collect();
        let names = if labels.is_empty() {
            "No hat applied".to_owned()
        } else {
            labels.join(" → ")
        };
        output!("{}: {names}", runtime.name());
    }
}

fn print_plan(
    mut plan: core::Plan,
    command: Command,
    dry_run: bool,
    show_content: bool,
    as_json: bool,
    report: &mut Report,
) -> u8 {
    if !dry_run {
        plan.files.clear();
    } else if !show_content || !plan.issues.is_empty() {
        for file in &mut plan.files {
            file.content.clear();
        }
    }
    if as_json {
        if !matches!(command, Command::Sync | Command::Clean) {
            report.source = Some(format!("{}@{}", plan.hat.id, plan.hat.version));
        }
        let code = plan.exit_code();
        let failure = plan
            .issues
            .iter()
            .find(|issue| issue.code == code)
            .map(|issue| (issue.reason.as_str(), Error::default_action(code)));
        if matches!(command, Command::Sync | Command::Clean) {
            let mut data = json!(plan);
            // A sync plan describes the entire stack, with no single requested hat.
            data.as_object_mut().expect("serialized plan").remove("hat");
            report.print("plan", &data, failure);
        } else {
            report.print("plan", &plan, failure);
        }
    } else {
        if matches!(command, Command::Sync | Command::Clean) {
            output!("Pinned hats in {}", plan.project.display());
            print_pinned_hats(&plan.hats);
        } else if matches!(command, Command::Update) {
            let current = plan
                .previous_hats
                .as_ref()
                .and_then(|hats| hats.values().flatten().next())
                .expect("update requires one selected hat");
            output!(
                "{}: {} -> {} in {}",
                current.id,
                current.version,
                plan.hat.version,
                plan.project.display()
            );
        } else {
            output!(
                "{}@{} in {}",
                plan.hat.id,
                plan.hat.version,
                plan.project.display()
            );
        }
        if dry_run
            && plan.version_requests_changed
            && plan.previous_hats.as_ref() == Some(&plan.hats)
        {
            for (runtime, requests) in &plan.version_requests {
                for hat in &plan.hats[runtime] {
                    if let Some(request) = requests.get(&hat.id) {
                        output!(
                            "{}  {}  requested after selection: {}",
                            runtime.name(),
                            hat.id,
                            request.label(&hat.version)
                        );
                    }
                }
            }
        }
        for file in &plan.files {
            output!("{}: {} {}", file.runtime.name(), file.action, file.path);
            for server in &file.servers {
                output!("  {} {}", server.action, server.name);
            }
            if !file.content.is_empty() {
                output!("{}", file.content);
            }
        }
    }
    for issue in &plan.issues {
        diagnostic!("{}: {}", issue.path, issue.reason);
    }
    print_diagnostics(&plan.diagnostics);
    plan.exit_code()
}

fn parse(command: Command, args: &[OsString], options: &mut Options) -> Result<()> {
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        match arg.to_str() {
            Some("--json") => {}
            Some("--exact") if matches!(command, Command::Release) && !options.exact => {
                options.exact = true;
            }
            Some("--to")
                if matches!(command, Command::Release | Command::Update)
                    && options.to.is_none() =>
            {
                options.to = Some(required_value(arg, args.next())?.to_owned());
            }
            Some("--check") if matches!(command, Command::Update) && !options.dry_run => {
                options.dry_run = true;
            }
            Some("--all") if matches!(command, Command::Status) && !options.all => {
                options.all = true
            }
            Some("--non-interactive") if matches!(command, Command::Sync) => {}
            Some("--format") if matches!(command, Command::Graph) && options.format.is_none() => {
                options.format = Some(required_value(arg, args.next())?.to_owned())
            }
            Some("--from") if matches!(command, Command::Sync) && options.from.is_none() => {
                options.from = Some(PathBuf::from(required_value(arg, args.next())?));
            }
            Some("--output") if matches!(command, Command::Export) && options.output.is_none() => {
                options.output = Some(PathBuf::from(required_value(arg, args.next())?));
            }
            Some("--into") if matches!(command, Command::Import) && options.into.is_none() => {
                options.into = Some(PathBuf::from(required_value(arg, args.next())?))
            }
            Some("--dir") if matches!(command, Command::Create) && options.dir.is_none() => {
                options.dir = Some(PathBuf::from(required_value(arg, args.next())?));
            }
            Some("--kind")
                if matches!(command, Command::Create | Command::Import)
                    && options.kind.is_none() =>
            {
                options.kind = Some(required_value(arg, args.next())?.to_owned());
            }
            Some("--project")
                if !matches!(
                    command,
                    Command::Install
                        | Command::SourceAdd
                        | Command::Import
                        | Command::Create
                        | Command::Edit
                        | Command::Release
                        | Command::Check
                        | Command::List
                        | Command::Show
                        | Command::Registration(_)
                ) && options.project.is_none() =>
            {
                options.project = Some(PathBuf::from(required_value(arg, args.next())?));
            }
            Some("--runtime")
                if matches!(
                    command,
                    Command::Use
                        | Command::Fusion
                        | Command::Off
                        | Command::McpList
                        | Command::McpCheck
                ) && options.runtime.is_none() =>
            {
                options.runtime = Some(required_value(arg, args.next())?.to_owned());
            }
            Some("--dry-run")
                if matches!(
                    command,
                    Command::Use | Command::Fusion | Command::Off | Command::Sync | Command::Clean
                ) && !options.dry_run =>
            {
                options.dry_run = true
            }
            Some("--show-content")
                if matches!(
                    command,
                    Command::Use | Command::Fusion | Command::Off | Command::Sync
                ) && !options.show_content =>
            {
                options.show_content = true
            }
            _ if matches!(
                command,
                Command::Trace
                    | Command::Install
                    | Command::SourceAdd
                    | Command::Import
                    | Command::Create
                    | Command::Edit
                    | Command::Release
                    | Command::Check
                    | Command::Show
                    | Command::Registration(_)
                    | Command::Use
                    | Command::Fusion
                    | Command::Off
                    | Command::McpCheck
            ) && options.positional.is_none()
                && !arg.as_encoded_bytes().starts_with(b"-") =>
            {
                options.positional = Some(arg.clone())
            }
            _ if matches!(command, Command::SourceAdd)
                && options.source_dir.is_none()
                && !arg.as_encoded_bytes().starts_with(b"-") =>
            {
                options.source_dir = Some(PathBuf::from(arg))
            }
            _ => return Err(unexpected(arg)),
        }
    }
    if options.exact && options.to.is_none() {
        return Err(Error::invalid("--exact requires --to VERSION"));
    }
    if options.all && options.project.is_some() {
        return Err(Error::invalid("--all and --project cannot be combined"));
    }
    if options.show_content && !options.dry_run {
        return Err(Error::invalid("--show-content requires --dry-run"));
    }
    Ok(())
}

fn required_value<'a>(option: &OsStr, value: Option<&'a OsString>) -> Result<&'a OsStr> {
    value
        .map(OsString::as_os_str)
        .filter(|value| !value.as_encoded_bytes().starts_with(b"--"))
        .ok_or_else(|| Error::invalid(format!("{option:?} requires a value")))
}

fn unexpected(arg: &OsStr) -> Error {
    Error::invalid(format!("unexpected argument {arg:?}"))
}
