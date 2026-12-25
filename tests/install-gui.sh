#!/usr/bin/env bash
# scripts/install.sh's --gui and --no-gui, from a stand-in release download in
# throwaway homes: the binaries are stubs, so nothing is downloaded or started.
set -euo pipefail

root="$(cd "$(dirname "$0")/.." && pwd)"
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT
die() { echo "not ok - $*" >&2; exit 1; }

release="$tmp/release"
mkdir -p "$release/bin" "$release/scripts"
cp "$root/scripts/install.sh" "$release/scripts/"
cp "$root/install.sh" "$release/"
printf '#!/bin/sh\n' > "$release/scripts/install-runtime.sh"
for b in vinosearch vinosearch-settings; do printf '#!/bin/sh\n' > "$release/bin/$b"; done
printf '#!/bin/sh\necho "ovfetch 99.0.0"\n' > "$release/bin/ovfetch"
chmod +x "$release"/bin/* "$release"/scripts/*

home="$tmp/home"
entry="$home/.local/share/applications/dev.vinosearch.search.desktop"
mkdir -p "$home"
run() {
    env -i PATH=/usr/bin:/bin HOME="$home" "$release/scripts/install.sh" --device CPU "$@" \
        </dev/null >"$tmp/out" 2>&1 || die "install.sh $*: $(cat "$tmp/out")"
    [ -x "$home/.local/bin/vinosearch" ] || die "install.sh $*: no vinosearch"
}
windows() { [ -e "$home/.local/bin/vinosearch-settings" ]; }

run
windows || die "a new install has no windows"
run --no-gui
! windows || die "--no-gui kept the windows"
run
! windows || die "an upgrade of a --no-gui install added the windows"
run --gui
windows || die "--gui added no windows"
mkdir -p "$(dirname "$entry")"
touch "$entry"
run
{ windows && [ -e "$entry" ]; } || die "an upgrade dropped the windows"
run --no-settings
! windows || die "--no-settings kept the windows"
[ ! -e "$entry" ] || die "--no-settings left the search window's menu entry"
echo "ok - --gui and --no-gui"
