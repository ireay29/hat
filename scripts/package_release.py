"""Build the Apple Silicon release ZIP and generate notices from its locked dependencies.

Run with the matching rust-src component installed: python3 scripts/package_release.py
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


def dependency_notices(metadata, root):
    sections = []
    packages = {pkg["id"]: pkg for pkg in metadata["packages"]}
    dependencies = {node["id"]: [d["pkg"] for d in node["deps"] if
                                 any(kind["kind"] != "dev" for kind in d["dep_kinds"])]
                    for node in metadata["resolve"]["nodes"]}
    needed = set()
    pending = list(dependencies[root])
    while pending:
        dep = pending.pop()
        if dep not in needed:
            needed.add(dep)
            pending.extend(dependencies[dep])
    for pkg in sorted((packages[dep] for dep in needed), key=lambda p: (p["name"], p["version"])):
        if pkg["source"] is None:  # In-tree Rust code is covered by the standard library notice.
            continue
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
    return ("\n" + "=" * 65 + "\n").join(sections)


def standard_library_notices():
    compiler = os.environ.get("RUSTC", "rustc")
    sysroot = Path(subprocess.check_output([compiler, "--print", "sysroot"], cwd=ROOT, text=True).strip())
    library = sysroot / "lib/rustlib/src/rust/library"
    if not (library / "Cargo.lock").is_file():
        raise ValueError("Install rust-src for the release toolchain before packaging Hat.")
    docs = next((p for p in (sysroot / "share/doc/rust", sysroot / "share/doc/rustc")
                 if (p / "COPYRIGHT-library.html").is_file()), None)
    if docs is None:
        raise ValueError("Missing COPYRIGHT-library.html in the release toolchain.")
    # Compiler distributions can omit third-party notices or optional backtrace
    # crates from their HTML. Resolve std's own lockfile for the release target.
    cmd = ["cargo", "metadata", "--locked", "--format-version", "1", "--filter-platform", TARGET,
           "--manifest-path", str(library / "Cargo.toml"), "--features", "std/backtrace"]
    vendor = library / "vendor"
    if vendor.is_dir():
        cmd += ["--config", 'source.crates-io.replace-with="std-vendor"',
                "--config", f"source.std-vendor.directory={json.dumps(str(vendor))}"]
    # Rust's own manifest uses Cargo's internal features, even on stable.
    meta = json.loads(subprocess.check_output(cmd, cwd=ROOT, env={**os.environ, "RUSTC_BOOTSTRAP": "1"}))
    std = next(p["id"] for p in meta["packages"] if p["name"] == "std" and p["source"] is None)
    mit = next((p for p in (docs / "LICENSE-MIT", sysroot / "LICENSE-MIT", docs / "licenses/MIT.txt")
                if p.is_file()), None)
    if mit is None:
        raise ValueError("Missing Rust MIT license in the release toolchain.")
    return ((docs / "COPYRIGHT-library.html").read_bytes(),
            mit.read_text(encoding="utf-8") + "\n" + dependency_notices(meta, std))


def build():
    metadata = json.loads(subprocess.check_output(
        ["cargo", "metadata", "--locked", "--format-version", "1", "--filter-platform", TARGET], cwd=ROOT))
    app = next(p for p in metadata["packages"] if p["id"] == metadata["resolve"]["root"])
    copyright_html, std_notices = standard_library_notices()
    notices = (f"Hat v{app['version']} — third-party license notices\n\n"
               + dependency_notices(metadata, app["id"]) + "\n\nRust standard library\n\n"
               + std_notices).encode()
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
               ("THIRD-PARTY-NOTICES.txt", 0o644, notices),
               ("COPYRIGHT-library.html", 0o644, copyright_html)]
    for resource in ("assets/hat-banner.png", "tests/fixtures/my-hats/editor/agents/reviewer.yaml",
                 "tests/fixtures/my-hats/docs/mcp/internal-docs.yaml"):
        entries.append((resource, 0o644, (ROOT / resource).read_bytes()))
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
