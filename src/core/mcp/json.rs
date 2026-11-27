// Only splice the member being changed. Re-serializing a user's other values
// could change their formatting, order, or even the precision of a number.
use super::{Error, Result};
use serde_json::{Deserializer, value::RawValue};
use std::{collections::BTreeSet, ops::Range};

struct Member {
    key: String,
    start: usize,
    value: Range<usize>,
}

fn members(text: &str) -> Result<Vec<Member>> {
    let invalid = || Error::conflict("expected a valid JSON object with unique member names");
    let skip = |i: usize| {
        i + text[i..].len() - text[i..].trim_start_matches([' ', '\t', '\r', '\n']).len()
    };
    let mut i = skip(0);
    if text.as_bytes().get(i) != Some(&b'{') {
        return Err(invalid());
    }
    i = skip(i + 1);
    let mut result = Vec::new();
    let mut seen = BTreeSet::new();
    while text.as_bytes().get(i) != Some(&b'}') {
        let start = i;
        let mut keys = Deserializer::from_str(&text[i..]).into_iter::<String>();
        let key = keys.next().and_then(|r| r.ok()).ok_or_else(invalid)?;
        if !seen.insert(key.clone()) {
            return Err(invalid());
        }
        i = skip(i + keys.byte_offset());
        if text.as_bytes().get(i) != Some(&b':') {
            return Err(invalid());
        }
        i = skip(i + 1);
        let mut values = Deserializer::from_str(&text[i..]).into_iter::<&RawValue>();
        values.next().and_then(|r| r.ok()).ok_or_else(invalid)?;
        let end = i + values.byte_offset();
        result.push(Member {
            key,
            start,
            value: i..end,
        });
        i = skip(end);
        if text.as_bytes().get(i) == Some(&b'}') {
            break;
        }
        if text.as_bytes().get(i) != Some(&b',') {
            return Err(invalid());
        }
        i = skip(i + 1);
        if text.as_bytes().get(i) == Some(&b'}') {
            return Err(invalid());
        }
    }
    if skip(i + 1) != text.len() {
        return Err(invalid());
    }
    Ok(result)
}

pub(super) fn get<'a>(text: &'a str, key: &str) -> Result<Option<&'a str>> {
    Ok(members(text)?
        .into_iter()
        .find(|m| m.key == key)
        .map(|m| &text[m.value]))
}

pub(super) fn set(text: &mut String, key: &str, value: Option<&str>) -> Result<()> {
    let entries = members(text)?;
    if let Some((index, member)) = entries.iter().enumerate().find(|(_, m)| m.key == key) {
        if let Some(new) = value {
            text.replace_range(member.value.clone(), new);
        } else {
            let range = if index > 0 {
                entries[index - 1].value.end..member.value.end
            } else if entries.len() > 1 {
                member.start..entries[1].start
            } else {
                member.start..member.value.end
            };
            text.replace_range(range, "");
        }
    } else if let Some(new) = value {
        let (at, comma) = entries
            .last()
            .map(|m| (m.value.end, ","))
            .unwrap_or_else(|| (text.find('{').unwrap() + 1, ""));
        text.insert_str(
            at,
            &format!("{comma}{}: {new}", serde_json::to_string(key)?),
        );
    }
    Ok(())
}

pub(super) fn empty(text: &str) -> Result<bool> {
    Ok(members(text)?.is_empty())
}
