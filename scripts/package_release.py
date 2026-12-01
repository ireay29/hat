"""Build the Apple Silicon release ZIP and generate notices from its locked dependencies.

Run from a release checkout with: python3 scripts/package_release.py
The resulting ZIP and its checksum are for the maintainer to review before publishing.
"""

import hashlib
import json
import os
from pathlib import Path
import subprocess
import tempfile
import zipfile


ROOT = Path(__file__).resolve().parents[1]
TARGET = "aarch64-apple-darwin"
NOTICE_NAMES = ("license", "licence", "copying", "copyright", "notice", "unlicense")


def third_party_notices(metadata, app):
    sections = [f"Hat v{app['version']} — third-party license notices\n"]
    packages = {pkg["id"]: pkg for pkg in metadata["packages"]}
    dependencies = {node["id"]: node["dependencies"] for node in metadata["resolve"]["nodes"]}
    needed = set()
    pending = list(dependencies[app["id"]])
    while pending:
        dep = pending.pop()
        if dep not in needed:
            needed.add(dep)
            pending.extend(dependencies[dep])
    for pkg in sorted((packages[dep] for dep in needed), key=lambda p: (p["name"], p["version"])):
        source = Path(pkg["manifest_path"]).parent
        files = {f for f in source.rglob("*") if f.is_file() and
                 f.name.lower().startswith(NOTICE_NAMES)}
        if pkg["license_file"]:
            files.add(source / pkg["license_file"])
        if not files:
            raise ValueError(f"Missing license text in {pkg['name']} {pkg['version']}")
        for file in sorted(files):
            sections.append(f"{pkg['name']} {pkg['version']} — {file.relative_to(source)}\n\n"
                            + file.read_text(encoding="utf-8").rstrip() + "\n")
    return ("\n" + "=" * 65 + "\n").join(sections).encode()


def build():
    metadata = json.loads(subprocess.check_output(
        ["cargo", "metadata", "--locked", "--format-version", "1", "--filter-platform", TARGET], cwd=ROOT))
    app = next(p for p in metadata["packages"] if p["id"] == metadata["resolve"]["root"])
    notices = third_party_notices(metadata, app)
    subprocess.run(["cargo", "build", "--locked", "--release", "--target", TARGET, "--bin", "hat"],
                   cwd=ROOT, check=True)
    target = Path(metadata["target_directory"])
    binary = target / TARGET / "release/hat"
    folder = target / "dist"
    folder.mkdir(exist_ok=True)
    path = folder / f"hat-{app['version']}-macos-arm64.zip"
    entries = [("hat", 0o755, binary.read_bytes()),
               ("README.md", 0o644, (ROOT / "README.md").read_bytes()),
               ("LICENSE", 0o644, (ROOT / "LICENSE").read_bytes()),
               ("THIRD-PARTY-NOTICES.txt", 0o644, notices)]
    with tempfile.NamedTemporaryFile(dir=folder) as temp:
        with zipfile.ZipFile(temp, "w") as archive:
            for name, mode, data in entries:
                info = zipfile.ZipInfo(name)  # Fixed timestamp and Unix permissions.
                info.create_system = 3
                info.external_attr = (0o100000 | mode) << 16
                archive.writestr(info, data, compress_type=zipfile.ZIP_DEFLATED, compresslevel=9)
        temp.flush()
        temp.seek(0)
        checksum = hashlib.sha256(temp.read()).hexdigest()
        # Refuse to replace a different archive for the same version.
        try:
            os.link(temp.name, path)
        except FileExistsError:
            if hashlib.sha256(path.read_bytes()).hexdigest() != checksum:
                raise ValueError(f"A different archive already exists at {path}")
    print(f"{checksum}  {path}")
    print(f"{hashlib.sha256(entries[0][2]).hexdigest()}  hat (installer upgrade checksum)")


if __name__ == "__main__":
    build()
