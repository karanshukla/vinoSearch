---
title: How it works
nav_order: 7
---

# How vinoSearch works

Technical details covering indexing, file watching, the background runner, encryption, runtime setup, and NPU behavior.

## What gets indexed

### Text

Markdown, plain text, and HTML files are split into chunks, preserving line numbers for match opening. A chunk holds up to 900 characters, or fewer where the text is dense in tokens (tables, code, URLs), so the model reads all of it. When a file changes, only the chunks that differ are embedded again. HTML pages are stripped of tags, scripts, styles, and comments. Configuration formats such as TOML, YAML, and JSON are excluded because they often contain credentials. Hidden directories, build outputs, vendored dependencies, and generated reports (`target`, `node_modules`, `vendor`, `obj`, `coverage`, etc.) are skipped across all formats.

### Images

Image indexing is disabled by default. When enabled, images are embedded directly from their pixels using EmbeddingGemma 2's vision encoder.

- Text queries match images under **vinoSearch Images** in KRunner, or after text results in GNOME Shell, using their own `min_score` threshold.
- Turning images on scans all roots for photos (download the vision encoder first via `vinosearch fetch-model` or the Model page); turning them off removes them from the index.
- HEIC and AVIF photos are converted to JPEG in a private temporary directory via `libheif`'s `heif-convert` (`libheif-tools` on Fedora, `libheif-examples` on Debian/Ubuntu, `libheif` on Arch). If `heif-convert` is missing, those photos are skipped and automatically picked up once it is installed.
- Visible text inside images is extracted via [OCR](#ocr) so screenshots and receipts match by their words as well as visually.
- Near-duplicate grouping (`dupes::collapse`) collapses copies, resized exports, edits, and burst shots under the best-scoring image as `(+N similar)` in KRunner and GNOME Shell.
- `vinosearch similar <image>` finds visually similar indexed photos by image-to-image similarity (use `--min-score` to filter results).

### Documents

Document indexing is disabled by default because document directories often contain financial statements, tax forms, and bank exports whose extracted text stays readable in the index unless [Encryption at rest](#encryption-at-rest) is enabled. Turning documents off drops them from the index.

Supported formats: PDF (per-page text), Word, PowerPoint, Excel, and OpenDocument (including macro/template variants and `.fodt`/`.fodp`), legacy `.doc`/`.ppt`, RTF, EPUB, SRT/WebVTT subtitles, and CSV/TSV. Spreadsheet and CSV chunks prepend the header row.

- Repeated running headers, footers, and page numbers are stripped from PDFs during extraction.
- Scanned PDFs without a text layer are OCR'd page by page when poppler (`pdfinfo` and `pdftoppm`, from `poppler-utils` or `poppler`) is installed.
- Long documents index their initial sections immediately and finish remaining parts in the background so one large book does not block smaller files.
- Each document parses in a memory- and CPU-limited child process (`vinosearch extract`). Unparseable files are skipped until modified.

### Code

Source code indexing is disabled by default. It covers Rust, Python, JavaScript, TypeScript, Go, C, C++, Java, Kotlin, shell, SQL, CSS, and other common languages. Turning code off drops it from the index.

- Normal queries never return code; prefix a query with `code:` to search source code exclusively.
- Respects `.gitignore`, `.ignore`, `.git/info/exclude`, and global git excludes, and skips `third_party`, `third-party`, `3rdparty`, and `vendored` directories.
- Skips generated files (protobuf outputs, `.d.ts`, minified JS, `@generated` headers), secret filenames (`secrets.py`, `credentials.js`), private keys, and recognizable API tokens.
- Splits at blank lines, functions, classes, and nested definitions instead of arbitrary character offsets, repeating parent signatures on split blocks.

### vinoWhisper sessions

Session indexing is disabled by default because transcripts record spoken or played audio.

- `.vwsession` bundles saved by vinoWhisper contain `transcript.txt`, an optional `summary.md`, and `attestation.json`.
- Transcripts and summaries are indexed as chunks of the same file. Matches show under **vinoWhisper sessions** with timestamp, date, and duration (or AI-generated summary status), and offer **Open summary** or **Open transcript** actions.
- Sessions open in `vinowhisper-gui` at the matched timestamp or summary. If vinoWhisper is not installed, the matched part is written to a temporary file under `$XDG_RUNTIME_DIR/vinosearch/sessions` and opened as text.
- Enabling sessions automatically adds `$XDG_DATA_HOME/vinowhisper/transcripts` (taking only `.vwsession` files, ignoring active logs) while also indexing `.vwsession` files under other roots.

### Default exclusions

When `exclude` is omitted from `config.toml`, vinoSearch skips package and game trees: `~/snap`, `~/go/pkg`, `~/sdk`, `~/Android/Sdk`, `~/R`, `~/perl5`, and `~/Games`, along with conda environments (`miniconda3`, `anaconda3`, etc.).

## Exact words

Vector embeddings do not preserve exact identifiers (such as `INV-20431`). Every chunk's text and filename are also indexed in a contentless SQLite FTS5 table kept in sync via triggers.

Queries combine vector similarity and FTS5 lookups:
- Chunks containing all query terms receive a small score boost.
- Identifier-like queries (digits, punctuation, all-caps) and fully quoted queries prioritize exact FTS5 matches first while keeping cosine-scale thresholds.
- A plain word no chunk holds (`recieve`) is looked up again as the nearest indexed words (one or two edits, same first letter), so a typo keeps the boost. Numbers, identifiers and quoted words are never corrected, and this only runs when the query's words match nothing ([#274](https://github.com/karanshukla/vinoSearch/issues/274)).
- Very common terms are skipped by FTS5, and query tokens are quoted so `AND`, `NEAR`, `*`, and `:` act as literal text.
- Files opened from KRunner or GNOME Shell results rank higher among near ties ([#273](https://github.com/karanshukla/vinoSearch/issues/273)). Each open adds 1 to a weight that halves every 30 days; the bonus is `0.02 × log2(1 + weight)`, at most 0.05, added after the `min_score` cut so it never brings in a result that wouldn't show. Turn off with `rank_opened = false`, which forgets the record.

## OCR

Images and scanned PDFs are read with PaddleOCR's PP-OCRv6 small detector and recognizer ([arankays/pp-ocrv6-small-onnx](https://huggingface.co/arankays/pp-ocrv6-small-onnx)), compiled with static tensor shapes for the NPU.

Detected text regions are deskewed to match text slope before recognition, and extracted text is stored as document chunks attached to the file. Scanned PDFs are rendered with `pdftoppm` inside the sandboxed extractor; PDFs with an embedded text layer are parsed directly. Run `vinosearch read-text <image or PDF>` to inspect extracted OCR text.

In a PDF with a text layer, pages with no text that draw an image, and pages whose text doesn't decode, are OCR'd and merged in page order; blank pages are skipped ([#271](https://github.com/karanshukla/vinoSearch/issues/271)). OCR output is cached in the index by content hash, page and OCR model, so a re-index or an interrupted scan reads no page twice. Entries no file holds are dropped after 30 days unused ([#272](https://github.com/karanshukla/vinoSearch/issues/272)).

A PDF with no text layer at all is OCR'd in its own queue rather than inline, so a long scan doesn't hold up the files behind it. Its row is written at once with no chunks, and its pages are read one at a time once new and changed files are done and the rest of long documents is in, the most recently modified scan first. Each page becomes searchable as it's read ([#275](https://github.com/karanshukla/vinoSearch/issues/275)).

## Keeping the index current

Indexed roots are watched with `inotify` using one non-recursive watch per visited directory so skipped trees (`target/`, `node_modules/`, hidden folders) consume no watches. File edits index shortly after writes settle.

Because `inotify` can drop events or hit watch limits, every root is also reconciled by mtime and size hourly, after wake from sleep, after dropped events, and on demand from Settings.

## The runner

`vinosearch krunner` runs the background service. It starts at login via `~/.config/autostart/dev.vinosearch.Runner.desktop` or on demand via D-Bus activation.

- A lock in `$XDG_RUNTIME_DIR` ensures one instance runs, and the supervisor restarts `krunner --worker` crashes with backoff (except on clean exits or startup failures).
- Logs go to the systemd journal when launched by systemd (`journalctl --user -u '*dev.vinosearch*'`), to `~/.local/state/vinosearch/service.log` otherwise, or to stdout in a terminal.
- On startup, the runner compares roots by mtime and size without loading ML models, and automatically drops and re-indexes vectors if a newer model revision ships. Files indexed by an older version with text past the model's limit are indexed again once, and stay searchable until then.
- A single worker thread owns OpenVINO handles and SQLite, reading config changes live and prioritizing watcher events, explicit `Reindex` requests, periodic scan diffs, and remaining parts of long documents.
- KRunner and GNOME Shell search on every keystroke. A query still waiting when the same launcher asks for a newer one is dropped, so the last one isn't held up by those before it.
- After `idle_unload_minutes` (default `5`; `0` disables), the runner unloads models from memory and reloads them on the next query. Opening the search window also loads the search model; if no search follows, it unloads after a minute.
- Vectors are searched as int8 in memory, and loaded beside the model from a table holding them that way. An index from before that table gets it filled in the background after the first query.
- Exposes `dev.vinosearch.Control1` at `/control` (see [dbus.md](dbus.md)). `vinosearch krunner --install` sets up autostart, D-Bus activation, icons, and the active desktop's search provider; `vinosearch integrate kde|gnome [--off]` toggles individual providers.

## Encryption at rest

Disabled by default; enable via the **Security** page or `[encryption] enabled = true` in `config.toml`.

- Uses full-database SQLCipher 4 (AES-256) encryption against system `libcrypto`, keeping temporary tables in memory.
- On systemd 256+, a random key is sealed into `index.key` via `systemd-creds --user` bound to your TPM and UID (without explicit PCR binding so BIOS/kernel updates do not break unsealing). Without a TPM, sealing is refused unless `allow_host_key = true`.
- Without `systemd-creds`, the key is stored via the freedesktop Secret Service (`seal = "keyring"`). Existing TPM credentials never silently downgrade to the keyring.
- Inside Flatpak, `systemd-creds` runs on the host via `flatpak-spawn --host`, keeping `index.sqlite` and `index.key` interchangeable with native installs.
- While a keyring is locked, the runner preserves the encrypted index (`seal_waiting`), returns empty searches, and retries periodically or on **Unlock**. If a `systemd-creds` key cannot unseal, the runner deletes and rebuilds the index from saved `index.roots` (`seal_broken`).
- Toggling encryption converts the database with `sqlcipher_export` and swaps the file atomically without re-indexing. Enable encryption before initial indexing (or use full-disk encryption) so old unencrypted blocks are not left in free disk space.

## The settings window

`vinosearch-settings` is built with `egui` and styled with [vinoUserInterface](https://github.com/karanshukla/vinoUserInterface). Pass `--page index|folders|file-types|search|security|model|hardware|integration` to open a specific page.

- **Index:** Status, counts, disk usage, last indexed/checked times, **Check now**, and **Largest folders** with one-click exclusions.
- **Folders:** Included roots and excluded directories, desktop folder picker, typed paths, and re-index controls.
- **File types:** Format toggles, each with its share of the index, image extensions, and optional media duration limit.
- **Search:** Editor/player pickers, **Opened files first**, and per-format `min_score` sliders.
- **Model:** Model download, verify, delete, unload, compiled cache clear, device selection (`NPU`, `GPU`, `CPU`), idle unload timeout, and background indexing share.
- **Hardware:** `vinosearch doctor` output and **Index on battery** toggle.
- **Integration:** Toggles for KRunner, GNOME Shell, standalone search window app-menu entry, and background service.

### Each setting

- **Checked:** File changes update via `inotify`; full metadata checks run hourly, on wake, and on demand.
- **Included / Excluded folders:** Exclusions apply immediately and drop matching indexed entries. Default exclusions skip package and game trees.
- **Model download:** Downloads SHA-256-verified models from Hugging Face. **Verify** downloads missing or corrupt files.
- **Compiled cache:** OpenVINO compiled blobs for your device; clearing forces recompilation on next load.
- **Device:** NPU is fastest and lowest power, with GPU and CPU fallback.
- **Unload after:** Unloads models from memory after idle time (`0` keeps loaded).
- **Indexing share:** Caps device time used by background indexing (halved on battery).
- **Images / Documents / Sessions / Code / Media:** Format toggles; turning a format off removes its entries from the index.
- **Match threshold:** Minimum cosine score required for search results per format.
- **Encryption:** Full-database SQLCipher encryption with TPM sealing (`systemd-creds`) or desktop keyring fallback.
- **Index on battery:** When off, indexing pauses on battery (`Waiting for AC power`). Power-saver mode (`power-profiles-daemon` or `tuned-ppd`) always pauses indexing. Audio and video indexing always waits for AC power.
- **Search places / Search service:** Controls desktop search providers and login autostart.

Before adding a folder, the UI and `vinosearch estimate DIR` walk file metadata using the indexer's rules to estimate file count, indexing duration, index size, and the slowest subfolders.

## Runtime

OpenVINO is installed per user into `~/.local/lib/vinosearch/openvino` via [ovfetch](https://github.com/karanshukla/ovfetch) (0.6.0+):

```bash
scripts/install-runtime.sh
vinosearch doctor
```

- Freshly compiled non-CPU model stages are checked against reference vectors in `src/ml/parity/`; any stage that fails to compile or diverges from CPU output moves on to the next device: NPU, GPU, then CPU.
- OpenVINO loads dynamically at runtime (`runtime-linking`) with no build-time linking or rpaths. Only ONNX models are supported.
- If a distro packages the NPU driver without its compiler, `scripts/install-runtime.sh` runs `ovfetch npu install` into `~/.local/lib/ovfetch-npu`, and `vinosearch` preloads those libraries via `RTLD_GLOBAL` before opening the NPU.

## Ranking evals

`vinosearch eval` builds a temporary index from a testbed and checks end-to-end retrieval against `evals/queries.toml`, reporting `recall@1`, `recall@5`, and `MRR` (or `--json`) and exiting non-zero if thresholds are missed:

```bash
scripts/make-testbed.sh /tmp/testbed
vinosearch --device CPU eval /tmp/testbed
```

Pass `--images` to include image queries when the vision encoder is downloaded.

## NPU gotchas

- Static batch sizes greater than 1 mix rows across batch items on the NPU; batch size 1 with concurrent in-flight requests avoids the bug.
- `com.microsoft.RotaryEmbedding` with offset-form `position_ids` converts incorrectly in OpenVINO; `bench/patch_rope.py` rewrites the graph.
- OpenVINO rejects ONNX external weights through Hugging Face cache symlinks; models are downloaded into plain directories.
- The upstream vision encoder uses dynamic output shapes that the NPU compiler rejects; [arankays/embeddinggemma-2-vision-static-onnx](https://huggingface.co/arankays/embeddinggemma-2-vision-static-onnx) provides a static-shape fp32 rewrite.

## Demos

The README SVG animations use fictional data. The sample dog photo is by [Rafaëlla Waasdorp](https://unsplash.com/@krafaella_) on [Unsplash](https://unsplash.com/license).
