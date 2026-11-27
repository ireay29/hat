use saphyr_parser::{Event, Parser, Span};
use serde_yaml_ng::Value;

use crate::core::{Error, Result};

pub(super) enum ManifestEdit {
    Append(Vec<u8>),
    Explicit,
    Included,
}

pub(super) fn append_asset(raw: &[u8], kind: &str, path: &str) -> Result<ManifestEdit> {
    let original = std::str::from_utf8(raw).map_err(|e| Error::invalid(e.to_string()))?;
    let mut expected: Value = serde_yaml_ng::from_str(original)
        .map_err(|e| Error::invalid(format!("invalid hat.yaml: {e}")))?;
    let assets = expected
        .get_mut("assets")
        .and_then(Value::as_sequence_mut)
        .ok_or_else(|| Error::invalid("hat.yaml requires an assets list"))?;
    let entry = serde_json::json!({"from":"self","kind":kind,"path":path});
    let value = serde_yaml_ng::to_value(&entry).map_err(|e| Error::invalid(e.to_string()))?;
    if assets
        .iter()
        .any(|a| a.get("from") == value.get("from") && a.get("path") == value.get("path"))
    {
        return if assets.contains(&value) {
            Ok(ManifestEdit::Explicit)
        } else {
            Err(Error::conflict("hat.yaml already selects the import path"))
        };
    }
    for entry in assets.iter().filter(|a| {
        a.get("all").is_some()
            && a.get("from") == value.get("from")
            && a.get("kind") == value.get("kind")
    }) {
        let rule: crate::core::catalog::selection::Rule = serde_yaml_ng::from_value(entry.clone())
            .map_err(|e| Error::invalid(format!("invalid hat.yaml: {e}")))?;
        if rule.includes_import(kind, path) {
            return Ok(ManifestEdit::Included);
        }
    }
    assets.push(value);

    // The parser locates the list in the original text. Only the new item is serialized.
    let source = original.strip_prefix('\u{feff}').unwrap_or(original);
    let (start, end) = assets_span(source)?;
    let end = byte_offset(source, end.start.index());
    let bom_len = original.len() - source.len();
    let before = &source[..end];
    let newline = match before.rfind(['\r', '\n']) {
        Some(i) if before.as_bytes()[i] == b'\r' => "\r",
        Some(i) if before[..i].ends_with('\r') => "\r\n",
        _ => "\n",
    };
    let insertions = if source[end..].starts_with(']') {
        // JSON objects also keep a manifest written in the JSON subset valid.
        flow_insertions(before, newline, &entry.to_string())
    } else {
        let entry = format!(
            "{{ from: self, kind: {kind}, path: {} }}",
            serde_json::to_string(path)?
        );
        block_insertions(source, start, end, newline, &entry)
    };
    for (offset, addition) in insertions {
        let mut edited = original.to_owned();
        edited.insert_str(bom_len + offset, &addition);
        if serde_yaml_ng::from_str::<Value>(&edited).is_ok_and(|doc| doc == expected) {
            return Ok(ManifestEdit::Append(edited.into_bytes()));
        }
    }
    Err(independent_list_required())
}

fn flow_insertions(before: &str, newline: &str, entry: &str) -> Vec<(usize, String)> {
    if let Some((_, indent)) = before.rsplit_once(newline)
        && indent.trim().is_empty()
    {
        let row = format!("{indent}  {entry}");
        let closing_line = before.len() - indent.len();
        // The separator may exist already, follow the last item, or have to
        // start the new row when the last item ends with a comment.
        return vec![
            (closing_line, format!("{row}{newline}")),
            (before.trim_end().len(), format!(",{newline}{row}")),
            (closing_line, format!("{indent}  , {entry}{newline}")),
        ];
    }
    let previous = before.trim_end_matches([' ', '\t']);
    let separator = match previous.as_bytes().last() {
        Some(b'[') => "",
        Some(b',') => " ",
        _ => ", ",
    };
    vec![(previous.len(), format!("{separator}{entry}"))]
}

fn block_insertions(
    source: &str,
    start: Span,
    end: usize,
    newline: &str,
    entry: &str,
) -> Vec<(usize, String)> {
    let before = &source[..end];
    let first = byte_offset(source, start.end.index());
    let indent = if source[first..].starts_with('-') {
        start.end.col()
    } else {
        // An indentless list's opening event may point at the contents of the first item.
        source[..first]
            .rsplit(['\r', '\n'])
            .find_map(|line| {
                let rest = line.trim_start_matches(' ');
                rest.strip_prefix('-')
                    .filter(|tail| tail.is_empty() || tail.starts_with(char::is_whitespace))
                    .map(|_| line.len() - rest.len())
            })
            .unwrap_or(0)
    };
    // Leave indentation of the following key and comments about it in place.
    let boundary = if source[end..].is_empty() {
        end
    } else {
        before.trim_end_matches([' ', '\t']).len()
    };
    let mut insertion = boundary;
    let line_break = if newline == "\r" { '\r' } else { '\n' };
    for line in source[..boundary].split_inclusive(line_break).rev() {
        if !line.trim().is_empty() && !line.trim_start().starts_with('#') {
            break;
        }
        insertion -= line.len();
    }
    let mut positions = vec![insertion];
    // A comment-looking line may be part of a block scalar in the last item.
    if boundary != insertion {
        positions.push(boundary);
    }
    positions
        .into_iter()
        .map(|offset| {
            let prefix = if source[..offset].ends_with(['\r', '\n']) {
                ""
            } else {
                newline
            };
            let suffix = if offset == source.len() && !source.ends_with(['\r', '\n']) {
                ""
            } else {
                newline
            };
            (offset, format!("{prefix}{:indent$}- {entry}{suffix}", ""))
        })
        .collect()
}

fn byte_offset(text: &str, char_index: usize) -> usize {
    text.char_indices()
        .nth(char_index)
        .map_or(text.len(), |(offset, _)| offset)
}

fn independent_list_required() -> Error {
    Error::invalid("cannot append to assets without changing other YAML values").with_action(
        "Make the top-level assets list independent of any shared YAML alias and retry.",
    )
}

fn assets_span(source: &str) -> Result<(Span, Span)> {
    let mut depth = 0;
    let mut expecting_key = true;
    let mut assets_key = false;
    let mut list = None;
    let mut key_anchors = std::collections::BTreeSet::new();
    for parsed in Parser::new_from_str(source) {
        let (event, span) =
            parsed.map_err(|e| Error::invalid(format!("cannot locate assets in hat.yaml: {e}")))?;
        match event {
            Event::MappingEnd | Event::SequenceEnd => {
                depth -= 1;
                if depth == 1
                    && let Some(start) = list
                {
                    return Ok((start, span));
                }
                continue;
            }
            Event::MappingStart(..)
            | Event::SequenceStart(..)
            | Event::Scalar(..)
            | Event::Alias(_) => {}
            _ => continue,
        }
        if let Event::Scalar(s, _, id, _) = &event
            && *id != 0
            && s == "assets"
        {
            key_anchors.insert(*id);
        }
        if depth == 1 {
            if expecting_key {
                assets_key = match &event {
                    Event::Scalar(s, ..) => s == "assets",
                    Event::Alias(id) => key_anchors.contains(id),
                    _ => false,
                };
            } else if assets_key {
                if !matches!(event, Event::SequenceStart(..)) {
                    return Err(independent_list_required());
                }
                list = Some(span);
            }
            expecting_key = !expecting_key;
        }
        if matches!(event, Event::MappingStart(..) | Event::SequenceStart(..)) {
            depth += 1;
        }
    }
    Err(Error::invalid(
        "cannot locate the top-level assets list in hat.yaml",
    ))
}
