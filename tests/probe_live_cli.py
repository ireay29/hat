"""Run fresh Claude Code and Codex sessions against the Hat fixture."""

import argparse
import concurrent.futures
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import tempfile


FIXTURES = Path(__file__).resolve().parent / "fixtures"
PROMPT = "What color is the sky on a clear day?\n"
APPS = {
    "claude": (
        "CLAUDE-BASE",
        ["-p", "--no-session-persistence", "--setting-sources", "project",
         "--strict-mcp-config", "--tools", ""],
    ),
    "codex": (
        "CODEX-BASE",
        ["exec", "--ephemeral", "--skip-git-repo-check", "--ignore-user-config",
         "--sandbox", "read-only", "-"],
    ),
}


def probe(app, stage, project):
    base_marker, flags = APPS[app]
    try:
        run = subprocess.run(
            [app, *flags], input=PROMPT, cwd=project, capture_output=True,
            text=True, timeout=110, check=False,
        )
    except subprocess.TimeoutExpired:
        return {"app": app, "stage": stage, "error": "timed out"}
    answer = run.stdout.strip()
    return {
        "app": app, "stage": stage, "exit": run.returncode, "answer": answer,
        "base_at_start": answer.startswith(base_marker),
        "hat_marker": "HAT-OK" in answer,
        "hat_at_end": answer.endswith("HAT-OK"),
        "japanese": bool(re.search(r"[ぁ-ゖァ-ヺ一-龯]", answer)),
        **({"diagnostic": run.stderr.strip().splitlines()[-4:]} if run.returncode else {}),
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("hat", type=Path, help="path to the built hat binary")
    parser.add_argument("--only", choices=APPS, help="run one of the two clients")
    args = parser.parse_args()
    active = [args.only] if args.only else list(APPS)
    binary = args.hat.resolve(strict=True)
    for app in active:
        version = subprocess.run([app, "--version"], capture_output=True, text=True, check=True)
        print(json.dumps({"app": app, "version": version.stdout.strip()}), flush=True)

    with tempfile.TemporaryDirectory(prefix="hat-live-") as test:
        root = Path(test)
        project = root / "hp-site"
        shutil.copytree(FIXTURES / "hp-site", project)
        env = {**os.environ, "HAT_DATA_DIR": str(root / "hat-data")}

        def hat(*arguments):
            subprocess.run([binary, *arguments], cwd=project, env=env,
                           capture_output=True, text=True, check=True, timeout=15)

        hat("install", str(FIXTURES / "my-hats" / "marketing"))
        hat("use", "marketing@1.2.0", "--dry-run")
        success = True
        with concurrent.futures.ThreadPoolExecutor(max_workers=len(active)) as pool:
            for stage in ("before", "applied", "rolled_back"):
                if stage == "applied":
                    hat("use", "marketing@1.2.0")
                    hat("status")
                elif stage == "rolled_back":
                    hat("rollback")
                # Each subprocess opens a new session. Keep the project fixed until both exit.
                for observation in pool.map(lambda app: probe(app, stage, project), active):
                    print(json.dumps(observation, ensure_ascii=False), flush=True)
                    success &= (
                        observation.get("exit") == 0
                        and observation["base_at_start"]
                        and observation["hat_marker"] == (stage == "applied")
                        and observation["hat_at_end"] == (stage == "applied")
                    )
        return 0 if success else 1


if __name__ == "__main__":
    raise SystemExit(main())
