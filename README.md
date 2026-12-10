<p align="center"><img src="data/dev.vinosearch.svg" width="96" height="96" alt="vinoSearch logo"></p>

<h1 align="center">vinoSearch</h1>

<p align="center">Search your local files by content using natural language and keywords, from KRunner or GNOME Shell.</p>

<p align="center"><img src="docs/media/krunner.svg" width="800" alt="vinoSearch showing text and image results in KRunner"></p>

vinoSearch searches files by what is inside them rather than just filenames. You can find `signing-keys.md` by asking how to rotate a signing key, or find `IMG_2041.jpg` by searching for "dog watching the sunset".

- Indexes Markdown and plain text by default, with optional support for photos, documents, audio/video, vinoWhisper sessions, and source code (prefix queries with `code:` to search code separately).
- Runs locally on Intel NPUs via OpenVINO, with GPU and CPU fallback.
- Integrates with KRunner, GNOME Shell search, the CLI, and dmenu-style Wayland launchers via `vinosearch menu`.
- Watches indexed folders with `inotify` for live updates, backed by an hourly scan.
- Keeps everything local; network requests only download the OpenVINO runtime and SHA-256-verified models.

## Requirements

- Linux with an Intel NPU (Core Ultra or newer) and the [Intel Linux NPU driver](https://github.com/intel/linux-npu-driver), or CPU/GPU fallback without an NPU.
- KDE Plasma or GNOME on Wayland, or another Wayland desktop (Sway, Hyprland, COSMIC) using `vinosearch menu`.
- `x86_64` with glibc 2.39+ for prebuilt releases (Fedora 40+, Ubuntu 24.04+, Debian 13, Arch, openSUSE Tumbleweed, Fedora Atomic, openSUSE Aeon). On older distros, build [from source](docs/install.md#from-source).

## Install

```bash
curl -fsSL https://github.com/karanshukla/vinoSearch/releases/latest/download/install.sh | bash -s -- --index ~/Documents
```

This installs prebuilt binaries into `~/.local/bin`, downloads OpenVINO and the base models, indexes the folders you pass (`--index` is repeatable, or the installer prompts), and sets up desktop search without `sudo`.

- **Upgrade:** Click **Check for updates** on the About page in settings, or run `vinosearch-upgrade`.
- **Uninstall:** Run the same `curl` command with `--uninstall` (add `--purge` to also delete the index and runtime).
- **Flatpak:** Download the bundle from the latest release; see [Flatpak](docs/install.md#flatpak).
- **Verify:** Run `vinosearch doctor`.

See [Installing](docs/install.md) for source builds, distro dependencies, Fedora Atomic / openSUSE Aeon, and Flatpak permissions.

## Usage

- KDE Plasma: press `Alt+Space` to search in KRunner.
- GNOME: search from the GNOME Shell overview (active starting on the next login).
- Sway, Hyprland, COSMIC, and other Wayland desktops: bind `vinosearch menu` to a shortcut (uses `fuzzel`, `wofi`, `rofi`, `tofi`, or `bemenu`).
- Terminal: run `vinosearch search "how do I rotate the signing key"`, `vinosearch search "code: retry a failed download"`, or `vinosearch similar ~/Pictures/IMG_2041.jpg`.

Queries require at least 3 characters. Pressing `Enter` opens the file at the match (matching line in text, page in PDFs, or timestamp in audio/video). Choosing **Show all results** opens the search window with thumbnails and filters.

See [Using it](docs/using.md) for supported editors, viewers, media players, and CLI commands.

## Settings

<p align="center"><img src="docs/media/settings.svg" width="720" alt="vinoSearch settings window on the Index page"></p>

Open **vinoSearch** from your application menu or run `vinosearch-settings` to view index stats, manage folders, toggle formats, adjust match thresholds, pick your editor, media player, and device, and toggle desktop search integrations. Settings are stored in `~/.config/vinosearch/config.toml` and reload automatically. See [Settings](docs/configuration.md).

## Performance

Indexing and queries run locally on the Intel NPU, keeping CPU usage low and falling back to GPU or CPU if no NPU is available. Run `vinosearch estimate <folder>` to check expected indexing time and size before adding a folder. See [Performance and models](docs/performance.md) for model details.

## Privacy

The index lives in SQLite at `~/.local/share/vinosearch/index.sqlite`, restricted to your user. Because embeddings can be partially inverted back into source text, optional SQLCipher encryption sealed to your TPM is available (disabled by default). See [Privacy](docs/privacy.md).

## Documentation

- [vinosearch.vinopilot.ca](https://vinosearch.vinopilot.ca): documentation site.
- [How it works](docs/how-it-works.md): indexing pipeline, file watching, runner lifecycle, encryption, runtime, and NPU notes.
- [D-Bus interface](docs/dbus.md): KRunner, GNOME Shell, and control interface reference.
- [Releasing](docs/releasing.md): release workflow and versioning.

## License

MIT. Models are licensed under Apache 2.0 (EmbeddingGemma by Google DeepMind, PP-OCRv6 by PaddleOCR).
