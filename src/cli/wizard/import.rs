use std::{
    fs,
    path::{Path, PathBuf},
};

use crate::core::{self, Error, Result};

use super::{
    create,
    terminal::{Answer, Choice, Input, Line, Terminal},
};

enum Stage {
    Source,
    AdditionalSource(Line),
    Target,
    Name { from_target: bool },
    Finish,
}

struct Source {
    path: PathBuf,
    kind: &'static str,
}

struct Imported {
    hat: String,
    directory: PathBuf,
    message: String,
    back: Stage,
}

pub(super) fn run(
    terminal: &mut Terminal,
    base: &Path,
    messages: &mut Vec<String>,
) -> Result<Answer<()>> {
    let mut stage = Stage::Source;
    let mut source = None;
    let mut imports: Vec<Imported> = Vec::new();
    let mut path_line = Line::default();
    let mut name_line = Line::default();
    let mut target_cursor = 0;
    loop {
        stage = match stage {
            Stage::Source => match prompt_source(terminal, base, &mut path_line, None)? {
                Answer::Value(input) => {
                    source = Some(input);
                    Stage::Target
                }
                Answer::Back => return Ok(Answer::Back),
                Answer::Exit => return Ok(Answer::Exit),
            },
            Stage::AdditionalSource(mut line) => {
                let target = imports.last().expect("an import succeeded");
                match prompt_source(terminal, base, &mut line, Some(&target.hat))? {
                    Answer::Value(input) => {
                        imports.push(import(
                            &target.hat,
                            Some(&target.directory),
                            &input,
                            Stage::AdditionalSource(line),
                            messages,
                        )?);
                        Stage::Finish
                    }
                    Answer::Back => Stage::Finish,
                    Answer::Exit => return Ok(Answer::Exit),
                }
            }
            Stage::Target => {
                let ids = core::authoring::import_names()?;
                if ids.is_empty() {
                    stage = Stage::Name { from_target: false };
                    continue;
                }
                let mut choices: Vec<_> = ids.iter().map(Choice::enabled).collect();
                choices.push(Choice::enabled("Create a new hat…"));
                let source = source.as_ref().expect("source was selected");
                let details = [format!("Import {}", source.path.display())];
                match terminal.choose(
                    "Which hat should receive this?",
                    &details,
                    &choices,
                    target_cursor,
                )? {
                    Answer::Value(index) => {
                        target_cursor = index;
                        if let Some(id) = ids.iter().nth(index) {
                            imports.push(import(id, None, source, Stage::Target, messages)?);
                            Stage::Finish
                        } else {
                            Stage::Name { from_target: true }
                        }
                    }
                    Answer::Back => Stage::Source,
                    Answer::Exit => return Ok(Answer::Exit),
                }
            }
            Stage::Name { from_target } => match create(terminal, &mut name_line, true)? {
                Answer::Value(hat) => {
                    let source = source.as_ref().expect("source was selected");
                    messages.push(hat.message());
                    imports.push(import(
                        &hat.id,
                        Some(&hat.directory),
                        source,
                        Stage::Name { from_target },
                        messages,
                    )?);
                    Stage::Finish
                }
                Answer::Back if from_target => Stage::Target,
                Answer::Back => Stage::Source,
                Answer::Exit => return Ok(Answer::Exit),
            },
            Stage::Finish => {
                let item = imports.last().expect("an import succeeded");
                let choices = [
                    Choice::enabled("Finish"),
                    Choice::enabled(format!("Add another file or Skill to {}", item.hat)),
                ];
                match terminal.choose(&item.message, &[], &choices, 0)? {
                    Answer::Value(0) => return Ok(Answer::Value(())),
                    Answer::Value(_) => Stage::AdditionalSource(Line::default()),
                    Answer::Back => imports.pop().expect("an import succeeded").back,
                    Answer::Exit => return Ok(Answer::Exit),
                }
            }
        };
    }
}

fn import(
    id: &str,
    directory: Option<&Path>,
    source: &Source,
    back: Stage,
    messages: &mut Vec<String>,
) -> Result<Imported> {
    let (path, directory) = core::import_for_hat(&source.path, id, source.kind, directory)
        .map_err(|error| {
            Error::new(
                error.code,
                format!(
                    "Could not import {} into {id}. {}",
                    source.path.display(),
                    error.message
                ),
            )
            .with_action(error.next_action())
        })?;
    let message = format!("Imported {path} into {id} ({})", directory.display());
    messages.push(message.clone());
    Ok(Imported {
        hat: id.to_owned(),
        directory,
        message,
        back,
    })
}

fn prompt_source(
    terminal: &mut Terminal,
    base: &Path,
    line: &mut Line,
    target: Option<&str>,
) -> Result<Answer<Source>> {
    let title = target.map_or_else(
        || "Path to a Markdown file or Skill folder".into(),
        |id| format!("Path to another Markdown file or Skill folder for {id}"),
    );
    let mut notice = None;
    loop {
        let action = terminal.input(
            &title,
            "  Tab complete   Enter continue   Esc back   Ctrl+C exit",
            notice.as_deref(),
            line,
            true,
        )?;
        let value = line.value();
        match action {
            Answer::Value(Input::Enter) if value.is_empty() => {
                notice = Some("Enter the path to a Markdown file or Skill folder.".into());
            }
            Answer::Value(Input::Enter) => {
                let path = base.join(&value);
                match core::validate_import_source(&path) {
                    Ok(kind) => return Ok(Answer::Value(Source { path, kind })),
                    Err(error) => notice = Some(error.message),
                }
            }
            Answer::Value(Input::Complete) => match completions(base, &value) {
                Ok(paths) if paths.len() == 1 => {
                    line.fill(&paths[0]);
                    notice = None;
                }
                Ok(paths) if paths.is_empty() => {
                    notice = Some("No matching files or folders.".into())
                }
                Ok(paths) => {
                    let options: Vec<_> = paths.iter().map(Choice::enabled).collect();
                    match terminal.choose("Path completions", &[], &options, 0)? {
                        Answer::Value(index) => {
                            line.fill(&paths[index]);
                            notice = None;
                        }
                        Answer::Back => (),
                        Answer::Exit => return Ok(Answer::Exit),
                    }
                }
                Err(error) => notice = Some(error.message),
            },
            Answer::Back => return Ok(Answer::Back),
            Answer::Exit => return Ok(Answer::Exit),
        }
    }
}

fn completions(base: &Path, input: &str) -> Result<Vec<String>> {
    let (prefix, start) = input
        .rfind('/')
        .map_or(("", input), |offset| input.split_at(offset + 1));
    let directory = base.join(prefix);
    let error = |error| Error::io(4, directory.display(), error);
    let mut paths = Vec::new();
    for entry in fs::read_dir(&directory).map_err(error)? {
        let entry = entry.map_err(error)?;
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        if !name.starts_with(start) || (name.starts_with('.') && !start.starts_with('.')) {
            continue;
        }
        let kind = entry.file_type().map_err(error)?;
        if kind.is_dir() {
            paths.push(format!("{prefix}{name}/"));
        } else if kind.is_file()
            && Path::new(&name)
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("md"))
        {
            paths.push(format!("{prefix}{name}"));
        }
    }
    paths.sort();
    Ok(paths)
}
