# hex

hex is a digital audio workstation for macOS. Record audio and MIDI, play clips together in the console, and arrange them into a song. You can also build your own tuning and hear how it changes a melody.

**[Download hex for Apple silicon](https://github.com/fromvoid-audio/hex/releases/latest)** · [Manual](https://fromvoid.dev/hex/manual/) ([PDF](https://github.com/fromvoid-audio/hex/releases/latest/download/hex-manual.pdf)) · [Report a bug or suggest an idea](https://github.com/fromvoid-audio/hex/issues)

Choose the **.dmg** under **Assets**, open it, and drag hex into Applications. **hex is in active alpha.** Start with a new project or a copy of a song you want to keep.

![hex arrangement with grouped audio and MIDI tracks, the project browser, Insight meters and an open EQ](docs/screenshots/readme-arrangement.png)

## Make your first loop

1. Choose **file → new project** and check your audio output in **hex → settings**.
2. Drag a WAV file from Finder onto the arrangement.
3. Click the clip header and press **W** to loop it. Press **Space** to play or stop.

With the loop playing, select an empty track and press **⌘⌥B** if the browser is hidden. Click a short sample and tap **Return** in time with the beat. Each tap places a clip in the arrangement. Try a hi-hat on the offbeats.

## Explore hex

- **Play clips together.** Press **Tab** to switch between the arrangement and the console. Launch individual clips or a whole scene, then mix the tracks with built-in devices and VST3 plug-ins.
- **Explore a different tuning.** Press **⌘⌥T** to open the tuning editor. Move a scale degree and audition the interval with the built-in synth. Compatible VST3 instruments can follow it through MTS-ESP.
- **Share a mix.** Export the song as audio or render stems to take into another session.

## Help shape hex

[Search existing issues](https://github.com/fromvoid-audio/hex/issues) or [open an issue](https://github.com/fromvoid-audio/hex/issues/new). Tell me what you were trying to make and where you got stuck. The [contributor guide](CONTRIBUTING.md) covers bug reports, workflow ideas, manual corrections and code changes.

## Build from source

hex is a native Rust application built with GPUI and CPAL. Follow the setup instructions for your platform.

- [macOS on Apple silicon](docs/build.md#macos) — primary development platform
- [Linux on Ubuntu 24.04 LTS](docs/build.md#linux) — experimental
- [Windows 11 on Intel or AMD](docs/build.md#windows) — experimental, with [optional ASIO setup](docs/build.md#windows-asio)

<details>
<summary>macOS build and launch commands</summary>

Install Xcode Command Line Tools and Rustup, then run these commands from the hex folder. Python 3 prepares the plug-in helpers for `cargo run --release` and `./launch`; without them hex starts, but plug-ins do not load.

```sh
cargo run --release --locked            # build and run hex
cargo run --release --locked -- --demo  # launch with the demo session
cargo build --release --locked          # build release binary only
./launch                                # pull, build, and run a temporary macOS hex.app
./launch --installed                    # run the local development bundle (artifacts/hex.app)
./launch --source                       # pull and run the bare optimized executable
```

Source launches stop if updating the checkout requires merging or rebasing your commits.

</details>

## About

I’m [PORTALSURFER](https://soundcloud.com/portalsurfer). I make music and build instruments and tools for making it under [fromvoid](https://github.com/fromvoid-audio). I use AI extensively in that work and share these projects so more people can make music, whatever their budget.

I build this software for myself first and foremost and offer no guarantees of support. That said, I welcome code, documentation, and interesting ideas, and I’m happy to add them when we align on the direction.

[Read the fromvoid manifesto](MANIFESTO.md)

## Support

If you’d like to help cover development costs, you can chip in on Ko-fi:

<a href='https://ko-fi.com/F7X2225YCF' target='_blank'><img height='36' style='border:0px;height:36px;' src='https://storage.ko-fi.com/cdn/kofi6.png?v=6' border='0' alt='Buy Me a Coffee at ko-fi.com' /></a>

---

[MIT license](LICENSE) · [Development workflow](docs/development-workflow.md) · [Local CI](docs/local-ci.md) · [AGENTS.md](AGENTS.md) · [Attribution](ATTRIBUTION.md)
