"""Check Hex terminology in tracked paths, source, examples and documentation."""
from __future__ import annotations

from collections.abc import Iterator
from functools import lru_cache
import hashlib
import os
from pathlib import Path
import re
import subprocess
import sys


@lru_cache(maxsize=65536)
def fingerprint(word: bytes) -> str:
    """Use the first 16 hex digits of SHA-256 for each lowercase ASCII word."""
    return hashlib.sha256(word).hexdigest()[:16]


# Keep outside names out of the rule itself. For two-word names, store the
# fingerprints of the first and second word separately. Review new names for
# collisions with ordinary engineering and musical vocabulary before adding.
NAMES = {
    "03a1bc2421ef4baf", "0894a3078e28963f", "0a5951779b8ceaf3", "0f163323ad40e71b",
    "139b09b78a6fb505", "1f0da16b89bf6c2a", "21d0177ee8848628", "2893ab00e2a1447e",
    "2ae280b7b47499a3", "3255575957663700", "37edf9404d8649f6", "3ec3a0ad4c13750c",
    "41251a4ca3e2acf4", "4d11098c524e5e4b", "507f9328604ed92a", "5a7f15bca15bb51f",
    "75b62e504ca7021a", "7fe01e5bce7b57dc", "9743df893a0767c9", "9bb891624c1686e6",
    "a52d4e95bb8fc30f", "a8adf040d5380e11", "b5608c8abb38bbf2", "b6b84d8725392760",
    "b7b00c94a88f356d", "bc31050d72dc7334", "d33fe2ccad858f8d", "d36b3afc1d188cff",
    "ecee035522c9dcf1", "f2337a37baa27144", "f2381cfcbf3aa378", "f4d468c19d1ac3fa",
    "f7ecd1c40d99ccec", "fb72a2c607a6a371",
}

PAIRS = {
    ("d081f5e402980b26", "c00ae0a63348054e"),
    ("43385991f0be5fed", "ff884a9aae6e2c42"),
    ("e0ee8bb50685e05f", "cb2ac09362d67eac"),
    ("02195b8e989603e4", "96044d9734b60441"),
    ("07ed400759a0f606", "8e35c2cd3bf6641b"),
    ("07ed400759a0f606", "f9d35d43770d3909"),
    ("08e4e1c34e288c71", "07ed400759a0f606"),
    ("247610f4dedd4ab7", "6b51d431df5d7f14"),
    ("2752a2b5446f68dd", "440a19fb3fd6eed4"),
    ("593f2d04aab251f6", "da0daaba4b156961"),
    ("7d601f9d20703a97", "c195d2d875623436"),
    ("8fcfccf675b1f0bf", "e88ba55ec86a5cc2"),
    ("bb4c8eb92b6ec7b9", "5f067754ad0a5792"),
    ("c877647d1eef4e2a", "4162e845a2d0111f"),
    ("cda3c373f19f1c51", "2f51be81307927c8"),
    ("da0daaba4b156961", "7692c3ad3540bb80"),
}

# Two existing manual exclusions are common words in code and diagnostics.
MANUAL_ONLY = {"8fcfccf675b1f0bf", "fc8db96bab2a414d"}
# Check the distinct words before looking up positions. Single-line design
# archives contain millions of repeats, including mixed-case identifiers.
WORD_BYTES = bytes(i if bytes([i]).isalnum() else 32 for i in range(256))
CAMEL_BOUNDARY = rb"(?<=[a-z0-9])(?=[A-Z])"
LEFT = rb"(?:(?<![a-zA-Z0-9])|" + CAMEL_BOUNDARY + rb")"
RIGHT = rb"(?:(?![a-zA-Z0-9])|" + CAMEL_BOUNDARY + rb")"
SEPARATOR = rb"(?:[\s_-]+|" + CAMEL_BOUNDARY + rb")"


@lru_cache(maxsize=65536)
def _tokens(word: bytes) -> tuple[bytes, ...]:
    lower = word.lower()
    if lower == word:
        return (lower,)
    parts = re.split(CAMEL_BOUNDARY, word)
    return (lower, *(part.lower() for part in parts)) if len(parts) > 1 else (lower,)


def first_reference(
    data: bytes, *, manual: bool = False, design_study: bool = False
) -> int | None:
    """Return a line number without repeating a product name in the diagnostic."""
    words = {
        fingerprint(token): token
        for word in set(data.translate(WORD_BYTES).split())
        for token in _tokens(word)
    }
    names = NAMES | MANUAL_ONLY if manual else NAMES
    first = {words[key] for key in names if key in words}
    candidates = [rb"(?i:" + word + rb")" for word in first]
    for a, b in PAIRS:
        if a in words and b in words:
            first.add(words[a])
            candidates.append(rb"(?i:" + words[a] + rb")" + SEPARATOR + rb"(?i:" + words[b] + rb")")
    if not candidates:
        return None
    # Only check boundaries at a candidate's position. Searching for the
    # boundary itself at every byte is expensive on large design files.
    pattern = re.compile(LEFT + rb"(?:" + b"|".join(candidates) + rb")" + RIGHT)
    first_line = None
    study_names = set()
    for match in re.finditer(b"|".join(sorted(first)), data.lower()):
        found = pattern.match(data, match.start())
        if not found:
            continue
        if first_line is None:
            first_line = data.count(b"\n", 0, match.start()) + 1
        if not design_study or manual:
            return first_line
        # Spelling variations of a single source do not make a comparison.
        # Reviewers still check the sources and purpose of the study.
        study_names.add(re.sub(rb"[\s_-]+", b"", found[0].lower()))
        if len(study_names) >= 2:
            return None
    return first_line


def violations(root: Path) -> Iterator[str]:
    paths = subprocess.check_output(
        ["git", "ls-files", "-z", "--cached", "--others", "--exclude-standard"], cwd=root
    )
    for raw in paths.split(b"\0"):
        if not raw:
            continue
        name = os.fsdecode(raw)
        path = root / name
        if not os.path.lexists(path):
            continue
        if first_reference(raw):
            yield name
        if path.is_symlink() or not path.is_file():
            continue
        data = path.read_bytes()
        if b"\0" not in data:
            study = name.startswith("docs/design/research/") and path.suffix == ".md"
            line = first_reference(data, design_study=study)
            if line:
                yield f"{name}:{line}"


if __name__ == "__main__":
    findings = list(violations(Path(__file__).resolve().parents[1]))
    for location in findings:
        print(f"{location}: describe Hex without outside product names", file=sys.stderr)
    sys.exit(bool(findings))
