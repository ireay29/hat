use std::path::Path;

use super::terminal::{Answer, Choice, Terminal};
use crate::core::{self, AvailableHat, Error, Plan, Result, Runtime, UseOutcome};

const TARGETS: [(&str, &str, &str); 3] = [
    (
        "both",
        "Both apps (Claude Code and Codex)",
        "Claude Code and Codex",
    ),
    ("claude-code", "Claude Code only", "Claude Code"),
    ("codex", "Codex only", "Codex"),
];

pub(super) fn run(terminal: &mut Terminal, project: &Path) -> Result<Answer<Option<UseOutcome>>> {
    let mut cursor = 0;
    loop {
        let hats = core::use_choices()?;
        let choices: Vec<_> = hats
            .iter()
            .map(|(id, hat)| match hat {
                Ok(hat) => Choice::enabled(format!("{id}    {}", hat.version)),
                Err(e) => Choice {
                    label: format!("{id}    ({})", e.message),
                    enabled: false,
                },
            })
            .collect();
        let details = if hats.is_empty() {
            vec!["No hats are installed yet. Run 'hat release NAME' to register a hat.".into()]
        } else if hats.iter().any(|(_, hat)| hat.is_err()) {
            vec!["To use a specific version, run 'hat use NAME@VERSION'.".into()]
        } else {
            Vec::new()
        };
        let index = match terminal.choose("Choose a hat to use", &details, &choices, cursor)? {
            Answer::Value(index) => index,
            Answer::Back => return Ok(Answer::Back),
            Answer::Exit => return Ok(Answer::Exit),
        };
        cursor = index;
        let (name, hat) = &hats[index];
        let hat = hat.as_ref().expect("selectable hats are available");
        match choose_target(terminal, project, name, hat)? {
            Answer::Back => (),
            result => return Ok(result),
        }
    }
}

fn choose_target(
    terminal: &mut Terminal,
    project: &Path,
    id: &str,
    hat: &AvailableHat,
) -> Result<Answer<Option<UseOutcome>>> {
    match hat.runtimes.as_slice() {
        [Runtime::ClaudeCode] => return confirm(terminal, project, id, &hat.version, 1),
        [Runtime::Codex] => return confirm(terminal, project, id, &hat.version, 2),
        _ => (),
    }
    let mut active = core::status(project)
        .ok()
        .and_then(|status| status.selection)
        .map_or(0, |selection| {
            match selection.selected_runtimes().collect::<Vec<_>>().as_slice() {
                [Runtime::ClaudeCode] => 1,
                [Runtime::Codex] => 2,
                _ => 0,
            }
        });
    let choices = TARGETS.map(|(_, label, _)| Choice::enabled(label));
    let details = [format!("{id}@{}", hat.version)];
    loop {
        match terminal.choose(
            "Which apps should use this hat?",
            &details,
            &choices,
            active,
        )? {
            Answer::Value(index) => {
                active = index;
                match confirm(terminal, project, id, &hat.version, index)? {
                    Answer::Back => (),
                    answer => return Ok(answer),
                }
            }
            Answer::Back => return Ok(Answer::Back),
            Answer::Exit => return Ok(Answer::Exit),
        }
    }
}

fn confirm(
    terminal: &mut Terminal,
    project: &Path,
    id: &str,
    listed_version: &str,
    target: usize,
) -> Result<Answer<Option<UseOutcome>>> {
    let (runtime, _, apps) = TARGETS[target];
    let mut preview = use_plan(project, id, runtime);
    let mut notice = match &preview {
        Ok(plan) if plan.hat.version != listed_version => {
            Some("The available version changed. Review the updated plan.")
        }
        _ => None,
    };
    loop {
        let mut details = Vec::new();
        let can_apply = match &preview {
            Ok(plan) => {
                details.push(format!("Hat: {}@{}", plan.hat.id, plan.hat.version));
                details.push(format!("Project: {}", plan.project.display()));
                details.push(format!("Target apps: {apps}"));
                if let Some(notice) = notice {
                    details.push(notice.into());
                }
                describe_plan(plan, &mut details);
                plan.exit_code() == 0
            }
            Err(error) => {
                details.push(format!("Hat: {id}@{listed_version}"));
                details.push(format!("Project: {}", project.display()));
                details.push(format!("Target apps: {apps}"));
                if let Some(notice) = notice {
                    details.push(notice.into());
                }
                details.extend([error.message.clone(), error.next_action().into()]);
                false
            }
        };
        let choices = [
            Choice {
                label: "Apply".into(),
                enabled: can_apply,
            },
            Choice::enabled("Cancel"),
        ];
        match terminal.choose(
            "Review changes before applying",
            &details,
            &choices,
            usize::from(!can_apply),
        )? {
            Answer::Back => return Ok(Answer::Back),
            Answer::Exit => return Ok(Answer::Exit),
            Answer::Value(0) => {
                let plan = preview.as_ref().expect("only a valid plan can be applied");
                preview = match core::apply_reviewed_use(project, id, runtime, plan) {
                    Ok(outcome @ UseOutcome::Applied { .. }) => {
                        return Ok(Answer::Value(Some(outcome)));
                    }
                    Ok(UseOutcome::Plan(latest)) => {
                        notice = Some("The plan changed. Review it again before applying.");
                        Ok(latest)
                    }
                    Err(core::PlacementError::BeforeApply(error)) => {
                        notice = None;
                        Err(error)
                    }
                    Err(core::PlacementError::Apply(error)) => return Err(error),
                };
            }
            Answer::Value(_) => return Ok(Answer::Value(None)),
        }
    }
}

fn use_plan(project: &Path, id: &str, runtime: &str) -> Result<Plan> {
    match core::use_hat(project, id, Some(runtime), true)? {
        UseOutcome::Plan(plan) => Ok(plan),
        UseOutcome::Applied { .. } => unreachable!("preview never applies a hat"),
    }
}

fn describe_plan(plan: &Plan, details: &mut Vec<String>) {
    for file in plan.files.iter().filter(|file| file.action != "keep") {
        let label = app_label(file.runtime);
        details.push(format!("{label}: {} {}", file.action, file.path));
        details.extend(
            file.servers
                .iter()
                .map(|server| format!("  {} server {}", server.action, server.name)),
        );
    }
    if plan.records_changed() {
        if let Some(previous) = &plan.previous_hats
            && previous != &plan.hats
        {
            for (&runtime, old) in previous {
                if !old.is_empty() && Some(old) != plan.hats.get(&runtime) {
                    let hats = old
                        .iter()
                        .map(|hat| format!("{}@{}", hat.id, hat.version))
                        .collect::<Vec<_>>()
                        .join(", ");
                    details.push(format!("{} current selection: {hats}", app_label(runtime)));
                }
            }
        }
        details.push("The saved selection will change (automatic version selection).".into());
    } else if plan.exit_code() == 0 && plan.files.iter().all(|file| file.action == "keep") {
        details.push("No changes are needed.".into());
    }
    if plan.exit_code() != 0 {
        details.extend(
            plan.issues
                .iter()
                .map(|issue| format!("{}: {}", issue.path, issue.reason)),
        );
        details.push(Error::default_action(plan.exit_code()).into());
    }
    details.extend(
        plan.diagnostics
            .iter()
            .map(|item| format!("{}: {}", item.path, item.reason)),
    );
}

fn app_label(runtime: Runtime) -> &'static str {
    match runtime {
        Runtime::ClaudeCode => "Claude Code",
        Runtime::Codex => "Codex",
    }
}
