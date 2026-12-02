mod apply;
mod import;
mod terminal;

use std::{
    env,
    io::{self, IsTerminal},
    path::{Path, PathBuf},
};

use crate::core::{self, Error, Result, UseOutcome};
use terminal::{Answer, Choice, Line, Terminal};

pub(super) fn interactive() -> bool {
    io::stdin().is_terminal() && io::stdout().is_terminal()
}

struct Created {
    id: String,
    directory: PathBuf,
}

impl Created {
    fn message(&self) -> String {
        format!("Created {} in {}", self.id, self.directory.display())
    }
}

fn create(terminal: &mut Terminal, name: &mut Line, for_import: bool) -> Result<Answer<Created>> {
    let mut notice = None;
    loop {
        match terminal.input(
            "Name your hat",
            "Enter a name, such as review.   Enter create   Esc back   Ctrl+C exit",
            notice.as_deref(),
            name,
            false,
        )? {
            Answer::Value(_) => {
                let value = name.value();
                let id = core::hat_id(&value)?;
                let create_draft = || {
                    if for_import {
                        core::authoring::check_unregistered_id(&id)?;
                    }
                    core::create(Some(&value), "hat", None)
                };
                let directory = match create_draft() {
                    Err(error) if for_import && error.code == 3 => {
                        notice = Some(format!("{}. Choose another name.", error.message));
                        name.fill("");
                        continue;
                    }
                    result => result?,
                };
                return Ok(Answer::Value(Created { id, directory }));
            }
            Answer::Back => return Ok(Answer::Back),
            Answer::Exit => return Ok(Answer::Exit),
        }
    }
}

pub(super) fn run_create() -> Result<u8> {
    let answer = create(&mut Terminal::open()?, &mut Line::default(), false)?;
    if let Answer::Value(hat) = answer {
        print_lines([hat.message()]);
    }
    Ok(0)
}

pub(super) fn run() -> Result<u8> {
    let project = env::current_dir().map_err(|error| Error::io(2, "current directory", error))?;
    let mut messages = Vec::new();
    let result = menu(&mut Terminal::open()?, &project, &mut messages);
    print_lines(messages);
    if let Some(UseOutcome::Applied {
        selection,
        changed,
        session_changes,
        diagnostics,
    }) = result?
    {
        let hat = selection.single_hat().expect("use selects one hat");
        let action = if changed {
            "Applied"
        } else {
            "Already applied"
        };
        print_lines([format!("{action} {}@{}", hat.id, hat.version)]);
        print_lines(
            selection
                .placements
                .iter()
                .map(|file| format!("{}: {}", file.runtime.name(), file.path)),
        );
        super::print_session_changes(&session_changes);
        super::print_diagnostics(&diagnostics);
    }
    Ok(0)
}

fn menu(
    terminal: &mut Terminal,
    project: &Path,
    messages: &mut Vec<String>,
) -> Result<Option<UseOutcome>> {
    let mut current = 0;
    loop {
        let has_hats = core::has_registered_hats()?;
        let choices = [
            Choice::enabled("Create a new hat"),
            Choice::enabled("Import instructions or Skills into a hat"),
            Choice {
                label: if has_hats {
                    "Use a hat in this project"
                } else {
                    "Use a hat in this project   (no hats installed yet)"
                }
                .into(),
                enabled: has_hats,
            },
        ];
        let Answer::Value(action) =
            terminal.choose("What would you like to do?", &[], &choices, current)?
        else {
            return Ok(None);
        };
        current = action;
        match action {
            0 => match create(terminal, &mut Line::default(), false)? {
                Answer::Value(hat) => {
                    messages.push(hat.message());
                    return Ok(None);
                }
                Answer::Exit => return Ok(None),
                Answer::Back => (),
            },
            1 => {
                if !matches!(import::run(terminal, project, messages)?, Answer::Back) {
                    return Ok(None);
                }
            }
            _ => match apply::run(terminal, project)? {
                Answer::Value(outcome) => return Ok(outcome),
                Answer::Exit => return Ok(None),
                Answer::Back => (),
            },
        }
    }
}

fn print_lines(lines: impl IntoIterator<Item = String>) {
    for line in lines {
        super::write_output(format_args!("{}\n", terminal::visible(&line)));
    }
}
