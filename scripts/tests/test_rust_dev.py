"""Offline smoke test for the actual watcher. Requires macOS or Linux file events."""
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import time
import unittest

DEV = Path(__file__).resolve().parents[2] / "dev"


class RustDev(unittest.TestCase):
    def run_dev(self, *args, ok=True):
        result = subprocess.run(
            [str(DEV), *args], env=self.env, cwd=self.root, timeout=15,
            stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True,
        )
        self.assertEqual(result.returncode == 0, ok, result.stdout)
        return result.stdout

    def wait(self, state):
        deadline = time.monotonic() + 8
        while True:
            result = json.loads(self.run_dev("status"))
            if result["state"] == state:
                return result
            if time.monotonic() > deadline:
                self.fail(result)
            time.sleep(0.15)

    def test_watch_and_verify(self):
        with tempfile.TemporaryDirectory() as tmp:
            self.root = Path(tmp).resolve()
            self.env = dict(os.environ, CARGO_NET_OFFLINE="true", RUSTC_WRAPPER="",
                            CARGO_TARGET_DIR=str(self.root / "target"),
                            XDG_CACHE_HOME=str(self.root / "target/cache"))
            src = self.root / "core/src/lib.rs"
            src.parent.mkdir(parents=True)
            (src.parents[1] / "Cargo.toml").write_text(
                '[package]\nname="sample"\nversion="0.1.0"\nedition="2021"\n'
            )
            src.write_text("pub fn value() -> u8 { 0 }\n")
            self.root = src.parents[1]
            self.run_dev("check")
            self.root = self.root.parent
            (self.root / "Cargo.toml").write_text('[workspace]\nmembers=["core","app"]\nresolver="2"\n')
            app = self.root / "app"
            (app / "src").mkdir(parents=True)
            (app / "Cargo.toml").write_text(
                '[package]\nname="consumer"\nversion="0.1.0"\nedition="2021"\n'
                '[dependencies]\nsample={path="../core"}\n'
            )
            (app / "src/lib.rs").write_text("#[test] fn result() { assert_eq!(sample::value(), 1); }\n")
            try:
                self.run_dev("start", "sample")
                first = self.wait("passed")
                self.run_dev("start", "sample")
                self.run_dev("start", "consumer", ok=False)
                self.assertEqual(self.wait("passed")["pid"], first["pid"])
                src.write_text("pub fn value() -> u8 { missing }\n")
                self.wait("failed")
                details = self.run_dev("errors", ok=False)
                error = json.loads(details.splitlines()[1])
                self.assertEqual(error["severity"], "error")
                self.assertEqual(error["file"], "core/src/lib.rs")
                self.assertEqual(error["line"], 1)
                self.assertGreater(error["column"], 0)
                self.assertIn("missing", error["message"])
                src.write_text("pub fn value() -> u8 { 0 }\n")
                self.wait("passed")
                self.assertNotIn("missing", self.run_dev("errors"))
                self.assertIn("result", self.run_dev("test", "consumer", "result", ok=False))
                self.run_dev("test", "consumer", "no_such_test", ok=False)
                src.write_text("pub fn value() -> u8 { return 1; }\n")
                self.run_dev("test", "consumer", "result")
                self.assertIn("return", self.run_dev("lint", "sample", ok=False))
                src.write_text("pub fn value() -> u8 {\n    1\n}\n")
                self.env["TOKIO_WORKER_THREADS"] = "4"
                expected = "1" if sys.platform == "darwin" else "4"
                (app / "src/lib.rs").write_text(
                    "#[test]\nfn result() {\n    assert_eq!(sample::value(), 1);\n"
                    '    let threads = std::env::var("TOKIO_WORKER_THREADS").unwrap();\n'
                    '    if std::env::var_os("NEXTEST").is_some() {\n'
                    f'        assert_eq!(threads, "{expected}");\n'
                    '    } else {\n        assert_eq!(threads, "4");\n    }\n}\n'
                )
                self.run_dev("verify-all")
                self.run_dev("stop")
                self.run_dev("start", "consumer", "--job", "test", "--filter", "result")
                self.wait("passed")
                self.run_dev("stop")
                self.run_dev("start", "consumer", "--job", "test", "--filter", "missing")
                self.wait("failed")
                self.run_dev("stop")
                self.run_dev("test", "consumer", "result", "--cargo")
                self.run_dev("test", "consumer", "missing", "--cargo", ok=False)
                for cmd in (["init", "-q"], ["add", "Cargo.toml", "core/src", "core/Cargo.toml",
                            "app/src", "app/Cargo.toml", "Cargo.lock"],
                            ["-c", "user.email=test@example.invalid", "-c", "user.name=probe",
                             "-c", "commit.gpgsign=false", "commit", "-qm", "base"]):
                    subprocess.run(["git", *cmd], cwd=self.root, check=True)
                (self.root / ".git/info/exclude").write_text("target/\ncore/Cargo.lock\n")
                src.write_text(src.read_text() + "\n")
                output = self.run_dev("test-affected")
                self.assertIn("-p consumer", output)
                self.assertIn("-p sample", output)
            finally:
                self.run_dev("stop")
            self.run_dev("stop")
            self.wait("stopped")


if __name__ == "__main__":
    unittest.main()
