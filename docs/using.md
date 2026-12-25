---
title: Using it
nav_order: 3
---

# Using it

- KDE Plasma: press `Alt+Space` to open KRunner. Results appear under **vinoSearch Text**, **vinoSearch Documents**, **vinoSearch Images**, **vinoWhisper sessions**, and (for `code:` queries) **vinoSearch Code**.
- GNOME: search from the GNOME Shell overview (available starting on the next login).
- Sway, Hyprland, COSMIC, and other Wayland desktops: see [Other Wayland desktops](#other-wayland-desktops).
- Terminal: see [The CLI](#the-cli).

Queries require at least 3 characters. Pressing `Enter` opens the matched file at its location:

- Text files open at the matching line in your configured or default editor.
- PDFs open at the matching page in Okular, Evince, Atril, Xreader, Papers, Zathura, qpdfview, MuPDF, or the PDF viewer of Firefox or a Chromium-family browser (Chrome, Chromium, Brave, Edge, Vivaldi).
- Audio and video files play from the matching timestamp in mpv, VLC, or Celluloid.
- vinoWhisper sessions created from an indexed recording play that recording from the matched timestamp; choose **Open transcript** to open the text instead.
- Other file types and players without a start-time flag (Haruna, Totem, Showtime) open at the beginning.

See [Opening at the match](dbus.md#opening-at-the-match) for the full list of supported editors, viewers, and players.

## All results

Select **Show all results** on a KRunner match, or click the vinoSearch icon next to GNOME Shell results, to open the search window (`vinosearch-settings`). It shows matching files with image thumbnails, snippets, line or page numbers, and filters for category, folder, date, and file type.

Press `Enter` or double-click a result to open it. Action buttons at the bottom provide **Open folder** and **Copy file** (requires `wl-copy`).

You can also launch the search window directly with `vinosearch-settings --search "query"`, via the **App menu** toggle under **Integration**, or from the **Search Files** action in Flatpak.

## The tray icon

While indexing is active, a tray icon shows the number of indexed files and offers **Pause indexing** / **Resume indexing**, **Settings…**, and **Quit**. Clicking the icon opens Settings. It stays hidden during brief updates and hides automatically when indexing finishes (on GNOME, it requires the AppIndicator extension).

## Other Wayland desktops

`vinosearch menu` prompts using the first available dmenu-style launcher (`fuzzel`, `wofi`, `rofi`, `tofi`, or `bemenu`) and opens your pick. Bind it to a shortcut:

```
# sway
bindsym $mod+s exec vinosearch menu

# Hyprland
bind = SUPER, S, exec, vinosearch menu
```

Pass `--launcher "rofi -dmenu -i"` (or set `VINOSEARCH_LAUNCHER`) to use a custom dmenu command. Queries run against the background service.

## The CLI

```bash
vinosearch search "how do I rotate the signing key"
vinosearch search "code: retry a failed download"   # search source code only
vinosearch similar ~/Pictures/IMG_2041.jpg           # find visually similar indexed photos
vinosearch read-text screenshot.png                  # print extracted OCR text
vinosearch estimate ~/Development                    # estimate indexing duration and size
vinosearch doctor                                    # verify NPU, driver, and runtime
vinosearch doctor --json                             # as JSON: {"checks": [...], "failed": [names]}
```

Run `vinosearch --help` for all subcommands and flags.
