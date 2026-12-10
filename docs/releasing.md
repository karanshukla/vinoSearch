---
title: Releasing
nav_order: 9
---

# Releasing

vinoSearch uses consecutive integer release numbers (`v1`, `v2`, ...) rather than semantic versioning.

1. Bump the crate versions to `N.0.0`, add a `<release version="N.0.0" date="...">` entry at the top of `<releases>` in `packaging/flatpak/dev.vinosearch.VinoSearch.metainfo.xml`, and merge to `main`. (`release.yml` aborts if the metainfo entry is missing.)
2. Tag the merge commit and create the release:

   ```bash
   git tag vN <merge commit> && git push origin vN
   gh release create vN --verify-tag --generate-notes
   ```

Release builds set `VINOSEARCH_VERSION` from the crate version so `--version` prints `vinosearch <number>`. Local and `cargo install` builds print `vinosearch dev` and never prompt for self-updates.

Publishing triggers [`release.yml`](https://github.com/karanshukla/vinoSearch/blob/main/.github/workflows/release.yml), which builds and uploads `vinosearch-x86_64-linux.tar.gz`, `vinosearch-x86_64.flatpak`, and their `.sha256` checksums.

## Documentation site

[`pages.yml`](https://github.com/karanshukla/vinoSearch/blob/main/.github/workflows/pages.yml) builds `docs/` with Jekyll (`just-the-docs`) and deploys to `vinosearch.vinopilot.ca` on pushes to `main` affecting `docs/`.
