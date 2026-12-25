"""Exercise the launcher using fixture-owned git and cargo commands."""
import importlib.util
import json
import os
from pathlib import Path
import shutil
import sys
import subprocess
import tempfile
import unittest

REPO = Path(__file__).resolve().parents[2]
SCRIPT = REPO / "launch"
RUNNER = Path("scripts/run-desktop.sh")
CARGO_RUNNER = Path("scripts/run-cargo-program.sh")
HELPERS = Path("scripts/plugin-helpers.sh")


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
        for script in (RUNNER, CARGO_RUNNER, HELPERS):
            shutil.copy2(REPO / script, self.root / script)
        default_bundle = Path("artifacts/stable builds/hex.app")
        (self.root / "scripts/hex-test-build.json").write_text(
            '{"app_path": "artifacts/stable builds/hex.app"}\n'
        )
        self.bundled_executable = self.install_fixture_bundle(self.root / default_bundle)
        (self.root / "assets/app-icon").mkdir(parents=True)
        (self.root / "assets/app-icon/hex.icns").write_bytes(b"fixture icon")
        shutil.copy2(REPO / "scripts/run-source-bundle.py", self.root / RUNNER.parent)
        self.bin = Path(self.temp.name) / "bin"
        self.bin.mkdir()
        self.trace = Path(self.temp.name) / "trace"
        self.artifact = self.bin / "nonstandard cargo target/hex-desktop"
        self.artifact.parent.mkdir()
        self.artifact.write_text(
            "#!" + sys.executable + "\n"
            "import json, os, plistlib, sys\n"
            "from pathlib import Path\n"
            "exe = Path(sys.argv[0])\n"
            "contents = exe.parents[1]\n"
            "info = plistlib.loads((contents / 'Info.plist').read_bytes())\n"
            "icon = (contents / 'Resources' / info['CFBundleIconFile']).read_bytes()\n"
            "with open(os.environ['BUNDLE_TRACE'], 'w') as stream:\n"
            "    json.dump([str(exe), info, icon.decode(), sys.argv[1:]], stream)\n"
            "sys.exit(int(os.environ.get('APP_EXIT', '0')))\n"
        )
        self.artifact.chmod(0o755)
        self.bundle_trace = self.bin / "bundle-trace"
        for name in ("git", "cargo"):
            fake = self.bin / name
            fake.write_text(
                '#!/bin/sh\nprintf "%s\\n" "' + name + '" "$(pwd)" "$@" "--end--" >> "$TRACE"\n'
                + ('if [ "$1" = rev-parse ]; then printf "%s\\n" "${FIXTURE_COMMON_DIR:-.git}"; fi\n'
                   'if [ -n "${UPDATED_RUNNER:-}" ]; then mv "$UPDATED_RUNNER" scripts/run-desktop.sh; fi\n'
                   if name == "git" else '')
                + ('printf "%s\\n" "$HEX_LAUNCH_DISCOVERY_APP" "$HEX_LAUNCH_INSTANCE_APP" > "$TOOLS_TRACE"\n'
                   if name == "cargo" else '')
                + ('if [ "$1" = build ] && [ "${CARGO_EXIT:-0}" = 0 ]; then cat "$ARTIFACT_EVENT"; fi\n'
                   if name == "cargo" else '')
                + 'exit "${' + name.upper() + '_EXIT:-0}"\n'
            )
            fake.chmod(0o755)
        (self.bin / "uname").write_text(
            '#!/bin/sh\ncase "$1" in -s) echo "${HOST_OS:-Darwin}";; -m) echo arm64;; esac\n'
        )
        (self.bin / "python3").write_text(
            '#!/bin/sh\ncase "$1" in -c|scripts/run-source-bundle.py) exec "$REAL_PYTHON" "$@";; esac\n'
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
        artifact_event = self.bin / "cargo-artifact.json"
        artifact_event.write_text(json.dumps({
            "reason": "compiler-artifact",
            "target": {"name": "hex-desktop"},
            "profile": {"opt_level": "3"},
            "executable": str(self.artifact),
        }) + "\n")
        self.env = dict(os.environ, PATH=f"{self.bin}:{os.environ['PATH']}", TRACE=str(self.trace),
                        REAL_PYTHON=sys.executable, PYTHONPATH=str(REPO / "scripts"),
                        ARTIFACT_EVENT=str(artifact_event), BUNDLE_TRACE=str(self.bundle_trace),
                        TOOLS_TRACE=str(self.tools_trace), PREPARE_TRACE=str(self.prepare_trace),
                        TOOLS_APP=str(self.tools_app), INSTANCE_APP=str(self.instance_app),
                        HEX_LAUNCH_DISCOVERY_APP="", HEX_LAUNCH_INSTANCE_APP="",
                        HEX_CLAP_SDK=str(self.root / "clap sdk"))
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

    def test_macos_default_pulls_builds_and_runs_the_new_bundle(self):
        result = self.run_launch("--diagnostics=off", "project with spaces.hex", APP_EXIT="24")
        self.assertEqual(result.returncode, 24, result.stderr)
        self.assertEqual(self.trace.read_text().splitlines(), [
            "git", str(self.root), "pull", "--ff-only", "--end--",
            "cargo", str(self.root), "build", "--release", "--locked", "-p", "hex-desktop",
            "--bin", "hex-desktop", "--message-format=json-render-diagnostics", "--end--",
        ])
        executable, info, icon, args = json.loads(self.bundle_trace.read_text())
        self.assertEqual(Path(executable).parts[-4:], ("hex.app", "Contents", "MacOS", "hex-desktop"))
        self.assertEqual(info["CFBundleExecutable"], "hex-desktop")
        self.assertEqual(info["CFBundleIdentifier"], "org.portalsurfer.hex.source")
        self.assertEqual(icon, "fixture icon")
        self.assertEqual(args, ["--diagnostics=off", "project with spaces.hex"])
        self.assertEqual(self.tools_trace.read_text().splitlines(), [
            str(self.tools_app), str(self.instance_app),
        ])
        self.assertFalse(Path(executable).parents[2].exists())
        self.assertTrue(self.bundled_executable.is_file())

    def test_macos_bundle_is_not_started_after_a_build_failure(self):
        result = self.run_launch(CARGO_EXIT="23")
        self.assertEqual(result.returncode, 23)
        self.assertFalse(self.bundle_trace.exists())
        self.assertTrue(self.bundled_executable.is_file())

    def test_runs_configured_macos_bundle_without_pull_or_build(self):
        result = self.run_launch("--installed", "--diagnostics=off", "project with spaces.hex", APP_EXIT="24")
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
        result = self.run_launch("--installed", HEX_DEV_APP_PATH=str(app))
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.trace.read_text().splitlines(), [str(executable), str(self.root)])

    def test_linked_checkout_runs_primary_checkouts_bundle(self):
        primary = self.bin / "primary checkout"
        common = primary / ".git"
        common.mkdir(parents=True)
        executable = self.install_fixture_bundle(primary / "artifacts/stable builds/hex.app")
        result = self.run_launch("--installed", FIXTURE_COMMON_DIR=str(common))
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.trace.read_text().splitlines()[-2:],
                         [str(executable.resolve()), str(self.root)])

    def test_missing_bundle_reports_the_path_and_how_to_run_from_source(self):
        self.bundled_executable.unlink()
        result = self.run_launch("--installed")
        self.assertEqual(result.returncode, 1)
        self.assertIn(str(self.bundled_executable.parents[2].resolve()), result.stderr)
        self.assertIn("use ./launch to build", result.stderr)
        self.assertEqual(self.trace.read_text().splitlines(), [
            "git", str(self.root), "rev-parse", "--git-common-dir", "--end--",
        ])

    def test_non_macos_defaults_to_source_launch(self):
        result = self.run_launch("--diagnostics=off", HOST_OS="Linux")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.trace.read_text().splitlines(), [
            "git", str(self.root), "pull", "--ff-only", "--end--",
            "cargo", str(self.root), "run", "-r", "--", "--diagnostics=off", "--end--",
        ])
        self.assertFalse(self.prepare_trace.exists())

    def test_pulls_then_runs_release_and_forwards_arguments_in_checkout(self):
        result = self.run_launch("--source", "--diagnostics=off", "path with spaces")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.trace.read_text().splitlines(), [
            "git", str(self.root), "pull", "--ff-only", "--end--",
            "cargo", str(self.root), "run", "-r", "--", "--diagnostics=off", "path with spaces", "--end--",
        ])
        self.assertEqual(self.prepare_trace.read_text().splitlines(), [
            "scripts/prepare-launch-discovery.py",
            "scripts/prepare-launch-discovery.py --instance",
        ])
        self.assertEqual(self.tools_trace.read_text().splitlines(), [
            str(self.tools_app), str(self.instance_app),
        ])

    def test_source_launch_prepares_clap_from_explicit_sdk(self):
        sdk = Path(self.env["HEX_CLAP_SDK"])
        (sdk / "include/clap").mkdir(parents=True)
        (sdk / "include/clap/clap.h").touch()
        result = self.run_launch("--source")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn(f"build_live_macos.py --sdk {sdk} --output", self.prepare_trace.read_text())

    def test_runs_the_desktop_script_installed_by_pull(self):
        (self.root / RUNNER).write_text("#!/bin/sh\nexit 19\n")
        updated = self.root / "incoming runner"
        updated.write_text(
            '#!/bin/sh\n[ "$1" != --source ] || shift\n'
            'export HEX_LAUNCH_INSTANCE_APP="$INSTANCE_APP"\n'
            'exec cargo run -r -- "$@"\n'
        )
        result = self.run_launch("--source", "path with spaces", UPDATED_RUNNER=str(updated))
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.tools_trace.read_text().splitlines(), ["", str(self.instance_app)])
        self.assertEqual(self.trace.read_text().splitlines(), [
            "git", str(self.root), "pull", "--ff-only", "--end--",
            "cargo", str(self.root), "run", "-r", "--", "path with spaces", "--end--",
        ])

    def test_pull_failure_stops_before_running_cargo(self):
        result = self.run_launch("--source", GIT_EXIT="17")
        self.assertEqual(result.returncode, 17)
        self.assertEqual(self.trace.read_text().splitlines(), ["git", str(self.root), "pull", "--ff-only", "--end--"])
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

    def run_through_cargo(self, program, *args, prepared=False, **env):
        """Start `program` the way `cargo run` does: from the caller's folder."""
        binary = self.root / "target" / program
        binary.parent.mkdir(parents=True, exist_ok=True)
        binary.write_text(
            '#!/bin/sh\nprintf "%s\\n" "$(pwd)" "$@" > "$TRACE"\n'
            'printf "%s\\n" "${HEX_LAUNCH_DISCOVERY_APP-unset}" "${HEX_LAUNCH_INSTANCE_APP-unset}"'
            ' > "$TOOLS_TRACE"\nexit "${APP_EXIT:-0}"\n'
        )
        binary.chmod(0o755)
        env = dict(self.env, **env)
        if not prepared:
            for name in ("HEX_LAUNCH_DISCOVERY_APP", "HEX_LAUNCH_INSTANCE_APP"):
                env.pop(name)
        return subprocess.run([str(self.root / CARGO_RUNNER), str(binary), *args], cwd=self.bin,
                              env=env, capture_output=True, text=True)

    def test_cargo_config_starts_programs_through_the_runner(self):
        config = (REPO / ".cargo/config.toml").read_text()
        # Cargo resolves this path from the folder that holds `.cargo`.
        self.assertIn("[target.'cfg(all(target_os = \"macos\", target_arch = \"aarch64\"))']\n"
                      f'runner = "{CARGO_RUNNER}"\n', config)
        self.assertTrue(os.access(REPO / CARGO_RUNNER, os.X_OK))

    def test_cargo_run_gives_the_desktop_its_plugin_helpers(self):
        result = self.run_through_cargo("release/hex-desktop", "--demo", "path with spaces", APP_EXIT="7")
        self.assertEqual(result.returncode, 7, result.stderr)
        self.assertEqual(self.tools_trace.read_text().splitlines(), [
            str(self.tools_app), str(self.instance_app),
        ])
        self.assertEqual(self.trace.read_text().splitlines(), [
            str(self.bin.resolve()), "--demo", "path with spaces",
        ])

    def test_cargo_run_starts_the_desktop_when_helpers_cannot_be_prepared(self):
        result = self.run_through_cargo("release/hex-desktop", PREPARE_EXIT="1", INSTANCE_EXIT="1")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.tools_trace.read_text().splitlines(), ["", ""])

    def test_cargo_run_keeps_helpers_the_launcher_already_prepared(self):
        result = self.run_through_cargo("release/hex-desktop", prepared=True,
                                        HEX_LAUNCH_INSTANCE_APP="/prepared/hex.app")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.tools_trace.read_text().splitlines(), ["", "/prepared/hex.app"])
        self.assertFalse(self.prepare_trace.exists())

    def test_cargo_starts_other_programs_without_preparing_helpers(self):
        for program in ("release/hex-cli", "debug/hex-desktop", "release/deps/hex_desktop-0123456789abcdef"):
            with self.subTest(program=program):
                result = self.run_through_cargo(program)
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertEqual(self.tools_trace.read_text().splitlines(), ["unset", "unset"])
                self.assertFalse(self.prepare_trace.exists())

    def test_cargo_failure_reaches_the_caller(self):
        result = self.run_launch("--source", CARGO_EXIT="23")
        self.assertEqual(result.returncode, 23)
