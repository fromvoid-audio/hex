"""Run via python3 scripts/cargo-slot.py python3 scripts/playback_stress.py.

Build release fixtures once, then run each workload alone. The VST3 profiles
use the same signed receipts as native_vst3_plugins and 256-frame workers.
The 64-frame stage profiles bracket track switching in separate processes.
Elapsed time includes scheduling interruptions. CPU time does not identify
their cause. Every ordinary deadline check remains in force.
"""
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import time

ROOT = Path(__file__).resolve().parents[1]


def build(package, target, features="", example=False):
    command = ["cargo", "build" if example else "test", "--locked", "--release",
               "--message-format=json-render-diagnostics", "-p", package]
    if features:
        command.extend(["--features", features])
    if target is None:
        command.extend(["--no-run", "--lib"])
        target = package.replace("-", "_")
    elif example:
        command.extend(["--example", target])
    else:
        command.extend(["--no-run", "--test", target])
    result = subprocess.run(command, stdout=subprocess.PIPE, text=True, check=True)
    paths = [item["executable"] for item in map(json.loads, result.stdout.splitlines())
             if item["reason"] == "compiler-artifact" and item["target"]["name"] == target
             and item["executable"]]
    if len(paths) != 1:
        raise ValueError(f"expected one executable for {target}, got {paths}")
    return paths[0]


def require_tests(output, count):
    if not re.search(rf"^test result: ok\. {count} passed; 0 failed; 0 ignored;", output, re.M):
        raise ValueError(f"expected {count} passing tests")


def fields(output, marker):
    lines = [line for line in output.splitlines() if marker in line]
    if len(lines) != 1:
        raise ValueError(f"expected one {marker} record, got {len(lines)}")
    return dict(re.findall(r"(\w+)=([^\s]+)", lines[0]))


def check_soak(output):
    for block in (128, 256):
        timing = fields(output, f"soak block={block} ")
        custody = fields(output, f"soak_custody block={block} ")
        parity = fields(output, f"parity block={block}:")
        if (parity["serial_vs_parallel_bit_exact"] != "true"
                or timing["callback_allocs"] != "(0,0,0,0)"
                or custody["non_finite"] != "0" or custody["unreturned_graphs"] != "0"
                or custody["shutdown_joined"] != "true" or int(custody["faults_recovered"]) != 3
                or int(custody["audible_blocks"]) == 0):
            raise ValueError(f"failed parity, recovery or resource checks at {block}")
        for key in ("domain_a_buffers", "domain_b_buffers"):
            returned, total = map(int, custody[key].split("/"))
            if not returned == total > 0:
                raise ValueError(f"stream buffers missing at {block}")
        if int(timing["above_period"]):
            raise ValueError(f"{block} frames: {timing['above_period']} over budget, "
                  f"{timing['playing_above_period']} while playing")
        if not 0 < float(timing["p99_us"]) < float(timing["period_us"]):
            raise ValueError(f"100-track p99 exceeds budget at {block}")


def check_profile(output, block):
    require_tests(output, 1)
    data = fields(output, "dense_playback rate=")
    slow = output.count("stage=slow_exchange")
    concealed = output.count("stage=concealed_output")
    print(f"workers: slow={slow} concealed={concealed}")
    if (int(data["block"]) != block or data["vst3_quantum"] != "256"
            or int(data["worker_blocks"]) == 0 or data["degraded_devices"] != "[]"
            or concealed or "worker_failure" in output or "diagnostics_loss" in output
            or not re.search(r"^session_finished .* failed=false .*queue_full: 0, closed: 0, "
                             r"truncated: 0, write_failed: 0, abandoned: 0 ", output, re.M)):
        raise ValueError("worker, diagnostics or coverage failure")
    deadlines = ("misses", "late_starts", "late_deliveries")
    if any(key not in data for key in deadlines):
        raise ValueError(f"incomplete delivery timing at {block}")
    if any(int(data[key]) for key in deadlines):
        raise ValueError(f"{block} frames: render misses={data['misses']} "
                         f"late starts={data['late_starts']} late deliveries={data['late_deliveries']} "
                         f"slow exchanges={slow}")
    p99, peak, budget = (int(data.get(k, 0)) for k in ("p99_ns", "max_ns", "budget_ns"))
    if not 0 < p99 <= peak <= budget or p99 == budget:
        raise ValueError(f"VST3 timing is incomplete or exceeds budget at {block}")


def check_switch_profile(output, phase, observed):
    data = fields(output, "dense_playback rate=")
    if (data["rate"], data["tracks"], data["vst3"], data["samples"]) != ("44100", "48", "16", "512"):
        raise ValueError(f"{phase}: incomplete 64-frame workload")
    pcm = data["pcm"]
    if not re.fullmatch(r"[0-9a-f]{16}", pcm) or pcm != observed.setdefault("pcm", pcm):
        raise ValueError(f"{phase}: 64-frame playback fingerprint mismatch")
    if phase != "deadline":
        cpu = fields(output, "dense_cpu samples=")
        if (cpu["samples"] != data["samples"] or cpu["callback_allocations"] != "0"
                or not 0 < int(cpu["cpu_p99_ns"]) <= int(cpu["cpu_max_ns"])):
            raise ValueError(f"{phase}: missing CPU coverage or callback allocation")
        print(f"64 frames {phase} track switch: wall_p99_ns={data['p99_ns']} "
              f"cpu_p99_ns={cpu['cpu_p99_ns']} budget_ns={data['budget_ns']} pcm={pcm}")
    check_profile(output, 64)


def main():
    os.chdir(ROOT)
    for name, folder in (("HEX_VST3_MACOS_RECEIPT", "controlled"),
                         ("HEX_VST3_INSTANCE_RECEIPT", "instance")):
        path = os.environ.setdefault(name, str(ROOT / "artifacts" / f"vst3-local-{folder}"
                                               / "controlled-macos.json"))
        subprocess.run([sys.executable, "crates/hex-plugin-scan/native/macos_bootstrap.py",
                        "verify", "--receipt", path], check=True)
    soak = build("hex-audio", "profile_endurance_soak", "allocation-probe", example=True)
    probes = build("hex-audio", "allocation_probes", "allocation-probe")
    session = build("hex-engine", "session_and_live")
    native = build("hex-desktop", "native_vst3_plugins", "ui-test-support")
    failures = []

    def run(command, check, block=0, *, phase=""):
        print(f"\n{command} block={block}", flush=True)
        started = time.monotonic()
        try:
            result = subprocess.run(command, env=dict(os.environ, HEX_PLAYBACK_PROFILE_BLOCK=str(block)),
                                    stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
                                    text=True, timeout=25)
            print(result.stdout, flush=True)
            result.check_returncode()
            check(result.stdout)
        except (ValueError, KeyError, subprocess.SubprocessError) as error:
            label = f" ({phase})" if phase else ""
            failures.append(f"{command[-1]}{label} block={block}: {error}")
        finally:
            print(f"elapsed={time.monotonic() - started:.3f}s")

    run([soak], check_soak)
    run([probes, "endurance_soak_boundary"], lambda out: require_tests(out, 1))
    run([session, "--ignored", "--test-threads=1", "mixed_profile_oracle_100_track_soak"],
        lambda out: require_tests(out, 2))
    run([native, "--ignored", "--test-threads=1", "plugins::live_stream::"],
        lambda out: require_tests(out, 8))
    run([native, "--ignored", "--test-threads=1", "plugins::latency_restart::"],
        lambda out: require_tests(out, 6))
    run([native, "--ignored", "--test-threads=1", "plugins::offline_bounce::"],
        lambda out: require_tests(out, 4))
    run([native, "--ignored", "--test-threads=1", "plugins::track_effect_move::",
         "plugins::track_effect_reorder::"], lambda out: require_tests(out, 7))
    observed = {}

    def switch_profile(phase):
        scenario = "deadline" if phase == "deadline" else "stage"
        name = f"plugins::performance_profile::dense_sixteen_vst3_{scenario}_profile"
        run([native, "--ignored", "--nocapture", "--exact", name],
            lambda out: check_switch_profile(out, phase, observed), 64, phase=phase)

    switch_profile("before")
    run([native, "--ignored", "--nocapture", "--test-threads=1",
         "plugins::performance_profile::track_switch::"],
        lambda out: require_tests(out, 2), 256)
    switch_profile("deadline")
    switch_profile("after")
    cases = [(block, "dense_sixteen_vst3_deadline_profile") for block in (128, 256)]
    cases.extend([(128, "dense_twelve_vst3_resume_deadline_profile"),
                  (128, "dense_sixteen_vst3_contended_deadline_profile")])
    for block, scenario in cases:
        name = f"plugins::performance_profile::{scenario}"
        run([native, "--ignored", "--nocapture", "--exact", name],
            lambda out: check_profile(out, block), block)
    if failures:
        sys.exit("\n".join(failures))


if __name__ == "__main__":
    main()
