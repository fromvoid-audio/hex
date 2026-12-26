#!/usr/bin/env python3
"""Refresh the online Hex manual for the latest public release."""
import argparse
import json
import os
import re
import subprocess
import sys


REPO = "fromvoid-audio/hex"
ARCHIVE = "hex-manual-web.tar.gz"


def release(fields, *tags):
    return json.loads(subprocess.check_output(
        ["gh", "release", "view", *tags, "--repo", REPO, "--json", fields],
        text=True, timeout=30,
    ))


def deploy(tag):
    if os.environ.get("SHIP_DRAFT") == "true":
        print("Deferring manual deployment until publication.")
        return
    selected = release("isDraft,isPrerelease", tag)
    if selected["isDraft"] or selected["isPrerelease"]:
        print("Drafts and prereleases leave the stable manual in place.")
        return

    # The site's updater always fetches the latest stable archive, even on a retry.
    latest = release("tagName,assets")
    if latest["tagName"] != tag:
        raise ValueError(f"{tag} is not the latest public release ({latest['tagName']})")
    assets = [a for a in latest["assets"] if a["name"] == ARCHIVE and a["state"] == "uploaded"]
    if len(assets) != 1 or not re.fullmatch(r"sha256:[0-9a-f]{64}", assets[0].get("digest") or ""):
        raise ValueError(f"expected one uploaded {ARCHIVE} with a SHA-256 digest")

    # The updater names each installation after the first 16 hex digits of its SHA-256.
    expected = assets[0]["digest"].split(":")[1][:16]
    installed = subprocess.check_output(
        ["ssh", "-nT", "-o", "BatchMode=yes", "-o", "StrictHostKeyChecking=yes",
         "fromvoid-hex-manual", "deploy"],
        text=True, timeout=330,
    ).strip()
    if installed != expected:
        raise ValueError(f"manual updater returned {installed!r}, expected {expected}")
    print(f"Deployed Hex {tag} manual ({installed}) at https://fromvoid.dev/hex/manual/")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("tag", help="published release tag, e.g. v0.1.13")
    tag = parser.parse_args().tag
    try:
        deploy(tag)
    except (OSError, subprocess.SubprocessError, ValueError, KeyError, TypeError) as error:
        print(f"Manual deployment failed for {tag}: {error}", file=sys.stderr)
        print(f"Retry only the manual with python3 scripts/deploy-manual.py {tag}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
