# Contributing

## Useful reports

Reports from other distros, desktops and Intel hardware are especially helpful. Please attach the output of `vinosearch doctor`. For a bad search result, include the query, the kind of file you expected, and what came up instead. Leave out anything private: file names and matched text can both give you away.

## Development setup

You need Rust, a C compiler and the OpenSSL development headers ([packages per distro](docs/install.md#other-distros)). Building and testing doesn't need OpenVINO, an NPU or the models.

```bash
cargo build --workspace
cargo test --workspace
```

The media and scanned page tests need `ffmpeg` and `poppler-utils`, and skip without them. To run your build for real, see [From source](docs/install.md#from-source).

## Before pushing

```bash
cargo fmt --all --check
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo test --locked --workspace
cargo deny check
```

If you changed a script, also run `shellcheck -S warning install.sh scripts/*.sh`.

CI also enforces a line coverage floor and runs the ranking evals on the CPU. If you changed indexing, chunking or ranking, run the evals yourself first ([how to](docs/how-it-works.md#ranking-evals)). They need OpenVINO and the models.

## Guidelines

- **Scope:** Keep each PR to one concern.
- **Hardware-only changes:** If a change can only be verified on an NPU, say so in the PR instead of mocking it away.
- **Comments:** Prefer extracting, naming, or pinning a rule with a test pair before adding a comment, and cite the governing test. See [docs/comment-style.md](docs/comment-style.md), checked by `tests/doc_links.rs`.
- **Commits:** Use Conventional Commits (`feat:`, `fix:`, `docs:`, etc.).
- **Documentation:** Update `docs/` when user-visible behaviour changes, and keep `README.md` concise.
- **CI actions:** Pin every GitHub Actions `uses:` reference to a full commit SHA with a version comment.
- **Dependency advisories:** Include a written reason beside any advisory ignore in `deny.toml`.

## LLM contributions

LLM contributions are welcome. Please follow these practices:

- **Keep changes small and specific.** One tightly scoped change per PR. Don't lump in multiple fixes unless they depend on each other.
- **Own all your code.** Be ready to explain it, take feedback and make changes.
- **Write simply.** PR descriptions and commit messages should be short and easy to understand. Technical details belong in self-documenting code.
- **Say when you're unsure.** Open a draft PR, and an issue that references it if you want to discuss the approach. Proofs of concept are welcome, but don't expect a quick merge.
- **Ask before introducing anything new.** New standards, architectures, languages and libraries need the maintainer's approval first. Open an issue to discuss them.
- **Refactor safely.** Smaller refactors are welcome if they make the code cleaner and better structured (SOLID principles). Add tests that cover the current behaviour first.
- **Always state your testing hardware and setup:** CPU/NPU/GPU, distro, desktop, and roughly what you indexed. If you couldn't test something, say so.

See [docs/releasing.md](docs/releasing.md) for releases.
