# Security Policy

## Supported Versions

Security fixes target the latest `0.4.x` release and the `main` branch.

## Reporting a Vulnerability

**Do not open a public GitHub issue for security vulnerabilities.**

Please report suspected security issues privately through [GitHub Security Advisories](https://github.com/zweck/ace-controller/security/advisories/new).

Include as much of the following as you can:

- ACE version or commit SHA, host OS/architecture, and client (desktop browser, Android, iOS, or PWA).
- Affected component (daemon HTTP/WebSocket API, Direct TLS listener, WebRTC/pairing flow, HTML preview sandbox, installer, etc.).
- Clear reproduction steps or a minimal proof of concept.
- Potential impact and any suggested mitigation.

Never attach real pairing links, device tokens, private keys, or personal chat databases.

## Security Model and Trust Boundaries

ACE is designed for a **trusted single-user computer** controlled by **trusted paired devices**:

- **Loopback dashboard (`127.0.0.1:7070`).** Loopback callers are trusted without login. Never expose port 7070 to the public internet or forward an unauthenticated reverse proxy to the loopback listener.
- **Agent execution permissions.** Built-in coding agents default to **Don’t ask** for new contexts, fresh schedules, and standalone loops. Depending on the provider and host rules, an agent can run commands, access the network, and modify files outside the selected workspace as your OS user. Choose **Ask** or an **Advanced** restriction in agent settings when you want stricter limits.
- **Paired devices.** A paired device can control agents, browse and download host files, and run terminal commands with your host user’s permissions. Pairing links and QR codes are single-use and short-lived—transfer them privately and revoke lost or untrusted devices immediately under **Settings → Hosts → Paired devices**.
- **Remote access.**
  - **Android / iOS Direct TLS (TCP 7443)** uses certificate-pinned TLS with the host’s private identity key (`$ACE_HOME/internet-identity.json`).
  - **iPhone / iPad HTTPS PWA** binds only to a private LAN/VPN or loopback address with user-supplied TLS certificates.
  - **WebRTC P2P** authenticates SDP fingerprints through the paired host without third-party relays.
- **Local storage.** On Unix, ACE creates `$ACE_HOME` (`~/.ace` by default) with mode `0700` and SQLite files with mode `0600`. These permissions restrict access by other OS accounts; they do not encrypt transcripts at rest or isolate other processes running as the same OS user.
- **Interactive HTML previews.** Previews start with scripts disabled and run in a sandboxed runner without access to ACE’s origin or storage. Saved HTML files opened outside ACE are not sandboxed by ACE.

Issues that bypass these stated boundaries (for example: unauthenticated remote access, pairing replay/revocation bypass, TLS pin verification bypass, HTML preview sandbox escape, path traversal outside allowed file-preview boundaries, or privilege/symlink attacks in storage or installers) are high-priority security bugs.
