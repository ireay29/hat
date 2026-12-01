/// The frontmatter starts on the first line and ends at the next delimiter.
pub(super) fn frontmatter(text: &str) -> Result<Option<&str>, ()> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let Some((first, rest)) = text.split_once('\n') else {
        return if text == "---" { Err(()) } else { Ok(None) };
    };
    if first.trim_end_matches('\r') != "---" {
        return Ok(None);
    }
    let mut offset = 0;
    for line in rest.split_inclusive('\n') {
        if line.trim_end_matches(['\n', '\r']) == "---" {
            return Ok(Some(&rest[..offset]));
        }
        offset += line.len();
    }
    Err(())
}

pub(super) fn has_paths(text: &str) -> bool {
    let Ok(Some(header)) = frontmatter(text) else {
        return false;
    };
    match yaml_serde::from_str::<yaml_serde::Value>(header) {
        Ok(yaml) => yaml.get("paths").is_some(),
        Err(_) => header.lines().any(|line| line.starts_with("paths:")),
    }
}
