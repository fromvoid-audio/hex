# mpk mini 3 presets

hold **prog select** and tap pad **1** for **hex relative** or pad **2** for **hex absolute** after installing these programs. select the mpk mini 3 input in hex, enable **auto map** and click a device parameter. click again after changing the knob format.

- **hex relative** is for endless encoders. use **knobs · auto** and turn from the focused parameter’s current value. the parameter itself still has limits.
- **hex absolute** is for matching the controller display. choose **absolute · scaled**. the first message takes over the parameter. 0 and 127 reach the ends of its scale. the controller stops sending at each limit.

both programs assign knobs 1–8 to cc 1–8. normal midi routing remains active, including modulation on cc 1. both use the same keyboard, pad, joystick and arpeggiator settings. installing a whole program replaces those settings too.

## backup and installation

the standalone tool runs outside hex. connect one mpk mini 3. run from the repository root with python 3.9 or later. keep backups outside the repository. use a new directory for each backup.

```sh
python3 -m venv /tmp/hex-mpk-tools
source /tmp/hex-mpk-tools/bin/activate
python -m pip install mido==1.3.3 python-rtmidi==1.5.8
tool=scripts/mpk_mini_3.py
backup="$HOME/Documents/mpk-backup"
python "$tool" backup "$backup"
python "$tool" monitor
```

the monitor shows channel, cc number and value. press ctrl-c to finish. the backup includes the current temporary program in 0.syx and the eight saved slots. each write also requires a fresh backup filename and checks the result by reading the program back. **slot 0 only changes the temporary program. slots 1 and 2 overwrite saved programs.** try the temporary program first.

```sh
python "$tool" write presets/mpk-mini-3/hex-relative.syx --slot 0 --backup "$backup/before-preview.syx"
python "$tool" write presets/mpk-mini-3/hex-relative.syx --slot 1 --backup "$backup/before-relative.syx"
python "$tool" write presets/mpk-mini-3/hex-absolute.syx --slot 2 --backup "$backup/before-absolute.syx"
```

to restore slot 1, use the following command. substitute 2 in both the filename and slot argument for slot 2. select the restored program on the controller.

```sh
python "$tool" write "$backup/1.syx" --slot 1 --backup "$backup/pre-restore-1.syx"
```

## reproducing the presets

the checked-in pair was exported from the current program on an mpk mini 3 on 21 december 2026. use a backup of your preferred program to retain your own non-knob settings. export works offline and creates two new sysex files.

```sh
python "$tool" export "$backup/0.syx" /tmp/hex-mpk-presets
python -m unittest discover -s scripts -p test_mpk_mini_3.py
```

the tool targets the mk3 only. it uses the [mpk3 message layout](https://github.com/tsmetana/mpk3-settings/blob/master/src/message.h) and [program exchange observations](https://joonas.fi/2021/02/reverse-engineering-midi-devices-akai-mpk-mini-mk3/). it converts device replies to 254-byte write messages. byte 7 selects the slot, bytes 8–23 hold the name and eight 20-byte knob records start at byte 92. each holds mode, cc, low, high and a 16-byte name. use only trusted programs. a successful readback confirms settings, not physical direction or plug-in behavior.
