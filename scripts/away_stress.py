"""Opt-in local qualification. Run from the checkout with
python3 scripts/cargo-slot.py python3 scripts/away_stress.py --rounds 3

Use short batches to release the build slot between runs. Capture stdout and
stderr together for the raw benchmark reports. The browser profile creates
about 1.7 GiB of temporary WAVs once per batch. Turnover uses 100 sparse
68 MB files per round. No external plugins or sound card.
"""
import argparse
import os
import re
import subprocess
import sys
import tempfile
import time

from playback_stress import ROOT, build, check_soak, fields, require_tests


def check_turnover(output):
    workload = fields(output, "sources=")
    shutdown = fields(output, "shutdown_joined=")
    if (workload.get("sources") != "100" or workload.get("pages_each") != "128"
            or workload.get("source_frames") != "17000000"
            or workload.get("first_page") != "2048" or workload.get("full_pcm") != "exact"):
        raise ValueError("missing sustained long-source render or PCM mismatch")
    returned, total = map(int, shutdown.get("accounted_buffers", "").split("/"))
    if shutdown.get("shutdown_joined") != "true" or not returned == total > 0:
        raise ValueError("stream worker or buffers did not return")


def check_workflows(output):
    for module in ("scene_editing", "bounce_fidelity", "project_recovery", "service"):
        if not any(line.startswith(f"test {module}::") and line.endswith(" ... ok")
                   for line in output.splitlines()):
            raise ValueError(f"no passing {module} workflow")


def check_integration(output):
    if not re.search(r"^test result: ok\. [1-9]\d* passed; 0 failed; 0 ignored;", output, re.M):
        raise ValueError("expected a nonempty integration target with no ignored tests")


def check_browser(output):
    # The profile prints a duration even if the final worker was cancelled.
    header = re.search(r"^mode shared; ([1-9]\d*) files;", output, re.M)
    if not header:
        raise ValueError("missing browser selection count")
    last = int(header[1]) - 1
    for job in ("Waveform", "Audition"):
        if not re.search(rf" {job} #{last} ready$", output, re.M):
            raise ValueError(f"{job} missing for final browser selection {last}")


def workloads(browser_dir):
    soak = build("hex-audio", "profile_endurance_soak", "allocation-probe", example=True)
    live = build("hex-engine", "session_and_live")
    handoff = build("hex-engine", "profile_session_handoff", example=True)
    edits = build("hex-project", "profile_edits", example=True)
    midi = build("hex-session", "profile_midi_edits", example=True)
    session = build("hex-session", "session_and_project")
    browser = build("hex-session", "profile_browser_stepping", example=True)
    cases = [
        ([soak], check_soak),
        ([live, "--ignored", "--test-threads=1", "mixed_profile_oracle_100_track_soak"],
         lambda output: require_tests(output, 2)),
        ([handoff], None),
        ([handoff, "--loop-tempo"], None),
        ([edits], None),
        ([session, "--test-threads=1"], check_workflows),
        ([midi], None),
        ([build("hex-session", "profile_device_gestures", example=True)], None),
        ([build("hex-session", "profile_trivial_edits", example=True)], None),
        ([build("hex-audio", "profile_transport_transitions", example=True)], None),
        ([build("hex-audio", "profile_session_routes", example=True), "256"], None),
        ([build("hex-audio", "profile_stream_callback", "allocation-probe", example=True)], None),
        ([build("hex-stream", "profile_active_turnover", example=True), "--sustained-long"],
         check_turnover),
        ([browser, "--dir", browser_dir, "--interval-ms", "0"], check_browser),
    ]
    for action in ("", "duplicate-", "paste-", "switch-", "time-copy-", "locator-"):
        cases.append(([midi, f"--{action}recovery"], None))
    for package, target, features, test in (
        ("hex-project", "midi", "", "midi_note_overwrite::dense_note_move_visible_geometry_profile"),
        ("hex-storage", "migrations", "", "decode_timing::large_current_project_decode_timing"),
        ("hex-stream", "reference_channel", "test-support", "granular_checkpoint_cache_profile"),
    ):
        binary = build(package, target, features)
        cases.append(([binary, "--ignored", "--nocapture", "--exact", test],
                      lambda output: require_tests(output, 1)))
    for package, features, targets in (
        ("hex-export", "instrument-test-support", ("compensated", "prepared_mutable")),
        ("hex-session", "", ("automation_take_density",)),
        ("hex-audio", "allocation-probe,stream-test-support",
         ("gain_recording_native", "stream_pressure_boundary", "stream_publication")),
        ("hex-stream", "test-support,allocation-probe",
         ("read_fault_gate", "worker_runtime", "warped_streaming", "callback_allocations")),
    ):
        for target in targets:
            binary = build(package, target, features)
            cases.append(([binary, "--test-threads=1"], check_integration))
    return cases


def run_rounds(cases, rounds):
    failures = 0
    for index in range(1, rounds + 1):
        for command, check in cases:
            print(f"\nround={index} command={command}", flush=True)
            start = time.monotonic()
            try:
                result = subprocess.run(command, stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
                                        text=True, timeout=25)
                print(result.stdout, flush=True)
                result.check_returncode()
                if check:
                    check(result.stdout)
            except (ValueError, KeyError, OSError, subprocess.SubprocessError) as error:
                if isinstance(error, subprocess.TimeoutExpired) and error.stdout:
                    print(error.stdout.decode(errors="replace"))
                print(f"FAILED round={index} command={command}: {error}", flush=True)
                failures += 1
            finally:
                print(f"elapsed={time.monotonic() - start:.3f}s", flush=True)
        if failures:
            break
    return failures


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--rounds", type=int, default=1)
    args = parser.parse_args()
    if args.rounds < 1:
        parser.error("--rounds must be positive")
    os.chdir(ROOT)
    revision = subprocess.check_output(["git", "rev-parse", "HEAD"], text=True).strip()
    print(f"revision={revision} rounds={args.rounds}", flush=True)
    start = time.monotonic()
    with tempfile.TemporaryDirectory(prefix="hex-away-") as browser_dir:
        cases = workloads(browser_dir)
        print(f"build_seconds={time.monotonic() - start:.3f}", flush=True)
        failures = run_rounds(cases, args.rounds)
    print(f"failures={failures}")
    return int(bool(failures))


if __name__ == "__main__":
    sys.exit(main())
