"""Exercise the README and installer against a local release archive."""

import hashlib
import os
from pathlib import Path
import re
import subprocess
import tempfile
import unittest
import zipfile


ROOT = Path(__file__).resolve().parents[1]
VERSION = re.search(r"^    version=(\S+)$", (ROOT / "install.sh").read_text(), re.M)[1]
README_COMMANDS = re.findall(r"\x60\x60\x60sh\n(\(\n.*?\n\))\n\x60\x60\x60", (ROOT / "README.md").read_text(), re.S)


class Installer(unittest.TestCase):
    def setUp(self):
        folder = tempfile.TemporaryDirectory(prefix="hat-installer-test-")
        self.addCleanup(folder.cleanup)
        self.root = Path(folder.name)
        self.home = self.root / "home"
        self.destination = self.home / ".local/bin/hat"
        self.bin = self.root / "fixture-bin"
        self.bin.mkdir()
        self.archive = self.root / "release.zip"
        self.binary = f"#!/bin/sh\nprintf '%s\\n' 'hat {VERSION}'\n".encode()
        with zipfile.ZipFile(self.archive, "w") as archive:
            archive.writestr("hat", self.binary)
        self.script = self.root / "install.sh"
        self.script.write_text(re.sub(
            r"(?m)^    zip_sha256=[0-9a-f]{64}$",
            f"    zip_sha256={hashlib.sha256(self.archive.read_bytes()).hexdigest()}",
            (ROOT / "install.sh").read_text().replace(
                "975d11d5e957a73884dbc19eb33f802ee7b9210ef13263d048dd6b41d4dfb6d2",
                hashlib.sha256(b"original executable").hexdigest()),
        ))
        self.write_command("uname", "echo Darwin arm64\n")
        self.write_command("curl", """
case "$2" in
    */install.sh)
        cp "$HAT_FIXTURE_SCRIPT" "$4"
        [ "$HAT_FIXTURE_FAILURE" != script ] ;;
    *.zip)
        case "$HAT_FIXTURE_FAILURE" in
            download) exit 22 ;;
            checksum) printf 'different bytes' > "$4" ;;
            *) cp "$HAT_FIXTURE_ARCHIVE" "$4" ;;
        esac ;;
    *) exit 2 ;;
esac
""")

    def write_command(self, name, body):
        path = self.bin / name
        path.write_text("#!/bin/sh\nset -eu\n" + body)
        path.chmod(0o700)

    def execute_readme(self, upgrade=False, failure=""):
        env = {
            **os.environ,
            "HOME": str(self.home),
            "PATH": os.pathsep.join([str(self.bin), os.environ["PATH"]]),
            "HAT_FIXTURE_ARCHIVE": str(self.archive),
            "HAT_FIXTURE_SCRIPT": str(self.script),
            "HAT_FIXTURE_FAILURE": failure,
        }
        return subprocess.run(["sh", "-c", README_COMMANDS[int(upgrade)]],
                              env=env, capture_output=True, timeout=10)

    def test_download_failure_stops_before_executing_a_partial_script(self):
        outcome = self.execute_readme(failure="script")
        self.assertNotEqual(outcome.returncode, 0)
        self.assertFalse(self.destination.parent.exists())

    def test_valid_archive_installs_and_can_be_installed_again(self):
        for _ in range(2):
            outcome = self.execute_readme()
            self.assertEqual(outcome.returncode, 0, outcome.stderr)
            self.assertEqual(self.destination.read_bytes(), self.binary)

    def test_upgrade_preserves_the_original_until_the_archive_passes_verification(self):
        self.destination.parent.mkdir(parents=True)
        self.destination.write_bytes(b"original executable")
        self.destination.chmod(0o700)
        for upgrade, failure, reason in [
            (False, "", b"--upgrade"),
            (True, "download", b"download the release ZIP"),
            (True, "checksum", b"SHA-256"),
        ]:
            outcome = self.execute_readme(upgrade, failure)
            self.assertNotEqual(outcome.returncode, 0)
            self.assertIn(reason, outcome.stderr)
            self.assertEqual(self.destination.read_bytes(), b"original executable")
        outcome = self.execute_readme(upgrade=True)
        self.assertEqual(outcome.returncode, 0, outcome.stderr)
        self.assertEqual(self.destination.read_bytes(), self.binary)

    def test_upgrade_preserves_a_non_executable_file(self):
        self.destination.parent.mkdir(parents=True)
        self.destination.write_bytes(b"personal notes")
        self.destination.chmod(0o600)
        outcome = self.execute_readme(upgrade=True)
        self.assertNotEqual(outcome.returncode, 0)
        self.assertIn(b"regular executable", outcome.stderr)
        self.assertEqual(self.destination.read_bytes(), b"personal notes")
        self.assertEqual(self.destination.stat().st_mode & 0o777, 0o600)

    def test_upgrade_preserves_unknown_executables_and_symlinks(self):
        self.destination.parent.mkdir(parents=True)
        marker = self.root / "executed"
        unknown = f"#!/bin/sh\ntouch '{marker}'\necho 'hat 0.1.0'\n".encode()
        self.destination.write_bytes(unknown)
        self.destination.chmod(0o755)
        self.assertIn(b"Unrecognized executable", self.execute_readme(upgrade=True).stderr)
        self.assertEqual(self.destination.read_bytes(), unknown)
        self.assertFalse(marker.exists())
        other = self.root / "other"
        self.destination.rename(other)
        self.destination.symlink_to(other)
        self.assertNotEqual(self.execute_readme(upgrade=True).returncode, 0)
        self.assertTrue(self.destination.is_symlink())
        self.assertEqual(other.read_bytes(), unknown)


if __name__ == "__main__":
    unittest.main()
