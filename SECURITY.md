# Security Policy

## Reporting a vulnerability

**Do not open a public issue.** Use **Security → Report a vulnerability** on the GitHub repository (private advisory). If that button is missing, ask the repository owner for a private channel, without technical details.

Include: affected version, configuration, impact and steps to reproduce. Use synthetic data only.

## What to expect

This is a small project. Target times, best effort: acknowledgement in 5 business days, assessment in 15. We agree the disclosure date with you and credit you, if you wish.

## Supported versions

Only the latest `0.1.x` release and `main` receive fixes.

## Scope

In scope: authentication, roles, TLS, the wire protocol, 4QL/Cypher parsing, metadata extractors, storage integrity and resource limits.

## Hardening your deployment

- Keep the default bind `127.0.0.1`; remote clients require TLS.
- Change the generated administrator password; give each client the lowest role (`read`, `write`, `admin`).
- Protect `/etc/4alldb/` and the data directory. See [docs/guide/operations.md](docs/guide/operations.md).
