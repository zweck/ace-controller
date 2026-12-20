# ACE Controller

ACE is a Rust host for coding agents with a browser interface and an Android client. Choose a workspace, start a context and switch providers mid-chat. ACE connects your devices to your own computer.

**[Set up Linux, macOS and Android](deploy/START.md)** · [Provider configuration examples](deploy/providers.example.json)

## Build from source

Install a current stable Rust toolchain and a C compiler. Install and sign in to at least one supported CLI. ACE detects Codex, Claude Code, OpenCode, Gemini CLI, Aider, Hermes, Pi, Grok, Antigravity, GitHub Copilot and Muse Code. You can also register a local provider.

```sh
cargo build --locked --profile release-min --bin ace
./target/release-min/ace daemon
```

Open [localhost](http://127.0.0.1:7070/). The daemon defaults to the current directory and listens only on loopback. Use `--workspace PATH` to select a project or `--address PRIVATE_IP` to additionally listen on a trusted interface. Linux users can run `./deploy/install.sh --workspace "$PWD"` to build, install and start a user service. See [setup and network precautions](deploy/START.md) before pairing. On macOS run `./deploy/Start-ACE.command` to start the host and open setup. `deploy/package.sh` builds a native Linux or macOS archive in `target/dist` with the APK if available. Build on the target OS and architecture.

## Workspaces and contexts

Each workspace has its own **Contexts** list. A context is a saved chat with its own transcript, draft and agent selection. Tap any workspace to show or hide its contexts and terminals without leaving your chat. You can keep several workspaces expanded. ACE remembers each choice on the device. Select a context or use the new context or terminal button under a workspace to work in that folder. On phones, swipe right to open the sidebar and left to close it. The sidebar stays open on wide screens.

The top gear opens **Settings & Ops**. You can also swipe left across a chat on mobile or press Ctrl+, or ⌘, on desktop. Model settings under the draft open in place.

**Settings → Hosts** lists the computers saved on this device. Select the current computer for its providers, paired devices, voice and other settings. In the app, choose **Add host**, paste a pairing link from another computer and tap **Connect**. To return, select a saved computer and tap **Switch host**. The app reconnects to the last paired computer on launch. If you use a private HTTP connection, choose **Manage saved hosts** to open the app’s list.

One computer is active at a time in the app. Switching leaves work running on the previous computer. Each host keeps its own chats, workspaces, loops and drafts. Rename a host for easier identification. Removing a shortcut leaves the pairing intact. To revoke access, open **Paired devices** on that computer.

In a browser, **Add host** saves a private HTTP or HTTPS shortcut for this dashboard in the current browser. Open it in a new tab to keep the original dashboard available. A one-time pairing code is used only when opening the link. Use the app for Direct links.

**Settings → Loops** stores named configurations on the host for all paired devices. Choose **New** to set a method, optional verification command, iteration and failure limits, delay and review. Saving starts no work. You can edit, duplicate or delete a configuration without changing existing chats or runs. **Save as configuration** also works on active runs and run history.

To reuse those settings with a new prompt, choose the configuration from the **Loop** menu under the draft. The chat keeps its provider and workspace and asks you to review the loop before launch. For a standalone run, choose **Run** in Settings, check the provider, folder and command, then enter or change the goal and tap **Start loop**. Verification commands run on the host after each iteration. Infinite loops continue until you stop them or they hit the consecutive failure limit.

Antigravity loops allow up to 30 minutes of agent work per iteration. ACE stops the agent early after five minutes without a progress update. An iteration succeeds only when the agent finishes successfully and any configured verification passes. A timeout counts toward the consecutive failure limit even if the tests pass.

**Scratch** is always pinned first. Press its plus button for a fresh chat outside your project. Files in Scratch persist in `$ACE_HOME/scratch` (normally `~/.ace/scratch`) and are shared by its contexts.

**Move a Scratch chat** by tapping **Move…** in the top bar once replies finish. Choose a saved workspace or **New workspace…**. For a new workspace, select a folder on the host. To start in an empty folder, enter a workspace name and enable **Create a subfolder with the workspace name**. Confirm the path and move the chat. The same context keeps its history, settings, subagent follow-ups and local draft. Future turns and Bash runs use the destination folder. Shared files stay in Scratch. Stop any chat loop and resolve pending questions before moving.

Use **Workspaces → +** to browse host folders or start an isolated Git worktree. Workspaces can be renamed, pinned, archived and restored. Multiple chats can reuse one checkout. Archiving keeps the files, branch and history. Existing ACE chats are automatically grouped by their working directories.

**Run** beside a completed `bash`, `sh` or `shell` block starts the whole script immediately in a new Bash terminal in the chat’s workspace. Review the script before tapping. It runs with your host account’s permissions. The terminal shows the output and exit code. Use **Chat** to return to the conversation.

Use **Paste** in the terminal header to insert clipboard text. If your browser blocks clipboard access, long-press in the text field or use Ctrl+V or ⌘V, then select **Paste into terminal**.

Choose a provider, model and thinking level below the draft. Use **Profiles** to save settings or make a profile the default for new contexts. The **Permissions** picker works the same way in chat, profiles, fresh schedules and standalone loops.

- **Ask** uses the provider’s normal review rules. Antigravity sends requests to your paired device. Other providers can block actions when they cannot prompt during a background run. Aider answers questions without editing files. Pi has no approval mode, so use **Advanced** to limit its tools.
- **Don’t ask** requests full access for trusted work. Check the confirmation before enabling it. Depending on the provider, the agent may run commands, use the network and edit files outside the workspace without asking. Host restrictions still apply. Changing providers never copies this grant to a different provider.
- **Advanced** shows individual modes such as Plan, Read only and Auto-edit. When neither button is selected, the current setting appears below the buttons. Saved settings keep their original meaning. Custom launchers only expose their configured options. A host that lacks a shortcut cannot use it.

The app saves the provider’s actual mode ID. For example, **Workspace only** keeps Codex’s existing `dontAsk` setting sandboxed. **Don’t ask** explicitly requests `danger-full-access` and no prompts. For Claude and Grok, `dontAsk` remains **Deny prompts** and **Don’t ask** requests `bypassPermissions`. See [Codex approvals](https://developers.openai.com/codex/agent-approvals-security/) and [Claude permission modes](https://code.claude.com/docs/en/permission-modes). Use `ace catalog` for the host’s available IDs.

**Antigravity.** ACE opens a private [Agent Client Protocol](https://agentclientprotocol.com/protocol/v1/tool-calls) session with `agy acp` for each built-in turn. Chats, subagents, schedules and loops stream replies and tool activity. ACE maps saved model variants to the model and thinking level reported by the CLI, then verifies the selected settings before sending your prompt. A failed session never automatically replays the prompt in print mode. Custom chat launchers keep their existing print adapter and policy.

On a paired device, tap **Review** to see which chat or loop needs access, the workspace and the requested file or command. **Allow once** returns the provider’s one-time option to the waiting process. **Deny** refuses it. Closing the review leaves it pending. Reconnecting retrieves outstanding requests. The first answer wins. Stopping, replacing the task or restarting the host invalidates its requests. ACE excludes tool arguments from the public timeline, notifications and transcript. A command may contain sensitive text, so review it privately.

Requests expire without approval after 15 minutes. Waiting for a decision suspends the five-minute silence check. The overall loop deadline still applies. Denying a loop request or letting it expire pauses the loop without consuming a breaker failure. Chat loops retain the provider, launcher, mode, model, thinking and Swarm settings selected at launch. Each iteration checks that the provider is still enabled and consults the originating chat’s current Assumed Intent setting. Resuming a loop restores its original selection. Choose a mode under **Standalone runs** or use `ace loop --provider codex --mode read-only "Review changes"`. Leaving the mode blank uses the CLI default.

**Antigravity modes** follow the selected chat or profile through subagents and completion checks. For a fresh schedule, choose a mode in the schedule editor. An attached schedule uses the chat settings captured when it was saved. Changes to settings never upgrade an outstanding Assumed Intent decision.

- **CLI default** leaves the provider’s configured mode alone. **Ask** selects the native Default mode. **Plan** and **Auto-edit** are available under **Advanced**. Auto-edit remains the suggestion for new Antigravity chats.
- **Auto (sandboxed)** keeps the existing `auto` setting and its terminal sandbox. It caps access at workspace edits or falls back to the host’s review policy. **Native Auto** (`native-auto`) explicitly requests Antigravity’s own `auto` mode, which may allow edits outside the workspace. Availability depends on the host.
- **Don’t ask** (`full-access`) is opt-in for built-in Antigravity. Finish or stop the active turn before switching it on or off. Following [Paseo’s approach](https://paseo.sh/docs/providers/antigravity), ACE selects **Allow once** for eligible file and command requests in a verified native Default session. This includes requests outside the workspace. Choose it only for trusted work. Host rules still apply. Explicit review settings, unreadable policy or a provider mode change prevent automatic grants.

ACE never chooses persistent grants, accepts sandbox bypass requests or supplies client-side terminal or file tools. Requests without a clear supported target and a unique one-time option are refused. Automatic grants never count as user choices for Assumed Intent.


**Context details.** Tap **…** beside a context in the sidebar to rename it or copy its ID. The name syncs across devices. Renaming keeps the same ID, drafts, active work, history position and schedules. Use `ace context rename ID "New name"` from the CLI.

**Scheduled tasks and heartbeats.** Open **Scheduled → +** or ask in chat. Choose a delay, a date or a recurring time. The presets fill in a five-field cron expression. A named time zone such as `Europe/London` keeps local times aligned across daylight saving changes. Recurring runs start at the next matching clock time.

- **A fresh chat each time** starts with the saved workspace and agent settings and an empty conversation. Choose the current settings, a saved profile or a provider. Auto-check and assumed intent start off. Under **Run options**, choose a new Git worktree per run for isolation. This needs an existing commit. ACE keeps branches and files. Finished chats are archived by default. Open the schedule’s **Run history** to read the result or send a follow-up to bring a chat back into the workspace.
- **A new subagent in this chat** keeps the parent in its workspace. Each occurrence gets its own worker with live progress, Adjust, Stop and Follow up. Existing schedules keep this behaviour. Tap the calendar count or the context’s **…** to manage its tasks.
- **This chat · Heartbeat** sends a repeating check-in to the same conversation with its recent history. Tap its pill above the composer to change the cadence, pause or delete it. Create a new heartbeat to change the prompt or destination.

Open **…** beside a schedule to edit, pause, resume, view the latest 50 runs or delete it. **Also run now** on creation and **Run once** on a saved schedule queue an extra run without shifting the next occurrence, including while paused. These options are unavailable for heartbeats. Optional limits count all starts, including manual ones. Deleting a schedule keeps running work and chat history.

The computer runs schedules while the phone is closed. Each run may incur provider charges. ACE waits for an attached chat to finish or resolve a pending clarification. Missed runs catch up once. A paused one-off past its due time runs on resume. A recurring schedule resumes at its next future occurrence. Changes to an attached chat’s workspace, provider or permissions pause dispatch for review. Schedules cannot start chat loops.

Inside ACE, `ace schedule create` defaults to a subagent in the current context. From a shell, set `id` to the desired context ID or select a workspace for independent runs.

```sh
ace schedule create --context "$id" --in 20m "Check the build"
ace schedule create --workspace default --provider codex --cron '0 9 * * 1-5' --timezone Europe/London "Review open issues"
ace schedule create --context "$id" --heartbeat --every 5m --max-runs 12 --expires-in 1h "Check build status"
ace schedule list
ace schedule logs "$schedule_id"
```

**Appearance.** ACE follows the device’s light or dark appearance, including scheduled changes. Chat, settings and open terminals switch together.

**Chat or delegate.** Your selected model estimates how long the request will take, including tool runs and verification. Quick requests (about 90 seconds or less) usually stay in chat. Longer work goes to a subagent. One message can start up to four subagents for substantial independent requests. Each gets its own part of the message and sees the other parts as context. Dependent steps, edits to the same files and verification of a fix belong together. When a split cannot be verified or there are too few slots, one worker gets the full request. Each worker uses a separate model call and has its own progress, follow-up and stop controls. Direct replies skip auto-check.

**Assumed intent.** When enabled, ACE uses your repeated requests and choices in this chat to fill in routine details and suggest next steps. Your current instructions and recent corrections take priority. For example, if you usually activate computer updates when idle, ACE can suggest that timing the next time you ask about an update. A failure report can lead to a safe, reversible repair and verification within your selected permissions. Say “diagnosis only” to limit the investigation.

ACE looks at up to 48 completed exchanges visible to the current task. It gives the agent a short list of choices you made at least twice, including answers to ACE cards and device update requests. A different answer breaks the pattern. Timer replies, scheduled prompts and unselected suggestions don't count. ACE derives these hints from the existing chat without storing a separate profile. Turn Assumed intent off under Model settings to stop using them.

For Antigravity tool reviews, ACE can recommend the same response after two matching taps in this chat. It keeps up to 48 explicit decisions as local fingerprints scoped to the chat, workspace, action and tool input. Changing your answer resets the pattern. Turning Assumed Intent off clears these fingerprints. These recommendations always wait for an explicit decision from a paired device.

For authorized choices, ACE can proceed with the recommendation shown after the selected timeout. Past approvals never authorize a new action. When you ask whether an update is installed and it is missing, ACE offers to install it and waits for your answer, even if Assumed intent is off.

**Remember ACE update permissions.** On a paired device, open an existing chat in the ACE Controller source folder. Go to **Model settings → Assumed intent → Always allow ACE updates**. Confirm each target separately. Both switches start off. The setting applies to future requests from that pairing in this chat. Switching it on installs nothing immediately.

- **This Android device** is available in the Android app. The agent checks the signed ACE package and matches the connected installation using a random ID in the app’s files. Android debugging must already be connected and authorized. If the ID cannot be verified, the build stays staged.
- **Host computer** lets the agent activate an update when ACE is idle, with a backup, verification and rollback on failure.

After the agent implements, tests and stages a new ACE build for your request, it can update the selected targets without another chat approval. The agent performs the installation with its existing tools and permissions. The host supplies a read-only permission check for the specific request. Platform and provider restrictions still apply. Say “leave it staged” to skip a release. Status checks, scheduled work, loops and timer answers do not use these permissions.

Turn either switch off to revoke it. Changing the choices invalidates earlier checks, including for work waiting for idle. Disabling Assumed intent clears the chat’s permissions across all pairings. Revoking a pairing removes its permissions.

**Send while working.** Each independent request gets its own estimate, even while the main chat is answering. Up to eight replies can run concurrently per chat. Agents share the workspace, so use separate worktrees for changes that may conflict. At the limit, ACE keeps your draft so you can stop a task or send later.

ACE handles short corrections like “Use blue instead” locally. The main chat can also recognize a follow-up by meaning and attach it to a matching running task that supports live adjustments. “Separately, check the docs” gets a fresh estimate. If a correction could refer to several tasks, ACE asks you to pick one. Use **Adjust** or **Stop** in the active list. To request one separate subagent directly, choose **Start a separate task** or begin your message with “New task”. The label above the draft applies to one send. Tap it to return to automatic routing.

**Follow a subagent.** The sidebar shows how many subagents are working in each context. The count includes completion checks and disappears when the last subagent finishes. Main-chat replies show **Working** on their own.

Expand **Sent to subagent** to follow replies in order. Open **Tool calls** and **Thinking** at the point they occurred for names, timings, outcomes, exit codes and any public summaries. A call’s result updates its entry. Completion checks have their own timeline. ACE keeps the reply text and the latest 96 activity steps per pass. Older replies without ordering information show grouped activity. Activity, summaries, raw arguments, private reasoning and tool output stay out of future prompts. Plain-text providers only supply reply text.


Choose **View full task** for the transcript and controls, or tap the **subagent count** in the top bar to see all active tasks. The full view stays open through adjustments. Use the back arrow to switch tasks or **Show in chat** to jump to the request.

Built-in Codex in **Workspace only**, **Don’t ask** or **Auto-review** mode accepts adjustments during the current turn using the Codex app server over private standard I/O. ACE sends changes as soon as Codex is ready. While Codex starts or acknowledges a change, ACE combines any further corrections to that task into one update in send order. Each message stays visible in the chat. Pending changes share the 64 KiB limit. If a turn finishes before accepting the changes, ACE resumes that task once with the outstanding instructions.

Other modes and providers take input at startup. ACE asks before stopping and restarting that task with its prior request, available progress and your change. Restarting cannot undo actions already performed. Select the same agent settings to adjust a live task.

Finished tasks leave the chip automatically. Use **Follow up** under a completed reply to continue with that task’s history. A subagent gets recent completed exchanges when it starts and its own work thereafter. A host restart leaves interrupted messages in history for manual retry.

**Auto-check** starts enabled for each context. After a successful subagent reply, ACE sends the same provider one follow-up with the task and the end of the reply. It asks the agent to complete any unfinished authorized work, verify it and summarize the result. This may consume additional tokens and run tools. Checks run independently for each task. A stop, failure or interrupted run skips the check. The follow-up never schedules another check. Turn it off under the draft for one-call replies. An agent waiting for input inside a running process does not count as finished.

Host-only account launchers can be configured in `$ACE_HOME/providers.json` (default `~/.ace/providers.json`). The supported provider IDs are `codex`, `claude_code`, `open_code`, `gemini_cli`, `aider`, `hermes`, `pi`, `grok`, `antigravity`, `copilot` and `muse`. Use [Codex sign-in](https://developers.openai.com/codex/auth/) for ChatGPT. Check `ace catalog` for installed and enabled providers. The browser can toggle providers and save profiles without receiving launcher credentials.

Tap the **microphone** to dictate into the draft. Pause as long as you need. Tap the microphone again to review the text or tap **Send** to finish dictating and send in one step. Resuming dictation keeps line breaks and indentation. Leaving the app or hiding the tab ends dictation and keeps the draft. **Voice Mode** (the waveform) sends automatically when you pause and reads replies aloud. In both modes the mic ring responds to your volume when audio levels are available. ACE marks messages containing speech as **Dictated** and asks the agent to consider misheard words and clarify consequential ambiguities. The Prism runs ACE commands.

Desktop Enter sends and Shift+Enter adds a line. Touch keyboards use the send button. Each turn receives up to 12 completed exchanges within 32 KiB. Switching providers shares that context with the new provider. Full transcripts stay in SQLite. Unsent drafts stay on the client.

**Swarm** is opt-in, independent of approval mode, and stored with the context or profile. Copilot uses [Fleet](https://docs.github.com/en/copilot/how-tos/copilot-cli/use-copilot-cli/speed-up-task-completion). ACE can request parallel work from [Codex](https://developers.openai.com/codex/subagents/), [Claude Code](https://code.claude.com/docs/en/sub-agents), [OpenCode](https://opencode.ai/docs/agents/), Grok and [Hermes](https://hermesagent.com/docs/user-guide/features/delegation). The provider decides whether to delegate. Custom providers can supply native Swarm switches.

## Agent commands

`ace tools` lists the commands available to agents as JSON, with usage and a read-only flag. ACE chat agents can call `"$ACE_CLI" tools` to discover them. Run any command with `--help` for flags. The [agent guide](skills/ace-controller/SKILL.md#agent-tools) covers host inspection, live activity, workspaces, contexts, schedules, loop runs, workspace memory and voice settings. Start with `ace inspect` and `ace activity`. The latter omits transcripts and command output.

Fresh installations prefer the British English female voice Emma (`bf_emma`) on local Kokoro. Without a speech server, ACE prefers an installed English female voice where the device identifies one. Saved voice choices take precedence. Use `ace voice show` to check the host’s selection.

The [ACE skill](skills/ace-controller/SKILL.md) ships inside the executable. Print it with `ace skill` or install it into a directory your agent reads. The installer preserves local changes. The following commands use the local daemon.

```sh
ace skill --install "$HOME/.agents/skills"
ace workspace list
ace workspace create "$PWD" --name "My app"
ace context list --workspace scratch
ace thread create --workspace scratch --title "Release ideas" --provider codex
```

`ace thread` and `ace context` are equivalent. Creating a context costs no model call. Use `ace context send ID --wait` with stdin to request work. Inspect `ace context messages ID` to read replies. Pass `--task TASK_ID` to follow up, `--new-task` for independent work, or `--dictated` for speech input. With a one-shot provider, `--task TASK_ID --replace-message-id MESSAGE_ID` confirms a restart of that exact pass. Choose a message ID from `active_messages` and use `ace context stop ID --message-id MESSAGE_ID --active-only` to stop only that pass. JSON output keeps IDs and settings usable by scripts. Use `ACE_URL` to select a local host on a different port. Chat processes receive `ACE_CLI`, `ACE_URL` and `ACE_CONTEXT_ID`. Only subagents receive `ACE_TASK_ID`. A `--wait` response includes `task_id` for a single worker or `task_ids` for a split request. Split replies share the original `request_id` and carry their own `task_scope` and `task_id`. Their CLI and sandbox policies still apply.

Register trusted host executables with `ace provider validate ID --file DEFINITION.json` followed by `ace provider add ID --file DEFINITION.json`. The definition is one JSON object. See [setup examples](deploy/START.md#custom-providers-and-swarm) and the [skill](skills/ace-controller/SKILL.md#register-a-provider-on-the-host). The CLI updates the file atomically and triggers a rescan. Keep command definitions private and use each CLI's own credential store. Select the result with `--provider '@ID'`.

## Direct connections

For Android away from home, click **Set up phone** or open [guided phone setup](http://127.0.0.1:7070/?setup=phone) on the computer. Follow Address, Firewall, Pair and Test. The host shows platform-specific instructions and distinguishes a live public connection from a private session. The Android app opens one certificate-pinned TLS connection directly to the computer. Pairing also works across networks. No relay, VPN, shared account or public HTTP endpoint is needed. The daemon needs a reachable public address. Use automatic router mapping, a forwarded TCP port with stable DNS or global IPv6. See [setup, firewall and carrier NAT limits](deploy/START.md#connect-from-mobile-data-or-another-network). Keep HTTP port 7070 private.

On a trusted private network, standard mode uses the host’s HTTP API and WebSocket. Optional peer mode sets up a [WebRTC data channel](https://developer.mozilla.org/en-US/docs/Web/API/WebRTC_API/Using_data_channels) between client and host. Choose it under **Hosts → current host → Chat connection on this device**. The authenticated host handles signaling. There are no third-party relays or signaling services. A private route supporting UDP is required. The client asks before switching back. Provider services and the host control connection are separate from chat transport.

## Android

Run `android/build-apk.sh` with Android SDK 35, build-tools 35.0.0, JDK 17 or newer and zip. The signing key stays under `~/.local/share/ace-controller` by default. Keep it for upgrades. Install `android/ace-controller.apk`, then paste a single-use link from the current computer’s settings. The APK bundles the full direct interface. Private HTTP sessions load their interface from the daemon. Rebuild the APK and Rust binary after changing web assets.

## Architecture

- **`ace-protocol`**: Compact shared wire types for agents, perpetual loops, hardware profiles, voice states, and real-time 16-band prism spectrum frames.
- **`ace-core`**: Cross-platform hardware prober (`CUDA` / `Metal` / `Vulkan` / `CPU` + adaptive memory tier), byte-budgeted bounded ring buffers (`BoundedRing`), low-RSS SQLite WAL persistence, live `/proc/self/statm` RSS telemetry, and LAN/Tailscale QR pairing.
- **`ace-voice`**: Zero-allocation 16-band Goertzel DSP + adaptive Voice Activity Detector (VAD), 24kHz WAV encoder, automatic idle ML weight eviction, and pluggable **Qwen3-TTS** / **Kokoro** / **OpenAI-compatible** speech synthesis.
- **`ace-agents`**: Auto-discovers installed coding CLIs (`claude`, `codex`, `opencode`, `gemini`, `aider`), isolates runs in dedicated `git worktree`s, and fronts everything with an instant **Voice Conductor**.
- **`ace-loops`**: Opinionated **Perpetual Loop & Methodology Engine** implementing Ralph fresh-context loops, deterministic verification gates, adversarial review passes, context hygiene handoffs, circuit breakers, and compounding repository memory (`.ace/MEMORY.md` + SQLite).
- **`ace-daemon` & `ace-cli`**: Single Rust binary embedding the mobile-first **Prism PWA** (`rust-embed`) with zero Node or Electron runtime overhead.

## Hardware Feature Flags (`ace-voice`)

```bash
cargo build --release --features ace-voice/cuda,ace-voice/qwen-tts   # NVIDIA GPUs
cargo build --release --features ace-voice/metal,ace-voice/qwen-tts  # Apple Silicon
cargo build --release --features ace-voice/vulkan                    # AMD / Intel / Cross-vendor GPUs
cargo build --release                                                # Universal lean build (CPU + remote/local TTS bridge)
```

## Chat verification

- `cargo test --workspace --locked` runs the Rust tests.
- `tests/direct.sh` places the native Java transport and a real daemon in separate, isolated Linux network namespaces. It exercises the packaged UI, an emulated NAT-PMP gateway with TCP forwarding, lease renewal and removal, reconnects, denial and revocation. Build the APK and `cargo build --bin ace` first. Requires user namespaces, iproute2, nftables, curl, Java 17, unzip, Python, Chromium and Playwright on `NODE_PATH`.
- `node tests/permission-picker.cjs` covers the phone controls for all 11 providers, saved modes, cancellation and custom launchers with simulated providers.
- `node tests/update-permissions.cjs` checks explicit update consent, restart, request scope, target matching and revocation with a fixture provider. Set `ACE_MESH_IP` to an isolated private interface and `ACE_TEST_PEER=1` for WebRTC.
- `python3 tests/modes.py` verifies provider modes, ACP grants and denials, schedules, loop restart and disabled providers on an isolated host.
- `python3 tests/control.py` tests the installed CLI and skill with isolated data and fixture agents. Set `ACE_TEST_BIN` to select a binary.
- `node tests/hosts.cjs` checks the nested host menu, saved shortcuts and draft isolation with two temporary loopback hosts. Set `ACE_TEST_BIN` to choose the build.
- `node tests/chat-smoke.cjs` uses Playwright, Chromium and fixture CLIs with a temporary Git repository.
  Set `ACE_TEST_PEER=1` to exercise the WebRTC data channel, assert no chat traffic travels on HTTP or WebSocket, and test blocked UDP. Set `ACE_MESH_IP` to an assigned private address to include remote pairing and revocation checks.
- `python3 tests/chat-memory.py` checks release daemon RSS over 1,280 simulated turns. This measures the
  Rust service separately from CLI subprocesses. Set `ACE_TEST_BIN` for either test to use another build.
- `node tests/live-handoff.mjs` is an opt-in live test using real CLI accounts. It expects an isolated
  daemon at `http://127.0.0.1:17071` with a workspace containing `marker.txt` whose contents are `jade-73`.
  It sends the test prompts through Codex, Claude Code and OpenCode, and reports unavailable logins.

## Screenshots

[Contexts](docs/screenshots/contexts.png) · [Composer](docs/screenshots/controls.png) · [Profiles](docs/screenshots/review-v3.png) · [Direct chat](docs/screenshots/desktop-v3.png) · [Phone](docs/screenshots/phone-v3.png) · [Launcher mask preview](docs/screenshots/icon-v3.png)
