"""Headless Console recording qualification on the exact local revision."""
from datetime import datetime, timezone
import json
import os
from pathlib import Path
import platform
import re
import subprocess
import sys
import tempfile
import time

ROOT = Path(__file__).resolve().parents[1]


def completed(log, groups):
    """Require every requested filter and every selected test to finish."""
    names = re.findall(r"^test (\S+) \.\.\. ", log, re.M)
    summary = re.findall(r"^test result: ok\. (\d+) passed; 0 failed; 0 ignored;", log, re.M)
    if not names or len(set(names)) != len(names) or summary != [str(len(names))]:
        raise ValueError("missing, skipped or duplicate cases")
    for group in groups:
        if not any(group in name for name in names):
            raise ValueError(f"unmatched test filter {group}")
    return len(names)


def rows(log, kind):
    result = []
    for line in re.findall(rf"(?:^| \.\.\. ){kind} (.*)$", log, re.M):
        fields = {}
        for pair in line.split():
            key, value = pair.split("=")
            if key in fields or not value.isdecimal():
                raise ValueError(f"invalid {kind} measurement {pair}")
            fields[key] = int(value)
        result.append(fields)
    return result


def profiles(log, hosted=False):
    """Check the workload and budgets independently of the measured times."""
    rates = [(44_100, 128), (48_000, 64)]
    combined = [dict(rate=rate) for rate, _ in rates]
    metrics = ("live_worker",) if hosted else ("live_queue", "live_storage")
    for kind in ("live_set", *metrics):
        evidence = rows(log, kind)
        if len(evidence) != len(rates):
            raise ValueError(f"expected exactly two {kind} records")
        for profile, row in zip(combined, evidence):
            if row.get("rate") != profile["rate"]:
                raise ValueError(f"wrong sample rate for {kind}")
            if (profile.keys() & row.keys()) - {"rate"}:
                raise ValueError(f"duplicate {kind} fields")
            profile.update(row)
    peaks = rows(log, "live_peak")
    if len(peaks) != len(rates) or rows(log, "live_late"):
        raise ValueError("missing peak details or late callback")
    for (rate, block), p, peak in zip(rates, combined, peaks):
        budget = block * 1_000_000_000 // rate
        try:
            if not (p["frames"] == block and p["scenes"] == 1000
                    and p["blocks"] == (rate * 1000 // 16) // block
                    and p["budget_ns"] == budget and p["misses"] == 0
                    and 0 < p["first_ns"] <= p["max_ns"]
                    and 0 < p["p50_ns"] <= p["p99_ns"] <= p["p999_ns"] <= p["max_ns"] <= budget):
                raise ValueError(f"unqualified callback at {rate}/{block}: {p}")
            if not (peak["rate"] == rate and peak["wall_ns"] == p["max_ns"]
                    and 0 < peak["frame"] <= block * p["blocks"] and peak["frame"] % block == 0
                    and peak["begin_ns"] + peak["render_ns"] + peak["finish_ns"] == peak["wall_ns"]
                    and peak["cpu_ns"] > 0 and peak["page_ins"] >= 0
                    and peak["wait_ns"] <= (p["wait_max_ns"] if hosted else 0)):
                raise ValueError(f"incomplete peak callback at {rate}/{block}: {peak}")
            if hosted:
                if not (p["calls"] == p["blocks"]
                        and 0 < p["wait_p50_ns"] <= p["wait_p99_ns"] <= p["wait_max_ns"] <= 2 * budget):
                    raise ValueError(f"incomplete worker timing at {rate}/{block}: {p}")
            elif not (p["routes_peak"] == 24 and p["starved_callbacks"] == 0
                    and 0 < p["midi_peak"] <= p["midi_capacity"]
                    and 0 < p["output_peak"] <= p["output_capacity"]
                    and 0 < p["pages"] <= p["page_bytes"]
                    and 0 < p["retained_bytes"] <= p["construction_bytes"]):
                raise ValueError(f"unqualified live set at {rate}/{block}: {p}")
        except KeyError as error:
            raise ValueError(f"missing measurement {error}") from error
    return combined


def delivery(log, hosted):
    """No worker catch-up between callbacks. Check the two-quantum bridge at consumption."""
    result = rows(log, "live_delivery")
    if len(result) != 2:
        raise ValueError("expected two continuous delivery profiles")
    for row, (rate, frames) in zip(result, [(44_100, 128), (48_000, 64)]):
        blocks = rate // frames
        expected = dict(rate=rate, frames=frames, blocks=blocks, bridge=2 if hosted else 0,
                        checked=blocks - int(hosted), late_starts=0, late_outputs=0, missing=0,
                        concealed=0)
        if (any(row.get(key) != value for key, value in expected.items())
                or not 0 < row.get("max_ns", 0) <= frames * 1_000_000_000 // rate):
            raise ValueError(f"unqualified continuous output at {rate}/{frames}: {row}")
    return result


def source():
    def git(*args):
        return subprocess.check_output(["git", *args], text=True).strip()

    if git("status", "--porcelain"):
        raise ValueError("use a clean checkout for exact-source measurements")
    return git("rev-parse", "HEAD")


def exercise(binaries, execute):
    """Keep the deadline trace separate from injected faults and editor work."""
    failures = []

    def run(name, binary, groups, ignored=False):
        try:
            execute(name, binary, groups, ignored=ignored)
        except (OSError, ValueError, subprocess.SubprocessError) as error:
            failures.append(f"{name} failed ({error})")

    native = ["live_set::live_set_thousand_scenes"]
    worker = ["live_set::hosted::live_hosted_mix"]
    for phase in ("first", "repeat"):
        run(phase, binaries["audio"], native, ignored=True)
    run("rapid", binaries["audio"], ["rapid::record_a_thousand_consecutive_cells"], ignored=True)
    run("playback", binaries["audio"], [
        "console_mixed_set_matches_independently_retriggered_attacks_and_scene",
        "console_mixed_set_joins_during_a_held_gate_without_retrigger_or_double_tail",
        "four_passes_sound_before_the_editor_drains_receipts",
        "finish_closes_a_held_key_at_the_confirmed_cursor",
        "console_recording_keeps_two_seconds_of_expression_without_editor_polling",
        "one_scene_records_the_keys_and_their_print_on_the_same_two_edges",
        "output_lead_input_preroll_yields_alignable_recorded_samples",
    ])
    run("faults", binaries["audio"], [
        "console_mixed_set_output_loss_ends_once_at_the_confirmed_prefix",
        "a_late_scene_keeps_the_playing_route_and_monitor_on_the_recording_clock",
        "input_failure_at_a_scene_cut_removes_only_the_monitored_signal",
        "event_pressure_preserves_prefix_and_reserved_aborted_terminal_before_rearm",
        "a_partial_disk_error_cannot_promote_the_live_tail",
        "disk_can_wait_through_sixty_seconds_and_two_wraps",
        "disconnected_scene_preserves_every_confirmed_prefix_without_a_complete_result",
        "no_clock_progress_releases_the_scene_and_closes_every_file",
        "callback_stops_while_a_worker", "pre_fault_session_launch_cannot_restart",
        "worker_failure_after_audible_pcm", "priority_stop_clears_pending",
    ])
    run("hosted", binaries["hosted"], [
        "console_hosted_instrument_and_print_loop_at_44100_128",
        "console_hosted_instrument_and_print_loop_at_48000_64",
        "effect_power_and_removal_preserve_a_paired_recording",
        "verified_stream_through_native_main_effect_keeps_compensated_pcm",
        "verified_stream_through_native_track_effect_keeps_compensated_pcm",
        "verified_stream_through_native_return_effect_keeps_compensated_pcm",
    ], ignored=True)
    run("mixed_worker", binaries["mixed_worker"], worker, ignored=True)
    run("paced_native", binaries["audio"], ["live_set::live_paced_native"], ignored=True)
    run("paced_worker", binaries["mixed_worker"], ["live_set::hosted::live_paced_worker"], ignored=True)
    run("history", binaries["session"], [
        "a_long_set_keeps_every_applied_change_and_one_undo",
        "a_jam_starting_on_a_later_pass_retains_the_running_audio_phase",
        "a_console_take_fills_its_cell_and_repeats_through_undo_and_reopen",
        "recorded_loop_overwrites_only_the_last_pass_and_reopens_with_earlier_audio",
        "recorded_scene_uses_one_history_entry_for_both_audio_files_and_the_instrument",
        "recorded_console_destinations_do_not_erase_clips_or_collapse_into_one",
        "continuous_overdub_reaches_the_worker_once_and_undo_removes_just_the_last_layer",
        "resident_overdub_publishes_only_the_final_layer_and_can_retry_refusal",
    ])
    run("editor", binaries["ui"], [
        "scene_trigger_includes_four_interface_pairs_in_the_same_undo",
        "scene_trigger_stop_before_the_cut_never_relaunches_either_lane",
        "scene_trigger_retains_the_notes_when_the_writer_fails",
        "alternating_midi_destinations_keep_their_own_pitches_and_last_launch",
        "alternating_audio_destinations_keep_their_source_and_last_launch",
        "record_rehearse_resume_and_undo_follow_the_same_playing_clip",
        "an_interrupted_jam_needs_confirmation_and_recovers_only_the_complete_part",
    ])
    run("prepared_native", binaries["audio"], native, ignored=True)
    run("prepared_worker", binaries["mixed_worker"], worker, ignored=True)
    if failures:
        raise ValueError(", ".join(failures))


def record_callbacks(output, record):
    record["peak_callbacks"] = rows(output, "live_peak")
    record["late_callbacks"] = rows(output, "live_late")


def measure(command, path, env, record):
    """Keep process memory and OS faults separate from callback counters."""
    record["load_before"] = os.getloadavg()
    deadline = time.monotonic() + 90
    with path.open("wb") as stream, subprocess.Popen(
            command, cwd=ROOT, env=env, stdout=stream, stderr=subprocess.STDOUT) as child:
        while True:
            pid, status, usage = os.wait4(child.pid, os.WNOHANG)
            if pid:
                # wait4 reaped the process, so Popen need not wait for it again.
                child.returncode = os.waitstatus_to_exitcode(status)
                break
            if time.monotonic() >= deadline:
                child.kill()
                raise subprocess.TimeoutExpired(command, 90)
            time.sleep(0.005)
    record.update(load_after=os.getloadavg(), involuntary_switches=usage.ru_nivcsw,
                  voluntary_switches=usage.ru_nvcsw,
                  minor_faults=usage.ru_minflt, major_faults=usage.ru_majflt,
                  peak_resident_bytes=usage.ru_maxrss * (1 if sys.platform == "darwin" else 1024))
    if child.returncode:
        # The extended test fails after reporting every miss and retiring
        # its workers. Preserve that trace alongside the original exit code.
        try:
            record_callbacks(path.read_text(errors="replace"), record)
        except (OSError, ValueError) as error:
            record["timing_error"] = str(error)
        raise subprocess.CalledProcessError(child.returncode, command)


def read_ahead(image):
    """Mirror one pass of hex-audio/src/executable_cache.rs before playback."""
    size = 0
    limit = 128 * 1024**2
    with image.open("rb") as stream:
        while size < limit:
            chunk = stream.read(min(1024**2, limit - size))
            if not chunk:
                break
            size += len(chunk)
    return size


def measure_prepared(command, path, env, record):
    """Start with a fresh executable identity, independent of the earlier runs."""
    with tempfile.TemporaryDirectory(dir=path.parent) as temp:
        image = Path(temp) / Path(command[0]).name
        start = time.monotonic()
        subprocess.run(["cp", "-c", command[0], image], check=True)
        record["clone_s"] = time.monotonic() - start
        start = time.monotonic()
        record["read_bytes"] = read_ahead(image)
        record["read_s"] = time.monotonic() - start
        record["source_executable"] = command[0]
        record["command"] = [str(image), *command[1:]]
        measure(record["command"], path, env, record)


def main():
    from playback_stress import build

    if sys.platform != "darwin" or platform.machine() != "arm64":
        raise SystemExit("The controlled live host fixture requires an arm64 Mac.")
    os.chdir(ROOT)
    os.environ.setdefault("RUST_MIN_STACK", "16777216")
    revision = source()
    stamp = datetime.now(timezone.utc).strftime("%Y%m%dT%H%M%SZ")
    directory = ROOT / "artifacts" / "live-set" / f"{stamp}-{revision[:12]}"
    directory.mkdir(parents=True)
    report = directory / "report.json"
    print(report, flush=True)
    started = time.monotonic()
    evidence = dict(revision=revision, profile="release", platform=platform.platform(),
                    rustc=subprocess.check_output(["rustc", "-Vv"], text=True), runs=[],
                    status="incomplete", started_utc=stamp, fixtures={})

    def save():
        evidence["elapsed_s"] = round(time.monotonic() - started, 3)
        report.write_text(json.dumps(evidence, indent=2) + "\n")

    def run(name, binary, groups, ignored=False):
        command = [binary, "--nocapture", "--test-threads=1"]
        if ignored:
            command.append("--ignored")
        command.extend(groups)
        print(name, flush=True)
        record = dict(name=name, command=command, log=f"{name}.log", status="incomplete")
        env = os.environ.copy()
        hosted_mix = name in ("mixed_worker", "prepared_worker")
        if hosted_mix or name == "paced_worker":
            record["environment"] = {"HEX_ORIGINAL_INSTANCE_VARIANT": "127"}
            env.update(record["environment"])
        evidence["runs"].append(record)
        save()
        start = time.monotonic()
        try:
            path = directory / record["log"]
            if name in ("prepared_native", "prepared_worker"):
                measure_prepared(command, path, env, record)
            else:
                measure(command, path, env, record)
            output = path.read_text()
            record["passed"] = completed(output, groups)
            if hosted_mix or name in ("first", "repeat", "prepared_native"):
                record_callbacks(output, record)
                record["profiles"] = profiles(output, hosted=hosted_mix)
            if name in ("paced_native", "paced_worker"):
                record["delivery"] = delivery(output, hosted=name == "paced_worker")
            if name == "rapid":
                expected = dict(batches=64, cells=1024, notes=1024, cuts=960, finishes=64, wraps=64)
                if rows(output, "live_recording") != [expected]:
                    raise ValueError("incomplete consecutive take coverage")
                record["recording"] = expected
        except (OSError, ValueError, subprocess.SubprocessError) as error:
            record.update(status="failed", error=str(error))
            raise
        finally:
            record["test_s"] = round(time.monotonic() - start, 4)
            save()
        record["status"] = "passed"
        save()

    save()
    try:
        for variable, role in (("HEX_VST3_MACOS_RECEIPT", "controlled"),
                               ("HEX_VST3_INSTANCE_RECEIPT", "instance")):
            default = ROOT / "artifacts" / f"vst3-local-{role}" / "controlled-macos.json"
            receipt = Path(os.environ.get(variable, default)).resolve()
            os.environ[variable] = str(receipt)
            subprocess.run([sys.executable, "crates/hex-plugin-scan/native/macos_bootstrap.py",
                            "verify", "--receipt", str(receipt)], check=True)
            data = json.loads(receipt.read_bytes())
            evidence["fixtures"][role] = {k: data[k] for k in ("scope", "sdk_pins", "source_sha256")}
        build_start = time.monotonic()
        binaries = {
            "audio": build("hex-audio", None, "allocation-probe,stream-test-support"),
            "mixed_worker": build("hex-audio", "native_vst3_sdk", "vst3-sdk-tests"),
            "session": build("hex-session", None),
            "ui": build("hex-ui", None, "ui-test-support"),
            "hosted": build("hex-desktop", "native_vst3_plugins", "ui-test-support"),
        }
        evidence["build_s"] = round(time.monotonic() - build_start, 3)
        if source() != revision:
            raise ValueError("source changed during build")
        exercise(binaries, run)
        if source() != revision:
            raise ValueError("source changed during qualification")
        evidence["status"] = "passed"
    except (OSError, ValueError, KeyError, subprocess.SubprocessError) as error:
        evidence.update(status="failed", error=str(error))
        raise
    finally:
        save()


if __name__ == "__main__":
    main()
