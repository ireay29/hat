# ![Hat — a blue bot trying on three hats](assets/hat-banner.png)

**A harness? I’d go with a hat.**

Hat is a CLI for switching between setups for Claude Code and Codex. A *hat* bundles instructions, Skills, agent definitions, and MCP server settings. In any project, switch hats with `hat use`, layer another on top with `hat fusion`, or take one off with `hat off`.

## Installation

### Quick install on an Apple Silicon Mac

```sh
(
  hat_tmp=$(mktemp -d) || exit
  trap 'rm -rf "$hat_tmp"' EXIT
  curl -fsSL https://raw.githubusercontent.com/ireay29/hat/v1.0.1/install.sh -o "$hat_tmp/install.sh" &&
    sh "$hat_tmp/install.sh"
)
```

The [installer](https://github.com/ireay29/hat/blob/v1.0.1/install.sh) downloads the Hat v1.0.1 ZIP, verifies its SHA-256 checksum, and installs `hat` in `~/.local/bin`. If you already have an earlier version there, use the [upgrade steps](#upgrade-the-prebuilt-binary). Follow any PATH instructions the installer prints, then [try on your first hat](#quick-start).

You can also build Hat from source on your Mac.

### Upgrade the prebuilt binary

Use `--upgrade` to replace a binary from an earlier official Hat ZIP. The installer checks the existing executable against known release checksums and verifies the downloaded [release ZIP](https://github.com/ireay29/hat/releases/tag/v1.0.1). If you built Hat yourself or another program uses the same name, move that file aside first.

```sh
(
  hat_tmp=$(mktemp -d) || exit
  trap 'rm -rf "$hat_tmp"' EXIT
  curl -fsSL https://raw.githubusercontent.com/ireay29/hat/v1.0.1/install.sh -o "$hat_tmp/install.sh" &&
    sh "$hat_tmp/install.sh" --upgrade
)
```

### Build from source

You'll need Git, a current stable Rust toolchain with Cargo, and the Xcode Command Line Tools on your Mac. From the directory where you want to keep the source, clone the release tag and build the executable.

```sh
git clone --branch v1.0.1 --depth 1 https://github.com/ireay29/hat.git
cd hat
(
  set -eu
  destination="$HOME/.local/bin/hat"
  if [ -e "$destination" ] || [ -L "$destination" ]; then
    printf 'Already present: %s. Choose another install location or move it aside first.\n' "$destination" >&2
    exit 1
  fi
  cargo install --locked --path . --root "$HOME/.local"
)
```

### Verify the installation

Make the install directory available in your current shell, then check the version.

```sh
export PATH="$HOME/.local/bin:$PATH"
hat --version
```

You should see `hat 1.0.1`. If `~/.local/bin` isn't already on your PATH in new terminals, add the `export PATH` line above to your shell configuration (`~/.zshrc` for zsh).

## Quick start

Create a hat named `design` and try it on in a project. If you already have instructions or Skills you want to reuse, you can [bring an existing harness into Hat](#bring-an-existing-harness-into-hat).

```sh
hat create design
```

The template works as is. To give the hat your own instructions, edit `~/.hat/my-hats/design/instructions/main.md`. Then check the hat and register this version on your machine.

```sh
hat check "$HOME/.hat/my-hats/design"
hat install design
```

In your terminal, change to the project directory where you want to use the hat. On first use, Hat targets both Claude Code and Codex by default. To try it with Codex alone, preview the changes, apply them, and check the result.

```sh
hat use design --runtime codex --dry-run
hat use design --runtime codex
hat status
```

Start a new Codex chat in that project to pick up the instructions. To take the hat off, run `hat off design` in the same project, then start another new chat.

### Guided setup

Run `hat` from a terminal in the project where you want to work. Use the arrow keys and Enter to create a hat, import a Markdown file or Skill, or apply a registered hat.

- `hat create` asks for a name and creates an editable template. When your hat is ready, register it with `hat release NAME`.
- When importing, type a path from the directory where you started Hat. Press Tab to complete a name or choose from several matches, then press Enter in the path field to continue. Select one of your hats or create a new one. After each import, you can finish or add another file to the same hat.
- To apply a hat, review its version, the project path, the target apps, and the files Hat will change. Choose **Apply** to proceed. If the plan changes while you review it, Hat shows the updated plan for confirmation.

Esc goes back and Ctrl+C exits. Imports already completed are saved. Without a terminal, `hat` displays help.

## Bring an existing harness into Hat

If your harness already has a `hat.yaml`, run `hat install /path/to/hat-folder` to register it from its current location.

For example, you can build a `review` hat using the instructions from project A and a proofreading Skill from project B. Replace the two source paths below with your own. For the Skill, use the directory containing `SKILL.md`.

```sh
hat create review
hat_dir="$HOME/.hat/my-hats/review"

# Replace the starter instructions with your existing AGENTS.md or CLAUDE.md.
cp "$HOME/projects/project-a/AGENTS.md" "$hat_dir/instructions/main.md"

# Copy the Skill and its supporting files, and add it to the hat's definition.
hat import "$HOME/projects/project-b/.claude/skills/proofread" --into review
```

Both source projects keep their original files. To add another Markdown instruction alongside the first, use `hat import /path/to/rules.md --into review`. For other parts of a harness, see the example Hat definitions for an [Agent](tests/fixtures/my-hats/editor/agents/reviewer.yaml) and an [MCP server](tests/fixtures/my-hats/docs/mcp/internal-docs.yaml).

Check and register the hat, then see which assets it contains. Registration saves a snapshot of the files as they are now.

```sh
hat check "$hat_dir"
hat install review
hat show local/review
```

In the project where you want to use those materials, preview and apply the registered hat by name. This example targets Codex.

```sh
hat use local/review --runtime codex --dry-run
hat use local/review --runtime codex
```

If that project already has its own Skill at the same path, the preview reports the conflict and preserves the existing files. After a successful application, open a new Codex chat in the project to use the hat.

### Add files to a hat by name

Run these commands from the folder containing your design instructions. Use an existing hat name, or run `hat create design` once to start a new one.

```sh
hat import ./DESIGN.md --into design
hat release design
```

Hat keeps the Markdown text in your personal working copy under `~/.hat/my-hats/`. To add a Skill, import the folder containing its `SKILL.md` in the same way. For a hat registered from another project, Hat restores the latest eligible version if a working copy is needed. The original project keeps its files. Releasing the edited hat creates a new version; projects using an older version keep their selection.

Older registrations may contain only the combined instruction text or may lack internal link information. To restore individual files and links, register the original folder again with the same command that produced the version.

If two hats share a short name, use the full ID, such as `studio/design`. To edit a particular folder directly, use an explicit path such as `--into ./design`.

## Edit and release a local hat

Use `hat edit` to open your draft in an editor, then run `hat release` when it is ready to use.

```sh
hat create design
hat import /path/to/company-site/DESIGN.md --into design
hat edit design
hat release design
hat use design@0.1.0 --project /path/to/website
```

`edit` opens a file in your personal working copy under `~/.hat/my-hats/`. If the hat was installed from another project, Hat first restores a private copy. With several instruction or Skill files, choose one by number or press Enter to cancel. Hat uses `VISUAL`, then `EDITOR`, then `vi`. For example, set `VISUAL='code --wait'` to edit in VS Code.

Save drafts as often as you like. When you run `release`, Hat registers a local snapshot marked `ready`. The first release uses the version in `hat.yaml`. Hat compares a draft with the newest eligible registration. When the content changes, it increments the patch number of the highest registered version, including deprecated versions. Use `hat release design --to 2.0.0` to choose the number yourself. Running `release` with unchanged content reports the existing version and its lifecycle. For example, an unchanged version previously registered with `hat install` as `draft` still shows `draft`. After an edit, `release` registers the changed content as `ready`. Hat records the new version and lifecycle on the snapshot and preserves the comments and values in your working copy.

After editing and releasing a second time, run `hat use design@0.1.1 --project /path/to/website` to switch that project. Each other project keeps its own pinned version.

## Share a project’s hats

On the sending machine, run `hat export --output share.json` in the project. Send that file and the hat folders used for its pinned versions. On the receiving machine, use the same Hat build, preserve the files, permissions and internal links, and register any shared sources.

Use the same registration method that produced each pinned version:

- **Registered with `hat install`**, as in Quick start: run `hat install /path/to/copied-hat` with the matching folder, including its original `hat.yaml`.
- **Issued by `hat release`**: place the matching working folder in `~/.hat/my-hats/`. For a shared `design@0.1.1`, run `hat release design --to 0.1.1 --exact`. This registers the requested number even if another version has identical content. A conflicting registration at that number is preserved and the command stops.

In the receiving project, preview the files that will be added, changed, or removed, then apply the shared configuration:

```sh
hat sync --from /path/to/share.json --dry-run
hat sync --from /path/to/share.json
```

## License

Copyright (c) 2026 ireay29. Hat is licensed under the [MIT License](LICENSE).
The release ZIP includes `LICENSE`, `THIRD-PARTY-NOTICES.txt`, and the Rust standard library’s `COPYRIGHT-library.html`. Quick install saves all three under `~/.local/share/hat/licenses/1.0.1/`.
