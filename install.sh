#!/usr/bin/env bash
# Install or upgrade vinoSearch from a GitHub release, for this user:
#
#   curl -fsSL https://github.com/karanshukla/vinoSearch/releases/latest/download/install.sh | bash
#
# Options go after `bash -s --`, e.g. `| bash -s -- --index ~/Documents`;
# `--help` lists them.
#
# It downloads the release's tarball and its .sha256, refuses the tarball
# unless the checksum matches, unpacks it into a private temporary directory
# and runs the release's own scripts/install.sh, which installs the binaries
# into ~/.local/bin, fetches OpenVINO and the model, and starts the service,
# restarting it if it was running. That also leaves this script as
# vinosearch-upgrade, which the settings window's Update button runs (with
# VINO_UPDATE_TAG set).
#
# From a checkout, scripts/install.sh builds from source instead.

# Everything is in main, called on the last line: piped into bash, a download
# cut short must not run half a script.
set -euo pipefail

REPO="karanshukla/vinoSearch"
ASSET="vinosearch-x86_64-linux.tar.gz"

# Its own text, not this file's header: piped into bash, $0 is the shell.
usage() {
    cat <<'EOF'
Install, upgrade or uninstall vinoSearch from a GitHub release, for this user.

  curl -fsSL https://github.com/karanshukla/vinoSearch/releases/latest/download/install.sh | bash -s -- [options]
  vinosearch-upgrade [options]

  vN             that release instead of the newest
  --index DIR    index DIR (repeatable)
  --device D     auto, NPU, GPU or CPU, written to config.toml if it doesn't
                 set a device already. auto, the default, writes nothing and
                 takes the NPU, then the GPU, then the CPU
  --no-gui       no settings or search window (--no-settings is the same);
                 upgrades keep it that way
  --gui          add the windows back
  --uninstall    remove the service, search integrations, binaries, models and
                 compiled cache; the index, config.toml and runtime are kept
  --purge        with --uninstall, also delete the index and the runtime
  -h, --help     show this and change nothing
EOF
}

main() {
    local tag="${VINO_UPDATE_TAG:-}" arg
    for arg in "$@"; do
        case "$arg" in
            -h|--help) usage; return 0 ;;
        esac
    done
    local args=()
    for arg in "$@"; do
        case "$arg" in
            v[0-9]*)
                if ! [[ "$arg" =~ ^v[0-9]+(\.[0-9]+)*$ ]]; then
                    echo "✗ Not a release tag: '$arg'" >&2
                    exit 2
                fi
                tag="$arg" ;;
            *) args+=("$arg") ;;
        esac
    done
    if [ -n "$tag" ] && ! [[ "$tag" =~ ^v[0-9]+(\.[0-9]+)*$ ]]; then
        echo "✗ Not a release tag: '$tag'" >&2
        exit 2
    fi

    if [ "$(id -u)" -eq 0 ]; then
        echo "✗ Run this as yourself, not root: vinoSearch installs into your home" >&2
        exit 1
    fi
    if [ "$(uname -m)" != x86_64 ]; then
        echo "✗ The release binaries are x86_64 only; build from source on $(uname -m)" >&2
        exit 1
    fi
    local tool
    for tool in curl tar sha256sum; do
        command -v "$tool" >/dev/null || { echo "✗ Missing $tool: install it, then run this again" >&2; exit 1; }
    done

    # Where the assets are: a mirror, or CI's file:// fake release.
    local base
    if [ -n "${VINOSEARCH_RELEASE_BASE:-}" ]; then
        base="$VINOSEARCH_RELEASE_BASE"
    elif [ -n "$tag" ]; then
        base="https://github.com/$REPO/releases/download/$tag"
    else
        base="https://github.com/$REPO/releases/latest/download"
    fi

    local work
    work="$(mktemp -d)"
    # shellcheck disable=SC2064 # expand now: $work is local
    trap "rm -rf '$work'" EXIT

    echo "== Downloading ${tag:-the latest release} from $base"
    local name
    for name in "$ASSET" "$ASSET.sha256"; do
        if ! curl -fsSL --retry 5 --retry-delay 2 --retry-all-errors --connect-timeout 20 \
                -o "$work/$name" "$base/$name"; then
            echo "✗ Download failed: $base/$name" >&2
            exit 1
        fi
    done
    # The .sha256 must name exactly this file: sha256sum -c alone would pass
    # whatever file it happened to list.
    if ! (cd "$work" \
            && grep -E "^[0-9a-f]{64} [ *]$ASSET\$" "$ASSET.sha256" > want \
            && [ "$(wc -l < want)" -eq 1 ] \
            && sha256sum -c --strict --quiet want); then
        echo "✗ Checksum verification failed for $ASSET. Nothing was installed." >&2
        exit 1
    fi
    echo "checksum verified"

    tar -xzf "$work/$ASSET" -C "$work" --no-same-owner
    [ -x "$work/vinosearch/scripts/install.sh" ] || { echo "✗ $ASSET has no scripts/install.sh" >&2; exit 1; }

    # At a terminal, the release's installer may ask which folder to index.
    # Piped into bash, stdin is this script, so it reads the terminal instead;
    # with none (the settings window's Update button) it asks nothing.
    if [ -t 1 ] && (: </dev/tty) 2>/dev/null; then
        "$work/vinosearch/scripts/install.sh" "${args[@]}" </dev/tty
    else
        "$work/vinosearch/scripts/install.sh" "${args[@]}" </dev/null
    fi
}

main "$@"
