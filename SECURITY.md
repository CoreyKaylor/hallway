# Security Policy

## Reporting a vulnerability

**Please do not report security vulnerabilities in public GitHub issues, pull requests, or discussions.**

Report vulnerabilities privately through GitHub Security Advisories:

- **Private advisory:** <https://github.com/CoreyKaylor/hallway/security/advisories/new>

Include enough detail to reproduce the issue: affected component (`hallway`, `hallway-tui`,
`hallway-cli`, `hallway-web`, `hallway-relay`, or crate name), version or commit SHA, impact, and
a minimal proof of concept where possible. Do not include real access tokens, secrets, or tenant
message data.

## Supported versions

Hallway is pre-1.0. Security fixes are applied to `main` and shipped in the next `v0.x` release:

| Version | Supported |
|---|---|
| `main` / latest `v0.x` release | Yes |
| Older `v0.x` releases | No (upgrade to latest) |

## Response timeline

- **Acknowledgment:** within 3 business days of receiving a private report.
- **Initial triage and assessment:** within 7 business days, including severity and expected fix window.
- **Coordinated disclosure:** maintainers will work with the reporter on a fix and advisory publication once a patched release is available.

## Microsoft API vulnerabilities and data breaches

In accordance with Section 4 of the Microsoft APIs Terms of Use:

- Any confirmed vulnerability affecting Hallway's integration with Microsoft Graph or Microsoft Entra
  ID, or any suspected unauthorized access or data breach involving Microsoft Graph data, is
  reported promptly by the Hallway maintainers to the **Microsoft Security Response Center (MSRC)**
  (<https://msrc.microsoft.com/report/vulnerability> / `secure@microsoft.com`).
- If you discover a vulnerability in Microsoft's own services or APIs rather than in Hallway,
  please report it directly to MSRC as well.

## Scope

In scope:

- Desktop (`hallway`), terminal (`hallway-tui`), CLI and MCP server (`hallway-cli`), browser build
  (`hallway-web`), and the self-hosted webhook relay (`hallway-relay`) source code in this repository.

Out of scope:

- Misconfigured or compromised third-party deployments of `hallway-relay` or custom Microsoft Entra
  app registrations operated by third parties.
- Social engineering or issues requiring physical access to an already unlocked OS user session.
