# ![Hat — a blue bot trying on three hats](assets/hat-banner.png)

**A harness? I’d go with a hat.**

Hat is a CLI for switching between setups for Claude Code and Codex. A *hat* bundles instructions, Skills, agent definitions, and MCP server settings. In any project, switch hats with `hat use`, layer another on top with `hat fusion`, or take one off with `hat off`.

## Install Hat on an Apple Silicon Mac

Download and unzip [Hat v0.1.0 for Apple Silicon](https://github.com/ireay29/hat/releases/download/v0.1.0/hat-0.1.0-macos-arm64.zip). From the folder containing the extracted `hat` executable, run these commands.

```sh
mkdir -p "$HOME/.local/bin"
install -m 755 ./hat "$HOME/.local/bin/hat"
export PATH="$HOME/.local/bin:$PATH"
hat --version
```

You should see `hat 0.1.0`. To use `hat` in new terminals, add the `export PATH` line above to your shell configuration (`~/.zshrc` for zsh).

## Try on your first hat

Create a hat named `design`.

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

## Build from source

With Rust and Cargo installed on your Mac, run these commands from the repository root.

```sh
cargo build --release --locked
./target/release/hat --help
```
