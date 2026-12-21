# Security Policy

## Supported versions

| Version | Supported |
| --- | --- |
| 0.1.x | ✅ |
| < 0.1 | ❌ (name-claim placeholders only) |

Relora is pre-1.0. Security fixes land in the latest release; there are
no long-term support branches yet.

## Reporting a vulnerability

**Do not report security vulnerabilities through public GitHub issues,
discussions, or pull requests.**

Use GitHub's private vulnerability reporting:
[Report a vulnerability](https://github.com/ademrdev/relora/security/advisories/new)
(Security tab → Advisories → Report a vulnerability). This creates a
private advisory visible only to you and the maintainers.

Please include:

- A description of the issue and its impact
- Affected crate(s) and version(s), backend (Postgres/SQLite)
- Steps to reproduce, ideally a minimal example
- Any suggested fix, if you have one

## What to expect

- Acknowledgement within 7 days.
- An initial assessment and, if confirmed, a fix plan with a target
  timeline. We aim to ship fixes for confirmed vulnerabilities in a
  patch release as quickly as the complexity allows, and to credit
  reporters in the release notes unless you prefer to remain anonymous.
- Please give us a reasonable window to fix before public disclosure.
  We will coordinate disclosure timing with you.

## Scope notes

Relora generates SQL with bound parameters; SQL injection through the
typed builder is a vulnerability. Raw SQL behind `AssertSqlSafe` is the
caller's responsibility by design. Error messages and logs are designed
never to contain parameter or row values — a leak of either is a
security issue worth reporting.
