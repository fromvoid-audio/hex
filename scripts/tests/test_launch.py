"""Exercise the launcher using fixture-owned git and cargo commands."""
import importlib.util
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import unittest

REPO = Path(__file__).resolve().parents[2]
SCRIPT = REPO / "launch"
RUNNER = Path("scripts/run-desktop.sh")


class NativeLaunchSourceTests(unittest.TestCase):
    def test_native_build_isolates_unrelated_edits_and_refuses_changed_helper_sources(self):
        spec = importlib.util.spec_from_file_location(
            "prepare_launch_discovery", REPO / "scripts/prepare-launch-discovery.py")
        launcher = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(launcher)
        with tempfile.TemporaryDirectory() as temp:
            checkout, staging = Path(temp) / "checkout", Path(temp) / "staging"
            checkout.mkdir()
            staging.mkdir()

            def git(*args, root=checkout):
                return subprocess.check_output(["git", *args], cwd=root, text=True).strip()

            git("init", "--quiet")
            tracked = checkout / "crates/hex-plugin-scan/native/helper.cpp"
            tracked.parent.mkdir(parents=True)
            unrelated = checkout / ".gitignore"
            unrelated.write_text("/artifacts/\n")
            tracked.write_text("original\n")
            git("add", ".")
            git("-c", "user.name=Fixture", "-c", "user.email=fixture@example.invalid",
                "commit", "--quiet", "-m", "Original")
            self.assertEqual(launcher.native_source_checkout(checkout, staging), checkout)
            untracked = checkout / "research-note.md"
            untracked.write_text("unpublished\n")
            source = launcher.native_source_checkout(checkout, staging)
            self.assertEqual(git("rev-parse", "HEAD", root=source), git("rev-parse", "HEAD"))
            self.assertEqual(git("status", "--porcelain", root=source), "")
            self.assertFalse((source / untracked.name).exists())
            self.assertEqual(untracked.read_text(), "unpublished\n")
            unrelated.write_text("/artifacts/\n/dist/\n")
            shutil.rmtree(source)
            source = launcher.native_source_checkout(checkout, staging)
            self.assertEqual((source / unrelated.name).read_text(), "/artifacts/\n")
            self.assertIn("/dist/", unrelated.read_text())
            tracked.write_text("changed\n")
            with self.assertRaisesRegex(launcher.delivery.DeliveryError, "unmodified native helper sources"):
                launcher.native_source_checkout(checkout, staging)


class LaunchTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name) / "checkout with spaces"
        self.root.mkdir()
        (self.root / ".git").mkdir()
        shutil.copy2(SCRIPT, self.root / "launch")
        (self.root / RUNNER.parent).mkdir()
        shutil.copy2(REPO / RUNNER, self.root / RUNNER)
        default_bundle = Path("artifacts/stable builds/hex.app")
        (self.root / "scripts/hex-test-build.json").write_text(
            '{"app_path": "artifacts/stable builds/hex.app"}\n'
        )
        self.bundled_executable = self.install_fixture_bundle(self.root / default_bundle)
        self.bin = Path(self.temp.name) / "bin"
        self.bin.mkdir()
        self.trace = Path(self.temp.name) / "trace"
        for name in ("git", "cargo"):
            fake = self.bin / name
            fake.write_text(
                '#!/bin/sh\nprintf "%s\\n" "' + name + '" "$(pwd)" "$@" "--end--" >> "$TRACE"\n'
                + ('if [ "$1" = rev-parse ]; then printf "%s\\n" "${FIXTURE_COMMON_DIR:-.git}"; fi\n'
                   'if [ -n "${UPDATED_RUNNER:-}" ]; then mv "$UPDATED_RUNNER" scripts/run-desktop.sh; fi\n'
                   if name == "git" else '')
                + ('printf "%s\\n" "$HEX_LAUNCH_DISCOVERY_APP" "$HEX_LAUNCH_INSTANCE_APP" > "$TOOLS_TRACE"\n'
                   if name == "cargo" else '')
                + 'exit "${' + name.upper() + '_EXIT:-0}"\n'
            )
            fake.chmod(0o755)
        (self.bin / "uname").write_text(
            '#!/bin/sh\ncase "$1" in -s) echo "${HOST_OS:-Darwin}";; -m) echo arm64;; esac\n'
        )
        (self.bin / "python3").write_text(
            '#!/bin/sh\nif [ "$1" = -c ]; then exec "$REAL_PYTHON" "$@"; fi\n'
            'printf "%s\\n" "$*" >> "$PREPARE_TRACE"\n'
            'if [ "$2" = --instance ]; then\n'
            '    [ "$INSTANCE_EXIT" = 1 ] && exit 1\n'
            '    printf "%s\\n" "$INSTANCE_APP"\n'
            '    exit\n'
            'fi\n'
            'if [ "${PREPARE_EXIT:-0}" != 0 ]; then echo "scanner unavailable" >&2; exit 1; fi\n'
            'printf "%s\\n" "$TOOLS_APP"\n'
        )
        for name in ("uname", "python3"):
            (self.bin / name).chmod(0o755)
        self.tools_trace = Path(self.temp.name) / "tools-trace"
        self.prepare_trace = Path(self.temp.name) / "prepare-trace"
        self.tools_app = self.root / "discovery tools" / "hex.app"
        self.instance_app = self.root / "instance tools" / "hex.app"
        self.env = dict(os.environ, PATH=f"{self.bin}:{os.environ['PATH']}", TRACE=str(self.trace),
                        REAL_PYTHON=shutil.which("python3"),
                        TOOLS_TRACE=str(self.tools_trace), PREPARE_TRACE=str(self.prepare_trace),
                        TOOLS_APP=str(self.tools_app), INSTANCE_APP=str(self.instance_app),
                        HEX_LAUNCH_DISCOVERY_APP="", HEX_LAUNCH_INSTANCE_APP="")
        self.env.pop("HEX_DEV_APP_PATH", None)
        self.env.pop("HOST_OS", None)

    def install_fixture_bundle(self, app):
        executable = app / "Contents/MacOS/hex"
        executable.parent.mkdir(parents=True)
        executable.write_text(
            '#!/bin/sh\nprintf "%s\\n" "$0" "$(pwd)" "$@" >> "$TRACE"\n'
            'exit "${APP_EXIT:-0}"\n'
        )
        executable.chmod(0o755)
        return executable

    def run_launch(self, *args, **env):
        return subprocess.run([str(self.root / "launch"), *args], cwd=self.bin,
                              env=dict(self.env, **env), capture_output=True, text=True)

    def test_runs_configured_macos_bundle_without_pull_or_build(self):
        result = self.run_launch("--diagnostics=off", "project with spaces.hex", APP_EXIT="24")
        self.assertEqual(result.returncode, 24, result.stderr)
        self.assertEqual(self.trace.read_text().splitlines(), [
            "git", str(self.root), "rev-parse", "--git-common-dir", "--end--",
            str(self.bundled_executable.resolve()), str(self.root),
            "--diagnostics=off", "project with spaces.hex",
        ])
        self.assertFalse(self.prepare_trace.exists())

    def test_runs_explicit_macos_bundle_from_environment(self):
        app = self.bin / "custom hex.app"
        executable = self.install_fixture_bundle(app)
        result = self.run_launch(HEX_DEV_APP_PATH=str(app))
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.trace.read_text().splitlines(), [str(executable), str(self.root)])

    def test_linked_checkout_runs_primary_checkouts_bundle(self):
        primary = self.bin / "primary checkout"
        common = primary / ".git"
        common.mkdir(parents=True)
        executable = self.install_fixture_bundle(primary / "artifacts/stable builds/hex.app")
        result = self.run_launch(FIXTURE_COMMON_DIR=str(common))
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.trace.read_text().splitlines()[-2:],
                         [str(executable.resolve()), str(self.root)])

    def test_missing_bundle_reports_the_path_and_how_to_run_from_source(self):
        self.bundled_executable.unlink()
        result = self.run_launch()
        self.assertEqual(result.returncode, 1)
        self.assertIn(str(self.bundled_executable.parents[2].resolve()), result.stderr)
        self.assertIn("./launch --source", result.stderr)
        self.assertEqual(self.trace.read_text().splitlines(), [
            "git", str(self.root), "rev-parse", "--git-common-dir", "--end--",
        ])

    def test_non_macos_defaults_to_source_launch(self):
        result = self.run_launch("--diagnostics=off", HOST_OS="Linux")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.trace.read_text().splitlines(), [
            "git", str(self.root), "pull", "--end--",
            "cargo", str(self.root), "run", "-r", "--", "--diagnostics=off", "--end--",
        ])
        self.assertFalse(self.prepare_trace.exists())

    def test_pulls_then_runs_release_and_forwards_arguments_in_checkout(self):
        result = self.run_launch("--source", "--diagnostics=off", "path with spaces")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.trace.read_text().splitlines(), [
            "git", str(self.root), "pull", "--end--",
            "cargo", str(self.root), "run", "-r", "--", "--diagnostics=off", "path with spaces", "--end--",
        ])
        self.assertEqual(self.prepare_trace.read_text().splitlines(), [
            "scripts/prepare-launch-discovery.py",
            "scripts/prepare-launch-discovery.py --instance",
        ])
        self.assertEqual(self.tools_trace.read_text().splitlines(), [
            str(self.tools_app), str(self.instance_app),
        ])

    def test_runs_the_desktop_script_installed_by_pull(self):
        (self.root / RUNNER).write_text("#!/bin/sh\nexit 19\n")
        updated = self.root / "incoming runner"
        updated.write_text(
            '#!/bin/sh\nexport HEX_LAUNCH_INSTANCE_APP="$INSTANCE_APP"\n'
            'exec cargo run -r -- "$@"\n'
        )
        result = self.run_launch("--source", "path with spaces", UPDATED_RUNNER=str(updated))
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.tools_trace.read_text().splitlines(), ["", str(self.instance_app)])
        self.assertEqual(self.trace.read_text().splitlines(), [
            "git", str(self.root), "pull", "--end--",
            "cargo", str(self.root), "run", "-r", "--", "path with spaces", "--end--",
        ])

    def test_pull_failure_stops_before_running_cargo(self):
        result = self.run_launch("--source", GIT_EXIT="17")
        self.assertEqual(result.returncode, 17)
        self.assertEqual(self.trace.read_text().splitlines(), ["git", str(self.root), "pull", "--end--"])
        self.assertFalse(self.prepare_trace.exists())

    def test_prepare_failure_preserves_source_launch_and_clears_an_old_tools_path(self):
        result = self.run_launch("--source", PREPARE_EXIT="1",
                                 HEX_LAUNCH_DISCOVERY_APP=str(self.tools_app))
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("scanner unavailable", result.stderr)
        self.assertEqual(self.tools_trace.read_text().splitlines(), ["", str(self.instance_app)])

    def test_instance_failure_keeps_discovery_and_clears_an_old_instance_path(self):
        result = self.run_launch("--source", INSTANCE_EXIT="1",
                                 HEX_LAUNCH_INSTANCE_APP=str(self.instance_app))
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.tools_trace.read_text().splitlines(), [str(self.tools_app), ""])

    def test_cargo_failure_reaches_the_caller(self):
        result = self.run_launch("--source", CARGO_EXIT="23")
        self.assertEqual(result.returncode, 23)
