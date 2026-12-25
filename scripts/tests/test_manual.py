"""Offline documentation integrity; real renderer output is a release-cut gate."""
import importlib.util
import hashlib
import io
import json
from pathlib import Path
import tarfile
import tempfile
import subprocess
from types import SimpleNamespace
import unittest
from unittest.mock import patch
import zipfile

SPEC = importlib.util.spec_from_file_location("manual_fixture", Path(__file__).resolve().parents[1] / "manual.py")
manual = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(manual)


class ManualTests(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.root = Path(self.tmp.name).resolve()
        (self.root / "hex-manual.pdf").write_bytes(b"%PDF-1.7\n/BaseFont /AAAAAA+Ioskeley-Mono\n%%EOF\n")
        self.write_web({"index.html": '<p>0.1.0-beta.1</p><a href="tracks.html#mute">mute</a>',
                        "tracks.html": '<h2 id="mute">mute</h2>'})
        self.manifest = {"schema": 1, "version": "0.1.0-beta.1", "source": "a" * 40,
                         "outputs": {name: manual.sha(self.root / name) for name in manual.OUTPUTS}}
        (self.root / "documentation.json").write_bytes(manual.encode(self.manifest))

    def write_web(self, pages):
        with tempfile.TemporaryDirectory() as temporary:
            site = Path(temporary)
            for name, body in pages.items():
                (site / name).write_text(body)
            manual.pack_web(site, self.root / manual.WEB)

    def test_version_source_and_output_corruption_are_refused(self):
        self.assertEqual(manual.verify(self.root, "0.1.0-beta.1", "a" * 40), self.manifest)
        with self.assertRaisesRegex(manual.Refusal, "provenance"):
            manual.verify(self.root, "0.1.0-beta.2", "a" * 40)
        with self.assertRaisesRegex(manual.Refusal, "provenance"):
            manual.verify(self.root, "0.1.0-beta.1", "b" * 40)
        (self.root / "hex-manual.pdf").write_bytes(b"modified")
        with self.assertRaisesRegex(manual.Refusal, "hash mismatch"):
            manual.verify(self.root)

    def test_online_manual_refuses_content_the_site_would_block_or_not_find(self):
        for content in ('<script>alert(1)</script>', '<img src="https://invalid/asset.png">',
                        '<a onclick="x()">go</a>', '<p style="color:red">x</p>', '<style>p{}</style>',
                        '<iframe src="other.html"></iframe>', '<img src="missing.png">',
                        '<a href="missing.html">x</a>', '<a href="#missing">x</a>'):
            self.write_web({"index.html": "0.1.0-beta.1" + content})
            with self.subTest(content=content), self.assertRaises(manual.Refusal):
                manual.validate(self.root, "0.1.0-beta.1")
        self.write_web({"index.html": "0.1.0-beta.1", "manual.css": "@font-face{src:url(gone.ttf)}"})
        with self.assertRaisesRegex(manual.Refusal, "gone.ttf"):
            manual.validate(self.root, "0.1.0-beta.1")
        (self.root / manual.WEB).write_bytes(b"not an archive")
        with self.assertRaisesRegex(manual.Refusal, "unreadable"):
            manual.validate(self.root, "0.1.0-beta.1")

    def test_shortcut_tables_gain_a_windows_and_linux_column(self):
        source = ("| action | shortcut |\n| --- | --- |\n"
                  "| save / zoom in | `command+s` / `command+=` |\n"
                  "| delete a scene marker | `option+command+backspace` |\n"
                  "| record | backtick (`` ` ``) |\n"
                  "| full screen (windows only) | `f11` |\n\n"
                  "press `command+s`.\n\n| name | value |\n| --- | --- |\n| a | `option` |\n")
        self.assertEqual(manual.add_other_platform_shortcuts(source), (
            "| action | mac | windows and linux |\n| --- | --- | --- |\n"
            "| save / zoom in | `command+s` / `command+=` | `ctrl+s` / `ctrl+=` |\n"
            "| delete a scene marker | `option+command+backspace` | `ctrl+alt+backspace` |\n"
            "| record | backtick (`` ` ``) | backtick (`` ` ``) |\n"
            "| full screen (windows only) | – | `f11` |\n\n"
            "press `command+s`.\n\n| name | value |\n| --- | --- |\n| a | `option` |\n"))

    def test_device_pictures_show_at_half_their_pixels(self):
        with tempfile.TemporaryDirectory() as temporary:
            site = Path(temporary)
            (site / "devices").mkdir()
            header = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR" + (430).to_bytes(4, "big") + (396).to_bytes(4, "big")
            (site / "devices/hex.eq.png").write_bytes(header)
            page = '<img src="devices/hex.eq.png" class="device" alt="eq" /><img src="images/a.png" alt="a" />'
            self.assertEqual(
                manual.size_device_pictures(page, site),
                '<img src="devices/hex.eq.png" class="device" width="215" height="198" alt="eq" />'
                '<img src="images/a.png" alt="a" />')

    def test_online_manual_archive_is_reproducible_and_has_only_plain_files(self):
        first = (self.root / manual.WEB).read_bytes()
        self.write_web({"tracks.html": '<h2 id="mute">mute</h2>',
                        "index.html": '<p>0.1.0-beta.1</p><a href="tracks.html#mute">mute</a>'})
        self.assertEqual(first, (self.root / manual.WEB).read_bytes())
        with tarfile.open(self.root / manual.WEB, "w:gz") as archive:
            entry = tarfile.TarInfo("../outside.html")
            archive.addfile(entry, io.BytesIO())
        with self.assertRaisesRegex(manual.Refusal, "unexpected file"):
            manual.validate(self.root, "0.1.0-beta.1")

    def test_complete_font_and_manual_inputs_are_content_bound(self):
        source = self.root / "source"
        (source / "docs/manual").mkdir(parents=True)
        (source / "assets/fonts/ioskeley-mono").mkdir(parents=True)
        (source / "docs/manual/manual.md").write_text("# first use\n")
        font = source / "assets/fonts/ioskeley-mono/ioskeley-mono-regular.ttf"
        font.write_bytes(b"font-one")
        (font.parent / "OFL.txt").write_text("license")
        before = manual.inputs(source)
        (source / "docs/manual/.DS_Store").write_bytes(b"Finder metadata")
        self.assertEqual(before, manual.inputs(source))
        (source / "docs/manual/.DS_Store").unlink()
        (source / "docs/manual/.DS_Store").symlink_to(source / "docs/manual/manual.md")
        with self.assertRaisesRegex(manual.Refusal, "symlinks"):
            manual.inputs(source)
        (source / "docs/manual/.DS_Store").unlink()
        font.write_bytes(b"font-two")
        self.assertNotEqual(before, manual.inputs(source))
        font.unlink()
        font.symlink_to(self.root / "hex-manual.pdf")
        with self.assertRaisesRegex(manual.Refusal, "symlinks"):
            manual.inputs(source)

    def test_pdf_cannot_silently_substitute_another_font_for_code(self):
        (self.root / "hex-manual.pdf").write_bytes(b"%PDF-1.7\n/BaseFont /AAAAAA+Ioskeley-Mono\n/FontName /DejaVuSansMono\n%%EOF\n")
        with self.assertRaisesRegex(manual.Refusal, "alternate font"):
            manual.validate(self.root, "0.1.0-beta.1")

    def test_manifest_cannot_select_unexpected_output_paths(self):
        self.manifest["outputs"]["../outside.pdf"] = "a" * 64
        (self.root / "documentation.json").write_bytes(manual.encode(self.manifest))
        with self.assertRaisesRegex(manual.Refusal, "inventory"):
            manual.verify(self.root)

    def test_tool_setup_recovers_missing_or_partial_receipt_without_replacing_binary(self):
        memory = io.BytesIO()
        with zipfile.ZipFile(memory, "w") as archive:
            archive.writestr("pandoc/bin/pandoc", b"pinned executable fixture")
        raw = memory.getvalue()
        tools = {"pandoc": ("3.12", "https://invalid/pinned.zip", hashlib.sha256(raw).hexdigest(), "pandoc/bin/pandoc")}
        calls = []
        def run(argv, directory):
            if argv[0] == "curl":
                calls.append("download")
                Path(argv[argv.index("--output") + 1]).write_bytes(raw)
                return ""
            return "pandoc 3.12"
        with patch.object(manual, "TOOLS", tools), patch.object(manual, "run", side_effect=run), \
                patch.object(manual.os, "uname", return_value=SimpleNamespace(sysname="Darwin", machine="arm64")):
            cache = self.root / "tools"
            manual.setup(cache)
            executable = cache / "pandoc-3.12"
            inode = executable.stat().st_ino
            receipt = cache / "pandoc-3.12.json"
            receipt.unlink()
            manual.setup(cache)
            receipt.write_bytes(b"{")
            manual.setup(cache)
            manual.setup(cache)
            self.assertEqual(executable.stat().st_ino, inode)
            self.assertEqual(executable.read_bytes(), b"pinned executable fixture")
            self.assertEqual(len(calls), 3)

    def test_render_cannot_attribute_dirty_or_different_source_to_a_release(self):
        subprocess.run(["git", "init", "-q", str(self.root)], check=True)
        subprocess.run(["git", "add", "."], cwd=self.root, check=True)
        subprocess.run(["git", "-c", "user.name=manual fixture", "-c", "user.email=fixture@invalid",
                        "commit", "-qm", "manual fixture"], cwd=self.root, check=True)
        source = subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=self.root).decode().strip()
        with self.assertRaisesRegex(manual.Refusal, "exact manual source"):
            manual.build(self.root, self.root / "out", "0.1.0-beta.1", "a" * 40)
        (self.root / "new-uncommitted-manual.md").write_text("new manual")
        with self.assertRaisesRegex(manual.Refusal, "exact manual source"):
            manual.build(self.root, self.root / "out", "0.1.0-beta.1", source)

    def test_render_allows_dirty_working_tree_and_overwrites_staging_dir(self):
        source = self.root / "repo"
        (source / "docs/manual").mkdir(parents=True)
        (source / "assets/fonts/ioskeley-mono").mkdir(parents=True)
        (source / "docs/manual/manual.md").write_text("# welcome to hex\n")
        for name in ("web.html", "manual.css", "mark.svg"):
            (source / "docs/manual" / name).write_text("")
        (source / "docs/manual/template.typ").write_text("$body$\n")
        for weight in ("regular", "medium", "bold"):
            (source / f"assets/fonts/ioskeley-mono/ioskeley-mono-{weight}.ttf").write_bytes(b"font")
        (source / "assets/fonts/ioskeley-mono/OFL.txt").write_text("license")
        out_dir = self.root / "ship-manual"
        out_dir.mkdir()
        (out_dir / "stale.txt").write_text("old")

        def fake_run(argv, directory):
            if "--output" in argv:
                target = Path(argv[argv.index("--output") + 1])
                resolved = target if target.is_absolute() else directory / target
                if "chunkedhtml" in argv:
                    resolved.mkdir()
                    (resolved / "index.html").write_text("0.1.2" + manual.CHAPTER_LIST)
                    section = {"title": "first <steps>", "path": "index.html", "number": "1"}
                    (resolved / "sitemap.json").write_text(json.dumps(
                        {"subsections": [{"section": section, "subsections": []}]}))
                else:
                    resolved.write_text("$body$")
            elif argv[0] == "/fake/typst":
                Path(argv[-1]).write_bytes(b"%PDF-1.7\n/BaseFont /AAAAAA+Ioskeley-Mono\n%%EOF\n")
            return ""

        fake_tools = {
            "pandoc": {"path": "/fake/pandoc", "sha256": "a" * 64, "version": "3.12"},
            "typst": {"path": "/fake/typst", "sha256": "b" * 64, "version": "0.15.1"},
        }
        with patch.object(manual, "run", side_effect=fake_run):
            manifest = manual.render(source, out_dir, "0.1.2", "c" * 40, tools=fake_tools)
        self.assertEqual(manifest["version"], "0.1.2")
        self.assertFalse((out_dir / "stale.txt").exists())
        self.assertTrue((out_dir / "hex-manual.pdf").is_file())
        pages = manual.web_members((out_dir / manual.WEB).read_bytes())
        self.assertIn(b'aria-current="page"><span>1</span> first &lt;steps&gt;</a>', pages["index.html"])
        self.assertNotIn("sitemap.json", pages)


if __name__ == "__main__":
    unittest.main()
