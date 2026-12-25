#!/usr/bin/env bash
# Install vinoSearch for this user: the binaries, the OpenVINO runtime, the
# model, the first indexed folder, and the running desktop's search (KRunner
# on Plasma, GNOME Shell on GNOME, `vinosearch menu` elsewhere) with a user
# service. Safe to re-run: each step skips what is done.
# `vinosearch integrate kde|gnome` adds or removes a search place later.
#
# From a release download (bin/ next to scripts/) it copies the prebuilt
# binaries into ~/.local/bin; from a source checkout it builds them with cargo.
#
#   scripts/install.sh [--index DIR]... [--device auto|NPU|GPU|CPU] [--no-gui|--gui]
#   scripts/install.sh --uninstall [--purge]
#
#   --index DIR    index DIR (repeatable). Without it you're asked for one;
#                  nothing is indexed unless you name it. At a terminal it
#                  says how long indexing will take and asks first.
#   --device D     run the model on D: auto, NPU, GPU or CPU (written to
#                  config.toml if it doesn't set a device already). auto,
#                  the default, writes nothing and takes the NPU, then the
#                  GPU, then the CPU.
#   --no-gui       only the vinosearch command and desktop search, without the
#                  settings and search windows (vinosearch-settings). A re-run
#                  keeps it that way. --no-settings is the same.
#   --gui          add the windows to an install that left them out
#   --uninstall    remove the service, KRunner / GNOME files and binaries,
#                  and delete the models and their compiled cache. The
#                  index, config.toml and the OpenVINO runtime are kept.
#   --purge        with --uninstall, also delete the index and the runtime
#                  (config.toml is kept)
set -euo pipefail

cd "$(dirname "$0")/.."

OVFETCH_MIN="0.6.0"
# The release binaries are built on Ubuntu 24.04 (release.yml).
GLIBC_MIN="2.39"
# Building: the settings window's egui needs 1.95, vinosearch alone 1.89.
RUST_MIN="1.95"
RUST_MIN_NO_SETTINGS="1.89"
USER_PATH="$PATH"
CARGO_BIN="${CARGO_INSTALL_ROOT:-${CARGO_HOME:-$HOME/.cargo}}/bin"
LOCAL_BIN="$HOME/.local/bin"
prebuilt=0
[ -x bin/vinosearch ] && prebuilt=1
BIN="$CARGO_BIN"
[ "$prebuilt" = 1 ] && BIN="$LOCAL_BIN"
DATA="${XDG_DATA_HOME:-$HOME/.local/share}/vinosearch"
CACHE="${XDG_CACHE_HOME:-$HOME/.cache}/vinosearch"
RUNTIME="${VINOSEARCH_OPENVINO_DIR:-$HOME/.local/lib/vinosearch/openvino}"
CONFIG="${VINOSEARCH_CONFIG:-${XDG_CONFIG_HOME:-$HOME/.config}/vinosearch/config.toml}"

roots=()
device=""
settings=""
uninstall=0
purge=0
while [ $# -gt 0 ]; do
    case "$1" in
        --index) [ $# -ge 2 ] || { echo "--index needs a directory" >&2; exit 2; }
                 roots+=("$2"); shift ;;
        --device) [ $# -ge 2 ] || { echo "--device needs auto, NPU, GPU or CPU" >&2; exit 2; }
                  device="$2"; shift ;;
        --no-gui|--no-settings) settings=0 ;;
        --gui) settings=1 ;;
        --uninstall) uninstall=1 ;;
        --purge) purge=1 ;;
        -h|--help) sed -n '2,29p' "$0" | sed 's/^# \{0,1\}//'; exit 0 ;;
        *) echo "unknown argument: $1" >&2; exit 2 ;;
    esac
    shift
done

die() { echo "install.sh: $*" >&2; exit 1; }
step() { printf '\n== %s\n' "$*"; }

# auto is what no device means, so it is never written to config.toml.
auto=0
if [ "${device,,}" = auto ]; then device=""; auto=1; fi

if [ "$uninstall" = 1 ]; then
    for dir in "$CARGO_BIN" "$LOCAL_BIN"; do
        [ -x "$dir/vinosearch" ] || continue
        step "Removing the service and the KRunner / GNOME search files"
        "$dir/vinosearch" krunner --uninstall
        break
    done
    step "Removing the binaries"
    rm -f -- "$LOCAL_BIN/vinosearch-upgrade"
    for b in vinosearch vinosearch-settings; do
        if [ -x "$CARGO_BIN/$b" ]; then cargo uninstall "$b"; fi
        if [ -x "$LOCAL_BIN/$b" ]; then rm -f -- "$LOCAL_BIN/$b" && echo "removed $LOCAL_BIN/$b"; fi
    done
    # After `krunner --uninstall`: the service is stopped, so nothing has
    # the models loaded. Only vinoSearch's own directories; ovfetch's and
    # OpenVINO's are shared with other apps.
    step "Deleting the models and their compiled cache"
    for d in "$DATA/models" "$CACHE/ov-cache" "$CACHE/scratch"; do
        if [ -e "$d" ]; then rm -rf -- "$d" && echo "removed $d"; fi
    done
    rmdir -- "$CACHE" 2>/dev/null || true
    if [ "$purge" = 1 ]; then
        step "Deleting the index and runtime"
        for d in "$DATA" "$CACHE" "$RUNTIME"; do
            if [ -e "$d" ]; then rm -rf -- "$d" && echo "removed $d"; fi
        done
        echo "kept $CONFIG and ovfetch"
    else
        echo "kept the index, $CONFIG and the runtime; --uninstall --purge deletes the index and runtime"
    fi
    exit 0
fi
[ "$purge" = 0 ] || die "--purge only goes with --uninstall"

# With neither --gui nor --no-gui, a re-run keeps what is installed and a new
# install gets the windows.
installed() { [ -x "$LOCAL_BIN/$1" ] || [ -x "$CARGO_BIN/$1" ]; }
if [ -z "$settings" ]; then
    settings=1
    if installed vinosearch && ! installed vinosearch-settings; then settings=0; fi
fi

# `a` >= `b`, as dotted versions.
version_ge() { [ "$(printf '%s\n%s\n' "$2" "$1" | sort -V | head -1)" = "$2" ]; }

# Image-based systems (Fedora Atomic, openSUSE Aeon) have a read-only /usr
# and no compiler on the host. Everything vinoSearch installs lives in
# $HOME, so the release download needs nothing from the system there.
image_based() {
    [ -e /run/ostree-booted ] || findmnt -no OPTIONS / 2>/dev/null | tr , '\n' | grep -qx ro
}

# The command that installs the C compiler, from /etc/os-release.
cc_hint() {
    local id=""
    [ -r /etc/os-release ] && id="$(. /etc/os-release && echo "${ID:-} ${ID_LIKE:-}")"
    if image_based; then
        echo "use the release download (no build needed), or run this inside a toolbox or distrobox"
        return
    fi
    case " $id " in
        *" fedora "*|*" rhel "*) echo "sudo dnf install gcc openssl-devel" ;;
        *" debian "*|*" ubuntu "*) echo "sudo apt install build-essential libssl-dev" ;;
        *" arch "*) echo "sudo pacman -S --needed base-devel openssl" ;;
        *" suse "*|*" opensuse "*) echo "sudo zypper install gcc libopenssl-devel" ;;
        *) echo "install gcc and OpenSSL's headers" ;;
    esac
}

# Prerequisites, before anything is built or downloaded.
if [ "$prebuilt" = 1 ]; then
    arch="$(uname -m)"
    [ "$arch" = x86_64 ] ||
        die "the release binaries are x86_64 and this is $arch: build from a source checkout instead"
    # Before getconf, which passes on NixOS, where without nix-ld they fail with a bare ENOENT.
    interp="$(LC_ALL=C head -c 4096 bin/vinosearch |
        grep -ao '/lib[0-9]*/ld-linux[-a-z0-9_]*\.so\.[0-9]*' | head -1 || true)"
    [ -z "$interp" ] || [ -e "$interp" ] ||
        die "$interp is missing: this needs a standard dynamic linker (on NixOS, enable programs.nix-ld)"
    glibc="$(getconf GNU_LIBC_VERSION 2>/dev/null | awk '{print $2}')" || true
    [ -n "$glibc" ] ||
        die "the release binaries need glibc (not musl): build from a source checkout instead"
    version_ge "$glibc" "$GLIBC_MIN" ||
        die "the release binaries need glibc $GLIBC_MIN or newer and this has $glibc: build from a source checkout instead"
else
    command -v cargo >/dev/null || [ -x "$HOME/.cargo/bin/cargo" ] ||
        die "Rust is not installed: get it from https://rustup.rs, then run this again"
    command -v cargo >/dev/null || PATH="$HOME/.cargo/bin:$PATH"
    need="$RUST_MIN"
    [ "$settings" = 1 ] || need="$RUST_MIN_NO_SETTINGS"
    have="$(rustc --version 2>/dev/null | awk '{print $2}')" || true
    if [ -n "$have" ] && ! version_ge "${have%%-*}" "$need"; then
        die "Rust $have is too old (needs $need; distro packages often lag): get a current one from https://rustup.rs, then run this again"
    fi
    command -v cc >/dev/null || die "no C compiler (cc): $(cc_hint), then run this again"
    # SQLCipher, which encrypts the index (#4), builds against libcrypto.
    [ -e /usr/include/openssl/evp.h ] || pkg-config --exists libcrypto 2>/dev/null ||
        die "no OpenSSL headers: $(cc_hint), then run this again"
fi
for r in "${roots[@]}"; do
    [ -d "$r" ] || die "--index $r: not a directory"
done
want="$device"
if [ -z "$want" ] && [ -f "$CONFIG" ]; then
    want="$(sed -n 's/^[[:space:]]*device[[:space:]]*=[[:space:]]*"\([^"]*\)".*/\1/p' "$CONFIG" | head -1)"
fi
if [ "${want,,}" = auto ]; then want=""; fi
if [ "$auto" = 1 ] && [ -n "$want" ]; then
    echo "$CONFIG already sets a device; leaving it (the settings window changes it)"
fi
# An Intel NPU on the PCI bus (class 0x12, processing accelerator), whether
# or not its driver is loaded.
intel_npu_on_bus() {
    local d
    for d in /sys/bus/pci/devices/*; do
        [ "$(cat "$d/vendor" 2>/dev/null)" = 0x8086 ] || continue
        case "$(cat "$d/class" 2>/dev/null)" in 0x12*) return 0 ;; esac
    done
    return 1
}
if [ "$(printf %s "${want:-NPU}" | tr a-z A-Z)" = NPU ] && ! compgen -G '/dev/accel/accel*' >/dev/null; then
    # Nothing asked for the NPU and there is none (AMD handhelds, pre-Core
    # Ultra Intel): the device stays unset, so vinosearch takes the GPU or
    # the CPU. An Intel NPU without its driver still stops here, since the
    # driver is the fix.
    if [ -n "$want" ] || intel_npu_on_bus; then
        die "no NPU (/dev/accel/accel*): install Intel's NPU driver, or run on another device with --device CPU"
    fi
    echo "no Intel NPU here, so the model runs on the GPU if there is one, else the CPU"
fi

ovfetch_ok() {
    local bin have
    for bin in "$(command -v ovfetch 2>/dev/null || true)" "$BIN/ovfetch"; do
        [ -n "$bin" ] && [ -x "$bin" ] || continue
        have="$("$bin" --version 2>/dev/null | awk '{print $2}')"
        [ -n "$have" ] &&
            [ "$(printf '%s\n%s\n' "$OVFETCH_MIN" "$have" | sort -V | head -1)" = "$OVFETCH_MIN" ] &&
            return 0
    done
    return 1
}

if [ "$prebuilt" = 1 ]; then
    step "Installing the binaries into $BIN"
    mkdir -p "$BIN"
    bins=(vinosearch)
    [ "$settings" = 1 ] && bins+=(vinosearch-settings)
    ovfetch_ok || bins+=(ovfetch)
    for b in "${bins[@]}"; do
        cp --remove-destination "bin/$b" "$BIN/$b" && echo "installed $BIN/$b"
    done
    # The release's one-line installer, kept as the upgrade command: the
    # settings window's Update button runs it with VINO_UPDATE_TAG set.
    if [ -f install.sh ]; then
        install -m 755 install.sh "$BIN/vinosearch-upgrade" && echo "installed $BIN/vinosearch-upgrade"
    fi
    # A source build left in ~/.cargo/bin would keep the service on it. Only
    # once the new copy is in place, so a failed install keeps the old one.
    for b in vinosearch vinosearch-settings; do
        [ -x "$CARGO_BIN/$b" ] || continue
        if command -v cargo >/dev/null; then cargo uninstall "$b"; else rm -f -- "$CARGO_BIN/$b"; fi
    done
else
    step "Building vinosearch"
    cargo install --locked --path .
    if [ "$settings" = 1 ]; then
        step "Building vinosearch-settings"
        cargo install --locked --path crates/settings
    fi
    if ! ovfetch_ok; then
        step "Installing ovfetch"
        cargo install --locked ovfetch
    fi
    # A release install left in ~/.local/bin comes first on PATH and would
    # shadow this build; its vinosearch-upgrade marks it as a release install.
    for f in vinosearch vinosearch-settings vinosearch-upgrade; do
        if [ -e "$LOCAL_BIN/$f" ]; then rm -f -- "$LOCAL_BIN/$f" && echo "removed $LOCAL_BIN/$f"; fi
    done
fi
if [ "$settings" = 0 ]; then
    if [ -x "$CARGO_BIN/vinosearch-settings" ]; then
        cargo uninstall vinosearch-settings 2>/dev/null || rm -f -- "$CARGO_BIN/vinosearch-settings"
    fi
    # The search window's menu entry; `vinosearch krunner --install` below rewrites the main one.
    rm -f -- "$LOCAL_BIN/vinosearch-settings" \
        "${XDG_DATA_HOME:-$HOME/.local/share}/applications/dev.vinosearch.search.desktop"
fi
export PATH="$BIN:$PATH"

step "OpenVINO runtime"
scripts/install-runtime.sh

if [ -n "$device" ]; then
    if [ -f "$CONFIG" ] && grep -q '^[[:space:]]*device[[:space:]]*=' "$CONFIG"; then
        echo "$CONFIG already sets a device; leaving it (the settings window changes it)"
    else
        mkdir -p "$(dirname "$CONFIG")"
        printf 'device = "%s"\n' "$device" >>"$CONFIG"
        echo "device = \"$device\" written to $CONFIG"
    fi
fi

step "Checking the device"
if ! vinosearch doctor; then
    # With no device set and no Intel NPU, a GPU that fails its probe isn't
    # fatal: loading the model falls back to the CPU.
    { [ -z "$want" ] && ! intel_npu_on_bus && vinosearch --device CPU doctor; } ||
        die "vinosearch doctor failed (above). Fix the driver, or run on another device with --device CPU"
    echo "the picked device failed its check; the model falls back to the CPU, which passed"
fi

step "Model"
vinosearch fetch-model

if [ ${#roots[@]} -eq 0 ] && [ -t 0 ]; then
    printf '\nFolder to index, e.g. ~/Documents (blank to skip): '
    read -r answer
    answer="${answer/#\~/$HOME}"
    if [ -n "$answer" ]; then
        [ -d "$answer" ] || die "$answer: not a directory"
        roots+=("$answer")
    fi
fi
if [ ${#roots[@]} -gt 0 ]; then
    step "Indexing ${roots[*]}"
    vinosearch index -- "${roots[@]}"
else
    echo "nothing indexed; add folders later with vinosearch index DIR or the settings window"
fi

step "Desktop search"
# The service, and the search place for the running desktop. It starts the
# service, restarting one already running so a re-run runs the new binary,
# replaces the systemd unit older installs used with the autostart entry, and
# restarts KRunner when that is running.
vinosearch krunner --install

printf '\nDone. Search with: vinosearch search "..." , KRunner, or GNOME Shell (GNOME: from the next login).\n'
echo 'On sway, Hyprland and other desktops: bind a key to vinosearch menu (needs fuzzel, wofi, rofi, tofi or bemenu).'
echo 'Another desktop'"'"'s search: vinosearch integrate kde|gnome'
case ":$USER_PATH:" in
    *":$BIN:"*) ;;
    *) echo "$BIN is not on your PATH; add it to run vinosearch by name." ;;
esac
