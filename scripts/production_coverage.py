"""Intersect LLVM test hits with the Rust code emitted by a production build.

Pass full llvm-cov export JSON files from one checkout and compiler. Production
exports define the denominator, even for files with no test hits. Use separate
invocations for default and gated observations, or combine them for a union.
A function is identified by its first code region, so monomorphizations and
different test symbols at the same source span count once. Counts describe
emitted source spans, not branches, disabled code, or runtime acceptance.
"""
import argparse
from collections import defaultdict
import csv
from functools import lru_cache
import json
from pathlib import Path
import sys


def spans(root, exports):
    @lru_cache(maxsize=None)
    def source(name):
        file = Path(name)
        if file.is_relative_to(root):
            relative = file.relative_to(root)
            parts = relative.parts
            if (len(parts) >= 4 and parts[0] == "crates" and parts[2] == "src"
                    and file.suffix == ".rs" and ".." not in parts):
                return relative.as_posix()
        return None

    for path in exports:
        for unit in json.loads(path.read_bytes())["data"]:
            if "functions" not in unit:
                raise ValueError(f"{path} requires a full LLVM export with functions")
            for function in unit["functions"]:
                first = True
                for line, col, end, stop, hits, index, _, kind in function["regions"]:
                    if kind != 0:  # LLVM code regions only
                        continue
                    relative = source(function["filenames"][index])
                    if relative is None:
                        continue
                    span = (line, col, end, stop)
                    if first:
                        yield relative, "function", span, function["count"]
                        first = False
                    yield relative, "region", span, hits


def measure(root, production, observations):
    """Report total and covered functions and regions for every emitted source."""
    inventory = defaultdict(dict)
    for file, kind, span, _ in spans(root, production):
        inventory[file, kind][span] = False
    if not inventory:
        raise ValueError("no production Rust spans under this checkout")
    for profile in observations:
        matched = False
        for file, kind, span, hits in spans(root, [profile]):
            counts = inventory.get((file, kind))
            if counts is not None and span in counts:
                matched = True
                if hits:
                    counts[span] = True
        if not matched:
            raise ValueError(f"{profile} has no matching production spans")
    for file in sorted({name for name, _ in inventory}):
        functions = inventory[file, "function"]
        regions = inventory[file, "region"]
        yield file, len(functions), sum(functions.values()), len(regions), sum(regions.values())


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--root", type=Path, default=Path.cwd())
    parser.add_argument("--production", type=Path, nargs="+", required=True)
    parser.add_argument("--observations", type=Path, nargs="+", required=True)
    args = parser.parse_args()
    writer = csv.writer(sys.stdout)
    writer.writerow(["file", "functions", "covered_functions", "regions", "covered_regions"])
    writer.writerows(measure(args.root.resolve(), args.production, args.observations))


if __name__ == "__main__":
    main()
