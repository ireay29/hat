use std::{
    io::{self, Write},
    mem::MaybeUninit,
};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use crate::core::{Error, Result};

const ENTER_SCREEN: &str = "\x1b[?1049h";
const LEAVE_SCREEN: &str = "\x1b[?25h\x1b[?1049l";
const REDRAW: &str = "\x1b[?25l\x1b[H\x1b[2J";

pub(super) fn visible(text: &str) -> String {
    let mut result = String::new();
    for ch in text.chars() {
        if ch.is_control() {
            result.extend(ch.escape_default());
        } else {
            result.push(ch);
        }
    }
    result
}

pub(super) enum Answer<T> {
    Value(T),
    Back,
    Exit,
}

pub(super) struct Choice {
    pub(super) label: String,
    pub(super) enabled: bool,
}

impl Choice {
    pub(super) fn enabled(label: impl Into<String>) -> Self {
        Self {
            label: label.into(),
            enabled: true,
        }
    }
}

// Keep each grapheme together. Allow for terminals that use wide ambiguous
// characters, or display a joined emoji as its parts plus a visible <200d>.
fn cluster_columns(cluster: &str) -> usize {
    let separate = cluster
        .chars()
        .map(|ch| match ch {
            '\u{200d}' => 6,
            _ => ch.width_cjk().unwrap_or(0),
        })
        .sum::<usize>();
    cluster.width_cjk().max(separate)
}

fn wrap_line(text: &str, columns: usize) -> Vec<String> {
    let text = visible(text);
    let mut rows = Vec::new();
    let mut line = String::new();
    let mut used = 0;
    for cluster in text.graphemes(true) {
        let width = cluster_columns(cluster);
        if used > 0 && used + width > columns {
            rows.push(std::mem::take(&mut line));
            used = 0;
        }
        line.push_str(cluster);
        used += width;
    }
    rows.push(line);
    rows
}

struct ChoiceRow {
    choice: usize,
    selectable: bool,
    dimmed: bool,
    text: String,
}

struct MenuLayout {
    heading: String,
    detail_lines: Vec<String>,
    labels: Vec<ChoiceRow>,
    detail_rows: usize,
    choice_rows: usize,
    spacious: bool,
    hint: &'static str,
}

impl MenuLayout {
    fn new(
        rows: usize,
        columns: usize,
        title: &str,
        details: &[String],
        choices: &[Choice],
    ) -> Self {
        let mut headings = wrap_line(title, columns).into_iter();
        let heading = headings.next().expect("a title has a first row");
        let detail_lines: Vec<_> = headings
            .chain(details.iter().flat_map(|text| wrap_line(text, columns)))
            .collect();
        let mut labels = Vec::new();
        for (index, choice) in choices.iter().enumerate() {
            for (part, text) in wrap_line(&choice.label, columns - 5)
                .into_iter()
                .enumerate()
            {
                labels.push(ChoiceRow {
                    choice: index,
                    selectable: part == 0 && choice.enabled,
                    dimmed: !choice.enabled,
                    text,
                });
            }
        }
        let spacious = rows >= 8;
        let room = rows - if spacious { 6 } else { 2 };
        let reserved = choices.len().clamp(1, rows / 2);
        let detail_rows = detail_lines.len().min(room - reserved.min(room - 1));
        let choice_rows = room - detail_rows;

        let paged = detail_lines.len() > detail_rows || labels.len() > choice_rows;
        let hint = if paged {
            "  ↑/↓ move   Enter select   Esc back   Ctrl+C exit   PgUp/PgDn scroll"
        } else {
            "  ↑/↓ move   Enter select   Esc back   Ctrl+C exit"
        };
        let short = if paged {
            "↑/↓ Enter Esc ^C PgUp/PgDn"
        } else {
            "↑/↓ Enter Esc ^C"
        };
        let hint = if hint.width_cjk() <= columns {
            hint
        } else if short.width_cjk() <= columns {
            short
        } else {
            "↑/↓ ↵"
        };
        Self {
            heading,
            detail_lines,
            labels,
            detail_rows,
            choice_rows,
            spacious,
            hint,
        }
    }

    fn frame(
        &self,
        visible_choices: std::ops::Range<usize>,
        current: Option<usize>,
        detail_start: usize,
    ) -> String {
        use std::fmt::Write as _;
        // Terminal emulators disagree on the width of some emoji. Keep each
        // logical row on its assigned screen row even when a label is wider.
        let mut frame = format!("{REDRAW}\x1b[?7l{}", self.heading);
        let mut screen_row = 2 + usize::from(self.spacious);
        for detail in self
            .detail_lines
            .iter()
            .skip(detail_start)
            .take(self.detail_rows)
        {
            write!(frame, "\x1b[{screen_row};1H").expect("write to String");
            frame.push_str(detail);
            screen_row += 1;
        }
        if self.spacious && self.detail_rows > 0 {
            screen_row += 1;
        }
        for index in visible_choices {
            let row = &self.labels[index];
            write!(frame, "\x1b[{screen_row};1H").expect("write to String");
            frame.push_str(if current == Some(index) {
                "  🎩 "
            } else {
                "     "
            });
            if row.dimmed {
                frame.push_str("\x1b[2m");
            }
            frame.push_str(&row.text);
            if row.dimmed {
                frame.push_str("\x1b[0m");
            }
            screen_row += 1;
        }
        screen_row += usize::from(self.spacious);
        write!(frame, "\x1b[{screen_row};1H").expect("write to String");
        frame.push_str(self.hint);
        frame.push_str("\x1b[?7h");
        frame
    }
}

#[derive(Default)]
pub(super) struct Line {
    chars: Vec<char>,
    cursor: usize,
}

impl Line {
    pub(super) fn value(&self) -> String {
        self.chars.iter().collect()
    }

    pub(super) fn fill(&mut self, value: &str) {
        self.chars = value.chars().collect();
        self.cursor = self.chars.len();
    }
}

pub(super) enum Input {
    Enter,
    Complete,
}

#[derive(Clone, Copy)]
enum Key {
    Resize,
    Character(char),
    Enter,
    Tab,
    Up,
    Down,
    Left,
    Right,
    PageUp,
    PageDown,
    Home,
    End,
    Backspace,
    Delete,
    Escape,
    Exit,
    Other,
}

pub(super) struct Terminal {
    saved: libc::termios,
    pending: Option<u8>,
}

impl Terminal {
    pub(super) fn open() -> Result<Self> {
        let mut saved = MaybeUninit::uninit();
        // tcgetattr initializes the complete termios on success.
        if unsafe { libc::tcgetattr(libc::STDIN_FILENO, saved.as_mut_ptr()) } != 0 {
            return Err(terminal_error(io::Error::last_os_error()));
        }
        let saved = unsafe { saved.assume_init() };
        let mut raw = saved;
        unsafe { libc::cfmakeraw(&mut raw) };
        // Keep the terminal's existing output processing, including newlines.
        raw.c_oflag = saved.c_oflag;
        if unsafe { libc::tcsetattr(libc::STDIN_FILENO, libc::TCSANOW, &raw) } != 0 {
            return Err(terminal_error(io::Error::last_os_error()));
        }
        let terminal = Self {
            saved,
            pending: None,
        };
        terminal.draw(ENTER_SCREEN)?;
        Ok(terminal)
    }

    fn draw(&self, text: &str) -> Result<()> {
        let mut output = io::stdout().lock();
        output
            .write_all(text.as_bytes())
            .and_then(|()| output.flush())
            .map_err(terminal_error)
    }

    pub(super) fn choose(
        &mut self,
        title: &str,
        details: &[String],
        choices: &[Choice],
        initial: usize,
    ) -> Result<Answer<usize>> {
        let mut selected = choices
            .get(initial)
            .filter(|choice| choice.enabled)
            .map(|_| initial)
            .or_else(|| choices.iter().position(|choice| choice.enabled));
        let mut navigation = None;
        let mut detail_start = 0usize;
        'resize: loop {
            let size = screen_size();
            let (rows, columns) = size;
            if rows < 5 || columns < 8 {
                let message = "Resize terminal";
                self.draw(&format!(
                    "{REDRAW}{}",
                    &message[..columns.min(message.len())]
                ))?;
                match self.menu_key(size)? {
                    Key::Escape => return Ok(Answer::Back),
                    Key::Exit => return Ok(Answer::Exit),
                    _ => continue,
                }
            }
            let layout = MenuLayout::new(rows, columns, title, details, choices);
            let labels = &layout.labels;
            let choice_rows = layout.choice_rows;
            let last_start = labels.len().saturating_sub(choice_rows);
            let detail_rows = layout.detail_rows;
            let detail_end = layout.detail_lines.len().saturating_sub(detail_rows);
            let mut current = labels
                .iter()
                .position(|row| row.selectable && Some(row.choice) == selected);
            let mut first = current.map_or(0, |i| (i + 1).saturating_sub(choice_rows));
            detail_start = detail_start.min(detail_end);
            loop {
                first = first.min(last_start);
                let visible_choices = first..(first + choice_rows).min(labels.len());
                // Enter can only confirm a choice marked on the current page.
                if current.is_none_or(|index| !visible_choices.contains(&index)) {
                    current = visible_choices
                        .clone()
                        .find(|&index| labels[index].selectable)
                        .or_else(|| visible_choices.clone().find(|&index| !labels[index].dimmed));
                }
                self.draw(&layout.frame(visible_choices, current, detail_start))?;
                let key = match navigation.take() {
                    Some(key) => key,
                    None => self.menu_key(size)?,
                };
                if matches!(key, Key::Resize) || screen_size() != size {
                    selected = current.map(|index| labels[index].choice);
                    match key {
                        Key::Up | Key::Down | Key::PageUp | Key::PageDown => navigation = Some(key),
                        Key::Escape => return Ok(Answer::Back),
                        Key::Exit => return Ok(Answer::Exit),
                        _ => (),
                    }
                    continue 'resize;
                }
                match key {
                    Key::Escape => return Ok(Answer::Back),
                    Key::Exit => return Ok(Answer::Exit),
                    Key::Enter => {
                        if let Some(index) = current {
                            return Ok(Answer::Value(labels[index].choice));
                        }
                    }
                    key @ (Key::Up | Key::Down) => {
                        let down = matches!(key, Key::Down);
                        let next = if down {
                            (current.map_or(first, |index| index + 1)..labels.len())
                                .find(|&index| labels[index].selectable)
                        } else {
                            (0..current.unwrap_or(first))
                                .rev()
                                .find(|&index| labels[index].selectable)
                        };
                        if let Some(next) = next {
                            current = Some(next);
                            first = first.min(next).max((next + 1).saturating_sub(choice_rows));
                        } else {
                            first = if down {
                                (first + 1).min(last_start)
                            } else {
                                first.saturating_sub(1)
                            };
                        }
                    }
                    Key::PageUp if detail_start > 0 && first == 0 => {
                        detail_start = detail_start.saturating_sub(detail_rows)
                    }
                    Key::PageDown if detail_start < detail_end => {
                        detail_start = (detail_start + detail_rows).min(detail_end)
                    }
                    Key::PageUp => first = first.saturating_sub(choice_rows),
                    Key::PageDown => first = (first + choice_rows).min(last_start),
                    _ => (),
                }
            }
        }
    }

    pub(super) fn input(
        &mut self,
        title: &str,
        hint: &str,
        notice: Option<&str>,
        line: &mut Line,
        complete: bool,
    ) -> Result<Answer<Input>> {
        loop {
            let mut frame = format!("{REDRAW}{}\n\n{}\n", visible(title), visible(hint));
            if let Some(notice) = notice {
                frame.push_str(&visible(notice));
                frame.push('\n');
            }
            let before: String = line.chars[..line.cursor].iter().collect();
            let after: String = line.chars[line.cursor..].iter().collect();
            use std::fmt::Write as _;
            write!(
                frame,
                "\n  > {}\x1b7{}\x1b8\x1b[?25h",
                visible(&before),
                visible(&after)
            )
            .expect("write to String");
            self.draw(&frame)?;
            match self.key()? {
                Key::Enter => return Ok(Answer::Value(Input::Enter)),
                Key::Tab if complete => return Ok(Answer::Value(Input::Complete)),
                Key::Escape => return Ok(Answer::Back),
                Key::Exit => return Ok(Answer::Exit),
                Key::Character(ch) if !ch.is_control() => {
                    line.chars.insert(line.cursor, ch);
                    line.cursor += 1;
                }
                Key::Backspace if line.cursor > 0 => {
                    line.cursor -= 1;
                    line.chars.remove(line.cursor);
                }
                Key::Delete if line.cursor < line.chars.len() => {
                    line.chars.remove(line.cursor);
                }
                Key::Left => line.cursor = line.cursor.saturating_sub(1),
                Key::Right => line.cursor = (line.cursor + 1).min(line.chars.len()),
                Key::Home => line.cursor = 0,
                Key::End => line.cursor = line.chars.len(),
                _ => (),
            }
        }
    }

    fn menu_key(&mut self, size: (usize, usize)) -> Result<Key> {
        loop {
            if screen_size() != size {
                return Ok(Key::Resize);
            }
            if self.pending.is_some() || input_ready(200)? {
                return self.key();
            }
        }
    }

    fn key(&mut self) -> Result<Key> {
        let Some(byte) = self.byte(None)? else {
            return Ok(Key::Exit);
        };
        Ok(match byte {
            b'\r' | b'\n' => Key::Enter,
            b'\t' => Key::Tab,
            0x03 | 0x04 => Key::Exit,
            0x08 | 0x7f => Key::Backspace,
            0x1b => return self.escape(),
            0x20..=0x7e => Key::Character(char::from(byte)),
            0xc2..=0xf4 => {
                let mut utf8 = [byte, 0, 0, 0];
                let len = byte.leading_ones() as usize;
                for slot in &mut utf8[1..len] {
                    let Some(next) = self.byte(Some(50))? else {
                        return Ok(Key::Other);
                    };
                    if next & 0xc0 != 0x80 {
                        self.pending = Some(next);
                        return Ok(Key::Other);
                    }
                    *slot = next;
                }
                std::str::from_utf8(&utf8[..len])
                    .ok()
                    .and_then(|s| s.chars().next())
                    .map_or(Key::Other, Key::Character)
            }
            _ => Key::Other,
        })
    }

    fn escape(&mut self) -> Result<Key> {
        let Some(prefix) = self.byte(Some(50))? else {
            return Ok(Key::Escape);
        };
        if !matches!(prefix, b'[' | b'O') {
            self.pending = Some(prefix);
            return Ok(Key::Escape);
        }
        let mut params = Vec::new();
        for _ in 0..12 {
            let Some(byte) = self.byte(Some(50))? else {
                return Ok(Key::Other);
            };
            if byte == 0x03 {
                return Ok(Key::Exit);
            }
            if (0x40..=0x7e).contains(&byte) {
                return Ok(match byte {
                    b'A' => Key::Up,
                    b'B' => Key::Down,
                    b'C' => Key::Right,
                    b'D' => Key::Left,
                    b'H' => Key::Home,
                    b'F' => Key::End,
                    b'~' => match params.as_slice() {
                        b"1" | b"7" => Key::Home,
                        b"3" => Key::Delete,
                        b"4" | b"8" => Key::End,
                        b"5" => Key::PageUp,
                        b"6" => Key::PageDown,
                        _ => Key::Other,
                    },
                    _ => Key::Other,
                });
            }
            params.push(byte);
        }
        Ok(Key::Other)
    }

    fn byte(&mut self, timeout: Option<i32>) -> Result<Option<u8>> {
        if let Some(pending) = self.pending.take() {
            return Ok(Some(pending));
        }
        let mut slot = 0u8;
        loop {
            if let Some(timeout) = timeout
                && !input_ready(timeout)?
            {
                return Ok(None);
            }
            match unsafe { libc::read(libc::STDIN_FILENO, (&mut slot as *mut u8).cast(), 1) } {
                0 => return Ok(None),
                1 => return Ok(Some(slot)),
                _ => {
                    let error = io::Error::last_os_error();
                    if error.kind() == io::ErrorKind::Interrupted {
                        continue;
                    }
                    return Err(terminal_error(error));
                }
            }
        }
    }
}

impl Drop for Terminal {
    fn drop(&mut self) {
        // Discard input left over after the wizard so it cannot reach the shell.
        unsafe { libc::tcsetattr(libc::STDIN_FILENO, libc::TCSAFLUSH, &self.saved) };
        let _ = self.draw(LEAVE_SCREEN);
    }
}

fn input_ready(timeout: i32) -> Result<bool> {
    let mut fd = libc::pollfd {
        fd: libc::STDIN_FILENO,
        events: libc::POLLIN,
        revents: 0,
    };
    loop {
        let ready = unsafe { libc::poll(&mut fd, 1, timeout) };
        if ready >= 0 {
            return Ok(ready > 0);
        }
        let error = io::Error::last_os_error();
        if error.kind() != io::ErrorKind::Interrupted {
            return Err(terminal_error(error));
        }
    }
}

fn screen_size() -> (usize, usize) {
    let mut size = MaybeUninit::<libc::winsize>::uninit();
    if unsafe { libc::ioctl(libc::STDOUT_FILENO, libc::TIOCGWINSZ, size.as_mut_ptr()) } == 0 {
        let size = unsafe { size.assume_init() };
        let rows = if size.ws_row == 0 { 24 } else { size.ws_row };
        let columns = if size.ws_col == 0 { 80 } else { size.ws_col };
        return (usize::from(rows), usize::from(columns));
    }
    (24, 80)
}

fn terminal_error(error: io::Error) -> Error {
    Error::io(9, "interactive terminal", error).with_action("Run Hat in an interactive terminal.")
}
