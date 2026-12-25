---
title: Home
layout: home
nav_order: 1
permalink: /
---

# vinoSearch

Search your local files by content from KRunner or GNOME Shell. Models run locally on your Intel NPU through OpenVINO, with GPU and CPU fallback.

<img src="media/krunner.svg" width="800" alt="vinoSearch showing text and image results in KRunner">

vinoSearch searches files by what is inside them rather than just filenames. You can find `signing-keys.md` by asking how to rotate a signing key, or find `IMG_2041.jpg` by searching for "dog watching the sunset".

- Indexes Markdown and plain text by default, with optional support for photos, documents, audio/video, vinoWhisper sessions, and source code (prefix queries with `code:` to search code separately).
- Runs locally on Intel NPUs with GPU and CPU fallback.
- Integrates with KRunner, GNOME Shell search, the CLI, and dmenu-style Wayland launchers via `vinosearch menu`.
- Watches indexed folders with `inotify` for live updates, backed by an hourly scan.
- Keeps everything local; network requests only download the runtime and SHA-256-verified models.

## Start here

You need Linux with an Intel NPU (Core Ultra or newer) and the [Intel Linux NPU driver](https://github.com/intel/linux-npu-driver). Without an NPU, it runs on an Intel GPU if there is one, else the CPU.

```bash
curl -L https://github.com/karanshukla/vinoSearch/releases/latest/download/vinosearch-x86_64-linux.tar.gz | tar xz
vinosearch/scripts/install.sh --index ~/Documents
```

See [Installing](install.md) for source builds, distro notes, Flatpak, and uninstallation. See [Using it](using.md) for KRunner, GNOME Shell, other Wayland desktops, and CLI usage.
