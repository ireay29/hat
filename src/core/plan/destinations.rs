use std::{
    collections::{BTreeMap, btree_map::Entry},
    path::Path,
};

use super::Issue;

struct Destination<'a> {
    spelling: &'a str,
    file: &'a str,
}

pub(super) fn conflicts<'a>(
    files: impl IntoIterator<Item = &'a str>,
    filename_key: impl Fn(&str) -> String,
    same_existing_parent: impl Fn(&str, &str) -> bool,
) -> Vec<Issue> {
    let mut names = BTreeMap::<_, Destination<'_>>::new();
    let mut issues = Vec::new();
    for file in files {
        for path in Path::new(file)
            .ancestors()
            .filter(|path| !path.as_os_str().is_empty())
        {
            let spelling = path.to_str().expect("ancestor of a UTF-8 path");
            match names.entry(filename_key(spelling)) {
                Entry::Vacant(slot) => {
                    slot.insert(Destination { spelling, file });
                }
                // Outputs may share a directory spelled the same way, or one
                // already known to exist under both spellings. Two separately
                // planned directories cannot both be created at the same path.
                Entry::Occupied(slot)
                    if spelling != file
                        && slot.get().spelling != slot.get().file
                        && (spelling == slot.get().spelling
                            || same_existing_parent(spelling, slot.get().spelling)) => {}
                Entry::Occupied(slot) => {
                    issues.push(Issue {
                        path: spelling.to_owned(),
                        code: 3,
                        reason: format!(
                            "planned outputs {:?} and {file:?} use the same destination",
                            slot.get().file,
                        ),
                    });
                    break;
                }
            }
        }
    }
    issues
}

#[cfg(test)]
mod tests {
    use super::conflicts;

    fn no_existing_parent(_: &str, _: &str) -> bool {
        false
    }

    #[test]
    fn skill_files_that_differ_only_by_case_conflict_on_an_insensitive_volume() {
        let files = [
            ".agents/skills/review/SKILL.md",
            ".agents/skills/review/Reference.md",
            ".agents/skills/review/reference.md",
        ];
        let issues = conflicts(files, str::to_lowercase, no_existing_parent);
        assert_eq!(issues.len(), 1);
        assert_eq!(issues[0].path, files[2]);
        assert_eq!(issues[0].code, 3);
        assert!(issues[0].reason.contains(files[1]));
        assert!(issues[0].reason.contains(files[2]));
        assert!(conflicts(files, str::to_owned, no_existing_parent).is_empty());
    }

    #[test]
    fn a_skill_file_and_an_aliased_parent_directory_conflict_in_either_order() {
        let file = ".claude/skills/review/data";
        let nested = ".claude/skills/review/Data/notes.md";
        for files in [[file, nested], [nested, file]] {
            let issues = conflicts(files, str::to_lowercase, no_existing_parent);
            assert_eq!(issues.len(), 1);
            assert_eq!(issues[0].path.to_lowercase(), file);
            assert!(issues[0].reason.contains(file));
            assert!(issues[0].reason.contains(nested));
        }
    }

    #[test]
    fn shared_directory_spelling_can_recur_but_distinct_spellings_conflict() {
        let first = ".agents/skills/review/Info/one.md";
        let second = ".agents/skills/review/Info/two.md";
        let alias = ".agents/skills/review/info/three.md";
        assert!(conflicts([first, second], str::to_lowercase, no_existing_parent).is_empty());
        assert_eq!(
            conflicts([first, alias], str::to_lowercase, no_existing_parent).len(),
            1
        );
        assert_eq!(
            conflicts([first, first], str::to_owned, no_existing_parent).len(),
            1
        );
        assert!(
            conflicts([first, alias], str::to_lowercase, |a, b| {
                a.ends_with("/info") && b.ends_with("/Info")
            })
            .is_empty()
        );
    }
}
