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


def codex_skill_present(reply, project):
    if "error" in reply:
        raise RuntimeError(f"Codex skills/list failed: {reply['error']}")
    groups = reply["result"]["data"]
    if len(groups) != 1 or Path(groups[0]["cwd"]).resolve(strict=True) != project.resolve(strict=True):
        raise RuntimeError("Codex did not return the requested project's Skill list")
    group = groups[0]
    if group["errors"]:
        raise RuntimeError(f"Codex reported Skill discovery errors: {group['errors']}")
    if not isinstance(group["errors"], list) or not isinstance(group["skills"], list):
        raise RuntimeError("Codex returned a malformed Skill list")
    return any(skill["name"] == "proofread" and skill["enabled"] for skill in group["skills"])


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
        initialization = await receive(process, lambda m: m.get("id") == 1)
        if "error" in initialization:
            raise RuntimeError(f"Codex initialization failed: {initialization['error']}")
        await send(process, {"method": "initialized"})
        await send(process, {"id": 2, "method": "skills/list",
                             "params": {"cwds": [str(project)], "forceReload": True}})
        reply = await receive(process, lambda m: m.get("id") == 2)
        return codex_skill_present(reply, project)
    finally:
        if process.returncode is None:
            process.kill()
        await process.wait()


async def main(binary, runtime):
    fixture = Path(__file__).resolve().parent / "fixtures/my-hats/proofreader"
    with tempfile.TemporaryDirectory(prefix="hat-skill-") as tmp:
        root = Path(tmp).resolve()
        project = root / "project"
        project.mkdir()
        env = {**os.environ, "HOME": str(root), "HAT_DATA_DIR": str(root / "hat-data"),
               "CODEX_HOME": str(root / "codex"), "CLAUDE_CONFIG_DIR": str(root / "claude"),
               "CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC": "1"}
        for directory in ["codex", "claude"]:
            (root / directory).mkdir()
        # Codex uses the repository boundary and project trust for discovery.
        (project / ".git").mkdir()
        (root / "codex/config.toml").write_text(
            f'[projects.{json.dumps(str(project))}]\ntrust_level = "trusted"\n')
        apps = {"claude": "claude-code", "codex": "codex"}
        for stage, args in [("before", ["install", str(fixture)]),
                            ("applied", ["use", "proofreader", "--runtime", runtime]),
                            ("removed", ["off", "proofreader", "--runtime", runtime])]:
            subprocess.run([binary, *args], cwd=project, env=env, check=True, capture_output=True,
                           timeout=30)
            results = await asyncio.gather(*(
                asyncio.wait_for(discover(app, project, env), timeout=30) for app in apps
            ), return_exceptions=True)
            expected = [stage == "applied" and runtime in ("both", app) for app in apps.values()]
            print(runtime, stage, dict(zip(apps, results)), flush=True)
            if results != expected:
                raise RuntimeError(f"unexpected Skill list for {runtime} at {stage}: expected {expected}")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("hat", type=Path)
    parser.add_argument("--runtime", choices=["claude-code", "codex", "both"], default="both")
    options = parser.parse_args()
    asyncio.run(main(options.hat.resolve(strict=True), options.runtime))
