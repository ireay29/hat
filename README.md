# ![Hat — a blue bot trying on three hats](assets/hat-banner.png)

**A harness? I’d go with a hat.**

Hat is a CLI for switching between setups for Claude Code and Codex. A *hat* bundles instructions, Skills, agent definitions, and MCP server settings. In any project, switch hats with `hat use`, layer another on top with `hat fusion`, or take one off with `hat off`.

## Installation

### Quick install on an Apple Silicon Mac

```sh
curl -fsSL https://raw.githubusercontent.com/ireay29/hat/main/install.sh | sh
```

The [installer](install.sh) downloads Hat v0.1.1, verifies its SHA-256 checksum, and installs `hat` in `~/.local/bin`. If you already have an earlier version there, use the [manual installation steps](#download-the-prebuilt-binary) to replace it. Follow any PATH instructions the installer prints, then [try on your first hat](#quick-start).

You can also install the release manually or build it from source on your Mac.

### Download the prebuilt binary

This option uses the command-line tools included with macOS. Run the following commands to download the ZIP from [GitHub Releases](https://github.com/ireay29/hat/releases/tag/v0.1.1) and install the executable.

```sh
hat_tmp="$(mktemp -d)"
curl -fL https://github.com/ireay29/hat/releases/download/v0.1.1/hat-0.1.1-macos-arm64.zip \
  -o "$hat_tmp/hat.zip"
unzip -q "$hat_tmp/hat.zip" hat -d "$hat_tmp"
mkdir -p "$HOME/.local/bin"
install -m 755 "$hat_tmp/hat" "$HOME/.local/bin/hat"
```

### Build from source

You'll need Git, a current stable Rust toolchain with Cargo, and the Xcode Command Line Tools on your Mac. From the directory where you want to keep the source, clone the release tag and build the executable.

```sh
git clone --branch v0.1.1 --depth 1 https://github.com/ireay29/hat.git
cd hat
cargo build --release --locked
mkdir -p "$HOME/.local/bin"
install -m 755 target/release/hat "$HOME/.local/bin/hat"
```

### Verify the installation

Make the install directory available in your current shell, then check the version.

```sh
export PATH="$HOME/.local/bin:$PATH"
hat --version
```

You should see `hat 0.1.1`. If `~/.local/bin` isn't already on your PATH in new terminals, add the `export PATH` line above to your shell configuration (`~/.zshrc` for zsh).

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

From the folder containing your design instructions, use the hat's name for both `import` and `install`.

```sh
hat create design                          # Once, for a new hat
hat import ./DESIGN.md --into design
hat install design
```

Hat adds the Markdown text to the hat's instructions. To add a Skill, pass the folder containing its `SKILL.md`, for example `hat import ./proofread --into design`.

For an installed hat, skip `create`. When you first import by name, Hat uses your working copy under `~/.hat/my-hats/`. If it needs to create one, it copies the latest eligible installed version there. The command prints the directory it edited. The project you registered the hat from keeps its original files.

Before installing your changes, set a new `version` in the working copy's `hat.yaml`. Projects already using the previous version keep it until you select the new version. If an older registration contains several instructions saved as one text, run `hat install /path/to/original-hat` once to save the individual files.

If two hats share a short name, use the full ID, such as `studio/design`. To edit a particular folder directly, use an explicit path such as `--into ./design`.
