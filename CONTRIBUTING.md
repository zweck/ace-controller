# Contributing to ACE

Contributions, bug reports, and documentation improvements are welcome.

## Getting Started

1. Read [docs/development.md](docs/development.md) for prerequisites, crate layout, and platform build notes.
2. Build and test locally from the repository root:

   ```sh
   cargo fmt --all -- --check
   cargo clippy --workspace --all-targets --locked -- -D warnings
   cargo test --workspace --locked
   python3 tests/installer.py
   python3 tests/release_installer.py
   ```

3. For UI, pairing, or transport changes, run the relevant Playwright or integration suites listed in [docs/development.md](docs/development.md#chat-verification).

## Pull Request Guidelines

- Keep pull requests focused on one clear change.
- Update or add tests alongside behavior changes, and update docs when user-visible behavior or CLI flags change.
- Run `cargo fmt --all` and ensure `cargo clippy --workspace --all-targets --locked -- -D warnings` passes with zero warnings.
- If you change files under `web/` or `launcher/`, verify `launcher/assets.txt`, `web/sw.js`, and Android/iOS asset bundling stay in sync.
- Never commit personal paths, local databases, credentials, signing keystores, pairing links, or screenshots containing private data.

## Reporting Bugs and Security Issues

- Use GitHub Issues for bugs and feature requests.
- **For security vulnerabilities**, follow [SECURITY.md](SECURITY.md) and report privately instead of opening a public issue.

## Licensing

ACE is dual-licensed under **MIT OR Apache-2.0** ([LICENSE-MIT](LICENSE-MIT) and [LICENSE-APACHE](LICENSE-APACHE)).

Unless you explicitly state otherwise, any contribution intentionally submitted for inclusion in this repository, as defined in the Apache-2.0 license, is dual-licensed under the terms above, without any additional terms or conditions.
