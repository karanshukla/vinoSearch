---
title: Privacy
nav_order: 5
---

# Privacy

The only network requests vinoSearch makes are for downloading models and the OpenVINO runtime, with every model file verified against a pinned SHA-256 checksum. Indexing and search run locally.

The index is stored in SQLite at `~/.local/share/vinosearch/index.sqlite`, restricted to your user. Because vector embeddings can be partially inverted back to source text, treat the index with the same sensitivity as the indexed files. It also caches the text OCR read from images and scanned pages, which can outlive a deleted file by up to 30 days, and which files you opened from results (up to 2,000 paths, unless `rank_opened` is off).

## Encryption at rest

Index encryption is optional and disabled by default. Enable it on the **Security** page in settings, or set `enabled = true` under `[encryption]` in `config.toml`.

- Uses SQLCipher (AES-256) across the entire database, including extracted text, embeddings, filenames, and the FTS5 word index.
- Turning encryption on or off converts the existing database in place without re-indexing.
- On systems with systemd 256+, a random key is sealed via `systemd-creds` to your machine's TPM and user ID. Without a TPM, encryption is refused unless `allow_host_key = true` (**Host-key fallback** in settings), which `root` can read. If a sealed key can no longer be unsealed (such as after clearing the TPM), the index is rebuilt from your files rather than left readable.
- Flatpak seals and unseals keys using the host's `systemd-creds` over `flatpak-spawn --host`, staying compatible with native installs. If the host is unreachable, the encrypted index is preserved while waiting and never downgraded to the keyring.
- Once sealed with `systemd-creds`, an index is never silently migrated to the keyring.
- Previously unencrypted data may remain in free disk space until overwritten; enable encryption before initial indexing or use full-disk encryption.

### Desktop keyring fallback (without `systemd-creds`)

On systems without systemd or with systemd older than 256, the key is stored in your desktop keyring via the freedesktop Secret Service API (GNOME Keyring, KWallet, or compatible backends):

- Keyring storage is weaker than TPM sealing: once unlocked at login, any process in your user session can read the key. It primarily protects backups, synced home directories, and removed disks when the keyring uses a non-empty password.
- If the keyring is locked or the entry is missing, the encrypted index is preserved and searches return empty results. The runner prompts to unlock at startup, retries periodically, and re-prompts when you click **Unlock** on the Security page. Turning encryption off while the key is unavailable rebuilds the index in plaintext from your folders.

See [Encryption at rest](how-it-works.md#encryption-at-rest) for implementation details.

## Documents and code

Document indexing is disabled by default because document folders often contain financial statements, tax forms, and bank exports whose extracted text stays in the index unless encryption is enabled.

Source code indexing is also disabled by default. When enabled, files named for secrets and files containing private keys or recognizable API tokens are automatically skipped. See [What gets indexed](how-it-works.md#what-gets-indexed).
