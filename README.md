<p align="center">
  <img src="web/icon.svg" width="92" height="92" alt="ACE logo">
</p>

<h1 align="center">ACE · Agent Control Environment</h1>

<p align="center">
  <strong>Run coding agents in parallel on your own computers. Steer them from your phone.</strong>
</p>

<p align="center">
  <a href="#install">Install</a> ·
  <a href="#connect-your-phone">Pair a phone</a> ·
  <a href="docs/guide.md">User guide</a> ·
  <a href="docs/development.md">Developer guide</a> ·
  <a href="https://github.com/zweck/ace-controller/releases">Releases</a>
</p>

![ACE on desktop over P2P. One subagent is drafting release notes, another is profiling page load and a third has finished checking keyboard navigation.](docs/screenshots/parallel.png)

Ask for a performance review, a keyboard audit and release notes in the same chat. ACE hands independent jobs to subagents, shows what each one is doing and brings the results back to you. Close the browser and pick up on your phone. Work continues while the host is awake.

## Work in parallel

- **Fully managed subagents.** ACE can split a request across four subagents and keep up to eight replies running per chat. Open **Tasks** to inspect tool output, answer a question, redirect one agent or stop it without interrupting the others.
- **Assumed Intent keeps agents working while you’re away.** Turn it on to let ACE use previous choices in this chat to recommend a next step. You see the action and a countdown. Choose another option, snooze or cancel. If the timer expires, ACE proceeds, including on eligible approval cards.
- **P2P connections to your hosts.** Pair directly with your computers. Switch from a workstation to a laptop without stopping either host’s jobs. Each host keeps its own projects, CLI logins and chat history. Cloud-backed agents still contact their model providers.

<p align="center">
  <img src="docs/screenshots/mobile-tasks.png" width="31%" alt="Phone task list grouped by needs input, working and completed">
  <img src="docs/screenshots/mobile-details.png" width="31%" alt="Adding a slow 4G test to a running subagent’s brief">
  <img src="docs/screenshots/mobile-chat.png" width="31%" alt="Assumed Intent recommending a short changelog with a countdown and cancel control">
</p>

## Bring your favourite harness

ACE supports the major coding harnesses through their own CLIs. Sign in on the host, then switch agents mid-chat without repeating the brief.

**Codex** · **Claude Code** · **OpenCode** · **Gemini CLI** · **GitHub Copilot** · **Aider** · **Hermes** · **Pi** · **Grok** · **Antigravity** · **Muse Code**

You can also [add a custom CLI](deploy/START.md#custom-providers-and-swarm), save model profiles and [schedule recurring work](docs/guide.md#schedules-and-heartbeats). Use separate [Git worktrees](docs/guide.md#scratch-and-worktrees) when agents might edit the same files.

## Install

Choose a trusted Linux or Mac computer and sign in to at least one coding CLI. On Linux, run the installer from your project folder. **Built-in agents default to Don’t ask** and may run commands or edit files outside the project. [Review permissions](docs/guide.md#providers-and-permissions) before your first task.

These commands use the latest **published** [release](https://github.com/zweck/ace-controller/releases). Until the first release, [build from source](#build-from-source) or [use a workflow artifact](docs/releases.md#try-a-build-before-release).

**Private repository** — Sign in with [GitHub CLI](https://cli.github.com/) using `gh auth login` and an account with repository access.

```bash
(script=$(gh release download -R zweck/ace-controller -p install.sh -O -) && test -n "$script" && printf '%s\n' "$script" | bash)
```

**Public releases** — When anonymous downloads are available, use curl.

```bash
(script=$(curl -fsSL https://github.com/zweck/ace-controller/releases/latest/download/install.sh) && test -n "$script" && printf '%s\n' "$script" | bash)
```

[Inspect the installer](install.sh) before running it. It selects your architecture and checks the archive’s SHA-256 digest. Finish active work before upgrading.

| Host | What happens next |
| --- | --- |
| **Linux** · x86-64 or ARM64, glibc 2.39+, systemd user session, `ss` (iproute2) | Starts a user service. Open [ACE on localhost](http://127.0.0.1:7070/). Rerunning restarts the service and preserves saved settings. |
| **macOS** · Apple silicon or Intel, macOS 13+ | Open `~/Applications/ACE.app`. Use the **ACE** menu to reopen the dashboard or quit the host. The app is ad hoc signed and isn’t notarised. See [Mac setup](deploy/START.md#start-on-linux-or-macos). |

## Connect your phone

### Android

Download **`ace-controller.apk`** from the same [release](https://github.com/zweck/ace-controller/releases) onto Android 8 or later. Install it, choose **Set up phone** on the computer and scan the single-use pairing code. Only pair devices you trust.

### Direct connections

Android connects directly over certificate-pinned TLS when the host is reachable. On a trusted private network you can also use WebRTC. No ACE relay or ACE account is required. Keep HTTP port 7070 private. [Connection guide and network requirements](deploy/START.md#connect-from-mobile-data-or-another-network)

### iPhone and iPad web app

[Set up private HTTPS](docs/guide.md#iphone-and-ipad-web-app), pair in Safari and choose **Share → Add to Home Screen**.

## Build from source

With stable Rust and a C compiler, run from the repository root.

```sh
cargo build --locked --profile release-min --bin ace
./target/release-min/ace daemon --workspace "$PWD"
```

Open [the dashboard](http://127.0.0.1:7070/). For a Linux walkthrough without an AI account, build **ACE Practice** with `deploy/package.sh --practice` and follow the [practice guide](docs/private-beta.md).

[Host setup](deploy/START.md) · [Agent commands](docs/guide.md#agent-commands) · [Provider examples](deploy/providers.example.json) · [Build and test](docs/development.md) · [Release pipeline](docs/releases.md) · [Beta checklist](docs/private-beta-review.md)
