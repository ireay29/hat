use std::{
    collections::BTreeMap,
    fs, io,
    path::{Path, PathBuf},
    process::Command,
};

use tempfile::TempDir;

const FIXTURES: &[(&str, &[u8])] = &[
    (
        "my-hats/docs/hat.yaml",
        include_bytes!("../fixtures/my-hats/docs/hat.yaml"),
    ),
    (
        "my-hats/docs/mcp/internal-docs.yaml",
        include_bytes!("../fixtures/my-hats/docs/mcp/internal-docs.yaml"),
    ),
    (
        "my-hats/editor/hat.yaml",
        include_bytes!("../fixtures/my-hats/editor/hat.yaml"),
    ),
    (
        "my-hats/editor/agents/reviewer.yaml",
        include_bytes!("../fixtures/my-hats/editor/agents/reviewer.yaml"),
    ),
    (
        "my-hats/proofreader/hat.yaml",
        include_bytes!("../fixtures/my-hats/proofreader/hat.yaml"),
    ),
    (
        "my-hats/proofreader/skills/proofread/SKILL.md",
        include_bytes!("../fixtures/my-hats/proofreader/skills/proofread/SKILL.md"),
    ),
    (
        "my-hats/design/hat.yaml",
        include_bytes!("../fixtures/my-hats/design/hat.yaml"),
    ),
    (
        "my-hats/design/instructions/design.md",
        include_bytes!("../fixtures/my-hats/design/instructions/design.md"),
    ),
    (
        "my-hats/marketing/hat.yaml",
        include_bytes!("../fixtures/my-hats/marketing/hat.yaml"),
    ),
    (
        "my-hats/marketing/instructions/brand.md",
        include_bytes!("../fixtures/my-hats/marketing/instructions/brand.md"),
    ),
    (
        "hp-site/CLAUDE.md",
        include_bytes!("../fixtures/hp-site/CLAUDE.md"),
    ),
    (
        "hp-site/AGENTS.md",
        include_bytes!("../fixtures/hp-site/AGENTS.md"),
    ),
];

#[derive(Debug, PartialEq, Eq)]
pub enum Entry {
    Directory,
    File(Vec<u8>),
    Symlink(PathBuf),
}

pub type Snapshot = BTreeMap<PathBuf, Entry>;

pub struct TestProject {
    root: TempDir,
    pub hat_dir: PathBuf,
    pub project_dir: PathBuf,
    pub data_dir: PathBuf,
    pub initial: Snapshot,
}

impl TestProject {
    pub fn new() -> io::Result<Self> {
        let root = tempfile::tempdir()?;
        for (relative, content) in FIXTURES {
            let destination = root.path().join(relative);
            fs::create_dir_all(destination.parent().expect("fixture has a parent"))?;
            fs::write(destination, content)?;
        }
        let data_dir = root.path().join("hat-data");
        fs::create_dir(&data_dir)?;

        let hat_dir = root.path().join("my-hats/marketing");
        let project_dir = root.path().join("hp-site");
        let initial = snapshot(&project_dir)?;
        Ok(Self {
            root,
            hat_dir,
            project_dir,
            data_dir,
            initial,
        })
    }

    pub fn command(&self) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_hat"));
        command
            .current_dir(self.root.path())
            .env("HOME", self.root.path())
            .env("HAT_DATA_DIR", &self.data_dir)
            .env("CODEX_HOME", self.data_dir.join("codex-home"));
        command
    }

    pub fn snapshot(&self) -> io::Result<Snapshot> {
        snapshot(&self.project_dir)
    }
}

fn snapshot(root: &Path) -> io::Result<Snapshot> {
    let mut entries = BTreeMap::new();
    collect(root, Path::new(""), &mut entries)?;
    Ok(entries)
}

fn collect(root: &Path, relative: &Path, entries: &mut Snapshot) -> io::Result<()> {
    for child in fs::read_dir(root.join(relative))? {
        let child = child?;
        let relative = relative.join(child.file_name());
        let file_type = child.file_type()?;
        let entry = if file_type.is_dir() {
            collect(root, &relative, entries)?;
            Entry::Directory
        } else if file_type.is_file() {
            Entry::File(fs::read(child.path())?)
        } else if file_type.is_symlink() {
            Entry::Symlink(fs::read_link(child.path())?)
        } else {
            return Err(io::Error::other(format!("unsupported entry: {relative:?}")));
        };
        entries.insert(relative, entry);
    }
    Ok(())
}
