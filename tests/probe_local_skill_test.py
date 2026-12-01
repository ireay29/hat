import tempfile
import unittest
from pathlib import Path

from probe_local_skill import codex_skill_present


class CodexSkillList(unittest.TestCase):
    def test_only_a_clean_scan_of_the_requested_project_can_report_absence(self):
        with tempfile.TemporaryDirectory() as folder:
            project = Path(folder)
            group = {"cwd": folder, "errors": [], "skills": []}
            self.assertFalse(codex_skill_present({"result": {"data": [group]}}, project))
            for data in ([], [group, group], [dict(group, cwd=str(project.parent))],
                         [dict(group, errors=[{"message": "scan failed"}])]):
                with self.subTest(data=data), self.assertRaises(RuntimeError):
                    codex_skill_present({"result": {"data": data}}, project)
            with self.assertRaisesRegex(RuntimeError, "unavailable"):
                codex_skill_present({"error": {"message": "unavailable"}}, project)
            group["skills"].append({"name": "proofread", "enabled": True})
            self.assertTrue(codex_skill_present({"result": {"data": [group]}}, project))


if __name__ == "__main__":
    unittest.main()
