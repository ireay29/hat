"""Check how both local clients read a single added project MCP entry."""

import argparse
import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import tomllib


def inspect(app, name, project, env, expected_url=None):
    cmd = [app, "mcp", "get", name]
    if app == "codex":
        cmd.append("--json")
    run = subprocess.run(cmd, cwd=project, env=env, capture_output=True, text=True, timeout=20)
    if run.returncode:
        if name in run.stderr + run.stdout and "no " in (run.stderr + run.stdout).lower():
            return False
        raise RuntimeError(f"{app}: {run.stderr or run.stdout}")
    if expected_url:
        if app == "codex":
            transport = json.loads(run.stdout)["transport"]
            assert transport["type"] == "streamable_http" and transport["url"] == expected_url, transport
        else:
            fields = {line.strip() for line in run.stdout.splitlines()}
            assert {"Type: http", f"URL: {expected_url}"} <= fields, fields
    return name in run.stdout


def main(binary, http):
    with tempfile.TemporaryDirectory(prefix="hat-mcp-") as folder:
        root = Path(folder).resolve()
        project = root / "project"
        project.mkdir()
        (project / ".git").mkdir()
        for directory in ["claude", "codex"]:
            (root / directory).mkdir()
        (project / ".codex").mkdir()
        env = {**os.environ, "CLAUDE_CONFIG_DIR": str(root / "claude"),
               "HAT_DATA_DIR": str(root / "hat-data"), "DOCS_TOKEN": "local-probe",
               "CODEX_HOME": str(root / "codex"), "CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC": "1"}
        (root / "codex/config.toml").write_text(
            f'[projects.{json.dumps(str(project))}]\ntrust_level = "trusted"\n')
        claude = project / ".mcp.json"
        codex = project / ".codex/config.toml"
        # A pending or disabled test entry can be inspected without starting a server.
        existing = {"type": "stdio", "command": "true", "args": ["existing"]}
        entry = {"type": "stdio", "command": "true", "args": ["hat"]}
        claude.write_text(json.dumps({"mcpServers": {"existing": existing}}))
        original = '# User settings\n[mcp_servers.existing]\ncommand="true"\nargs=["existing"]\nenabled=false\n'
        block = '\n[mcp_servers.internal-docs]\ncommand="true"\nargs=["hat"]\nenabled=false\n'
        codex.write_text(original)
        def hat(*args):
            subprocess.run([binary, *args], cwd=project, env=env, check=True, capture_output=True)

        url = "http://127.0.0.1:1/mcp" if http else None
        if binary:
            fixture = Path(__file__).resolve().parent / "fixtures/my-hats/docs"
            if http:
                fixture = Path(shutil.copytree(fixture, root / "docs"))
                (fixture / "mcp/internal-docs.yaml").write_text(f"transport: http\nurl: {url}\n")
            hat("install", fixture)
        for stage in ["before", "added", "removed"]:
            if stage == "added":
                if binary:
                    hat("use" if http else "fusion", "docs")
                else:
                    document = json.loads(claude.read_text())
                    document["mcpServers"]["internal-docs"] = entry
                    claude.write_text(json.dumps(document))
                    codex.write_text(codex.read_text() + block)
            elif stage == "removed":
                document = json.loads(claude.read_text())
                document["mcpServers"]["existing"]["args"].append("user-edit")
                claude.write_text(json.dumps(document))
                codex.write_text(codex.read_text().replace('["existing"]', '["existing", "user-edit"]'))
                if binary:
                    hat("off", "docs")
                else:
                    assert document["mcpServers"]["internal-docs"] == entry
                    del document["mcpServers"]["internal-docs"]
                    claude.write_text(json.dumps(document))
                    assert codex.read_text().count(block) == 1
                    codex.write_text(codex.read_text().replace(block, ""))
            for app in ["claude", "codex"]:
                assert inspect(app, "existing", project, env), (stage, app, "existing")
                present = inspect(app, "internal-docs", project, env, url if stage == "added" else None)
                assert present == (stage == "added"), (stage, app, "internal-docs")
                print(stage, app, "existing: present, internal-docs:", present, flush=True)
        expected = ["existing", "user-edit"]
        assert json.loads(claude.read_text())["mcpServers"]["existing"]["args"] == expected
        assert tomllib.loads(codex.read_text())["mcp_servers"]["existing"]["args"] == expected
        assert codex.read_text() == original.replace('["existing"]', '["existing", "user-edit"]')


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("hat", nargs="?", type=Path, help="use this Hat binary for placement")
    parser.add_argument("--http", action="store_true", help="check Streamable HTTP placement with Hat")
    args = parser.parse_args()
    if args.http and not args.hat:
        parser.error("--http requires a Hat binary")
    main(args.hat.resolve(strict=True) if args.hat else None, args.http)
