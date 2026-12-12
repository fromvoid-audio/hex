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
fi
if [ "$platform" = Darwin ] && [ "$raw_source" = false ]; then
    exec python3 scripts/run-source-bundle.py "$@"
fi
exec cargo run -r -- "$@"
