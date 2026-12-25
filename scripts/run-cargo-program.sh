#!/bin/sh
# Cargo starts every program it runs through this script (.cargo/config.toml).
# Only the optimized desktop can host plug-ins; ./launch prepares them itself.
case "$1" in
    */release/hex-desktop)
        if [ -z "${HEX_LAUNCH_INSTANCE_APP+x}" ]; then
            hex_checkout=$(CDPATH= cd -P "$(dirname "$0")/.." && pwd -P)
            . "$hex_checkout/scripts/plugin-helpers.sh"
            prepare_plugin_helpers "$hex_checkout"
        fi
        ;;
esac
exec "$@"
