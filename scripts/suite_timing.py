"""Summarize three successful, prebuilt Nextest JUnit runs of one selection.

Run with three XML paths. Redirect stdout to CSV. Include setup and discovery
from the surrounding command timer separately. A CSV cannot certify the build,
feature flags, exit status, or completeness of the selected inventory.
"""
import argparse
import csv
import math
from pathlib import Path
import statistics
import sys
import xml.etree.ElementTree as ET


def p95(values):
    ordered = sorted(values)
    return ordered[math.ceil(0.95 * len(ordered)) - 1]


def samples(paths):
    if len(paths) != 3:
        raise ValueError("expected three runs")
    runs = set()
    times = {}
    for path in paths:
        root = ET.parse(path).getroot()
        run = root.get("uuid")
        if not run or run in runs or root.get("failures") != "0" or root.get("errors") != "0":
            raise ValueError(f"{path} lacks a distinct successful run")
        runs.add(run)
        seen = {}
        for case in root.iter("testcase"):
            identity = (case.get("classname"), case.get("name"))
            seconds = float(case.get("time", "nan"))
            if not all(identity) or identity in seen:
                raise ValueError(f"{path} missing or duplicate identity {identity}")
            if not math.isfinite(seconds) or seconds < 0:
                raise ValueError(f"{path} invalid time for {identity}")
            if any(child.tag not in {"system-out", "system-err", "properties"} for child in case):
                raise ValueError(f"{path} unsuccessful or retried case {identity}")
            seen[identity] = seconds
        if not seen or len(seen) != int(root.get("tests", "-1")):
            raise ValueError(f"{path} empty or incomplete selection")
        if times and seen.keys() != times.keys():
            raise ValueError(f"{path} changed selection")
        for identity, seconds in seen.items():
            times.setdefault(identity, []).append(seconds)
    return times


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("reports", type=Path, nargs=3)
    args = parser.parse_args()
    try:
        cases = samples(args.reports)
    except (ValueError, OSError, ET.ParseError) as error:
        parser.error(str(error))
    writer = csv.writer(sys.stdout)
    writer.writerow(["binary", "case", "run1_s", "run2_s", "run3_s", "median_s", "p95_s", "worst_s"])
    for key, row in sorted(cases.items()):
        writer.writerow([*key, *row, statistics.median(row), p95(row), max(row)])


if __name__ == "__main__":
    main()
