#!/bin/sh
# Run the optimized desktop from the checkout already updated by launch.
set -e
raw_source=false
if [ "${1-}" = --source ]; then
    shift
    raw_source=true
fi
platform=$(uname -s)
if [ "$platform:$(uname -m)" = Darwin:arm64 ]; then
    HEX_LAUNCH_DISCOVERY_APP=$(python3 scripts/prepare-launch-discovery.py) || HEX_LAUNCH_DISCOVERY_APP=
    export HEX_LAUNCH_DISCOVERY_APP
    HEX_LAUNCH_INSTANCE_APP=$(python3 scripts/prepare-launch-discovery.py --instance) || HEX_LAUNCH_INSTANCE_APP=
    export HEX_LAUNCH_INSTANCE_APP
    HEX_LAUNCH_CLAP_HELPER=
    clap_sdk=${HEX_CLAP_SDK:-"$HOME/.cache/hex/clap-sdk"}
    if [ -f "$clap_sdk/include/clap/clap.h" ]; then
        clap_tools="$PWD/target/hex-clap-tools"
        if python3 -B crates/hex-clap-scan/native/build_live_macos.py --sdk "$clap_sdk" --output "$clap_tools"; then
            HEX_LAUNCH_CLAP_HELPER="$clap_tools/hex-clap-live"
        else
            echo "clap helper unavailable · check the pinned clap sdk" >&2
        fi
    fi
    export HEX_LAUNCH_CLAP_HELPER
fi
if [ "$platform" = Darwin ] && [ "$raw_source" = false ]; then
    exec python3 scripts/run-source-bundle.py "$@"
fi
exec cargo run -r -- "$@"
