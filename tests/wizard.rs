use std::{
    fs::{self, File},
    io::{self, Read, Write},
    mem::MaybeUninit,
    os::fd::{AsRawFd, FromRawFd},
    path::PathBuf,
    process::{Child, Command, Output, Stdio},
    time::{Duration, Instant},
};

use serde_json::Value;

const UP: &str = "\x1b[A";
const DOWN: &str = "\x1b[B";
const PAGE_UP: &str = "\x1b[5~";
const PAGE_DOWN: &str = "\x1b[6~";
const ESC: &str = "\x1b";
const INTERRUPT: &str = "\x03";
const MENU: &str = "What would you like to do?";
const ASK_NAME: &str = "Name your hat";
const SOURCE: &str = "Path to a Markdown file or Skill folder";
const TARGET: &str = "Which hat should receive this?";
const APPS: &str = "Which apps should use this hat?";
const REVIEW: &str = "Review changes before applying";

struct Fixture {
    root: tempfile::TempDir,
    project: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let project = root.path().join("project");
        for directory in [
            &project,
            &root.path().join("home"),
            &root.path().join("data"),
        ] {
            fs::create_dir(directory).unwrap();
        }
        Self { root, project }
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_hat"));
        command
            .args(args)
            .current_dir(&self.project)
            .env("HOME", self.root.path().join("home"))
            .env("CODEX_HOME", self.root.path().join("codex"))
            .env("HAT_DATA_DIR", self.root.path().join("data"))
            .env("TERM", "xterm-256color");
        command
    }

    fn wizard(&self, args: &[&str]) -> Session {
        Session::start(self.command(args), true, true)
    }

    fn run(&self, args: &[&str]) -> Value {
        result(self.command(args).arg("--json").output().unwrap(), 0)
    }

    fn register(&self, id: &str, version: &str, runtimes: &str, text: &str) -> PathBuf {
        let source = self
            .root
            .path()
            .join(format!("{}-{version}", id.replace('/', "+")));
        fs::create_dir_all(source.join("instructions")).unwrap();
        fs::write(source.join("instructions/main.md"), text).unwrap();
        fs::write(source.join("hat.yaml"), format!(
            "schema_version: 1\nid: {id}\nversion: {version}\nruntimes: [{runtimes}]\nassets:\n  - {{from: self, kind: instructions, path: instructions/main.md}}\n"
        )).unwrap();
        self.run(&["install", source.to_str().unwrap()]);
        source
    }

    fn draft(&self, name: &str) -> PathBuf {
        self.root.path().join("home/.hat/my-hats").join(name)
    }

    fn start_import(&self) -> Session {
        let mut session = self.wizard(&[]);
        session.expect(MENU);
        session.send(DOWN);
        session.expect("🎩 Import instructions or Skills into a hat");
        session.send("\r");
        session.expect(SOURCE);
        session
    }

    fn start_use(&self) -> Session {
        let mut session = self.wizard(&[]);
        session.expect(MENU);
        session.send(DOWN);
        session.expect("🎩 Import instructions or Skills into a hat");
        session.send(DOWN);
        session.expect("🎩 Use a hat in this project");
        session.send("\r");
        session.expect("Choose a hat to use");
        session
    }

    fn assert_unapplied(&self) {
        assert!(self.run(&["status"])["selection"].is_null());
        assert!(!self.project.join("AGENTS.override.md").exists());
        assert!(!self.project.join(".claude/rules/hat.md").exists());
    }
}

fn result(output: Output, code: i32) -> Value {
    assert_eq!(output.status.code(), Some(code), "{output:?}");
    let envelope: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(envelope["schema_version"], 1);
    envelope["result"].clone()
}

struct Session {
    child: Child,
    master: File,
    slave: File,
    saved: libc::termios,
    transcript: Vec<u8>,
    mark: usize,
    interactive: bool,
}

impl Session {
    fn start(mut command: Command, tty_in: bool, tty_out: bool) -> Self {
        let mut master = -1;
        let mut slave = -1;
        let mut size = libc::winsize {
            ws_row: 32,
            ws_col: 100,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        let status = unsafe {
            libc::openpty(
                &mut master,
                &mut slave,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                &mut size,
            )
        };
        assert_eq!(status, 0, "{}", io::Error::last_os_error());
        // The parent retains the slave to verify the restored modes after exit.
        let master = unsafe { File::from_raw_fd(master) };
        let slave = unsafe { File::from_raw_fd(slave) };
        for file in [&master, &slave] {
            assert_eq!(
                unsafe { libc::fcntl(file.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC) },
                0
            );
        }
        let saved = termios(&slave);
        if tty_in {
            command.stdin(slave.try_clone().unwrap());
        } else {
            command.stdin(Stdio::null());
        }
        if tty_out {
            command.stdout(slave.try_clone().unwrap());
        } else {
            command.stdout(Stdio::piped());
        }
        let child = command.stderr(slave.try_clone().unwrap()).spawn().unwrap();
        Self {
            child,
            master,
            slave,
            saved,
            transcript: Vec::new(),
            mark: 0,
            interactive: tty_in && tty_out,
        }
    }

    fn send(&mut self, keys: &str) {
        self.mark = self.transcript.len();
        self.master.write_all(keys.as_bytes()).unwrap();
    }

    fn resize(&self, rows: u16, columns: u16) {
        let size = libc::winsize {
            ws_row: rows,
            ws_col: columns,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        assert_eq!(
            unsafe { libc::ioctl(self.slave.as_raw_fd(), libc::TIOCSWINSZ, &size) },
            0
        );
    }

    fn read(&mut self, timeout: i32) -> bool {
        let mut fd = libc::pollfd {
            fd: self.master.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        let ready = unsafe { libc::poll(&mut fd, 1, timeout) };
        if ready <= 0 {
            return false;
        }
        let mut buffer = [0; 8192];
        let size = self.master.read(&mut buffer).unwrap();
        self.transcript.extend_from_slice(&buffer[..size]);
        size != 0
    }

    fn recent(&self) -> String {
        String::from_utf8_lossy(&self.transcript[self.mark..]).into_owned()
    }

    fn expect(&mut self, token: &str) {
        let deadline = Instant::now() + Duration::from_secs(8);
        while !self.recent().contains(token) {
            assert!(
                Instant::now() < deadline,
                "missing terminal text {token:?}; transcript:\n{}",
                String::from_utf8_lossy(&self.transcript)
            );
            self.read(50);
        }
    }

    fn finish(mut self, code: i32, raw_was_used: bool) -> String {
        let start = Instant::now();
        let status = loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                break status;
            }
            assert!(
                start.elapsed() < Duration::from_secs(8),
                "terminal command did not exit"
            );
            self.read(50);
        };
        while self.read(0) {}
        if let Some(mut pipe) = self.child.stdout.take() {
            pipe.read_to_end(&mut self.transcript).unwrap();
        }
        let current = termios(&self.slave);
        assert_eq!(current.c_iflag, self.saved.c_iflag);
        assert_eq!(current.c_oflag, self.saved.c_oflag);
        assert_eq!(current.c_cflag, self.saved.c_cflag);
        assert_eq!(current.c_lflag, self.saved.c_lflag);
        assert_eq!(current.c_cc, self.saved.c_cc);
        let output = String::from_utf8_lossy(&self.transcript).into_owned();
        assert_eq!(status.code(), Some(code), "{output}");
        if raw_was_used {
            assert!(self.interactive && output.contains("\x1b[?1049h"));
            assert!(output.contains("\x1b[?25h\x1b[?1049l"), "{output}");
        } else {
            assert!(!output.contains('\x1b'), "{output}");
        }
        output
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn termios(file: &File) -> libc::termios {
    let mut value = MaybeUninit::uninit();
    assert_eq!(
        unsafe { libc::tcgetattr(file.as_raw_fd(), value.as_mut_ptr()) },
        0
    );
    unsafe { value.assume_init() }
}

#[test]
fn entry_respects_redirection_and_always_restores_terminal_modes() {
    let fixture = Fixture::new();
    let output = fixture.command(&[]).stdin(Stdio::null()).output().unwrap();
    assert!(output.status.success());
    assert!(String::from_utf8_lossy(&output.stdout).contains("Usage: hat"));
    assert!(!output.stdout.contains(&0x1b));
    for (input, output) in [(false, true), (true, false)] {
        let text = Session::start(fixture.command(&[]), input, output).finish(0, false);
        assert!(text.contains("Usage: hat"));
    }
    for args in [&["--help"][..], &["create", "--help"][..]] {
        assert!(fixture.wizard(args).finish(0, false).contains("Usage: hat"));
    }
    let mut session = fixture.wizard(&[]);
    session.expect("🎩 Create a new hat");
    session.expect("\x1b[2mUse a hat in this project   (no hats installed yet)\x1b[0m");
    assert_eq!(
        termios(&session.slave).c_lflag & (libc::ICANON | libc::ECHO),
        0
    );
    session.send(DOWN);
    session.expect("🎩 Import instructions or Skills into a hat");
    session.send(DOWN);
    session.expect("🎩 Import instructions or Skills into a hat");
    session.send(ESC);
    session.finish(0, true);

    let mut session = fixture.wizard(&[]);
    session.expect(MENU);
    session.send("\r");
    session.expect(ASK_NAME);
    session.send(ESC);
    session.expect(MENU);
    session.send(INTERRUPT);
    session.finish(0, true);
    assert!(!fixture.draft("review").exists());
    assert!(
        fixture.run(&["list"])["hats"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    fixture.assert_unapplied();
}

#[test]
fn three_create_entry_points_generate_the_same_draft() {
    let mut drafts = Vec::new();
    for entry in ["menu", "prompt", "command"] {
        let fixture = Fixture::new();
        if entry == "command" {
            let output = fixture.wizard(&["create", "review"]).finish(0, false);
            assert!(!output.contains(ASK_NAME));
        } else {
            let mut session = if entry == "menu" {
                fixture.wizard(&[])
            } else {
                fixture.wizard(&["create"])
            };
            if entry == "menu" {
                session.expect(MENU);
                session.send("\r");
            }
            session.expect(ASK_NAME);
            session.send("review\r");
            assert!(session.finish(0, true).contains("Created local/review"));
        }
        let draft = fixture.draft("review");
        drafts.push((
            fs::read(draft.join("hat.yaml")).unwrap(),
            fs::read(draft.join("instructions/main.md")).unwrap(),
        ));
        assert!(
            fixture.run(&["list"])["hats"]
                .as_array()
                .unwrap()
                .is_empty()
        );
        fixture.assert_unapplied();
    }
    assert!(drafts.windows(2).all(|pair| pair[0] == pair[1]));
}

#[test]
fn standard_create_preserves_an_existing_draft_with_the_same_id_in_a_different_folder() {
    let fixture = Fixture::new();
    let side = fixture.draft("side");
    fixture.run(&["create", "review", "--dir", side.to_str().unwrap()]);
    let manifest = fs::read(side.join("hat.yaml")).unwrap();
    fs::write(side.join("instructions/main.md"), "Original instructions").unwrap();

    let mut menu = fixture.wizard(&[]);
    menu.expect(MENU);
    menu.send("\r");
    menu.expect(ASK_NAME);
    menu.send("review\r");
    assert!(menu.finish(3, true).contains("local/review"));

    let mut prompt = fixture.wizard(&["create"]);
    prompt.expect(ASK_NAME);
    prompt.send("local/review\r");
    assert!(prompt.finish(3, true).contains("local/review"));
    let conflict = result(
        fixture
            .command(&["create", "review", "--json"])
            .output()
            .unwrap(),
        3,
    );
    let message = conflict["message"].as_str().unwrap();
    assert!(
        message.contains("local/review") && message.contains("my-hats/side"),
        "{message}"
    );
    assert!(!fixture.draft("review").exists());
    assert_eq!(fs::read(side.join("hat.yaml")).unwrap(), manifest);
    assert_eq!(
        fs::read_to_string(side.join("instructions/main.md")).unwrap(),
        "Original instructions"
    );

    fs::write(fixture.project.join("notes.md"), "More instructions").unwrap();
    let mut import = fixture.start_import();
    import.send("notes.md\r");
    import.expect("🎩 local/review");
    import.send("\r");
    import.expect("🎩 Finish");
    import.send("\r");
    import.finish(0, true);
    assert!(side.join("instructions/notes.md").is_file());
    assert_eq!(fixture.run(&["release", "review"])["id"], "local/review");

    fixture.run(&["create", "team/review"]);
    assert!(fixture.draft("review").join("hat.yaml").is_file());
}

#[test]
fn create_keeps_argument_errors_and_cancellation_behavior() {
    let fixture = Fixture::new();
    for key in [ESC, INTERRUPT] {
        let mut session = fixture.wizard(&["create"]);
        session.expect(ASK_NAME);
        session.send("review");
        session.expect("> review");
        session.send(key);
        session.finish(0, true);
        assert!(!fixture.draft("review").exists());
    }
    let mut invalid = fixture.wizard(&["create"]);
    invalid.expect(ASK_NAME);
    invalid.send("../invalid\r");
    assert!(
        invalid
            .finish(2, true)
            .contains("hat ID must be namespace/name")
    );

    let missing = fixture
        .command(&["create"])
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert_eq!(missing.status.code(), Some(2));
    assert!(missing.stdout.is_empty());
    assert_eq!(
        result(fixture.command(&["create", "--json"]).output().unwrap(), 2)["message"],
        "create requires a hat name"
    );
    assert!(
        fixture
            .wizard(&["create", "--json"])
            .finish(2, false)
            .contains("\"schema_version\":1")
    );
    fixture
        .wizard(&["create", "--kind", "closet"])
        .finish(0, false);
    fixture.wizard(&["create", "review"]).finish(0, false);
    let mut duplicate = fixture.wizard(&["create"]);
    duplicate.expect(ASK_NAME);
    duplicate.send("review\r");
    assert!(duplicate.finish(3, true).contains("already exists"));
}

#[test]
fn tab_completion_keeps_the_input_until_enter_and_resolves_from_the_startup_directory() {
    let fixture = Fixture::new();
    let project = &fixture.project;
    fs::write(project.join("DESIGN.md"), "Project design").unwrap();
    fs::write(project.join("DESIGN-system.md"), "Project design system").unwrap();
    fs::write(fixture.root.path().join("DESIGN.md"), "Parent design").unwrap();
    fs::write(project.join("plain.txt"), "Not Markdown").unwrap();
    let mut session = fixture.start_import();
    session.send("\t");
    session.expect("Path completions");
    session.expect("DESIGN-system.md");
    session.send(ESC);
    session.expect(SOURCE);
    session.send("missing\t");
    session.expect("No matching files or folders.");
    session.expect("> missing");
    session.send("\r");
    session.expect("No such file or directory");
    session.send(&"\x7f".repeat(7));
    session.expect("> \x1b7");
    session.send("plain.txt\r");
    session.expect("expected a Markdown file or a Skill directory");
    session.send(&"\x7f".repeat(9));
    session.expect("> \x1b7");
    session.send("./DES\t");
    session.expect("Path completions");
    session.send(DOWN);
    session.expect("🎩 ./DESIGN.md");
    session.send(ESC);
    session.expect("> ./DES\x1b7");
    assert!(!fixture.draft("review").exists());
    session.send("\t");
    session.expect("Path completions");
    session.send(DOWN);
    session.expect("🎩 ./DESIGN.md");
    session.send("\r");
    session.expect("> ./DESIGN.md\x1b7");
    assert!(!fixture.draft("review").exists());
    session.send("\r");
    session.expect(ASK_NAME);
    session.send("review\r");
    session.expect("Imported instructions/DESIGN.md into local/review");
    session.expect("🎩 Finish");
    session.send("\r");
    session.finish(0, true);
    assert_eq!(
        fs::read_to_string(fixture.draft("review").join("instructions/DESIGN.md")).unwrap(),
        "Project design"
    );

    let mut session = fixture.start_import();
    session.send("../DES\t");
    session.expect("> ../DESIGN.md\x1b7");
    session.send("\r");
    session.expect(TARGET);
    session.send(DOWN);
    session.expect("🎩 Create a new hat…");
    session.send("\r");
    session.expect(ASK_NAME);
    session.send("parent\r");
    session.expect("🎩 Finish");
    session.send("\r");
    session.finish(0, true);
    assert_eq!(
        fs::read_to_string(fixture.draft("parent").join("instructions/DESIGN.md")).unwrap(),
        "Parent design"
    );
}

#[test]
fn paging_path_candidates_updates_the_marked_choice() {
    let fixture = Fixture::new();
    for i in 0..12 {
        fs::write(fixture.project.join(format!("{i:02}.md")), "Notes").unwrap();
    }

    let mut session = fixture.start_import();
    session.resize(11, 100);
    session.send("\t");
    session.expect("🎩 00.md");
    session.expect("PgUp/PgDn scroll");
    session.send(PAGE_DOWN);
    session.expect("PgUp/PgDn scroll");
    assert!(
        session.recent().contains("🎩 05.md"),
        "{}",
        session.recent()
    );
    session.send(PAGE_UP);
    session.expect("🎩 00.md");
    session.expect("PgUp/PgDn scroll");
    session.send(PAGE_DOWN);
    session.expect("🎩 05.md");
    session.send("\r");
    session.expect("> 05.md\x1b7");
    session.send(INTERRUPT);
    session.finish(0, true);
}

#[test]
fn narrow_completion_menu_keeps_the_confirmed_file_on_screen() {
    let fixture = Fixture::new();
    let names: Vec<_> = (0..8)
        .map(|i| format!("{i:02}-設計チームの onboarding notes 👩‍💻 for the next release.md"))
        .collect();
    for name in &names {
        fs::write(fixture.project.join(name), "Notes").unwrap();
    }
    let mut session = fixture.start_import();
    session.send("\t");
    session.expect("🎩 00-設計");
    session.mark = session.transcript.len();
    session.resize(12, 40);
    for (key, index) in [("", 0), (PAGE_DOWN, 3), (UP, 2)] {
        if !key.is_empty() {
            session.send(key);
        }
        session.expect("PgUp/PgDn");
        let output = session.recent();
        let frame = output.rsplit_once("\x1b[2J").unwrap().1;
        assert!(frame.starts_with("\x1b[?7l"), "{frame}");
        assert!(!frame.contains('\n'), "{frame}");
        let rows: Vec<usize> = frame
            .split("\x1b[")
            .filter_map(|part| {
                part.split_once(";1H")
                    .map(|(number, _)| number.parse().unwrap())
            })
            .collect();
        assert!(rows.windows(2).all(|pair| pair[0] < pair[1]));
        assert!(matches!(rows.last(), Some(1..=12)), "{frame}");
        assert!(frame.contains(&format!("🎩 {index:02}-設計")), "{frame}");
    }
    session.send("\r");
    session.expect(&format!("> {}\x1b7", names[2]));
    session.send(INTERRUPT);
    session.finish(0, true);
}

#[test]
fn resizing_and_immediately_paging_uses_the_new_page_size() {
    let fixture = Fixture::new();
    for i in 0..15 {
        fs::write(fixture.project.join(format!("{i:02}.md")), "Notes").unwrap();
    }
    let mut session = fixture.start_import();
    session.resize(11, 100);
    session.send("\t");
    session.expect("🎩 00.md");
    session.resize(12, 100);
    session.send(PAGE_DOWN);
    session.expect("🎩 06.md");
    session.send("\r");
    session.expect("> 06.md\x1b7");
    session.send(INTERRUPT);
    session.finish(0, true);
}

#[test]
fn completion_rows_fit_terminals_that_expand_emoji_or_use_wide_symbols() {
    for (symbol, cells) in [("👩‍💻", 10), ("①②③", 6)] {
        let fixture = Fixture::new();
        let name = format!("00-{symbol}{}.md", "x".repeat(27));
        for candidate in [&name[..], "01-other.md"] {
            fs::write(fixture.project.join(candidate), "Notes").unwrap();
        }
        let mut session = fixture.start_import();
        session.resize(12, 40);
        session.send("\t");
        session.expect("01-other.md");
        let output = session.recent();
        let (_, label) = output.split_once("🎩 ").unwrap();
        let (first_row, rest) = label.split_once("\x1b[").unwrap();
        let (_, second_row) = rest.split_once(";1H     ").unwrap();
        let (continuation, _) = second_row.split_once("\x1b[").unwrap();
        assert_eq!(format!("{first_row}{continuation}"), name);
        // Five marker cells plus ASCII and the cells used by this emulator.
        assert!(5 + first_row.replace(symbol, "").len() + cells <= 40);
        session.send("\r");
        session.expect(&format!("> {name}\x1b7"));
        session.send(INTERRUPT);
        session.finish(0, true);
    }
}

#[test]
fn import_choices_require_a_working_copy_or_a_restorable_registration() {
    let fixture = Fixture::new();
    fs::write(fixture.project.join("DESIGN.md"), "Notes").unwrap();
    fixture.register("local/old", "1.0.0", "codex", "Old instructions");
    fixture.run(&["deprecate", "local/old@1.0.0"]);

    let mut session = fixture.start_import();
    session.send("DESIGN.md\r");
    session.expect(ASK_NAME);
    assert!(!fixture.draft("old").exists());
    session.send(INTERRUPT);
    session.finish(0, true);

    fixture.run(&["create", "old"]);
    fixture.register("team/review", "1.0.0", "codex", "Active instructions");
    fixture.register("team/review", "2.0.0", "codex", "Retired instructions");
    fixture.run(&["deprecate", "team/review@2.0.0"]);
    let mut session = fixture.start_import();
    session.send("DESIGN.md\r");
    session.expect("🎩 local/old");
    session.expect("team/review");
    assert!(!fixture.draft("review").exists());
    session.send(DOWN);
    session.expect("🎩 team/review");
    session.send("\r");
    session.expect("🎩 Finish");
    session.send("\r");
    session.finish(0, true);
    assert_eq!(
        fs::read_to_string(fixture.draft("review").join("instructions/main.md")).unwrap(),
        "Active instructions"
    );
}

#[test]
fn import_choices_skip_legacy_hats_whose_instruction_files_cannot_be_restored() {
    let fixture = Fixture::new();
    let source = fixture.register("local/legacy", "1.0.0", "codex", "First");
    let manifest = source.join("hat.yaml");
    let yaml = fs::read_to_string(&manifest)
        .unwrap()
        .replace("1.0.0", "1.1.0");
    fs::write(
        &manifest,
        format!("{yaml}  - {{from: self, kind: instructions, path: instructions/second.md}}\n"),
    )
    .unwrap();
    fs::write(source.join("instructions/second.md"), "Second").unwrap();
    fixture.run(&["install", source.to_str().unwrap()]);
    fixture.register("local/single", "1.0.0", "codex", "Single");
    rusqlite::Connection::open(fixture.root.path().join("data/hat.sqlite3"))
        .unwrap()
        .execute("DROP TABLE working_files", [])
        .unwrap();

    fs::write(fixture.project.join("extra.md"), "Notes").unwrap();
    let mut session = fixture.start_import();
    session.send("extra.md\r");
    session.expect("🎩 local/single");
    session.expect("Create a new hat…");
    assert!(!session.recent().contains("local/legacy"));
    assert!(!fixture.draft("single").exists());
    session.send(INTERRUPT);
    session.finish(0, true);
}

#[test]
fn import_hides_hats_with_occupied_restore_paths_or_an_unreadable_draft() {
    let fixture = Fixture::new();
    fs::write(fixture.project.join("extra.md"), "Notes").unwrap();
    fixture.register("aa/review", "1.0.0", "codex", "Review");
    fixture.run(&["create", "bb/review"]);
    fixture.run(&[
        "create",
        "spare",
        "--dir",
        fixture.draft("aa+review").to_str().unwrap(),
    ]);
    fixture.register("local/broken", "1.0.0", "codex", "Broken draft");
    fixture.run(&["create", "broken"]);
    let manifest = fixture.draft("broken").join("hat.yaml");
    fs::write(&manifest, "id: [").unwrap();

    let mut session = fixture.start_import();
    session.send("extra.md\r");
    session.expect("Create a new hat…");
    let menu = session.recent();
    assert!(menu.contains("bb/review") && menu.contains("local/spare"));
    assert!(!menu.contains("aa/review") && !menu.contains("local/broken"));
    session.send(INTERRUPT);
    session.finish(0, true);
    assert_eq!(fs::read_to_string(manifest).unwrap(), "id: [");
}

#[test]
fn backing_out_of_add_another_requires_choosing_the_next_destination() {
    let fixture = Fixture::new();
    for name in ["alpha", "beta"] {
        fixture.run(&["create", name]);
    }
    for name in ["A.md", "B.md", "C.md"] {
        fs::write(fixture.project.join(name), name).unwrap();
    }
    let mut session = fixture.start_import();
    session.send("A.md\r");
    session.expect("🎩 local/alpha");
    session.send("\r");
    session.expect("🎩 Finish");
    session.send(&format!("{DOWN}\r"));
    session.expect("Path to another");
    session.send("C.md\r");
    session.expect("Imported instructions/C.md");
    session.send(ESC);
    session.expect("Path to another");
    session.send(ESC);
    session.expect("Imported instructions/A.md");
    session.send(ESC);
    session.expect(TARGET);
    session.send(ESC);
    session.expect(SOURCE);
    session.send("\x7f\x7f\x7f\x7fB.md\r");
    session.expect(TARGET);
    assert!(!fixture.draft("alpha").join("instructions/B.md").exists());
    session.send(&format!("{DOWN}\r"));
    session.expect("Imported instructions/B.md into local/beta");
    session.send("\r");
    session.finish(0, true);
    assert!(fixture.draft("alpha").join("instructions/C.md").exists());
    assert!(fixture.draft("beta").join("instructions/B.md").exists());
}

#[test]
fn create_during_import_reprompts_when_the_id_already_exists() {
    let fixture = Fixture::new();
    fixture.run(&[
        "create",
        "review",
        "--dir",
        fixture.draft("side").to_str().unwrap(),
    ]);
    fixture.register("local/registered", "1.0.0", "codex", "Saved");
    fs::write(fixture.project.join("extra.md"), "Notes").unwrap();
    let mut session = fixture.start_import();
    session.send("extra.md\r");
    session.expect("Create a new hat…");
    session.send(&format!("{DOWN}{DOWN}\r"));
    session.expect(ASK_NAME);
    for id in ["review", "registered"] {
        session.send(&format!("{id}\r"));
        session.expect(&format!("local/{id} already exists"));
        assert!(!fixture.draft(id).exists());
    }
    session.send("fresh\r");
    session.expect("Imported instructions/extra.md into local/fresh");
    session.send("\r");
    session.finish(0, true);
    assert!(
        fixture
            .draft("fresh")
            .join("instructions/extra.md")
            .is_file()
    );
    assert!(!fixture.draft("side").join("instructions/extra.md").exists());
}

#[test]
fn import_reuses_the_selected_hat_and_preserves_successful_copies() {
    let fixture = Fixture::new();
    let registered = fixture.register(
        "local/review",
        "1.0.0",
        "claude-code, codex",
        "Released instructions",
    );
    fixture.run(&[
        "create",
        "studio/review",
        "--dir",
        fixture.draft("studio+review").to_str().unwrap(),
    ]);
    let shadow = fixture.project.join("local/review");
    fs::create_dir_all(&shadow).unwrap();
    fs::write(fixture.project.join("DESIGN.md"), "Design from the project").unwrap();
    let skill = fixture.project.join(".claude/skills/日本語 skill");
    fs::create_dir_all(&skill).unwrap();
    fs::write(
        skill.join("SKILL.md"),
        "---\nname: review\ndescription: Review a file.\n---\nExample",
    )
    .unwrap();

    let mut session = fixture.start_import();
    session.send("DESIGN.md\r");
    session.expect(TARGET);
    session.expect("🎩 local/review");
    session.expect("studio/review");
    assert!(!fixture.draft("review").exists());
    session.send("\r");
    session.expect("🎩 Finish");
    assert!(
        fixture
            .draft("review")
            .join("instructions/DESIGN.md")
            .exists()
    );
    assert!(!shadow.join("instructions").exists());
    assert!(!registered.join("instructions/DESIGN.md").exists());
    assert_eq!(
        fixture.run(&["show", "local/review"])["assets"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    session.send(DOWN);
    session.expect("🎩 Add another file or Skill to local/review");
    session.send("\r");
    session.expect("Path to another Markdown file or Skill folder for local/review");
    session.send(".cl\t");
    session.expect("> .claude/\x1b7");
    session.send("\t");
    session.expect("> .claude/skills/\x1b7");
    session.send("\t");
    session.expect("> .claude/skills/日本語 skill/\x1b7");
    assert!(!fixture.draft("review").join("skills").exists());
    session.send("\r");
    session.expect("Imported skills/日本語 skill into local/review");
    session.expect("🎩 Finish");
    session.send(INTERRUPT);
    session.finish(0, true);
    assert!(
        fixture
            .draft("review")
            .join("skills/日本語 skill/SKILL.md")
            .exists()
    );
    assert!(skill.join("SKILL.md").exists());
}

#[test]
fn a_failed_import_reports_the_created_hat_and_keeps_prior_work() {
    let fixture = Fixture::new();
    fs::write(
        fixture.project.join("main.md"),
        "Collides with the template",
    )
    .unwrap();
    fs::write(fixture.project.join("DESIGN.md"), "Saved once").unwrap();
    let mut session = fixture.start_import();
    session.send("main.md\r");
    session.expect(ASK_NAME);
    session.send("review\r");
    let text = session.finish(3, true);
    assert!(
        text.contains("Created local/review")
            && text.contains("Could not import")
            && text.contains("main.md")
    );
    assert!(!text.contains("Imported instructions/main.md"));
    let draft = fixture.draft("review");
    assert!(
        !fs::read_to_string(draft.join("instructions/main.md"))
            .unwrap()
            .contains("Collides")
    );

    let mut session = fixture.start_import();
    session.send("DESIGN.md\r");
    session.expect("🎩 local/review");
    session.send("\r");
    session.expect("🎩 Finish");
    session.send(DOWN);
    session.expect("🎩 Add another file or Skill to local/review");
    session.send("\r");
    session.expect("Path to another");
    fs::write(fixture.project.join("DESIGN.md"), "Do not overwrite").unwrap();
    session.send("DESIGN.md\r");
    let text = session.finish(3, true);
    assert!(text.contains("Could not import") && text.contains("DESIGN.md"));
    assert_eq!(
        fs::read_to_string(draft.join("instructions/DESIGN.md")).unwrap(),
        "Saved once"
    );
}

#[test]
fn complete_workflow_creates_imports_releases_cancels_and_applies_to_codex() {
    let fixture = Fixture::new();
    let mut create = fixture.wizard(&[]);
    create.expect("🎩 Create a new hat");
    create.send("\r");
    create.expect(ASK_NAME);
    create.send("review\r");
    create.finish(0, true);
    fs::write(
        fixture.project.join("DESIGN.md"),
        "Check the project design.",
    )
    .unwrap();
    let mut import = fixture.start_import();
    import.send("./DESIGN.md\r");
    import.expect("🎩 local/review");
    import.send("\r");
    import.expect("🎩 Finish");
    import.send("\r");
    import.finish(0, true);
    fixture.run(&["release", "review"]);
    fixture.assert_unapplied();

    let mut use_hat = fixture.start_use();
    use_hat.expect("🎩 local/review");
    use_hat.send("\r");
    use_hat.expect(APPS);
    use_hat.expect("🎩 Both apps (Claude Code and Codex)");
    use_hat.send("\r");
    use_hat.expect(REVIEW);
    use_hat.expect("Target apps: Claude Code and Codex");
    use_hat.expect("Claude Code: create .claude/rules/hat.md");
    use_hat.expect("Codex: create AGENTS.override.md");
    use_hat.send(ESC);
    use_hat.expect(APPS);
    use_hat.send(DOWN);
    use_hat.expect("🎩 Claude Code only");
    use_hat.send(DOWN);
    use_hat.expect("🎩 Codex only");
    use_hat.send("\r");
    use_hat.expect(REVIEW);
    use_hat.expect("Target apps: Codex");
    use_hat.expect(&format!(
        "Project: {}",
        fixture.project.canonicalize().unwrap().display()
    ));
    use_hat.expect("🎩 Apply");
    fixture.assert_unapplied();
    use_hat.send(DOWN);
    use_hat.expect("🎩 Cancel");
    use_hat.send("\r");
    use_hat.finish(0, true);
    fixture.assert_unapplied();
    assert!(
        fixture.run(&["history"])["entries"]
            .as_array()
            .unwrap()
            .is_empty()
    );

    let mut use_hat = fixture.start_use();
    use_hat.send("\r");
    use_hat.expect(APPS);
    use_hat.send(&format!("{DOWN}{DOWN}"));
    use_hat.expect("🎩 Codex only");
    use_hat.send("\r");
    use_hat.expect("Codex: create AGENTS.override.md");
    use_hat.expect("🎩 Apply");
    use_hat.send("\r");
    let output = use_hat.finish(0, true);
    assert!(output.contains("Applied local/review@") && output.contains("start a new Codex chat"));
    assert!(
        fs::read_to_string(fixture.project.join("AGENTS.override.md"))
            .unwrap()
            .contains("Check the project design.")
    );
    assert!(!fixture.project.join(".claude/rules/hat.md").exists());
    let status = fixture.run(&["status"]);
    assert_eq!(status["apps"][1]["versions"][0]["request"], "automatic");
}

#[test]
fn use_hat_choices_group_versions_and_skip_only_deprecated_hats() {
    let fixture = Fixture::new();
    fixture.register("local/review", "1.1.0", "codex", "Older material");
    fixture.register("local/review", "1.2.0", "codex", "Current material");
    fixture.register("local/review", "1.3.0", "codex", "Deprecated material");
    fixture.run(&["deprecate", "local/review@1.3.0"]);
    fixture.register("studio/review", "2.0.0", "codex", "Other review");
    fixture.register("aa/old", "1.0.0", "codex", "Old only");
    fixture.run(&["deprecate", "aa/old@1.0.0"]);
    let mut session = fixture.start_use();
    session.expect("aa/old    (all installed versions");
    session.expect("🎩 local/review    1.2.0");
    session.expect("studio/review    2.0.0");
    assert!(!session.recent().contains("local/review    1.1.0"));
    assert!(!session.recent().contains("local/review    1.3.0"));
    session.send("\r");
    session.expect(REVIEW);
    session.expect("Hat: local/review@1.2.0");
    session.expect("Target apps: Codex");
    assert!(!session.recent().contains(APPS));
    session.send(ESC);
    session.expect("Choose a hat to use");
    session.send("\r");
    session.expect("🎩 Apply");
    session.send("\r");
    session.finish(0, true);
    assert_eq!(
        fs::read_to_string(fixture.project.join("AGENTS.override.md")).unwrap(),
        "Current material"
    );
    assert_eq!(
        fixture.run(&["status"])["apps"][1]["versions"][0]["request"],
        "automatic"
    );

    fixture.run(&["deprecate", "local/review@1.2.0"]);
    fixture.run(&["deprecate", "local/review@1.1.0"]);
    fixture.run(&["deprecate", "studio/review@2.0.0"]);
    let mut session = fixture.start_use();
    session.expect("studio/review    (all installed versions");
    session.expect("hat use NAME@VERSION");
    session.send("\r");
    session.expect("Choose a hat to use");
    session.send(ESC);
    session.expect(MENU);
    session.send(INTERRUPT);
    session.finish(0, true);
}

#[test]
fn paging_to_only_disabled_hats_prevents_confirming_an_offscreen_hat() {
    let fixture = Fixture::new();
    for i in 0..9 {
        let id = format!("local/hat-{i}");
        fixture.register(&id, "1.0.0", "codex", "Notes");
        if i != 0 {
            fixture.run(&["deprecate", &format!("{id}@1.0.0")]);
        }
    }

    let mut session = fixture.wizard(&[]);
    session.expect(MENU);
    session.resize(11, 100);
    session.send(DOWN);
    session.expect("🎩 Import instructions or Skills into a hat");
    session.send(DOWN);
    session.expect("🎩 Use a hat in this project");
    session.send("\r");
    session.expect("🎩 local/hat-0");
    session.expect("PgUp/PgDn scroll");
    session.send(PAGE_DOWN);
    session.expect("local/hat-4");
    session.expect("PgUp/PgDn scroll");
    assert!(!session.recent().contains("🎩"), "{}", session.recent());
    session.send("\r");
    session.expect("Choose a hat to use");
    session.expect("PgUp/PgDn scroll");
    assert!(!session.recent().contains(REVIEW), "{}", session.recent());
    session.send(UP);
    session.expect("🎩 local/hat-0");
    session.send("\r");
    session.expect("Hat: local/hat-0@1.0.0");
    session.send(INTERRUPT);
    session.finish(0, true);
    fixture.assert_unapplied();
}

#[test]
fn switching_uses_the_current_app_default_and_lists_removed_files() {
    let fixture = Fixture::new();
    fixture.register("local/review", "1.0.0", "claude-code, codex", "Review");
    fixture.run(&["use", "review", "--runtime", "codex"]);
    fixture.register("local/design", "1.0.0", "claude-code, codex", "Design");

    let mut session = fixture.start_use();
    session.expect("🎩 local/design");
    session.send("\r");
    session.expect("🎩 Codex only");
    session.send("\r");
    session.expect("Target apps: Codex");
    session.expect("Codex: replace AGENTS.override.md");
    session.send(ESC);
    session.expect("🎩 Codex only");
    session.send(&format!("{UP}{UP}"));
    session.expect("🎩 Both apps");
    session.send("\r");
    session.expect("Target apps: Claude Code and Codex");
    session.expect("Claude Code: create .claude/rules/hat.md");
    session.send(ESC);
    session.expect("🎩 Both apps");
    session.send(DOWN);
    session.expect("🎩 Claude Code only");
    session.send("\r");
    session.expect("Target apps: Claude Code");
    session.expect("Codex: remove AGENTS.override.md");
    session.send("\r");
    session.finish(0, true);
    assert!(!fixture.project.join("AGENTS.override.md").exists());
    assert_eq!(
        fs::read_to_string(fixture.project.join(".claude/rules/hat.md")).unwrap(),
        "Design"
    );
}

#[test]
fn changes_to_catalog_or_project_require_a_second_confirmation() {
    let fixture = Fixture::new();
    fixture.register("local/review", "1.0.0", "codex", "Review v1");
    let mut session = fixture.start_use();
    session.send("\r");
    session.expect("Hat: local/review@1.0.0");
    session.expect("🎩 Apply");
    fixture.register("local/review", "1.1.0", "codex", "Review v2");
    session.send("\r");
    session.expect("The plan changed. Review it again before applying.");
    session.expect("Hat: local/review@1.1.0");
    fixture.assert_unapplied();

    fs::write(
        fixture.project.join("AGENTS.md"),
        "Current project instructions",
    )
    .unwrap();
    session.send("\r");
    session.expect("The plan changed. Review it again before applying.");
    session.expect("🎩 Apply");
    fixture.assert_unapplied();

    fixture.register("team/selected", "1.0.0", "claude-code", "A selected hat");
    fixture.run(&["use", "team/selected", "--runtime", "claude-code"]);
    session.send("\r");
    session.expect("The plan changed. Review it again before applying.");
    session.expect("Claude Code: remove .claude/rules/hat.md");
    assert!(fixture.project.join(".claude/rules/hat.md").exists());
    assert!(!fixture.project.join("AGENTS.override.md").exists());
    session.send("\r");
    session.finish(0, true);
    assert!(!fixture.project.join(".claude/rules/hat.md").exists());
    let output = fs::read_to_string(fixture.project.join("AGENTS.override.md")).unwrap();
    assert!(output.contains("Review v2") && output.contains("Current project instructions"));
}

#[test]
fn blockers_use_normal_diagnostics_and_disable_apply() {
    let fixture = Fixture::new();
    fixture.register("local/review", "1.0.0", "codex", "Review");
    let mut session = fixture.start_use();
    session.send("\r");
    session.expect("🎩 Apply");
    let unmanaged = fixture.project.join("AGENTS.override.md");
    fs::write(&unmanaged, "User file").unwrap();
    session.send("\r");
    session.expect("The plan changed. Review it again before applying.");
    session.expect("AGENTS.override.md:");
    session.expect("Resolve the reported conflict and retry.");
    session.expect("\x1b[2mApply\x1b[0m");
    session.expect("🎩 Cancel");
    session.send("\r");
    session.finish(0, true);
    assert_eq!(fs::read_to_string(unmanaged).unwrap(), "User file");
    assert!(fixture.run(&["status"])["selection"].is_null());
}

#[cfg(feature = "verification-faults")]
#[test]
fn apply_write_failure_exits_with_the_normal_diagnostic_and_restores_files() {
    let fixture = Fixture::new();
    fixture.register("local/review", "1.0.0", "codex", "Review");
    let mut command = fixture.command(&[]);
    command.env("HAT_VERIFY_FAIL", "after-publish:AGENTS.override.md");
    let mut session = Session::start(command, true, true);
    session.expect(MENU);
    session.send(&format!("{DOWN}{DOWN}\r"));
    session.expect("Choose a hat to use");
    session.send("\r");
    session.expect("🎩 Apply");
    session.send("\r");
    let output = session.finish(6, true);
    let after_wizard = output.rsplit_once("\x1b[?1049l").unwrap().1;
    assert!(
        after_wizard.contains("injected write failure"),
        "{after_wizard}"
    );
    assert!(!output.contains("The plan changed"));
    fixture.assert_unapplied();
}

#[cfg(feature = "verification-faults")]
#[test]
fn pending_recovery_blocks_confirmation_without_applying() {
    use std::thread;

    let fixture = Fixture::new();
    fixture.register("local/review", "1.0.0", "codex", "Review");
    let mut session = fixture.start_use();
    session.send("\r");
    session.expect("🎩 Apply");
    let marker = fixture.root.path().join("data/paused");
    let mut external = fixture
        .command(&["use", "review", "--runtime", "codex"])
        .env("HAT_VERIFY_PAUSE", "after-commit")
        .env("HAT_VERIFY_MARKER", &marker)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let start = Instant::now();
    while !marker.exists()
        && external.try_wait().unwrap().is_none()
        && start.elapsed() < Duration::from_secs(8)
    {
        thread::sleep(Duration::from_millis(10));
    }
    let reached = marker.exists();
    let _ = external.kill();
    external.wait().unwrap();
    assert!(reached, "operation did not reach its test checkpoint");

    session.send("\r");
    session.expect("needs recovery in");
    session.expect("Run 'hat recover'");
    session.expect("\x1b[2mApply\x1b[0m");
    session.expect("🎩 Cancel");
    session.send("\r");
    session.finish(0, true);
    assert_eq!(
        result(fixture.command(&["status", "--json"]).output().unwrap(), 7)["pending"]["operation"],
        "use"
    );
    fixture.run(&["recover"]);
    assert_eq!(
        fixture.run(&["history"])["entries"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
}

#[test]
fn reviewed_use_distinguishes_an_updated_record_from_no_changes() {
    let fixture = Fixture::new();
    fixture.register("local/review", "1.0.0", "codex", "Review");
    fixture.register("team/second", "1.0.0", "codex", "Second");
    fixture.run(&["use", "local/review@1.0.0", "--runtime", "codex"]);
    fixture.run(&["fusion", "team/second", "--runtime", "codex"]);
    let mut session = fixture.start_use();
    session.send("\r");
    session.expect("Codex current selection: local/review@1.0.0, team/second@1.0.0");
    session.expect("Codex: replace AGENTS.override.md");
    session.send("\r");
    session.finish(0, true);
    assert_eq!(
        fixture.run(&["status"])["selection"]["hats"]["codex"]
            .as_array()
            .unwrap()
            .len(),
        1
    );

    fixture.run(&["use", "local/review@1.0.0", "--runtime", "codex"]);
    let before = fs::read(fixture.project.join("AGENTS.override.md")).unwrap();
    let mut session = fixture.start_use();
    session.send("\r");
    session.expect("The saved selection will change (automatic version selection).");
    session.expect("🎩 Apply");
    assert!(!session.recent().contains("Codex: replace"));
    session.send("\r");
    session.finish(0, true);
    assert_eq!(
        fixture.run(&["status"])["apps"][1]["versions"][0]["request"],
        "automatic"
    );
    let history = fixture.run(&["history"]);
    let mut session = fixture.start_use();
    session.send("\r");
    session.expect("No changes are needed.");
    session.send("\r");
    assert!(session.finish(0, true).contains("Already applied"));
    assert_eq!(fixture.run(&["history"]), history);
    assert_eq!(
        fs::read(fixture.project.join("AGENTS.override.md")).unwrap(),
        before
    );
}
