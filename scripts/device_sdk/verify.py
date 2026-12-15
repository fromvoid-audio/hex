"""Integration check for an already staged SDK, independent of the source tree."""
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile


def verify(sdk: Path) -> None:
    with tempfile.TemporaryDirectory() as td:
        root = Path(td)
        key = root / "publisher.pem"
        subprocess.run([os.environ.get("OPENSSL", "openssl"), "genpkey", "-algorithm",
                        "ED25519", "-out", key], check=True)

        def run(*args, expected_error=None):
            result = subprocess.run([sys.executable, sdk / "hex-device", *args], cwd=root,
                                    text=True, capture_output=True, timeout=30)
            if expected_error is None:
                if result.returncode:
                    raise RuntimeError(result.stderr)
            elif result.returncode == 0 or expected_error not in result.stderr:
                raise RuntimeError(f"expected {expected_error}, got {result.stderr}")

        run("new", "invalid", "--publisher", "example.audio", "--type-id", "example.invalid",
            "--external-audio", "--rust", expected_error="no DSP module")
        run("new", "motion", "--publisher", "example.audio", "--type-id", "example.motion",
            "--modulator", "lfo")
        profile = root / "motion/modulator.json"
        settings = json.loads(profile.read_text())
        source = settings["source"]
        source.update(rate={"beats_per_cycle": 2}, waveform="triangle", phase=0.25)
        profile.write_text(json.dumps(settings))
        run("build", "motion", "--key", key)
        output = root / "motion/dist/motion.hexdevice"
        run("validate", output)
        original = output.read_bytes()
        source["rate"] = {"beats_per_cycle": 0}
        profile.write_text(json.dumps(settings))
        run("build", "motion", "--key", key, expected_error="invalid host device settings")
        if output.read_bytes() != original:
            raise RuntimeError("invalid source replaced the installed preset candidate")
        print("custom synced modulator passed")
        for name, field, invalid in [
            ("external_audio", "send_pair", 32), ("external_instrument", "midi_channel", 0),
            ("drum_rack", "base_note", 127), ("midi_rack", "branches", []),
        ]:
            kind = "rack" if name.endswith("_rack") else "hardware"
            run("new", name, "--publisher", "example.audio", "--type-id", f"example.{name}",
                "--" + name.replace("_", "-"))
            folder = root / name
            run("build", name, "--key", key)
            archive = folder / "dist" / f"{name}.hexdevice"
            run("validate", archive)
            data = archive.read_bytes()
            offset = 12 + int.from_bytes(data[8:12], "little")
            header = json.loads(data[12:offset])
            profile = folder / f"{kind}.json"
            if ([entry["path"] for entry in header["entries"]] != ["host/device.json"]
                    or data[offset:] != profile.read_bytes()):
                raise RuntimeError("expected only the profile settings")
            settings = json.loads(profile.read_text())
            settings[field] = invalid
            profile.write_text(json.dumps(settings))
            run("build", name, "--key", key, expected_error=f"invalid {kind} profile")
            profile.write_bytes(data[offset:] + b" " * 4097)
            run("build", name, "--key", key, expected_error="exceeds 4096 bytes")
            profile.write_bytes(data[offset:])
            (folder / "device.c").touch()
            run("build", name, "--key", key, expected_error="settings only")
            if archive.read_bytes() != data:
                raise RuntimeError("failed build replaced a good profile")
            print(f"{name} passed")
        run("new", "invalid", "--publisher", "example.audio", "--type-id", "example.invalid",
            "--instrument", "--sidechain", expected_error="sidechain requires an effect")
        run("new", "invalid", "--publisher", "example.audio", "--type-id", "example.invalid",
            "--midi", "--sidechain", expected_error="sidechain requires an effect")
        run("new", "invalid", "--publisher", "example.audio", "--type-id", "example.invalid",
            "--midi", "--sample-player", expected_error="sample player requires an instrument")
        run("new", "duck", "--publisher", "example.audio", "--type-id", "example.duck",
            "--effect", "--sidechain", "--rust")
        run("build", "duck", "--key", key)
        run("validate", root / "duck/dist/duck.hexdevice")
        preset = root / "duck/presets/example.hexpreset.json"
        for values, error in [([[1, 0.5]], "invalid device preset"),
                              ([[99, 1]], "invalid device preset"),
                              ([[1, 2], [1, 4]], "invalid device preset")]:
            preset.write_text(json.dumps(dict(name="bad", values=values)))
            run("build", "duck", "--key", key, expected_error=error)
        print("sidechain and presets passed")
        # Turn mix into a dry/wet switch. Probe both the panel and strict
        # binary preset values through the actual packaged host adapter.
        switch = root / "switch"
        run("new", "switch", "--publisher", "example.audio", "--type-id", "example.switch",
            "--effect")
        config = switch / "device.json"
        metadata = json.loads(config.read_text())
        metadata["capabilities"] |= 1 << 10
        config.write_text(json.dumps(metadata))
        source = switch / "device.c"
        source.write_text(source.read_text().replace(
            "HEX_CAP_AUDIO_EFFECT |", "HEX_CAP_TYPED_PARAMETERS | HEX_CAP_AUDIO_EFFECT |"
        ).replace("out->id = PARAM_MIX;", "out->id = PARAM_MIX; out->flags = HEX_PARAM_BOOLEAN;"))
        panel = switch / "panel.json"
        layout = json.loads(panel.read_text())
        layout["capabilities"].append("toggle")
        layout["sections"][0]["items"][1].update(widget="toggle_switch", label="wet")
        panel.write_text(json.dumps(layout))
        run("build", "switch", "--key", key, expected_error="invalid device preset")
        (switch / "presets/example.hexpreset.json").write_text(json.dumps(
            dict(name="dry", values=[[2, 0]])))
        run("build", "switch", "--key", key)
        print("typed switch passed")
        run("new", "player", "--publisher", "example.audio", "--type-id", "example.player",
            "--instrument", "--sample-player", "--rust")
        run("build", "player", "--key", key)
        run("validate", root / "player/dist/player.hexdevice")
        print("sample player passed")
        for kind in ("effect", "instrument", "midi"):
            for rust in (True, False):
                name = kind + ("_rust" if rust else "_c")
                folder = root / name
                run("new", name, "--publisher", "example.audio", "--type-id", f"example.{name}",
                    f"--{kind}", *(["--rust"] if rust else []))
                assets = folder / "assets"
                assets.mkdir()
                (assets / "sample").write_bytes(b"test resource")
                run("build", name, "--key", key)
                archive = folder / "dist" / f"{name}.hexdevice"
                run("validate", archive)
                original = archive.read_bytes()
                duplicate = root / "duplicate.hexdevice"
                run("bundle", archive, archive, "--key", key, "--output", duplicate,
                    expected_error="duplicate bundle target")
                if duplicate.exists():
                    raise RuntimeError("published an invalid bundle")
                run("build", name, "--key", key)
                if original != archive.read_bytes():
                    raise RuntimeError(f"non-reproducible output for {name}")
                damaged = root / "damaged.hexdevice"
                damaged.write_bytes(original[:-1] + bytes([original[-1] ^ 1]))
                run("validate", damaged, expected_error="digest mismatch")
                link = assets / "linked"
                link.symlink_to(key)
                run("build", name, "--key", key, expected_error="invalid resource")
                link.unlink()
                panel = folder / "panel.json"
                layout = panel.read_text()
                broken = json.loads(layout)
                broken["sections"][0]["items"][0]["parameter_id"] = 999
                panel.write_text(json.dumps(broken))
                run("build", name, "--key", key, expected_error="invalid device panel")
                panel.write_text(layout)
                config = folder / "device.json"
                metadata = json.loads(config.read_text())
                metadata["version"] = "2.0.0"
                config.write_text(json.dumps(metadata))
                run("build", name, "--key", key, expected_error="descriptor differs")
                metadata["sdk_sha256"] = "0" * 64
                config.write_text(json.dumps(metadata))
                run("build", name, "--key", key, expected_error="SDK ABI header mismatch")
                if original != archive.read_bytes():
                    raise RuntimeError("failed build replaced previous release")
                print(name, "passed")


if __name__ == "__main__":
    verify(Path(sys.argv[1]).resolve())
