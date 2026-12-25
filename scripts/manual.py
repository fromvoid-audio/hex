#!/usr/bin/env python3
"""Versioned user manuals; Markdown/CSS/Typst are documentation only.

The repository owns content and rendering inputs. Pinned Pandoc/Typst CLI tools
produce a PDF and the online manual, one page per chapter, using bundled Ioskeley
Mono. The online manual is packed as one archive which fromvoid.dev serves at
/hex/manual. No application framework, script runtime, network asset or sibling
repository is a dependency.
Builds stage a complete input snapshot and publish create-only output directories;
the manifest binds source, tool binaries, fonts, content and final output bytes.
"""
from __future__ import annotations

import argparse
import gzip
import hashlib
import html
from html.parser import HTMLParser
import io
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import tarfile
import tempfile
import zipfile


class Refusal(ValueError):
    pass


# Same pinned release tools used by plugin-release, independently installed here.
TOOLS = {
    "pandoc": ("3.12", "https://github.com/jgm/pandoc/releases/download/3.12/pandoc-3.12-arm64-macOS.zip",
               "f148ca09c9f36594db527a9fc988ad736290ce428f79594c50208cd1ec58b3c0", "pandoc-3.12-arm64/bin/pandoc"),
    "typst": ("0.15.1", "https://github.com/typst/typst/releases/download/v0.15.1/typst-aarch64-apple-darwin.tar.xz",
              "48f62ed034aa3a7978309579ac6ca00045e2ef0da73114e8af27cfd8e74dc05a", "typst-aarch64-apple-darwin/typst"),
}

PDF = "hex-manual.pdf"
WEB = "hex-manual-web.tar.gz"
OUTPUTS = (PDF, WEB)
WEB_SUFFIXES = {".html", ".css", ".png", ".svg", ".ttf", ".txt"}
# Pictures sit next to the text about them, so their description is only the alt text.
MARKDOWN = "markdown+smart+gfm_auto_identifiers-implicit_figures"
CHAPTER_LIST = "<!-- chapters -->"


def sha(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def encode(value):
    return (json.dumps(value, indent=2, sort_keys=True) + "\n").encode()


def run(argv, directory):
    result = subprocess.run([str(a) for a in argv], cwd=directory, capture_output=True, text=True)
    if result.returncode:
        raise Refusal(f"documentation tool failed: {argv[0]}: {result.stderr[-4000:]}")
    return result.stdout.strip()


def setup(directory):
    """Install only hash-verified pinned native-arm64 documentation executables."""
    if os.uname().sysname != "Darwin" or os.uname().machine != "arm64":
        raise Refusal("automatic documentation tool setup currently supports macOS arm64")
    directory.mkdir(parents=True, exist_ok=True)
    result = {}
    for name, (version, url, digest, member) in TOOLS.items():
        destination = directory / (name + "-" + version)
        receipt = destination.with_suffix(destination.suffix + ".json")
        if destination.is_symlink() or receipt.is_symlink():
            raise Refusal("documentation tools must be regular files")
        try:
            proof = json.loads(receipt.read_bytes())
            installed = (destination.is_file() and proof.get("archive_sha256") == digest
                         and proof.get("executable_sha256") == sha(destination))
        except (FileNotFoundError, ValueError, TypeError, AttributeError):
            installed = False
        if not installed:
            with tempfile.TemporaryDirectory(prefix=".doc-tool-", dir=directory) as temporary:
                stage = Path(temporary)
                archive = stage / "download"
                run(["curl", "--fail", "--location", "--proto", "=https", "--tlsv1.2",
                     "--output", archive, url], stage)
                if sha(archive) != digest:
                    raise Refusal("documentation tool archive hash mismatch: " + name)
                # Read one exact named member; never extract paths from an archive.
                if name == "pandoc":
                    with zipfile.ZipFile(archive) as source:
                        raw = source.read(member)
                else:
                    with tarfile.open(archive, "r:xz") as source:
                        entry = source.getmember(member)
                        if not entry.isfile() or entry.size > 256 * 1024 * 1024:
                            raise Refusal("invalid pinned documentation executable")
                        with source.extractfile(entry) as executable:
                            raw = executable.read()
                binary = stage / name
                binary.write_bytes(raw)
                binary.chmod(0o755)
                proof = {"name": name, "version": version, "url": url,
                         "archive_sha256": digest, "executable_sha256": sha(binary)}
                # Recover a crash between executable and receipt publication by
                # re-verifying the pinned archive and comparing the existing
                # binary. Never overwrite an unknown/different executable.
                if destination.exists():
                    if not destination.is_file() or sha(destination) != sha(binary):
                        raise Refusal("existing documentation executable differs from pinned download")
                else:
                    os.link(binary, destination)
                temporary_receipt = stage / "receipt.json"
                with temporary_receipt.open("wb") as output:
                    output.write(encode(proof))
                    output.flush()
                    os.fsync(output.fileno())
                os.replace(temporary_receipt, receipt)
        proof = json.loads(receipt.read_bytes())
        if proof.get("archive_sha256") != digest or proof.get("executable_sha256") != sha(destination):
            raise Refusal("documentation tool differs from verified installation: " + name)
        actual = run([destination, "--version"], directory).splitlines()[0]
        if not actual.startswith(name + " " + version) or (len(actual) > len(name + " " + version)
                                                         and actual[len(name + " " + version)] not in " (\t"):
            raise Refusal("documentation tool version mismatch: " + actual)
        result[name] = {"path": str(destination.resolve()), "sha256": sha(destination), "version": version}
    return result


def inputs(root):
    files = [
        p for p in (root / "docs/manual").rglob("*")
        if p.is_symlink() or (p.is_file() and p.name != ".DS_Store")
    ]
    files += list((root / "assets/fonts/ioskeley-mono").glob("*.ttf"))
    files += [root / "assets/fonts/ioskeley-mono/OFL.txt"]
    if any(p.is_symlink() for p in files):
        raise Refusal("manual inputs cannot be symlinks")
    return {p.relative_to(root).as_posix(): sha(p) for p in sorted(files) if p.is_file()}


def require_source(root, source):
    if (run(["git", "rev-parse", "HEAD"], root) != source
            or run(["git", "status", "--porcelain", "--untracked-files=normal"], root)):
        raise Refusal("commit the clean exact manual source before rendering qualified documentation")


class WebPage(HTMLParser):
    """Collect references while refusing anything the site's content policy blocks."""

    def __init__(self):
        super().__init__()
        self.ids, self.references = set(), []

    def handle_starttag(self, tag, attrs):
        attrs = dict(attrs)
        if tag in {"script", "style", "iframe", "object", "embed", "audio", "video", "base"}:
            raise Refusal(f"online manual contains <{tag}>")
        if "style" in attrs or "srcset" in attrs or any(key.startswith("on") for key in attrs):
            raise Refusal("online manual contains inline styles or event handlers")
        if "id" in attrs:
            self.ids.add(attrs["id"])
        if "src" in attrs or tag == "link":
            self.references.append(("asset", attrs.get("src") or attrs.get("href") or ""))
        elif tag == "a" and "href" in attrs:
            self.references.append(("link", attrs["href"]))


def web_members(raw):
    """Read the archive's regular files, refusing any other kind of member or path."""
    members = {}
    with tarfile.open(fileobj=io.BytesIO(raw), mode="r:gz") as archive:
        for entry in archive:
            path = Path(entry.name)
            if (not entry.isfile() or path.is_absolute() or ".." in path.parts
                    or path.suffix not in WEB_SUFFIXES or entry.name in members):
                raise Refusal("unexpected file in online manual: " + entry.name)
            members[entry.name] = archive.extractfile(entry).read()
    return members


def validate_web(raw, version):
    try:
        members = web_members(raw)
    except (tarfile.TarError, EOFError, OSError) as error:
        raise Refusal("online manual archive is unreadable") from error
    pages = {}
    for name, body in members.items():
        if name.endswith(".html"):
            pages[name] = WebPage()
            pages[name].feed(body.decode())
        elif name.endswith(".css"):
            for target in re.findall(r"url\(\s*['\"]?([^)'\"]+)", body.decode(), re.I):
                if target not in members:
                    raise Refusal("online manual style is missing " + target)
    if "index.html" not in pages or version not in members["index.html"].decode():
        raise Refusal("online manual is missing its contents page or release version")
    for name, page in pages.items():
        for kind, target in page.references:
            if kind == "link" and target.startswith(("https://", "/")):
                continue
            path, _, anchor = target.partition("#")
            path = path or name
            if path not in members or (anchor and anchor not in pages[path].ids):
                raise Refusal(f"broken reference in online manual: {name} -> {target}")


def validate(directory, version):
    validate_web((directory / WEB).read_bytes(), version)
    pdf = (directory / PDF).read_bytes()
    if not pdf.startswith(b"%PDF-") or b"%%EOF" not in pdf[-1024:]:
        raise Refusal("invalid manual PDF")
    fonts = re.findall(rb"/(?:BaseFont|FontName)\s*/([^\s>/]+)", pdf)
    if not fonts or any(re.fullmatch(rb"(?:[A-Z]{6}\+)?Ioskeley(?:-Mono|Mono)(?:-(?:Bold|Medium|Italic))?", font) is None
                        for font in fonts):
        raise Refusal("manual PDF contains a missing or alternate font")


def verify(directory, version=None, source=None):
    manifest = json.loads((directory / "documentation.json").read_bytes())
    if manifest.get("schema") != 1 or (version and manifest["version"] != version) or (source and manifest["source"] != source):
        raise Refusal("manual provenance differs from requested release")
    if set(manifest["outputs"]) != set(OUTPUTS):
        raise Refusal("manual output inventory differs")
    for name, digest in manifest["outputs"].items():
        if (directory / name).is_symlink() or sha(directory / name) != digest:
            raise Refusal("manual output hash mismatch: " + name)
    validate(directory, manifest["version"])
    return manifest


def chapter_list(sections, current):
    """The contents shown beside every page, with the open chapter's sections."""
    items = []
    for node in sections:
        section = node["section"]
        page = section["path"].partition("#")[0]
        here = page == current
        number = f'<span>{html.escape(section["number"])}</span> ' if section.get("number") else ""
        mark = ' aria-current="page"' if here else ""
        nested = ""
        if here and node["subsections"]:
            nested = "<ul>" + "".join(
                f'<li><a href="{html.escape(child["section"]["path"])}">{html.escape(child["section"]["title"])}</a></li>'
                for child in node["subsections"]) + "</ul>"
        items.append(f'<li><a href="{html.escape(page)}"{mark}>{number}{html.escape(section["title"])}</a>{nested}</li>')
    return "<ul>" + "".join(items) + "</ul>"


def pack_web(site, destination):
    """Pack the pages reproducibly: sorted names, no owners and no timestamps."""
    with destination.open("wb") as output, \
            gzip.GzipFile(filename="", mode="wb", fileobj=output, mtime=0) as compressed, \
            tarfile.open(fileobj=compressed, mode="w", format=tarfile.USTAR_FORMAT) as archive:
        for path in sorted(p for p in site.rglob("*") if p.is_file()):
            entry = tarfile.TarInfo(path.relative_to(site).as_posix())
            entry.size, entry.mode = path.stat().st_size, 0o644
            with path.open("rb") as body:
                archive.addfile(entry, body)


def add_other_platform_shortcuts(markdown):
    """Give every shortcut table a windows and linux column.

    hex binds one set of shortcuts: command becomes ctrl and option becomes alt.
    """
    def other(cell):
        def key(match):
            text = match[0].replace("command", "ctrl").replace("option", "alt").replace("return", "enter")
            return text.replace("alt+ctrl", "ctrl+alt")
        return re.sub(r"`[^`]+`", key, cell)

    lines, inside = [], False
    for line in markdown.splitlines():
        if line == "| action | shortcut |":
            line, inside = "| action | mac | windows and linux |", True
        elif inside and line.startswith("| ---"):
            line = "| --- | --- | --- |"
        elif inside and line.startswith("|"):
            action, shortcut = (cell.strip() for cell in line.strip("|").split(" | "))
            mac = "–" if "(windows only)" in action else shortcut
            line = f"| {action} | {mac} | {other(shortcut)} |"
        else:
            inside = False
        lines.append(line)
    return "\n".join(lines) + "\n"


def size_device_pictures(page, site):
    """Show retina device pictures at their size on screen, half their pixels."""
    def sized(match):
        header = (site / match[1]).read_bytes()[:24]
        width, height = (int.from_bytes(header[at:at + 4], "big") // 2 for at in (16, 20))
        return f'{match[0]} width="{width}" height="{height}"'
    return re.sub(r'<img src="(devices/[\w.-]+\.png)" class="device"', sized, page)


def render_web(pandoc, working, fonts, site, destination, metadata):
    run([pandoc, "manual.md", "--from", MARKDOWN, "--to", "chunkedhtml",
         "--template", "web.html", "--split-level=1", "--chunk-template=%i.html", "--toc", "--toc-depth=2",
         "--number-sections", "--columns=10000", *metadata, "--output", site], working)
    sitemap = site / "sitemap.json"
    sections = json.loads(sitemap.read_bytes())["subsections"]
    sitemap.unlink()
    for page in site.glob("*.html"):
        text = page.read_text().replace(CHAPTER_LIST, chapter_list(sections, page.name))
        page.write_text(size_device_pictures(text, site))
    for name in ("manual.css", "mark.svg"):
        shutil.copy2(working / name, site / name)
    for name in ("ioskeley-mono-regular.ttf", "ioskeley-mono-medium.ttf", "ioskeley-mono-bold.ttf", "OFL.txt"):
        shutil.copy2(fonts / name, site / name)
    pack_web(site, destination)


def _render_bundle(root, destination, version, source, tools=None, *, require_clean=True, overwrite=False):
    """Render version/source-bound PDF and online manuals and return their frozen manifest."""
    root, destination = Path(root).resolve(), Path(destination).absolute()
    if re.fullmatch(r"[0-9]+\.[0-9]+\.[0-9]+(?:-[a-z0-9.]+)?", version) is None or re.fullmatch(r"[0-9a-f]{40}", source) is None:
        raise Refusal("manual requires a release version and full source SHA")
    if require_clean:
        require_source(root, source)
    identity = inputs(root)
    tools = tools or setup(root / "artifacts/documentation-tools")
    if destination.exists() and not overwrite:
        manifest = verify(destination, version, source)
        if manifest["inputs"] != identity or manifest["tools"] != tools:
            raise Refusal("manual inputs changed; previous version preserved")
        return manifest
    destination.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix=".manual-", dir=destination.parent) as temporary:
        stage = Path(temporary)
        for relative in identity:
            target = stage / relative
            target.parent.mkdir(parents=True, exist_ok=True)
            shutil.copy2(root / relative, target)
        working = stage / "docs/manual"
        manuscript = working / "manual.md"
        manuscript.write_text(add_other_platform_shortcuts(manuscript.read_text(encoding="utf-8")), encoding="utf-8")
        output = stage / "output"
        output.mkdir()
        metadata = ["--metadata", "title:hex reference manual", "--metadata", f"subtitle:version {version}",
                    "--metadata", f"version:{version}", "--metadata", "lang:en"]
        fonts = stage / "assets/fonts/ioskeley-mono"
        render_web(tools["pandoc"]["path"], working, fonts, stage / "site", output / WEB, metadata)
        run([tools["pandoc"]["path"], "manual.md", "--from", MARKDOWN, "--to", "typst", "--standalone",
             "--columns=20",  # Give every table the full width.
             "--template", "template.typ", *metadata, "--output", "manual.generated.typ"], working)
        run([tools["typst"]["path"], "compile", "--creation-timestamp", "0", "--ignore-system-fonts",
             "--font-path", fonts, "--root", stage,
             "manual.generated.typ", output / PDF], working)
        if inputs(root) != identity:
            raise Refusal("manual source changed during rendering; no output published")
        if require_clean:
            require_source(root, source)
        validate(output, version)
        manifest = {"schema": 1, "version": version, "source": source, "inputs": identity, "tools": tools,
                    "outputs": {name: sha(output / name) for name in OUTPUTS}}
        (output / "documentation.json").write_bytes(encode(manifest))
        if overwrite and destination.exists():
            shutil.rmtree(destination)
        output.rename(destination)
    return manifest


def build(root, destination, version, source, tools=None):
    """Render exact clean-source release manuals (create-only destination)."""
    return _render_bundle(root, destination, version, source, tools=tools, require_clean=True, overwrite=False)


def render(root, destination, version, source=None, tools=None):
    """Render working-tree manuals for `ship` packaging (overwrites staging output)."""
    resolved_source = source or run(["git", "rev-parse", "HEAD"], Path(root).resolve())
    return _render_bundle(root, destination, version, resolved_source, tools=tools, require_clean=False, overwrite=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("operation", choices=("build", "render", "verify", "setup"))
    parser.add_argument("--version")
    parser.add_argument("--source")
    parser.add_argument("--output", type=Path)
    args = parser.parse_args()
    root = Path(__file__).resolve().parent.parent
    try:
        if args.operation == "setup":
            result = setup(root / "artifacts/documentation-tools")
        elif args.operation == "verify":
            result = verify(args.output, args.version, args.source)
        elif args.operation == "render":
            result = render(root, args.output, args.version, args.source)
        else:
            result = build(root, args.output, args.version, args.source)
        print(json.dumps(result, indent=2, sort_keys=True))
    except (Refusal, OSError, ValueError, KeyError, TypeError) as error:
        parser.exit(1, f"manual incomplete: {error}\n")


if __name__ == "__main__":
    main()
