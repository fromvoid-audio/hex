"""Export, back up and verify Akai MPK mini 3 programs. See docs/mpk-mini-3.md."""
import argparse
from pathlib import Path
import time

PORT = "MPK mini 3"
WRITE = bytes.fromhex("f0 47 7f 49 64 01 76")
REPLY = bytes.fromhex("f0 47 00 49 67 01 76")
QUERY = bytes.fromhex("f0 47 7f 49 66 00 01")


def validate(data, slot):
    if (slot not in range(9) or len(data) != 254
            or data[:7] != WRITE or data[7] != slot or data[-1] != 247
            or max(data[1:-1]) > 127):
        raise ValueError(f"invalid MPK mini 3 program for slot {slot}")


def preset(original, slot):
    validate(original, original[7] if len(original) > 7 else -1)
    if slot not in (1, 2):
        raise ValueError("Hex programs use slots 1 and 2")
    data = bytearray(original)
    data[7] = slot
    name = b"PGM:Hex Relative" if slot == 1 else b"PGM:Hex Absolute"
    data[8:24] = name
    for i in range(8):
        start = 92 + i * 20
        data[start:start + 4] = bytes([int(slot == 1), i + 1, 0, 127])
        data[start + 4:start + 20] = f"Knob{i + 1}".encode().ljust(16, b"\0")
    validate(data, slot)
    return bytes(data)


def read(port, slot):
    import mido

    port.send(mido.Message.from_bytes(QUERY + bytes([slot, 247])))
    deadline = time.monotonic() + 2
    while time.monotonic() < deadline:
        msg = port.poll()
        if msg is None:
            time.sleep(0.002)
        elif msg.type == "sysex":
            raw = bytes(msg.bytes())
            if raw.startswith(REPLY + bytes([slot])):
                data = WRITE + raw[7:]
                validate(data, slot)
                return data
    raise TimeoutError(f"no MPK mini 3 response for slot {slot}")


def save(path, data):
    with path.open("xb") as file:
        file.write(data)
    if path.read_bytes() != data:
        raise IOError(f"could not verify {path}")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="command", required=True)
    export = commands.add_parser("export")
    export.add_argument("source", type=Path)
    export.add_argument("directory", type=Path)
    commands.add_parser("monitor")
    backup = commands.add_parser("backup")
    backup.add_argument("directory", type=Path)
    write = commands.add_parser("write")
    write.add_argument("file", type=Path)
    write.add_argument("--slot", required=True, type=int, choices=range(9))
    write.add_argument("--backup", required=True, type=Path)
    args = parser.parse_args()
    if args.command == "export":
        source = args.source.read_bytes()
        args.directory.mkdir(parents=True, exist_ok=True)
        for slot, name in [(1, "hex-relative"), (2, "hex-absolute")]:
            save(args.directory / f"{name}.syx", preset(source, slot))
        return

    import mido

    if mido.get_input_names().count(PORT) != 1 or mido.get_output_names().count(PORT) != 1:
        raise SystemExit("connect exactly one MPK mini 3")
    if args.command == "monitor":
        with mido.open_input(PORT) as port:
            try:
                for msg in port:
                    if msg.type == "control_change":
                        print(msg.channel + 1, msg.control, msg.value, flush=True)
            except KeyboardInterrupt:
                return
    with mido.open_ioport(PORT) as port:
        if args.command == "backup":
            args.directory.mkdir(parents=True, exist_ok=False)
            for slot in range(9):
                save(args.directory / f"{slot}.syx", read(port, slot))
            return
        data = args.file.read_bytes()
        validate(data, data[7] if args.slot == 0 and len(data) > 7 else args.slot)
        # Slot zero is volatile. Never redirect a file to another saved slot.
        data = WRITE + bytes([args.slot]) + data[8:]
        save(args.backup, read(port, args.slot))
        port.send(mido.Message.from_bytes(data))
        time.sleep(0.25)
        if read(port, args.slot) != data:
            raise SystemExit(f"readback mismatch, previous program saved to {args.backup}")
        print(f"verified slot {args.slot}: {data[8:24]!r}")


if __name__ == "__main__":
    main()
