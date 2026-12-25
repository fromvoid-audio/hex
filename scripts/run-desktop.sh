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
    . ./scripts/plugin-helpers.sh
    prepare_plugin_helpers "$PWD"
fi
if [ "$platform" = Darwin ] && [ "$raw_source" = false ]; then
    exec python3 scripts/run-source-bundle.py "$@"
fi
exec cargo run -r -- "$@"
