---
title: Settings
nav_order: 4
---

# Settings

<img src="media/settings.svg" width="720" alt="vinoSearch settings window on the Index page">

Open **vinoSearch** from your application menu or run `vinosearch-settings`. You can view index status, manage included and excluded folders, toggle optional formats (images, documents, code, vinoWhisper sessions, audio/video), adjust match thresholds, pick your editor, media player, and inference device, and toggle KRunner or GNOME Shell integration. Changes apply automatically without restarting. See [Each setting](how-it-works.md#each-setting) for details.

On sway or Hyprland, **Add folder…** requires a file-chooser portal (`xdg-desktop-portal-gtk`, not `xdg-desktop-portal-wlr`). Without one, type the path directly.

## The config file

Settings are stored in `~/.config/vinosearch/config.toml`:

```toml
exclude = ["~/Downloads"]   # never indexed or watched, even under an indexed root
device = "NPU"              # or GPU, CPU, auto (NPU, then GPU, then CPU) [default: auto]
idle_unload_minutes = 5     # unload the model after this many idle minutes; 0 keeps it loaded
editor = "code"             # opens text results at their line [default: system default]; or "org.kde.kate.desktop", or "foot -e nvim +{line} {file}"
player = "mpv"              # plays media results at their timestamp (mpv, vlc, or celluloid) [default: system default]; or "mpv --start={seconds} {file}"
rank_opened = true          # list files opened from results higher among near ties; false forgets them [default: true]
system_title_bar = true     # off by default; the desktop's title bar on the settings and search windows
system_colors = true        # off by default; KDE's color scheme, or another desktop's accent color, on both windows

[formats.text]
min_score = 0.65            # lower values return more, looser matches

[formats.images]
enabled = true              # off by default; downloads the vision encoder
extensions = ["jpg", "jpeg", "png", "webp", "gif", "bmp", "tif", "tiff", "heic", "heif", "avif"]
min_score = 0.68

[formats.code]
enabled = true              # off by default; matched only by queries starting with "code:"
min_score = 0.72

[formats.sessions]
enabled = true              # off by default; indexes vinoWhisper saved transcripts and summaries

[formats.media]
enabled = true              # off by default; indexes audio and video by sound and frames (requires ffmpeg)
min_score = 0.68
max_minutes = 60            # off by default; skip longer audio and video files
```

Audio and video indexing requires `ffmpeg`, runs on AC power after other indexing finishes, and downloads the audio and vision encoders.

Custom `editor` and `player` commands are split on spaces and run without a shell, substituting `{file}` and `{line}` (or `{seconds}`).

CLI flags and environment variables override `config.toml`. Package trees such as `~/snap`, `~/go/pkg`, and conda environments are excluded by default; see [What gets indexed](how-it-works.md#what-gets-indexed).
