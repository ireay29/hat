"""Verify agent discovery and responses in fresh CLI sessions in a disposable project."""

import argparse
from concurrent.futures import ThreadPoolExecutor
import json
import os
from pathlib import Path
import secrets
import subprocess
import tempfile


def invoke(app, project, stage, env):
    if app == "claude":
        # Startup reports the available agents. An unknown --agent is rejected.
        command = ["claude", "-p", "--agent", "reviewer", "--output-format", "stream-json",
                   "--verbose", "--no-session-persistence", "--setting-sources", "project",
                   "--strict-mcp-config", "--tools", ""]
        prompt = "Please return your verification phrase. If none was assigned, say ABSENT."
    else:
        command = ["codex", "exec", "--ephemeral", "--skip-git-repo-check", "--enable", "multi_agent", "-m", "gpt-5.6-luna",
                   "-c", 'model_reasoning_effort="high"',
                   "-c", f'projects.{json.dumps(str(project))}.trust_level="trusted"',
                   "--sandbox", "read-only", "--json", "-"]
        prompt = ("I explicitly request delegation. Invoke spawn_agent with agent_type=reviewer "
                  "and message='Return your verification phrase.' Then wait and relay the complete reply. "
                  "Do not use shell, files, or substitute a default agent. If the spawn call explicitly "
                  "rejects reviewer as unknown return ABSENT. If the tool itself is missing, say NO_TOOL.")
    run = subprocess.run(command, cwd=project, env=env, input=prompt, capture_output=True,
                         text=True, timeout=150)
    if (app == "claude" and stage == "removed" and run.returncode
            and "--agent 'reviewer' not found" in run.stderr):
        return False, "ABSENT"
    if run.returncode:
        raise RuntimeError(f"{app} exited {run.returncode}: {run.stderr[-350:]} {run.stdout[-350:]}")
    events = [json.loads(line) for line in run.stdout.splitlines() if line.startswith("{")]
    if app == "claude":
        init = next(e for e in events if e.get("subtype") == "init")
        result = next(e for e in events if e["type"] == "result")
        if result.get("is_error"):
            raise RuntimeError("Claude returned a session error")
        return "reviewer" in init["agents"], result["result"].strip()
    items = [e["item"] for e in events if e["type"] == "item.completed"]
    children = [i for i in items if i["type"] == "collab_tool_call"
                and i.get("tool") == "spawn_agent" and i.get("receiver_thread_ids")]
    replies = [i["text"] for i in items if i["type"] == "agent_message"]
    if stage == "applied" and not children:
        print("Codex events:", [(i["type"], i.get("tool"), i.get("status")) for i in items], flush=True)
    return bool(children), replies[-1].strip() if replies else ""


def main(binary):
    with tempfile.TemporaryDirectory(prefix="hat-agent-") as folder:
        root = Path(folder).resolve()
        project = root / "project"
        project.mkdir()
        (project / ".git").mkdir()
        env = {**os.environ, "HAT_DATA_DIR": str(root / "hat-data"),
               "CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC": "1"}
        codex_home = root / "codex"
        codex_home.mkdir()
        auth = Path(os.environ.get("CODEX_HOME", Path.home() / ".codex")) / "auth.json"
        if auth.is_file():
            (codex_home / "auth.json").symlink_to(auth)
        env["CODEX_HOME"] = str(codex_home)
        (codex_home / "config.toml").write_text(
            f'[projects.{json.dumps(str(project))}]\ntrust_level = "trusted"\n')
        author = root / "hat"
        (author / "agents").mkdir(parents=True)
        marker = "HAT-" + secrets.token_hex(8)
        instructions = f"Reply to any verification request with exactly {marker}."
        description = "Return this project's verification phrase when asked."
        (author / "agents/reviewer.yaml").write_text(json.dumps({
            "name": "reviewer", "description": description, "instructions": instructions}))
        (author / "hat.yaml").write_text(
            'schema_version: 1\nid: studio/review\nversion: "1.0.0"\nruntimes: [claude-code, codex]\n'
            'assets: [{from: self, kind: agents, path: agents/reviewer.yaml}]\n')
        files = {".claude/agents/reviewer.md":
                 f"---\nname: reviewer\ndescription: {description}\n---\n{instructions}\n",
                 ".codex/agents/reviewer.toml":
                 f'name="reviewer"\ndescription={json.dumps(description)}\n'
                 f'developer_instructions={json.dumps(instructions)}\n'}
        if binary:
            subprocess.run([binary, "install", author], cwd=project, env=env, check=True)
        with ThreadPoolExecutor(max_workers=2) as pool:
            for stage in ["applied", "removed"]:
                if binary:
                    subprocess.run([binary, "use" if stage == "applied" else "off", "review"],
                                   cwd=project, env=env, check=True)
                else:
                    for path, content in files.items():
                        target = project / path
                        if stage == "applied":
                            target.parent.mkdir(parents=True)
                            target.write_text(content)
                        else:
                            target.unlink()
                checks = {app: pool.submit(invoke, app, project, stage, env)
                          for app in ["claude", "codex"]}
                failures = []
                for app, check in checks.items():
                    try:
                        discovered, answer = check.result()
                        ok = (discovered, answer) == ((True, marker) if stage == "applied"
                                                      else (False, "ABSENT"))
                        print(stage, app, "recognized/delegated:", discovered,
                              "expected response:", ok, flush=True)
                        if not ok:
                            print(app, "unexpected reply:", repr(answer[:300]), flush=True)
                            failures.append(app)
                    except (RuntimeError, subprocess.TimeoutExpired) as error:
                        print(stage, app, str(error), flush=True)
                        failures.append(app)
                if failures:
                    raise SystemExit(1)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("hat", nargs="?", type=Path, help="omit to place the two files manually")
    binary = parser.parse_args().hat
    main(binary.resolve(strict=True) if binary else None)
