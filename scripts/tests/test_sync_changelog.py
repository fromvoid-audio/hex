"""Unit and boundary tests for scripts/sync-changelog.py and manual-sync changelog validation."""
from __future__ import annotations

import importlib.util
import json
from pathlib import Path
import subprocess
import tempfile
import unittest

SCRIPTS_DIR = Path(__file__).resolve().parents[1]
REPO_ROOT = SCRIPTS_DIR.parent

SYNC_SPEC = importlib.util.spec_from_file_location(
    "sync_changelog_fixture",
    SCRIPTS_DIR / "sync-changelog.py",
)
sync_changelog = importlib.util.module_from_spec(SYNC_SPEC)
SYNC_SPEC.loader.exec_module(sync_changelog)

CHANGELOG_SPEC = importlib.util.spec_from_file_location(
    "changelog_fixture_for_sync",
    SCRIPTS_DIR / "changelog.py",
)
changelog_mod = importlib.util.module_from_spec(CHANGELOG_SPEC)
CHANGELOG_SPEC.loader.exec_module(changelog_mod)


SAMPLE_MANUAL_V1 = """# welcome to hex

hex is a native music application.

# what's new in hex

release history for hex.

## what's new in 0.1.0

released 2026-11-26.

### highlights

- **initial release**: signed macos apple silicon build with `ioskeley mono` typography and [standout features](#standout-features).

# standout features

hybrid tracks everywhere.
"""

SAMPLE_MANUAL_V2 = """# welcome to hex

hex is a native music application.

# what's new in hex

release history for hex.

## what's new in 0.1.1

released 2026-12-03.

### highlights

- **track focal points (`8`)**: mark primary arrangement elements across time on any track and spotlight active headers during playback.

### instruments and effects

- **6 new native audio effects**: `shifter` (pitch, frequency, and ring-mod shifter), `eq three` (3-band isolator), `channel eq` (3-band musical channel strip), `redux` (sample-rate reducer and bitcrusher), `erosion` (audio-rate phase-modulation degradation), and `phaser-flanger` (multi-mode phaser/flanger/doubler).

### arrangement, editing and mixing

- **zoom and paste ergonomics**: `z` toggles zoom-to-fit and `v` performs quantized paste in place.

### fixes and stability

- **audio engine**: fixed clip boundary de-click fades and tightened streaming buffer drains.

## what's new in 0.1.0

released 2026-11-26.

### highlights

- **initial release**: signed macos apple silicon build with `ioskeley mono` typography and [standout features](#standout-features).

# standout features

hybrid tracks everywhere.
"""


def _git(root: Path, *args: str) -> str:
    return subprocess.check_output(
        ["git", "-C", str(root), *args],
        stderr=subprocess.PIPE,
        text=True,
    ).strip()


def write_notes(root: Path, notes: str) -> None:
    """Split release notes as `ship` does: the latest in the manual, older ones in the history."""
    first = notes.index("## what's new in")
    second = notes.find("## what's new in", first + 1)
    end = notes.index("# standout features")
    older = notes[second:end] if second != -1 else ""
    (root / "docs/release-notes.md").write_text("# what's new in hex\n\n" + older, encoding="utf-8")
    (root / "docs/manual/manual.md").write_text(notes.replace(older, "") if older else notes, encoding="utf-8")


def _init_repo(root: Path, manual_text: str) -> str:
    _git(root, "init", "-q")
    _git(root, "config", "user.name", "Test User")
    _git(root, "config", "user.email", "test@example.invalid")
    (root / "docs/manual").mkdir(parents=True, exist_ok=True)
    write_notes(root, manual_text)
    _git(root, "add", ".")
    _git(root, "commit", "-qm", "initial release 0.1.0")
    return _git(root, "rev-parse", "HEAD")


class SyncChangelogTests(unittest.TestCase):
    def test_clean_and_split_entry_text_respects_lowercase_parentheses_and_limit(self):
        cleaned = sync_changelog.clean_bullet_text(
            "**Plug-In Hosting**: Added `VST3` and [CLAP](#clap-host) support\n\twith *Clean* routing."
        )
        self.assertEqual(cleaned, "plug-in hosting: added vst3 and clap support with clean routing.")
        self.assertEqual(cleaned, cleaned.lower())

        long_bullet = (
            "plug-in hosting and routing: discrete vst3 auxiliary stereo output bus transport "
            "with cycle-safe multi-output routing in live playback and offline bounce, "
            "processor midi output routing, and sandboxed macos arm64 clap hosting foundations "
            "(persistent helper, native editor lifecycle, realtime bridge, and project persistence)."
        )
        self.assertGreater(len(long_bullet), 320)
        pieces = sync_changelog.split_entry_text(long_bullet, limit=320)
        self.assertEqual(len(pieces), 2)
        for piece in pieces:
            self.assertLessEqual(len(piece), 320)
            self.assertEqual(piece, piece.lower())
            self.assertTrue(piece.startswith("plug-in hosting and routing: "))
            self.assertEqual(piece.count("("), piece.count(")"))
        self.assertNotIn(": and ", pieces[1])

        # Hard word-boundary fallback for a single giant clause without punctuation.
        giant = "engine: " + " ".join(["verylongfeatureword"] * 25)
        fallback = sync_changelog.split_entry_text(giant, limit=120)
        self.assertGreater(len(fallback), 2)
        self.assertTrue(all(1 <= len(item) <= 120 for item in fallback))

    def test_classify_subheading_and_oldest_first_section_order(self):
        self.assertEqual(sync_changelog.classify_subheading("highlights"), "features")
        self.assertEqual(sync_changelog.classify_subheading("instruments and effects"), "features")
        self.assertEqual(sync_changelog.classify_subheading("arrangement, editing and mixing"), "improvements")
        self.assertEqual(sync_changelog.classify_subheading("fixes and stability"), "fixes")

        sections = sync_changelog.parse_whats_new_sections(SAMPLE_MANUAL_V2)
        self.assertEqual([s["version"] for s in sections], ["0.1.0", "0.1.1"])
        cats_v2 = {entry["category"] for entry in sections[1]["entries"]}
        self.assertEqual(cats_v2, {"features", "improvements", "fixes"})
        for section in sections:
            for entry in section["entries"]:
                self.assertLessEqual(len(entry["text"]), 320)
                self.assertEqual(entry["text"], entry["text"].lower())

    def test_end_to_end_release_sync_idempotency_drift_and_changelog_py_compatibility(self):
        with tempfile.TemporaryDirectory(prefix="hex-sync-changelog-") as tmp:
            root = Path(tmp).resolve()
            sha_010 = _init_repo(root, SAMPLE_MANUAL_V1)
            _git(root, "tag", "v0.1.0", sha_010)

            # Without changelog/generated.json, verify must fail cleanly.
            with self.assertRaisesRegex(sync_changelog.SyncError, "missing or invalid"):
                sync_changelog.verify_changelog(root, version="0.1.0", head=sha_010, require_synced=True)

            # Simulate cutting 0.1.1: feature commit lands, then sync-manual updates manual.md.
            (root / "feature.txt").write_text("focal points\n", encoding="utf-8")
            _git(root, "add", "feature.txt")
            _git(root, "commit", "-qm", "feat: add focal points")
            head_011 = _git(root, "rev-parse", "HEAD")
            write_notes(root, SAMPLE_MANUAL_V2)

            update_args = sync_changelog.build_parser().parse_args(
                ["update", "--version", "0.1.1", "--head", head_011]
            )
            first = sync_changelog.run_update(root, update_args)
            self.assertEqual(first["status"], "updated")
            self.assertEqual(first["versions"], ["0.1.0", "0.1.1"])

            raw_first = (root / "changelog/generated.json").read_bytes()
            second = sync_changelog.run_update(root, update_args)
            self.assertEqual(second["status"], "up_to_date")
            self.assertEqual((root / "changelog/generated.json").read_bytes(), raw_first)

            # Both sync-changelog verify AND scripts/changelog.py validate_current must pass.
            verified = sync_changelog.verify_changelog(
                root, version="0.1.1", head=head_011, require_synced=True
            )
            self.assertEqual(verified["status"], "ok")
            validated = changelog_mod.validate_current(root, through=head_011)
            self.assertEqual([b["input"]["version"] for b in validated["batches"]], ["0.1.0", "0.1.1"])
            self.assertEqual(validated["batches"][0]["input"]["source"], sha_010)
            self.assertEqual(validated["batches"][1]["input"]["base"], sha_010)
            self.assertEqual(validated["batches"][1]["input"]["source"], head_011)

            # Editing manual.md without re-running sync-changelog.py must fail verify.
            drifted = SAMPLE_MANUAL_V2.replace(
                "fixed clip boundary de-click fades",
                "fixed clip boundary de-click fades and transport reset",
            )
            write_notes(root, drifted)
            with self.assertRaisesRegex(sync_changelog.SyncError, "out of date"):
                sync_changelog.verify_changelog(root, version="0.1.1", head=head_011, require_synced=True)

            # Restore manual, commit another change, and verify --require-synced catches stale HEAD.
            write_notes(root, SAMPLE_MANUAL_V2)
            (root / "later.txt").write_text("later\n", encoding="utf-8")
            _git(root, "add", "later.txt")
            _git(root, "commit", "-qm", "later change")
            with self.assertRaisesRegex(sync_changelog.SyncError, "expected"):
                sync_changelog.verify_changelog(root, version="0.1.1", require_synced=True)

    def test_tampered_manual_batch_is_refused_by_both_validators(self):
        with tempfile.TemporaryDirectory(prefix="hex-sync-changelog-tamper-") as tmp:
            root = Path(tmp).resolve()
            head = _init_repo(root, SAMPLE_MANUAL_V1)
            args = sync_changelog.build_parser().parse_args(["update", "--version", "0.1.0", "--head", head])
            sync_changelog.run_update(root, args)
            dataset_path = root / "changelog/generated.json"
            original = json.loads(dataset_path.read_text(encoding="utf-8"))

            # 1. Tampered entry text with uppercase fails both validators.
            bad_upper = json.loads(json.dumps(original))
            bad_upper["batches"][0]["result"]["entries"][0]["text"] = "Uppercase Violates Policy"
            dataset_path.write_text(json.dumps(bad_upper), encoding="utf-8")
            with self.assertRaises(sync_changelog.SyncError):
                sync_changelog.verify_changelog(root, version="0.1.0", head=head)
            with self.assertRaises(changelog_mod.Refusal):
                changelog_mod.validate_current(root)

            # 2. Tampered input_sha256 fails both validators.
            bad_hash = json.loads(json.dumps(original))
            bad_hash["batches"][0]["input_sha256"] = "0" * 64
            dataset_path.write_text(json.dumps(bad_hash), encoding="utf-8")
            with self.assertRaisesRegex(sync_changelog.SyncError, "input_sha256 mismatch"):
                sync_changelog.verify_changelog(root, version="0.1.0", head=head)
            with self.assertRaisesRegex(changelog_mod.Refusal, "declared input"):
                changelog_mod.validate_current(root)

    def test_repository_changelog_is_synced_and_valid(self):
        verified = sync_changelog.verify_changelog(REPO_ROOT)
        self.assertEqual(verified["status"], "ok")
        self.assertIn("0.1.0", verified["versions"])
        self.assertIn("0.1.1", verified["versions"])
        self.assertIn("0.1.2", verified["versions"])
        dataset = changelog_mod.validate_current(REPO_ROOT)
        self.assertEqual([b["input"]["version"] for b in dataset["batches"]], verified["versions"])


if __name__ == "__main__":
    unittest.main()
