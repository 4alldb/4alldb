# Contributing to 4alldb

Read the [Code of Conduct](CODE_OF_CONDUCT.md) first. Report vulnerabilities as described in [SECURITY.md](SECURITY.md), never in a public issue.

## Contributor License Agreement

4alldb is [dual licensed](LICENSING.md), so every external contribution needs a signed CLA before merge. **The CLA is not published yet**: until it is, issues and discussion are welcome, but external pull requests cannot be merged.

## Issues

Search first. For bugs, include version, OS and architecture, the 4QL statement, the error code and the steps to reproduce. Remove passwords, tokens and personal data.

## Setup

Linux x86_64 or aarch64, Rust stable 1.100+, a C compiler.

```sh
cargo build --release
scripts/ci.sh            # fmt, clippy, tests, maintenance, secret and traceability checks
```

## Pull requests

- Open an issue before any material change. One branch per change: `feat/…`, `fix/…`, `chore/…`.
- Write the failing test first. Name the requirement it covers.
- [Conventional Commits](https://www.conventionalcommits.org/) in English: `fix(4ql): …`. Scopes: `core`, `server`, `client`, `cli`, `4ql`, `cypher`, `embed`, `blob`, `proto`, `i18n`.
- Code, comments and docs in en-US. User-visible text comes from the message catalogs, added to **both** `en-US` and `pt-BR`.
- No new dependency without prior approval. Copyleft dependencies are rejected.
- Every `.rs` file starts with `// SPDX-License-Identifier: AGPL-3.0-only`.
- No `unwrap`/`expect` outside tests and `main`; every `unsafe` block has a `// SAFETY:` comment.
- Explain design decisions in the pull request description.
