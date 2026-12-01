use std::{
    env, io,
    path::Path,
    process::{Command, Stdio},
};

use crate::core::{self, Error, Result};

pub(super) fn edit(dir: &Path, id: &str, json: bool) -> Result<Option<String>> {
    let files = core::editable_files(dir, id)?;
    let relative = if let [only] = files.as_slice() {
        only
    } else {
        for (i, file) in files.iter().enumerate() {
            eprintln!("  {}  {}", i + 1, file.escape_debug());
        }
        eprintln!("Choose a file by number, or press Enter to cancel.");
        let mut answer = String::new();
        io::stdin()
            .read_line(&mut answer)
            .map_err(|e| Error::io(4, "file selection", e))?;
        let answer = answer.trim();
        if answer.is_empty() || answer.eq_ignore_ascii_case("q") {
            return Ok(None);
        }
        answer
            .parse::<usize>()
            .ok()
            .and_then(|n| n.checked_sub(1))
            .and_then(|i| files.get(i))
            .ok_or_else(|| Error::invalid("choose one of the displayed file numbers"))?
    };
    let file = core::editor_path(dir, relative)?;
    let editor = ["VISUAL", "EDITOR"]
        .iter()
        .filter_map(|key| env::var(key).ok())
        .find(|val| !val.trim().is_empty())
        .unwrap_or_else(|| "vi".into());
    let words =
        shlex::split(&editor).ok_or_else(|| Error::invalid("invalid quoting in editor command"))?;
    let (program, args) = words
        .split_first()
        .ok_or_else(|| Error::invalid("empty editor command"))?;
    let mut command = Command::new(program);
    if json {
        command.stdout(Stdio::from(io::stderr()));
    }
    let status = command
        .args(args)
        .arg(file)
        .status()
        .map_err(|e| Error::io(6, program, e))?;
    if !status.success() {
        return Err(Error::new(6, format!("editor exited with {status}"))
            .with_action("Check your editor and reopen the saved draft with 'hat edit'."));
    }
    Ok(Some(relative.clone()))
}
