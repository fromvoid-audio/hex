"""Offline checks for publishing the online manual with a public Hex release."""
from contextlib import redirect_stderr, redirect_stdout
import io
import json
import os
from pathlib import Path
import re
import runpy
import subprocess
import sys
import unittest
from unittest.mock import patch


ROOT = Path(__file__).resolve().parents[2]


class ManualDeploymentTests(unittest.TestCase):
    def test_only_publication_hooks_deploy_the_manual(self):
        config = (ROOT / "release.toml").read_text()
        section = re.search(r"(?ms)^\[hooks\]\n(.*?)(?:^\[|\Z)", config)
        self.assertIsNotNone(section, "publishing must trigger the online manual updater")
        hooks = dict(re.findall(r"^(post_\w+)\s*=\s*(.+)$", section[1], re.MULTILINE))
        for phase in ("post_release", "post_publish"):
            self.assertIn(["python3", "scripts/deploy-manual.py", "{tag}"], json.loads(hooks[phase]))
        self.assertNotIn("deploy-manual.py", hooks.get("post_package", ""))

    def run_hook(self, *responses, draft=False):
        output = io.StringIO()
        with patch.dict(os.environ, {"SHIP_DRAFT": "true" if draft else "false"}), \
                patch.object(sys, "argv", ["deploy-manual.py", "v1.2.3"]), \
                patch("subprocess.check_output", side_effect=responses) as run, \
                redirect_stderr(output), redirect_stdout(output), self.assertRaises(SystemExit) as result:
            runpy.run_path(str(ROOT / "scripts/deploy-manual.py"), run_name="__main__")
        self.commands = [call.args[0] for call in run.call_args_list]
        self.output = output.getvalue()
        return result.exception.code

    stable = json.dumps({"isDraft": False, "isPrerelease": False})

    @staticmethod
    def latest(tag="v1.2.3", digest="sha256:" + "ab" * 32, state="uploaded"):
        return json.dumps({"tagName": tag, "assets": [
            {"name": "hex-manual.pdf", "state": "uploaded", "digest": "sha256:" + "cd" * 32},
            {"name": "hex-manual-web.tar.gz", "state": state, "digest": digest},
        ]})

    def test_latest_release_uses_web_archive_and_requires_matching_receipt(self):
        self.assertEqual(self.run_hook(self.stable, self.latest(), "ab" * 8 + "\n"), 0)
        self.assertEqual([cmd[0] for cmd in self.commands], ["gh", "gh", "ssh"])
        self.assertIn("v1.2.3", self.commands[0])
        self.assertNotIn("v1.2.3", self.commands[1])
        self.assertEqual(self.commands[2][-2:], ["fromvoid-hex-manual", "deploy"])
        self.assertIn("https://fromvoid.dev/hex/manual/", self.output)

    def test_drafts_and_prereleases_do_not_connect_to_the_site(self):
        self.assertEqual(self.run_hook(draft=True), 0)
        self.assertEqual(self.commands, [])
        for field in ("isDraft", "isPrerelease"):
            selected = json.loads(self.stable)
            selected[field] = True
            with self.subTest(field=field):
                self.assertEqual(self.run_hook(json.dumps(selected)), 0)
                self.assertEqual([cmd[0] for cmd in self.commands], ["gh"])

    def test_stale_tag_or_unavailable_web_archive_stops_before_ssh(self):
        for latest in (self.latest("v1.2.4"), self.latest(digest=None), self.latest(state="new"),
                       self.latest(digest="sha256:abcd"), json.dumps({"tagName": "v1.2.3", "assets": []})):
            with self.subTest(latest=latest):
                self.assertEqual(self.run_hook(self.stable, latest), 1)
                self.assertEqual([cmd[0] for cmd in self.commands], ["gh", "gh"])

    def test_failed_or_stale_update_reports_a_manual_only_retry(self):
        for response in ("cd" * 8, "", subprocess.CalledProcessError(1, ["ssh"]),
                         subprocess.TimeoutExpired(["ssh"], 330)):
            with self.subTest(response=response):
                self.assertEqual(self.run_hook(self.stable, self.latest(), response), 1)
                self.assertIn("python3 scripts/deploy-manual.py v1.2.3", self.output)
                self.assertNotIn("Deployed Hex", self.output)
