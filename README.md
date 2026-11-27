# ![Hat — a blue bot trying on three hats](assets/hat-banner.png)

**A harness? I’d go with a hat.**

Hat is a CLI for switching between setups for Claude Code and Codex. A *hat* bundles instructions, Skills, agent definitions, and MCP server settings. In any project, switch hats with `hat use`, layer another on top with `hat fusion`, or take one off with `hat off`.

## Installation

Hat v0.1.0 has been tested on Apple Silicon Macs. Choose one of the two methods below. Both install `hat` in `~/.local/bin`.

### Download the prebuilt binary

This option uses the command-line tools included with macOS. Run the following commands to download the ZIP from [GitHub Releases](https://github.com/ireay29/hat/releases/tag/v0.1.0) and install the executable.

```sh
hat_tmp="$(mktemp -d)"
curl -fL https://github.com/ireay29/hat/releases/download/v0.1.0/hat-0.1.0-macos-arm64.zip \
  -o "$hat_tmp/hat.zip"
unzip -q "$hat_tmp/hat.zip" hat -d "$hat_tmp"
mkdir -p "$HOME/.local/bin"
install -m 755 "$hat_tmp/hat" "$HOME/.local/bin/hat"
```

### Build from source

You'll need Git, a current stable Rust toolchain with Cargo, and the Xcode Command Line Tools on your Mac. From the directory where you want to keep the source, clone the release tag and build the executable.

```sh
git clone --branch v0.1.0 --depth 1 https://github.com/ireay29/hat.git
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

You should see `hat 0.1.0`. If `~/.local/bin` isn't already on your PATH in new terminals, add the `export PATH` line above to your shell configuration (`~/.zshrc` for zsh).

## Quick start

Create a hat named `design` and try it on in a project.

```sh
hat create design
```

The template works as is. To give the hat your own instructions, edit `~/.hat/my-hats/design/instructions/main.md`. Then check the hat and register this version on your machine.

```sh
hat check "$HOME/.hat/my-hats/design"
hat install "$HOME/.hat/my-hats/design"
```

In your terminal, change to the project directory where you want to use the hat. On first use, Hat targets both Claude Code and Codex by default. To try it with Codex alone, preview the changes, apply them, and check the result.

```sh
hat use design --runtime codex --dry-run
hat use design --runtime codex
hat status
```

Start a new Codex chat in that project to pick up the instructions. To take the hat off, run `hat off design` in the same project, then start another new chat.
