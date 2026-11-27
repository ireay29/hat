"""Check project Skill discovery in fresh local CLI processes without a model call."""

import argparse
import asyncio
import json
import os
from pathlib import Path
import subprocess
import tempfile


async def send(process, message):
    process.stdin.write(json.dumps(message).encode() + b"\n")
    await process.stdin.drain()


async def receive(process, matches):
    while line := await process.stdout.readline():
        message = json.loads(line)
        if matches(message):
            return message
    raise RuntimeError("client exited before returning its Skill list")


async def discover(app, project, env):
    flags = {
        "claude": ["-p", "--input-format", "stream-json", "--output-format", "stream-json",
                   "--verbose", "--no-session-persistence", "--setting-sources", "project",
                   "--strict-mcp-config", "--tools", ""],
        "codex": ["app-server", "--listen", "stdio://"],
    }
    process = await asyncio.create_subprocess_exec(
        app, *flags[app], cwd=project, env=env, stdin=asyncio.subprocess.PIPE,
        stdout=asyncio.subprocess.PIPE, stderr=asyncio.subprocess.DEVNULL, limit=2**22)
    try:
        if app == "claude":
            await send(process, {"type": "control_request", "request_id": "probe",
                                 "request": {"subtype": "initialize"}})
            reply = await receive(process, lambda m: m.get("type") == "control_response")
            commands = reply["response"]["response"]["commands"]
            return any(command["name"] == "proofread" for command in commands)
        await send(process, {"id": 1, "method": "initialize", "params": {
            "clientInfo": {"name": "hat-probe", "version": "1"}}})
        await receive(process, lambda m: m.get("id") == 1)
        await send(process, {"method": "initialized"})
        await send(process, {"id": 2, "method": "skills/list",
                             "params": {"cwds": [str(project)], "forceReload": True}})
        reply = await receive(process, lambda m: m.get("id") == 2)
        return any(skill["name"] == "proofread" and skill["enabled"]
                   for group in reply["result"]["data"] for skill in group["skills"])
    finally:
        if process.returncode is None:
            process.kill()
        await process.wait()


async def main(binary):
    fixture = Path(__file__).resolve().parent / "fixtures/my-hats/proofreader"
    with tempfile.TemporaryDirectory(prefix="hat-skill-") as tmp:
        root = Path(tmp).resolve()
        project = root / "project"
        project.mkdir()
        env = {**os.environ, "HAT_DATA_DIR": str(root / "hat-data"),
               "CODEX_HOME": str(root / "codex"), "CLAUDE_CONFIG_DIR": str(root / "claude"),
               "CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC": "1"}
        for directory in ["codex", "claude"]:
            (root / directory).mkdir()
        # Codex uses the repository boundary and project trust for discovery.
        (project / ".git").mkdir()
        (root / "codex/config.toml").write_text(
            f'[projects.{json.dumps(str(project))}]\ntrust_level = "trusted"\n')
        for stage, args in [("before", ["install", str(fixture)]),
                            ("applied", ["use", "proofreader"]), ("removed", ["off", "proofreader"])]:
            subprocess.run([binary, *args], cwd=project, env=env, check=True, capture_output=True)
            results = await asyncio.gather(*(
                asyncio.wait_for(discover(app, project, env), timeout=30) for app in ("claude", "codex")
            ), return_exceptions=True)
            print(stage, dict(zip(("claude", "codex"), results)), flush=True)
            if results != [stage == "applied"] * 2:
                raise RuntimeError(f"unexpected Skill list at {stage}")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("hat", type=Path)
    asyncio.run(main(parser.parse_args().hat.resolve(strict=True)))
