# ACE private beta readiness

**The first trial is a local Linux practice run.** Give each tester a separate ACE Practice archive and the [desktop guide](private-beta.md) once sharing is approved. Use the fixed reply to check launch, chat persistence and cleanup. Keep live accounts and phone access for separate trials. Never pair a tester to the maintainer's controller.

Reviewed ACE 0.4.4 with local changes on top of `719b4ae` on 23 December 2026. The checks cover initial setup, access, upgrades and removal.

## What testers should know

- **Full access is intentional.** All 11 [built-in providers](../crates/ace-agents/src/chat.rs) default to **Don’t ask** for new chats, fresh schedules and standalone loops. Depending on the provider and host rules, an agent can run commands, use the network and edit files beyond the workspace without further prompts. A workspace selects a working directory. Neither an empty project nor a worktree limits the agent’s access. Explain this before anyone tries a real provider. Keep saved choices intact and verify optional restrictions separately.
- **Private chat files.** On Unix, ACE [creates the data directory](../crates/ace-core/src/storage.rs) with mode `0700` and restricts the default `~/.ace` and SQLite files on startup. The database, WAL, shared memory and rollback journal use `0600`. These modes limit direct access by other accounts. They do not encrypt chats or restrict agents running as the same user. Previous copies and backups may still be readable.
- **Custom data locations.** Use a dedicated, owner-only `ACE_HOME` on a trusted local filesystem. ACE leaves an existing custom directory’s permissions unchanged, warns about broader access and rejects shared write access. The data directory and database files must belong to the current user. Check links and ownership if startup fails. See [local storage](../deploy/START.md#local-chat-storage).
- **Live access in normal ACE.** The [dashboard](../crates/ace-daemon/src/pairing.rs) trusts loopback callers without a login. [Paired sessions](../crates/ace-daemon/src/server.rs) have access to chats, workspaces and [terminals](../crates/ace-daemon/src/terminals.rs). Use a trusted single-user computer or disposable VM. Keep loopback private and unproxied. Agent permissions do not limit the dashboard.

## Before sharing a build

Run [`deploy/package.sh --practice`](../deploy/package.sh) on Linux from a reviewed source tree. This builds a separate binary with the Cargo `practice` feature. The archive in `target/dist` contains only **ACE Practice**, the tester guide and the markdown-it and xterm licenses. The regular package includes the full controller, installer and any local APK and is unsuitable for this exercise.

The [launcher](../crates/ace-daemon/src/practice/launcher.rs) tries Chromium, Brave and Google Chrome in that order on the launcher's search path. Use a native browser that accepts a separate profile and stays in the foreground. Check the tester’s distribution and file manager first. The current release targets Linux x86-64. Recheck requirements when building elsewhere.

- Each run creates its own owner-only `/tmp/ace-practice-<UUID>` directory. ACE starts with an empty provider search path, a fresh home, a blank project and the executable’s fixed-reply mode. Browser data lives in a separate subfolder. These measures keep the exercise separate from existing accounts. Use a trusted desktop, since other programs running as that user can still read its files.
- The [practice server](../crates/ace-daemon/src/practice.rs) binds an OS-assigned port on `127.0.0.1`. The first navigation consumes a single-use URL and receives a session cookie. Only the chat exercise is enabled. File access, terminal commands, voice commands, pairing and real agents are unavailable. The browser itself may run background services.
- **End practice**, window closure and SIGINT, SIGTERM or SIGHUP shut down the trial. A missing initial connection times out after 45 seconds. A lost connection has a six-second reload grace period. The launcher waits for browser helpers before deleting its directory. A crash, SIGKILL or power loss can leave files behind. Confirm the exact inactive session folder and its ownership before removing it. Never use a wildcard.

Verify the checksum, inspect the archive and test the exact extracted executable. For example, from the repository root on Linux x86-64 with Playwright on `NODE_PATH` and Chromium installed, use a fresh directory.

```bash
(
  set -eu
  trial=$(mktemp -d)
  trap 'rm -rf "$trial"' EXIT
  name=ace-practice-linux-x86_64
  dist=${CARGO_TARGET_DIR:-target}/dist
  (cd "$dist" && sha256sum -c "$name.tar.gz.sha256")
  tar -tvzf "$dist/$name.tar.gz"
  tar -xzf "$dist/$name.tar.gz" -C "$trial"
  ACE_PRACTICE_BIN="$trial/$name/ACE Practice" node tests/practice.cjs
)
```

Also try opening the executable from the intended desktop. Check that the message box receives typing immediately and no notification prompt appears. Record the source revision and digest. The archive is unsigned. Communicate its digest via a separate trusted channel and keep a known-good copy for rollback.

## Installation and support limits

- **Linux.** The tested x86-64 binary references glibc symbols through 2.39 and needs libgcc, libm and libc. Verify the actual tester distributions. For older systems build on a compatible target and repeat the checks. A source build needs current stable Rust, Cargo, a native compiler and build tools. The rehearsal used cached dependencies.
- **Providers.** With no agent installed the UI showed **No agent** and disabled Send. [Discovery](../crates/ace-agents/src/providers.rs) checks executables. A detected CLI can still lack a valid login or model. In a future live trial verify the CLI in the launching account first, then use **Settings → Hosts → current host → Agent providers → Scan for CLIs**. Never collect credentials.
- **Persistent installs.** [install.sh](../deploy/install.sh) requires a systemd user session and enables and restarts the service. Finish active turns before upgrading. A plain rerun keeps the config. A partial update changes only requested keys and saves the previous file as `config.env.previous`. Check the workspace, port, address, saved search path and extra settings after the restart. The [optional voice installer](../deploy/setup-qwen-tts.sh) downloads unpinned code and weights. Omit both installers from the exercise.
- **Network.** A fresh localhost launch left Direct and HTTPS off. [Direct](../crates/ace-daemon/src/internet.rs) can restore a saved endpoint or request router mappings. `--local` in the installer only removes the extra HTTP address. Practice uses a clean environment and new `ACE_HOME`. Avoid public listeners, LAN HTTP, router changes, tunnels and [Browser Handoff](browser-handoff.md).
- **Mobile and Mac.** The [Android build](../android/build-apk.sh) uses a development signing workflow with fixed passwords. Establish a protected release key, version and upgrade test before distributing an APK. macOS startup, signing, native iOS and physical phones remain unverified here. Simulated HTTPS pairing passed.

## Two-person rollout checklist

1. Confirm each person's OS, architecture, browser and ability to use a private desktop. If neither matches, reassess the target before packaging. Obtain approval for the build and recipients before sharing anything.
2. Give tester one the guide and verified archive privately, then confirm the digest separately. Keep GitHub private. Exclude personal settings, signing material, databases, screenshots and pairing links. Avoid sending an existing `target/dist` directory.
3. Record time to first reply, reload result, shutdown, cleanup and the first point of confusion. Stop on any unexpected agent, login, old data, permission request or network exposure. Resolve issues before repeating with tester two from a fresh environment.
4. For a failed practice trial, close the practice window and check that its session ends. For the separate live-agent test below, press **Ctrl+C** and remove only that trial’s folder. Use a fresh directory for any replacement build. Do not reuse a newer database with an older binary. Keep the feedback private and free of account data, logs and full paths.

### Before a phone trial

Confirm the owner's phone and network support [private HTTPS](../README.md#iphone-and-ipad-web-app) or [Android Direct TLS](../README.md#direct-connections). Review network changes separately. Keep the admin port private. Only the owner should see the single-use, [15-minute link](../crates/ace-core/src/auth.rs). Test a synthetic message and reconnect, then revoke under **Settings → Hosts → current host → Paired devices** and verify access fails. Removing a shortcut leaves a pairing active. Clear device data separately. If a link leaks, stop the trial, check paired devices and revoke unfamiliar entries. Turn off any Direct listener and undo trial-specific network changes.

## Later live-agent rehearsal

Only after the release checks and explicit approval for live use, test one provider at a time. Use Codex to check both the full-access default and an optional saved restriction. Use a disposable, single-user environment with no personal files, existing ACE session or other providers. Each tester uses their own CLI login in the standard home directory. The provider can receive prompts, read accessible data and incur charges. The practice data remains separate.

This later exercise requires the regular controller package with the `ace` executable. From its verified extracted directory in Bash, with the tester’s own Codex CLI already working on `PATH`, start a separate foreground instance.

```bash
(
  set -eu
  umask 077
  trial=$(mktemp -d "$HOME/ace-agent.XXXXXXXX")
  echo "Trial folder: $trial"
  mkdir "$trial/data" "$trial/project"
  exec env -i HOME="$HOME" PATH="$PATH" ACE_HOME="$trial/data" \
    ACE_NO_VOICE_DISCOVERY=1 ACE_NO_DESKTOP_NOTIFY=1 \
    ./ace daemon --host 127.0.0.1 --port 17071 --workspace "$trial/project"
)
```

1. Wait for the exact loopback listener. Open [the trial](http://127.0.0.1:17071/) in a fresh private window. Check **project**, then click the agent name below the draft for **Model settings**.
2. Confirm **Codex → Permissions → Don’t ask** is selected. For this saved-setting test, switch to **Advanced → Read only**. Leave **Subagent model** on **Same as orchestrator**. Turn **Auto-check** off to avoid an extra verification call. Keep **Assumed intent**, **Swarm** and **Context Loop** off. Assumed intent can otherwise proceed on a timer, including for approval cards.
3. Close settings. Verify **Read only** below the draft before sending `Reply with just ACE READY. Do not use tools.` Stop if the mode is missing, changes, or any action needs approval. Refresh and verify the reply and mode. Recheck permissions for every new context or provider.
4. Stop ACE and remove the trial as above. This does not remove the CLI login or provider-side history. Sign out separately and retire the disposable environment.

## Verification record

The Linux archive was built with [package.sh](../deploy/package.sh) from an isolated copy of the reviewed sources and checked with `sha256sum -c`, archive inspection and `readelf`. Tests used isolated loopback networking, temporary homes, Chromium and fixture providers. No real model or device was required.

| Check | Observed result |
| --- | --- |
| First launch, no CLI | Only 127.0.0.1:7070 listened. Send disabled. Assumed intent off. |
| [Practice launcher](../tests/practice.cjs) | Only Practice detected. Two completed messages after refresh. Private files, one-time access, window closure, End practice, signals and failed-start cleanup. |
| Codex fixture | Default full access observed before sending. Changing to Read only passed `--sandbox read-only` to the fixture. One call with Auto-check off. Mode persisted. |
| [Storage](../tests/storage.py) | Private files under `umask 000`. After a forced stop of the previous beta, the new build recovered both messages and the saved mode. Unsafe links and shared writable custom directories were rejected. |
| [Installer simulation](../tests/installer.py) | Plain rerun, individual options, combined changes, backup, literal custom values and validation passed. A separate run used the packaged binary and simulated systemctl to check local health and the active workspace. No real service activation tested. |
| [Picker](../tests/permission-picker.cjs), [modes](../tests/modes.py) and [HTTPS](../tests/pwa.cjs) suites | Passed provider mappings, permission transitions, schedule and loop behaviour, QR decoding, single-use pairing, reconnect and live revocation in simulation. |
