#!/usr/bin/env bash
# install.sh's --help, and the device scripts/install.sh writes, from a
# stand-in release download in throwaway homes: the binaries are stubs, so
# nothing is downloaded or started.
set -euo pipefail

root="$(cd "$(dirname "$0")/.." && pwd)"
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT
die() { echo "not ok - $*" >&2; exit 1; }

# A curl that records that it ran.
mkdir -p "$tmp/path"
printf '#!/bin/sh\ntouch "%s/downloaded"\nexit 1\n' "$tmp" > "$tmp/path/curl"
chmod +x "$tmp/path/curl"

help_is() {
    local what="$1" out="$2" option
    for option in vN --index --device --no-gui --gui --uninstall --purge --help; do
        grep -qF -- "$option" <<<"$out" || die "$what: help says nothing of $option"
    done
    [ ! -e "$tmp/downloaded" ] || die "$what downloaded something"
}
for flag in --help -h; do
    out="$(PATH="$tmp/path:$PATH" bash "$root/install.sh" --uninstall "$flag")" || die "$flag failed"
    help_is "install.sh $flag" "$out"
    out="$(PATH="$tmp/path:$PATH" bash -s -- "$flag" < "$root/install.sh")" || die "piped $flag failed"
    help_is "piped $flag" "$out"
done
echo "ok - --help"

release="$tmp/release"
mkdir -p "$release/bin" "$release/scripts"
cp "$root/scripts/install.sh" "$release/scripts/"
printf '#!/bin/sh\n' > "$release/scripts/install-runtime.sh"
printf '#!/bin/sh\necho "ovfetch 99.0.0"\n' > "$release/bin/ovfetch"
# doctor fails on the picked device when the home says so, and passes on the CPU.
cat > "$release/bin/vinosearch" <<'STUB'
#!/bin/sh
[ "$*" = doctor ] && [ -e "$HOME/gpu-broken" ] && exit 1
exit 0
STUB
chmod +x "$release"/bin/* "$release"/scripts/*

home="$tmp/home"
config="$home/.config/vinosearch/config.toml"
run() {
    env -i PATH=/usr/bin:/bin HOME="$home" "$release/scripts/install.sh" --no-gui "$@" \
        </dev/null >"$tmp/out" 2>&1
}
fresh() { rm -rf "$home"; mkdir -p "$home"; }

# With an Intel NPU on the machine the rest depends on its driver.
npu=0
for d in /sys/bus/pci/devices/*; do
    if [ "$(cat "$d/vendor" 2>/dev/null)" = 0x8086 ]; then
        case "$(cat "$d/class" 2>/dev/null)" in 0x12*) npu=1 ;; esac
    fi
done

if [ "$npu" = 0 ]; then
    for args in "" "--device auto" "--device AUTO"; do
        fresh
        # shellcheck disable=SC2086 # split into flag and value
        run $args || die "install.sh $args: $(cat "$tmp/out")"
        [ ! -e "$config" ] || die "install.sh $args wrote $(cat "$config")"
    done
    fresh
    touch "$home/gpu-broken"
    run || die "a GPU that fails its check stopped the install: $(cat "$tmp/out")"
    [ ! -e "$config" ] || die "a failed GPU check wrote $(cat "$config")"
    fresh
    touch "$home/gpu-broken"
    mkdir -p "$(dirname "$config")"
    echo 'device = "GPU"' > "$config"
    ! run || die "a picked device that fails its check passed"
fi

fresh
run --device CPU || die "--device CPU: $(cat "$tmp/out")"
grep -qx 'device = "CPU"' "$config" || die "--device CPU was not written"
run --device auto || die "--device auto over a saved device: $(cat "$tmp/out")"
grep -qx 'device = "CPU"' "$config" || die "--device auto changed the saved device"
echo "ok - device"
