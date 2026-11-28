# Security Policy

This server handles Atlassian Jira Data Center credentials (personal access tokens, and
username/password for basic auth). Treat any way to read, leak or misuse
those credentials as a vulnerability.

## Supported versions

Only the latest release receives security fixes.

## Reporting a vulnerability

Please do **not** open a public issue. Report it privately through GitHub's
[private vulnerability reporting](https://github.com/guercheLE/jira-dc-mcp-rs/security/advisories/new)
and include:

- the version (`jira-dc-mcp version`) and the transport you use (`start` / `http`);
- steps to reproduce, with any token, URL or hostname redacted;
- what an attacker gains (credential exposure, request forgery, etc.).

You should get an acknowledgement within 7 days. Once a fix is released, the
advisory is published with credit to the reporter unless you'd rather stay
anonymous.

## Scope

In scope: credential storage (OS keychain and the encrypted file fallback),
the auth strategies, the HTTP transport and its per-request credential
headers, log redaction, and the bundled SQLite store.

Out of scope: vulnerabilities in Atlassian Jira Data Center itself (report those to
Atlassian), and in third-party crates with no project-specific exposure
(report those upstream; `cargo deny check advisories` tracks them here).

## Handling secrets in this repository

- Never commit real tokens. `.env.example` holds placeholders only.
- CI runs [gitleaks](https://github.com/gitleaks/gitleaks) on every push and
  pull request; run `gitleaks git --redact` locally before pushing.
- If a token was committed, revoke it in Atlassian Jira Data Center first, then rewrite history.
