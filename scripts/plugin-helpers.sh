# Shared by the ways to start Hex from source on macOS arm64; source this file.
# A bare hex-desktop has no app bundle, so it finds the signed plug-in helper
# packages through these variables. A helper that cannot be prepared leaves its
# variable empty: Hex still starts and its log says what is unavailable.
prepare_plugin_helpers() {
    hex_root=$1
    HEX_LAUNCH_DISCOVERY_APP=$(cd "$hex_root" && python3 scripts/prepare-launch-discovery.py) || HEX_LAUNCH_DISCOVERY_APP=
    HEX_LAUNCH_INSTANCE_APP=$(cd "$hex_root" && python3 scripts/prepare-launch-discovery.py --instance) || HEX_LAUNCH_INSTANCE_APP=
    HEX_LAUNCH_CLAP_HELPER=
    clap_sdk=${HEX_CLAP_SDK:-"$HOME/.cache/hex/clap-sdk"}
    if [ -f "$clap_sdk/include/clap/clap.h" ]; then
        clap_tools="$hex_root/target/hex-clap-tools"
        # The program may use stdout, so build output goes to stderr.
        if (cd "$hex_root" && python3 -B crates/hex-clap-scan/native/build_live_macos.py --sdk "$clap_sdk" --output "$clap_tools") >&2; then
            HEX_LAUNCH_CLAP_HELPER="$clap_tools/hex-clap-live"
        else
            echo "clap helper unavailable · check the pinned clap sdk" >&2
        fi
    fi
    export HEX_LAUNCH_DISCOVERY_APP HEX_LAUNCH_INSTANCE_APP HEX_LAUNCH_CLAP_HELPER
}
