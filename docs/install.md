---
title: Installing
nav_order: 2
---

# Installing

## Requirements

- Linux with an Intel NPU (Core Ultra or newer) and the [Intel Linux NPU driver](https://github.com/intel/linux-npu-driver). Without an NPU, the model runs on an Intel GPU if there is one, else the CPU (`--device` picks one).
- KDE Plasma or GNOME on Wayland. Other Wayland desktops (Sway, Hyprland, COSMIC) work via `vinosearch menu` with `fuzzel`, `wofi`, `rofi`, `tofi`, or `bemenu`. The settings window requires Wayland.
- Rust, a C compiler, and OpenSSL development headers are only needed when building from source.

## Release download

```bash
curl -fsSL https://github.com/karanshukla/vinoSearch/releases/latest/download/install.sh | bash -s -- --index ~/Documents
```

Or download and unpack the archive directly:

```bash
curl -L https://github.com/karanshukla/vinoSearch/releases/latest/download/vinosearch-x86_64-linux.tar.gz | tar xz
vinosearch/scripts/install.sh --index ~/Documents
```

This installs binaries into `~/.local/bin` (`x86_64`, glibc 2.39+), downloads OpenVINO and the base models, indexes the folders you pass (`--index` is repeatable, or the script prompts), and sets up desktop search as a login service. Re-running from a newer archive upgrades in place.

## Upgrading

Click **Check for updates** on the settings window's About page, or run `vinosearch-upgrade` (pass a tag like `vinosearch-upgrade v6` for a specific release).

## Without the windows

Pass `--no-gui` to either installer to leave out `vinosearch-settings`, which draws the settings and search windows. You get the `vinosearch` command, the background service, and KRunner or GNOME Shell search. Change settings in `config.toml` ([Settings](configuration.md)). Upgrades keep it that way; `vinosearch-upgrade --gui` adds the windows. `--no-settings` still works and does the same.

## From source

Building from source requires Rust and a C compiler. Running `scripts/install.sh` from a checkout compiles and installs binaries into `~/.cargo/bin`:

```bash
git clone https://github.com/karanshukla/vinoSearch && cd vinoSearch
scripts/install.sh --index ~/Documents
```

Manual steps:

```bash
cargo install --path .                     # install vinosearch into ~/.cargo/bin
cargo install --path crates/settings       # install vinosearch-settings GUI (optional)
cargo install ovfetch                      # requires 0.6.0 or newer
scripts/install-runtime.sh                 # install OpenVINO via ovfetch
vinosearch fetch-model                     # download base models (verified against pinned SHA-256)
vinosearch estimate ~/Development          # estimate indexing time and largest subfolders
vinosearch index ~/Documents ~/Development # index each root (unchanged files are skipped)
vinosearch krunner --install               # install login service, app menu entry, and desktop search
vinosearch integrate gnome                 # or kde: add another desktop's search integration (--off removes it)
```

Run `vinosearch doctor` to verify the NPU, driver, and runtime.

## Other distros

Prebuilt binaries require `x86_64` with glibc 2.39+: Fedora 40+, Ubuntu 24.04+, Debian 13, Arch, openSUSE Tumbleweed, Fedora Atomic, and openSUSE Aeon. On older distros, `install.sh` directs you to build from source. On NixOS, enable `programs.nix-ld`.

Building from source requires Rust 1.95+ (install via [rustup](https://rustup.rs) on distros with older Rust packages), a C compiler, and OpenSSL development headers:

| Distro | Command |
|---|---|
| Fedora | `sudo dnf install gcc openssl-devel` |
| Debian, Ubuntu | `sudo apt install build-essential libssl-dev` |
| Arch | `sudo pacman -S --needed base-devel openssl` |
| openSUSE | `sudo zypper install gcc libopenssl-devel` |

## Fedora Atomic and openSUSE Aeon

Everything installs inside `$HOME`: binaries in `~/.local/bin`, data under `~/.local`, and the autostart entry in `~/.config/autostart`. No package layering is needed for vinoSearch itself; only the Intel NPU driver must be on the host (`rpm-ostree install` on Fedora Atomic, `transactional-update pkg install` on Aeon).

To build from source, run `scripts/install.sh` inside a toolbox or distrobox matching your host. Indexed paths are canonicalized, so `/var/home` and `/home` symlinks both work.

## Flatpak

The `.flatpak` bundle packages the background service, CLI, settings window, OpenVINO, and Intel NPU/GPU userspace drivers, so the host only needs the kernel NPU driver (`intel_vpu`) and firmware.

```bash
curl -fLO https://github.com/karanshukla/vinoSearch/releases/latest/download/vinosearch-x86_64.flatpak
curl -fLO https://github.com/karanshukla/vinoSearch/releases/latest/download/vinosearch-x86_64.flatpak.sha256
sha256sum -c vinosearch-x86_64.flatpak.sha256
flatpak install --user vinosearch-x86_64.flatpak
```

Flatpak fetches `org.freedesktop.Platform` 26.08 from Flathub if needed. Launch **vinoSearch** once from your app menu to start the service, register login autostart, enable desktop search, and download models on the Model page. GNOME Shell search results appear on the next login.

Invoke the CLI with `flatpak run dev.vinosearch.VinoSearch` (for example, `flatpak run dev.vinosearch.VinoSearch doctor`).

### Updating and building the Flatpak

- **In-app updates:** Click **Update** on the settings window's About page (applies to release bundles on branch `stable`).
- **Manual updates:** Verify and install the new bundle, then restart the running service:
  ```bash
  busctl --user call dev.vinosearch.VinoSearch.Runner /control dev.vinosearch.Control1 Quit
  ```
- **Switching from a local build:** Run `flatpak uninstall dev.vinosearch.VinoSearch//master` first (data under `~/.var/app` is preserved), then install the release bundle.
- **Building from a checkout:**
  ```bash
  flatpak install --user flathub org.flatpak.Builder org.freedesktop.Sdk//26.08 \
    org.freedesktop.Sdk.Extension.rust-stable//26.08
  flatpak run --filesystem=$HOME org.flatpak.Builder --user --install --force-clean \
    --repo=repo build packaging/flatpak/dev.vinosearch.VinoSearch.yml
  flatpak build-bundle repo vinosearch.flatpak dev.vinosearch.VinoSearch
  ```

### Flatpak permissions

| Permission | Purpose |
|---|---|
| `--device=all` | Access to the NPU (`/dev/accel`) and GPU |
| `--filesystem=home` | Read files to be indexed |
| `--filesystem=host-os:ro`, `--filesystem=/var/lib/flatpak/exports/share/applications:ro` | Read host `.desktop` entries to list and launch editors and players |
| `--share=network` | Download models and check for updates |
| `--socket=wayland`, `--socket=fallback-x11`, `--share=ipc` | Display settings and search windows |
| `--talk-name=org.freedesktop.Flatpak` | Open files in host apps, toggle desktop search, install Flatpak updates, and seal the index key with host `systemd-creds` |
| `--talk-name=org.freedesktop.secrets` | Store the index key in the desktop keyring on hosts without `systemd-creds` |
| `--talk-name=org.kde.StatusNotifierWatcher` | Show the tray icon while indexing |
| `--system-talk-name=net.hadess.PowerProfiles` | Pause indexing on power-saver profile |

### Differences from a native install

- Config, index, and models live under `~/.var/app/dev.vinosearch.VinoSearch` (`config/vinosearch/config.toml`, `data/vinosearch`), separate from a native install. The D-Bus name is `dev.vinosearch.VinoSearch.Runner`.
- Flatpak leaves exported search providers disabled by default; enable them on the **Integration** page or with `integrate kde|gnome`.
- `vinosearch menu` runs host launchers (`fuzzel`, `wofi`, `rofi`, `tofi`, `bemenu`, or `--launcher`) via `flatpak run dev.vinosearch.VinoSearch menu`.
- Encryption seals the index key via host `systemd-creds` (`flatpak-spawn --host`), making `index.sqlite` and `index.key` interchangeable with native installs.
- HEIC and AVIF photos are not indexed inside Flatpak because `heif-convert` is not in the runtime.

Run `flatpak uninstall dev.vinosearch.VinoSearch` to remove the Flatpak (add `--delete-data` to delete its index, models, and config).

## Uninstalling

Run `vinosearch-upgrade --uninstall` (from a source checkout, `scripts/install.sh --uninstall`) to remove the service, search integrations, binaries, models (`~/.local/share/vinosearch/models`), and compiled cache (`~/.cache/vinosearch/ov-cache`). Your index, `config.toml`, and OpenVINO runtime are kept unless you pass `--purge` (which still keeps `config.toml`). `vinosearch-upgrade --help` lists every option.

To remove only downloaded models, click **Delete…** on the Model page or run `vinosearch delete-model`.
