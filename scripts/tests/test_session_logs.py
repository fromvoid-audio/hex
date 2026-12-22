"""Audit lifecycle evidence without treating an incomplete tail as a crash."""
import os
from pathlib import Path
import runpy
import tempfile
import unittest

audit = runpy.run_path(str(Path(__file__).resolve().parents[1] / "session_logs.py"))["audit"]


class SessionLogs(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.root = Path(directory.name)
        self.base = f"session-100-{os.getpid()}"

    def segment(self, text, suffix="", number=0):
        (self.root / f"{self.base}{suffix}.log").write_text(
            f"session_started log_schema=3 session={self.base} pid={os.getpid()} segment={number}\n{text}"
        )

    def test_active_pid_and_interrupted_session(self):
        self.segment("event kind=edit\n")
        self.assertEqual(audit(self.root, lambda _: True), {self.base: "pid present"})
        self.assertEqual(audit(self.root, lambda _: False), {self.base: "unfinished, cause unknown"})
        self.assertEqual(audit(self.root, lambda _: None), {self.base: "process unknown"})

    def test_rotation_and_missing_active_file(self):
        self.segment("event kind=edit\n", ".1")
        self.assertEqual(audit(self.root), {self.base: "active segment missing"})
        self.segment("session_finished elapsed_nanos=10 failed=false statistics=LogStatistics { write_failed: 0 }\n", number=1)
        self.assertEqual(audit(self.root), {self.base: "finished"})

    def test_truncated_finish_is_not_a_completed_session(self):
        self.segment("session_finished elapsed_nanos=10 failed=false")
        self.assertEqual(audit(self.root, lambda _: False), {self.base: "incomplete tail"})

    def test_failure_is_separate_from_process_exit(self):
        self.segment("session_finished elapsed_nanos=10 failed=true statistics=LogStatistics { write_failed: 1 }\n")
        self.assertEqual(audit(self.root), {self.base: "log write failure"})

    def test_event_text_cannot_forge_finish_or_failure(self):
        self.segment("event context=session_finished failed=false write_failed: 1\n")
        self.assertEqual(audit(self.root, lambda _: False), {self.base: "unfinished, cause unknown"})

    def test_mismatched_header_is_not_a_completed_session(self):
        (self.root / f"{self.base}.log").write_text(
            "session_started session=other\nsession_finished failed=false\n"
        )
        self.assertEqual(audit(self.root), {self.base: "unverified header"})

    def test_unrelated_log_and_symlink_are_ignored(self):
        self.segment("event kind=edit\n")
        path = self.root / f"{self.base}.log"
        (self.root / "session-200-123.log").symlink_to(path)
        (self.root / "notes.log").write_text("private")
        self.assertEqual(list(audit(self.root)), [self.base])

    @unittest.skipUnless(os.name == "posix", "process probe is POSIX only")
    def test_running_process_with_partial_tail(self):
        self.segment("event kind=edit")
        self.assertEqual(audit(self.root), {self.base: "pid present"})
