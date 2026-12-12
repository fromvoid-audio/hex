# hex

hex is a native Rust digital audio workstation using GPUI and CPAL, currently in active alpha for macOS arm64.

![hex arrangement view](docs/screenshots/arrangement.png)

- Arrange audio and MIDI tracks alongside a clip/scene Session view.
- Mix with built-in native devices and hosted VST3 plug-ins, with MTS-ESP tuning support.
- Render projects from the CLI or launch the desktop app directly from source.

## Build

**First time building hex?** Choose your computer for installation steps, copy-and-paste commands and troubleshooting.

- [macOS on Apple silicon](docs/build.md#macos) — primary development platform
- [Linux on Ubuntu 24.04 LTS](docs/build.md#linux) — experimental
- [Windows 11 on Intel or AMD](docs/build.md#windows) — experimental

### macOS quick reference

Install Xcode Command Line Tools and Rustup, then run these commands from the hex folder. The `./launch` shortcuts also use Python 3.

```sh
cargo run --release --locked            # build and run hex
cargo run --release --locked -- --demo  # launch with the demo session
cargo build --release --locked          # build release binary only
./launch                                # pull, build, and run a temporary macOS hex.app
./launch --installed                    # run the previously installed macOS hex.app
./launch --source                       # pull and run the bare optimized executable
```

Source launches stop if updating the checkout requires merging or rebasing your commits.

Run `python3 scripts/local-ci.py` to execute local checks.

## About

I’m [PORTALSURFER](https://soundcloud.com/portalsurfer). I make music and build instruments and tools for making it under [fromvoid](https://github.com/fromvoid-audio). I use AI extensively in that work and share these projects so more people can make music, whatever their budget.

I build this software for myself first and foremost and offer no guarantees of support. That said, I welcome code, documentation, and interesting ideas, and I’m happy to add them when we align on the direction.

---

Copyright wasn't just inconvenienced by AI; perhaps it was always the wrong bet.

We treated ideas like property, then acted surprised when progress slowed and wealth pooled upward. But evolution has always followed a simple pattern: copying, mutation, and selection. Ideas, like living things, develop through variation and iteration.

Perhaps the mistake was never copying, but our insistence on preventing it.

Soon, software will be something we simply wish into existence, endlessly adapting to our needs. When creation becomes abundant, artificial scarcity loses its purpose.

fromvoid is built in the open, not as charity, but as a refusal to restrict the evolution of ideas.

Copy. Mutate. Select. Repeat.

## Support

If you’d like to help cover development costs, you can chip in on Ko-fi:

<a href='https://ko-fi.com/F7X2225YCF' target='_blank'><img height='36' style='border:0px;height:36px;' src='https://storage.ko-fi.com/cdn/kofi6.png?v=6' border='0' alt='Buy Me a Coffee at ko-fi.com' /></a>

---

[Development workflow](docs/development-workflow.md) · [Local CI](docs/local-ci.md) · [AGENTS.md](AGENTS.md) · [Attribution](ATTRIBUTION.md)
