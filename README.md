<p align="center"><img src="data/dev.vinosearch.svg" width="96" height="96" alt="vinoSearch logo"></p>

<h1 align="center">vinoSearch</h1>

<p align="center">Search your files by what's inside them, from KRunner or GNOME Shell.</p>

<p align="center"><img src="docs/media/krunner.svg" width="800" alt="KRunner finding notes and a photo from plain-language searches"></p>

Ask how to rotate a signing key and vinoSearch finds `signing-keys.md`. Search for "dog watching the sunset" and it finds `IMG_2041.jpg`. You don't need to remember what you called the file.

## What it does

- Searches Markdown and plain text out of the box. Turn on photos, documents, audio, video, source code and [vinoWhisper](https://github.com/karanshukla/vinoWhisper) sessions if you want them.
- Works from KRunner, GNOME Shell, the terminal, or launchers like fuzzel and rofi.
- Opens the file at the match: the line, the PDF page or the timestamp.
- Notices changed files as you save them.
- Runs on your Intel NPU, with GPU and CPU fallback. It only goes online to download OpenVINO and the models, and to check for updates when you ask.

## Install

```bash
curl -fsSL https://github.com/karanshukla/vinoSearch/releases/latest/download/install.sh | bash -s -- --index ~/Documents
```

No `sudo` needed. For the terminal command and desktop search without the windows, add `--no-gui` at the end. It installs to `~/.local/bin`, downloads the models, indexes the folders you name and sets up desktop search.

| To | Do |
|---|---|
| Check the install | `vinosearch doctor` |
| Upgrade | `vinosearch-upgrade`, or **Check for updates** in settings |
| Add or drop the windows later | `vinosearch-upgrade --gui` or `vinosearch-upgrade --no-gui` |
| Uninstall | The same `curl` command with `--uninstall` (add `--purge` to delete the index too) |
| Use the Flatpak | Get the bundle from the latest release ([details](docs/install.md#flatpak)) |

## Requirements

- An Intel NPU (Core Ultra or newer) with the [Intel NPU driver](https://github.com/intel/linux-npu-driver). Without one it uses the GPU or CPU.
- KDE Plasma or GNOME on Wayland, or any Wayland desktop through `vinosearch menu`.
- `x86_64` with glibc 2.39 or newer: Fedora 40, Ubuntu 24.04, Debian 13, Arch, Tumbleweed. On anything older, [build from source](docs/install.md#from-source).

## Usage

- **KDE Plasma:** `Alt+Space`, then type.
- **GNOME:** search from the overview. It shows up after your next login.
- **Sway, Hyprland, COSMIC:** bind `vinosearch menu` to a key.
- **Terminal:**

```bash
vinosearch search "how do I rotate the signing key"
vinosearch search "code: retry a failed download"    # source code only
vinosearch similar ~/Pictures/IMG_2041.jpg
vinosearch estimate ~/Documents                      # how long would indexing take?
```

Searches need at least 3 characters. Pick folders, file types and your editor in the settings window:

<p align="center"><img src="docs/media/settings.svg" width="720" alt="vinoSearch settings window on the Index page"></p>

## Privacy

The index is a SQLite file in `~/.local/share/vinosearch` that only your user can read. Embeddings can be partly turned back into the original text, so if that worries you, turn on encryption sealed to your TPM. It's off by default. See [Privacy](docs/privacy.md).

## Docs

[Installing](docs/install.md) · [Using it](docs/using.md) · [Settings](docs/configuration.md) · [Performance and models](docs/performance.md) · [How it works](docs/how-it-works.md) · [D-Bus](docs/dbus.md) · [Contributing](CONTRIBUTING.md) · [Releasing](docs/releasing.md)

Or read them on [vinosearch.vinopilot.ca](https://vinosearch.vinopilot.ca).

## License

MIT. The models are Apache 2.0: EmbeddingGemma by Google DeepMind and PP-OCRv6 by PaddleOCR. Part of [vinoPilot](https://vinopilot.ca): Copilot+ PC features for Linux, running locally on an Intel NPU.
