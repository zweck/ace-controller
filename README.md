# ACE Controller

ACE is a Rust host for coding agents with a browser interface and an Android client. Choose a workspace, start a context and switch providers mid-chat. ACE connects your devices to your own computer.

**[Set up Linux, macOS and Android](deploy/START.md)** · [Install on iPhone or iPad](#iphone-and-ipad-web-app) · [Provider configuration examples](deploy/providers.example.json)

## Build from source

Install a current stable Rust toolchain and a C compiler. Install and sign in to at least one supported CLI. ACE detects Codex, Claude Code, OpenCode, Gemini CLI, Aider, Hermes, Pi, Grok, Antigravity, GitHub Copilot and Muse Code. You can also register a local provider.

```sh
cargo build --locked --profile release-min --bin ace
./target/release-min/ace daemon
```

Open [localhost](http://127.0.0.1:7070/). The daemon defaults to the current directory and listens only on loopback. Use `--workspace PATH` to select a project or `--address PRIVATE_IP` to additionally listen on a trusted interface. Linux users can run `./deploy/install.sh --workspace "$PWD"` to build, install and start a user service. See [setup and network precautions](deploy/START.md) before pairing. On macOS run `./deploy/Start-ACE.command` to start the host and open setup. `deploy/package.sh` builds a native Linux or macOS archive in `target/dist` with the APK if available. Build on the target OS and architecture.

## Workspaces and contexts

Each workspace has its own **Contexts** list. A context is a saved chat with its own transcript, draft and agent selection. Tap any workspace to show or hide its contexts and terminals without leaving your chat. You can keep several workspaces expanded. ACE remembers each choice on the device. Select a context or use the new context or terminal button under a workspace to work in that folder. On phones, swipe right to open the sidebar and left to close it. The sidebar stays open on wide screens.

**Web updates.** After a host update, the desktop tab or HTTPS web app checks whether the interface files changed. It refreshes once visible and idle for 12 seconds. It waits for tasks, running loops, terminals, voice sessions, open editors and unsent attachments. Your context, draft and follow-up recipient are restored without sending anything. If another tab has changed the saved context or draft, the first tab stays open. Tabs from before this feature need one manual reload after installation.

Open **Tasks** with the list icon at the top right or swipe left from the right half of the chat. On a phone the panel fills the screen. Unfold the phone or use a desktop to see the chat and selected task together. Swipe right on the panel to close it. **Settings** is at the bottom of the workspace sidebar. Ctrl+, or ⌘, also opens settings. Model settings under the draft open in place.

**Settings → Hosts** lists the computers saved on this device. Select the current computer for its providers, paired devices, voice and other settings. In the app, choose **Add host**, paste a pairing link from another computer and tap **Connect**. To return, select a saved computer and tap **Switch host**. The app reconnects to the last paired computer on launch. If you use a private HTTP connection, choose **Manage saved hosts** to open the app’s list.

One computer is active at a time in the app. Switching leaves work running on the previous computer. Each host keeps its own chats, workspaces, loops and drafts. Rename a host for easier identification. Removing a shortcut leaves the pairing intact. To revoke access, open **Paired devices** on that computer.

In a browser, **Add host** saves a private HTTP or HTTPS shortcut for this dashboard in the current browser. Open it in a new tab to keep the original dashboard available. A one-time pairing code is used only when opening the link. Use the app for Direct links.

**Settings → Loops** stores named configurations on the host for all paired devices. Choose **New** to set a method, optional verification command, iteration and failure limits, delay and review. Saving starts no work. You can edit, duplicate or delete a configuration without changing existing chats or runs. **Save as configuration** also works on active runs and run history.

To reuse those settings with a new prompt, choose the configuration from the **Loop** menu under the draft. The chat keeps its provider and workspace and asks you to review the loop before launch. For a standalone run, choose **Run** in Settings, check the provider, folder and command, then enter or change the goal and tap **Start loop**. Verification commands run on the host after each iteration. Infinite loops continue until you stop them or they hit the consecutive failure limit.

Choose **Agent time per iteration** in chat loop settings, on the launch card or in a saved configuration. For longer tasks, select **30 min**. The default is 5 minutes for most providers and 30 for Antigravity. This limit covers each execution attempt, including builds and permission reviews, even in infinite loops.

To change an existing run, open **Settings → Loops** and pause it. If the failure limit has already tripped, find the run in its history. Choose a new time limit on the run and then select **Resume** when ready. The change applies only to that run and keeps its history, verification command and failure settings.

The CLI accepts whole minutes from 1 to 120, for example `ace loop --provider codex --iteration-timeout-minutes 30 "Improve test coverage"`. The equivalent configuration field is `iteration_timeout_minutes`. Omit it or use `null` for the provider default.

The agent inactivity check stays separate and normally stops a silent agent after five minutes. The verification command still has its own three-minute limit. An iteration succeeds only when the agent finishes successfully and any configured verification passes. A timeout counts toward the consecutive failure limit even if the tests pass.

**Scratch** is always pinned first. Press its plus button for a fresh chat outside your project. Files in Scratch persist in `$ACE_HOME/scratch` (normally `~/.ace/scratch`) and are shared by its contexts.

**Move a Scratch chat** by tapping **Move…** in the top bar once replies finish. Choose a saved workspace or **New workspace…**. For a new workspace, select a folder on the host. To start in an empty folder, enter a workspace name and enable **Create a subfolder with the workspace name**. Confirm the path and move the chat. The same context keeps its history, settings, subagent follow-ups and local draft. Future turns and Bash runs use the destination folder. Shared files stay in Scratch. Stop any chat loop and resolve pending questions before moving.

To hide a workspace, including Scratch, tap **… → Hide from sidebar**. This affects only the sidebar on this device. Your open chat, draft and running tasks stay in place. To bring it back, expand **Hidden workspaces** below the list and tap **Show**.

Use **Workspaces → +** to browse host folders or start an isolated Git worktree. Workspaces can be renamed, pinned, archived and restored. Multiple chats can reuse one checkout. Archiving keeps the files, branch and history. Existing ACE chats are automatically grouped by their working directories.

**Download a file** by tapping its chat link or the download icon on a media preview, then **Save file**. ACE shows the size before transferring a large file. You can cancel in the dialog. If the connection drops or the source changes, reopen the link to start again.

The Android app and desktop browsers with a writable file picker support downloads up to **2 GiB** per file. Android keeps a temporary copy in private storage until you choose a destination. Allow space for both copies when saving locally. Browsers without a writable picker support up to **128 MiB**. Older Android apps need an update for files over 25 MiB. Uploads still have a 25 MiB limit.

**Run** beside a completed `bash`, `sh` or `shell` block starts the whole script immediately in a new Bash terminal in the chat’s workspace. Review the script before tapping. It runs with your host account’s permissions. The terminal shows the output and exit code. Use **Chat** to return to the conversation.

Scroll back through up to 5,000 lines of terminal output. Choose **Jump to latest output** to resume following the live session.

Use **Paste** in the terminal header to insert clipboard text. If your browser blocks clipboard access, long-press in the text field or use Ctrl+V or ⌘V, then select **Paste into terminal**.

Choose a provider, model and thinking level below the draft. Use **Profiles** to save settings or make a profile the default for new contexts. The **Permissions** picker works the same way in chat, profiles, schedules and standalone loops.

- **Ask** uses the provider’s normal review rules. Antigravity sends requests to your paired device. Other providers can block actions when they cannot prompt during a background run. Aider answers questions without editing files. Pi has no approval mode, so use **Advanced** to limit its tools.
- **Don’t ask** is the default for new contexts, fresh schedules and standalone loop configurations on built-in providers. Depending on the provider, the agent may run commands, use the network and edit files outside the workspace without asking. Host restrictions still apply. Choose **Ask** or **Advanced** at any time for stricter limits. Existing saved chats, profiles, schedules and loops keep their original settings.
- **Advanced** shows individual modes such as Plan, Read only and Auto-edit. When neither button is selected, the current setting appears below the buttons. Saved settings keep their original meaning. Custom launchers only expose their configured options. A host that lacks a shortcut cannot use it.

The app saves the provider’s actual mode ID. For example, **Workspace only** keeps Codex’s existing `dontAsk` setting sandboxed. **Don’t ask** explicitly requests `danger-full-access` and no prompts. For Claude and Grok, `dontAsk` remains **Deny prompts** and **Don’t ask** requests `bypassPermissions`. See [Codex approvals](https://developers.openai.com/codex/agent-approvals-security/) and [Claude permission modes](https://code.claude.com/docs/en/permission-modes). Use `ace catalog` for the host’s available IDs.

**Antigravity.** ACE opens a private [Agent Client Protocol](https://agentclientprotocol.com/protocol/v1/tool-calls) session with `agy acp` for each built-in turn. Chats, subagents, schedules and loops stream replies and tool activity. ACE maps saved model variants to the model and thinking level reported by the CLI, then verifies the selected settings before sending your prompt. A failed session never automatically replays the prompt in print mode. Custom chat launchers keep their existing print adapter and policy.

On a paired device, tap **Review** to see which chat or loop needs access, the workspace and the requested file or command. **Allow once** returns the provider’s one-time option to the waiting process. **Deny** refuses it. Closing the review leaves it pending. Reconnecting retrieves outstanding requests. The first answer wins. Stopping, replacing the task or restarting the host invalidates its requests. ACE excludes tool arguments from the public timeline, notifications and transcript. A command may contain sensitive text, so review it privately.

In chats and loops, ACE normally stops Antigravity after five minutes without an update. While Antigravity reports a command in progress, ACE allows up to 30 minutes of silence so a quiet build can finish. Daemon commands keep the five-minute limit. You can still stop the task at any time.

Requests expire without approval after 15 minutes. Waiting for a decision suspends the silence check. The overall loop deadline still applies. Denying a loop request or letting it expire pauses the loop without consuming a breaker failure. Chat loops retain the provider, launcher, mode, model, thinking and Swarm settings selected at launch. Each iteration checks that the provider is still enabled and consults the originating chat’s current Assumed Intent setting. Resuming a loop restores its original selection. Choose a mode under **Standalone runs** or use `ace loop --provider codex --mode read-only "Review changes"`. Leaving the mode blank uses the CLI default.

**Antigravity modes** follow the selected chat or profile through subagents and completion checks. You can choose a mode for an individual schedule in the schedule editor. Changes to settings never upgrade an outstanding Assumed Intent decision.

- **CLI default** leaves the provider’s configured mode alone. **Ask** selects the native Default mode. **Plan** and **Auto-edit** are available under **Advanced**.
- **Auto (sandboxed)** keeps the existing `auto` setting and its terminal sandbox. It caps access at workspace edits or falls back to the host’s review policy. **Native Auto** (`native-auto`) explicitly requests Antigravity’s own `auto` mode, which may allow edits outside the workspace. Availability depends on the host.
- **Don’t ask** (`full-access`) is the default for built-in Antigravity contexts. Switching it on or off applies to the next turn; active turns and subagents stay locked on the model and permissions they started with. Following [Paseo’s approach](https://paseo.sh/docs/providers/antigravity), ACE selects **Allow once** for eligible file and command requests in a verified native Default session. This includes requests outside the workspace. Host rules still apply. Explicit review settings, unreadable policy or a provider mode change prevent automatic grants.

ACE never chooses persistent grants, accepts sandbox bypass requests or supplies client-side terminal or file tools. Requests without a clear supported target and a unique one-time option are refused. Automatic grants never count as user choices for Assumed Intent.


**Sidebar icons & Needs-input locator.** A blue dot means **Unread**, a red exclamation mark means a reply failed or was interrupted, and a spinning ring means **Working**. An amber person means **Needs input** and takes priority over other activity. Check the chat for a question, decision or plan, or review a pending permission on a paired device.

When a chat has open questions or approval prompts, an in-chat **Needs input** / **Approval needed** banner above the composer shows the count and summary, flags older prompts that have newer chat activity as **May be superseded**, and lets you **Show** or step (**Next**) straight to the prompt—even across earlier message pages. When a running subagent needs approval and the main agent cannot safely grant it or isn’t sure, ACE pauses the subagent in place and surfaces a live **Subagent approval** card in both the main chat and that subagent’s **Tasks** view so you can **Approve** or **Deny** (with optional guidance) and let it continue immediately without restarting. You can also approve paused subagent decision cards directly inside the **Tasks** view, or dismiss open prompts from the banner, card, or **Context details**. Dismissing an approval card closes it on every device and rejects replays without changing drafts or sidebar order.

Unread and failed indicators clear across devices when the reply is visible in a focused chat. Opening a question leaves it pending. Choosing an option, continuing that same task, replying, or dismissing clears its indicator. Starting a separate task leaves it in place. The icons do not grant permission or change Assumed Intent timers. Read tracking starts with new results after the host update.

**Context details.** Tap **…** beside a context in the sidebar. **Mark as read** clears unread and failed indicators for the whole context, including older replies. **Mark as unread** adds a blue dot until you select the context again or mark it as read. **Dismiss needs input** clears all open input prompts (and any countdown linked to them) for that context. The changes sync across devices. A context already open on another screen keeps an unread dot. Mark as read / unread never answers a question, approves a request or changes a timer.

The same menu lets you rename a context, copy its ID, or **Archive context** when it is idle. Archiving hides a context from active workspace lists across devices, pauses any attached schedules, and keeps its full transcript and files intact. Open **Archived contexts** in the sidebar to read an archived context or tap **Restore** to bring it back. From the CLI, use `ace context rename ID "New name"`, `ace context archive ID`, `ace context restore ID`, and `ace context list --archived`.

**Scheduled tasks and heartbeats.** Switch to the **Schedules** tab in the left sidebar and tap **Scheduled → +**, or ask in chat. Choose a delay, a date or a recurring time. The presets fill in a five-field cron expression. A named time zone such as `Europe/London` keeps local times aligned across daylight saving changes. Recurring runs start at the next matching clock time.

- **A fresh chat each time** starts with the saved workspace and agent settings and an empty conversation. Choose the current settings, a saved profile or a provider. Auto-check and assumed intent start off. Under **Run options**, choose a new Git worktree per run for isolation. This needs an existing commit. ACE keeps branches and files. Finished chats are archived by default. Open the schedule’s **Run history** to read the result or send a follow-up to bring a chat back into the workspace.
- **A new subagent in this chat** keeps the parent in its workspace. Each occurrence gets its own worker with live progress, Adjust, Stop and Follow up. Existing schedules keep this behaviour. Open **Tasks** or the context’s **…** to manage its schedules.
- **This chat · Heartbeat** sends a repeating check-in to the same conversation with its recent history. Tap its pill above the composer to change the cadence, pause or delete it. Create a new heartbeat to change the prompt or destination.

To change the agent, open **…** beside a schedule and choose **Run with agent**. Select an installed provider or a saved profile, review the permissions and tap **Save**. ACE copies these settings for future runs of this schedule only. Editing the profile later leaves the schedule unchanged. For schedules attached to a chat, **Chat default** restores the chat’s usual subagent for tasks or its main agent for heartbeats.

The same menu lets you pause, resume, view the latest 50 runs or delete a schedule. **Also run now** on creation and **Run once** on a saved schedule queue an extra run without shifting the next occurrence, including while paused. These options are unavailable for heartbeats. Optional limits count all starts, including manual ones. Deleting a schedule keeps running work and chat history.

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

**Chat or delegate.** When the chat is idle and no decision is pending, ACE can send a clear job like “Implement and test offline search” or “Run the full test suite” straight to one subagent. This saves a model call. The same agent settings, permissions, Assumed Intent and Auto-check rules apply.

For other automatic requests, your selected model estimates how long the work will take, including tool runs and verification. Quick requests (about 90 seconds or less) usually stay in chat. Longer work goes to a subagent. One message can start up to four subagents for substantial independent requests. Each gets its own part of the message and sees the other parts as context. Dependent steps, edits to the same files and verification of a fix belong together. When a split cannot be verified or there are too few slots, one worker gets the full request. Each worker uses a separate model call and has its own progress, follow-up and stop controls. Direct replies skip auto-check.

**Assumed intent.** In **Model settings**, choose the time you want ACE to wait, from 1 to 120 minutes. Choose **Off** to disable it. The host setting applies to new chats. Each chat keeps its own timeout.

The agent does what you ask and uses the conversation to infer routine choices within that request. For example, if you usually choose a compact layout for reports, it can recommend that layout for the next report. The countdown shows the proposed action. Reply to change it, proceed now, snooze for 15 minutes or cancel. If you leave the countdown running, ACE resumes the same task with the displayed choice and asks the agent to verify the result. A timed continuation cannot start another countdown.

The agent sees recent messages, including typed follow-ups and corrections. ACE also looks at up to 48 completed exchanges visible to the task and summarizes repeated answers to cards, including typed option names. A different selection breaks the pattern. Suggestions, scheduled prompts and timer replies do not count as user choices. No separate preference profile is stored. Your current instructions take priority. If you report a failure, the agent can make a safe, reversible repair and verify it. Say “diagnosis only” to limit the investigation.

For Antigravity tool reviews, ACE can recommend the same response after two matching taps in this chat. It keeps up to 48 explicit decisions as local fingerprints scoped to the chat, workspace, action and tool input. Changing your answer resets the pattern. Turning Assumed Intent off clears these fingerprints. These recommendations always wait for an explicit decision from a paired device.

**One-time approvals.** If you ask ACE to “build, test and install this update on my phone”, that request covers the specified update on your phone only. ACE checks for an existing installation or queued job before retrying. A request to build or check the status alone leaves installation up to you.

When permission is still needed, tapping an option on an approval card starts that action **immediately**. When **Assumed intent** is enabled in the chat and an approval card has a single clear recommendation, ACE automatically starts your chat’s countdown for that visible action and carries it out after the timeout unless you choose an option now, reply, snooze or cancel. Approval cards without a recommendation—and all approval cards when Assumed intent is off—wait for an explicit reply. Answering on any device closes the approval on all devices.

During a countdown, you can tap an option on the card or **Go now** on the banner to proceed immediately, snooze by 15 minutes, reply with a correction, or tap **Cancel** to stop auto-proceeding while keeping the card open for manual choice. Only one countdown is active per chat, and a timed continuation never starts another countdown.

When you ask whether an update is installed and it is missing, ACE offers to install it. Upgrading the host removes any earlier saved ACE update permissions and invalidates their outstanding tickets. Your chats, pairings and timeout settings stay intact.

**Send while working.** Each independent request gets its own estimate, even while the main chat is answering. Up to eight replies can run concurrently per chat. Agents share the workspace, so use separate worktrees for changes that may conflict. At the limit, ACE keeps your draft so you can stop a task or send later.

ACE handles short corrections like “Use blue instead” locally. The main chat can also recognize a follow-up by meaning and attach it to a matching running task that supports live adjustments. “Separately, check the docs” gets a fresh estimate. If a correction could refer to several tasks, ACE asks you to pick one. Use **Adjust** or **Stop** in the active list. To request one separate subagent directly, choose **Start a separate task** or begin your message with “New task”. The label above the draft applies to one send. Tap it to return to automatic routing.

**Follow a task.** Each workspace contains contexts. Each context owns its tasks. **Tasks** shows the original goal for each assignment, including the specific part of a split request. Questions needing your input appear first. Select a goal to see the agent, live activity, steering receipts, main-chat replies and results. The sidebar shows which contexts are working or waiting for you. In built-in Codex modes that support live adjustments, the main chat displays reply text as it arrives. Other modes may provide only a completed message.

Expand **Sent to subagent** or **Subagent progress** to follow a task. Open **Thinking** for the provider’s public reasoning summary, when available. **Tool calls** shows each call’s text result, timing, status and exit code. Results appear as calls finish, both here and in **View full task**. Completion checks have a separate timeline. Older calls and tools without text results may have no saved output. Plain-text providers only supply reply text.

ACE saves up to 16 KiB of result text per call for the latest 96 steps per pass. Your device fetches the results when you open **Tool calls**. Results can include sensitive file contents or logs. ACE masks common credentials, but the filter can miss secrets. Only pair devices you trust. ACE excludes raw arguments and private reasoning from the timeline and keeps activity, summaries and tool output out of future prompts.

Choose **View full task** from a progress update or select a goal in **Tasks**. Type directly in the task to steer the assigned agent or continue a finished task. Each task has a separate local draft. Use the back arrow to switch goals or **Show in chat** to jump to the original request.

An agent can ask the main chat for clarification using its read-only consultation channel. The main chat can answer a routine blocker and send the agent back to work. **Review in chat** opens the original question or approval card. Viewing the task never grants permission. A task notification on a paired phone or supported remote browser opens that task in its own context. Local desktop alerts use the host’s existing notification service.

Built-in Codex in **Workspace only**, **Don’t ask** or **Auto-review** mode accepts adjustments during the current turn using the Codex app server over private standard I/O. ACE sends changes as soon as Codex is ready. While Codex starts or acknowledges a change, ACE combines any further corrections to that task into one update in send order. Each message stays visible in the chat. Pending changes share the 64 KiB limit. If a turn finishes before accepting the changes, ACE resumes that task once with the outstanding instructions.

Other modes and providers take input at startup. ACE asks before stopping and restarting that task with its prior request, available progress and your change. Restarting cannot undo actions already performed. Select the same agent settings to adjust a live task.

Completed, stopped and interrupted tasks stay in **Tasks**. Use **Earlier tasks** for older goals or **Earlier activity** in a long task. **Follow up** under a completed reply also continues its history. A subagent gets recent completed exchanges when it starts and its own work thereafter. A host restart leaves interrupted messages in history for manual retry.

**Auto-check** starts enabled for each context. After a successful subagent reply, ACE sends the same provider one follow-up with the task and the end of the reply. It asks the agent to complete any unfinished authorized work, verify it and summarize the result. This may consume additional tokens and run tools. Checks run independently for each task. A stop, failure or interrupted run skips the check. The follow-up never schedules another check. Turn it off under the draft for one-call replies. An agent waiting for input inside a running process does not count as finished.

Host-only account launchers can be configured in `$ACE_HOME/providers.json` (default `~/.ace/providers.json`). The supported provider IDs are `codex`, `claude_code`, `open_code`, `gemini_cli`, `aider`, `hermes`, `pi`, `grok`, `antigravity`, `copilot` and `muse`. Use [Codex sign-in](https://developers.openai.com/codex/auth/) for ChatGPT. Check `ace catalog` for installed and enabled providers. The browser can toggle providers and save profiles without receiving launcher credentials.

Tap the **microphone** to dictate into the draft. Pause as long as you need. Tap the microphone again to review the text or tap **Send** to finish dictating and send in one step. Resuming dictation keeps line breaks and indentation. Leaving the app or hiding the tab ends dictation and keeps the draft.

**Voice Mode** (the waveform) sends automatically when you pause and reads replies aloud. If the agent is still thinking after about a second, you'll hear two soft notes. They repeat every five seconds while you wait and stop when ACE starts speaking. The cue stays quiet when ACE is in the background.

In both modes the mic ring responds to your volume when audio levels are available. ACE marks messages containing speech as **Dictated** and asks the agent to consider misheard words and clarify consequential ambiguities. The Prism runs ACE commands.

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

Use `ace context tasks "$id"` to list goals, task IDs and latest pass IDs. Supply `--before` with the returned cursor for older tasks. Use `ace context messages "$id" --task "$task_id"` for one task’s transcript. Both commands are read-only.

`ace thread` and `ace context` are equivalent. Creating a context costs no model call. Use `ace context send ID --wait` with stdin to request work. Inspect `ace context messages ID` to read replies. Pass `--task TASK_ID` to follow up, `--new-task` for independent work, or `--dictated` for speech input. With a one-shot provider, `--task TASK_ID --replace-message-id MESSAGE_ID` confirms a restart of that exact pass. Choose a message ID from `active_messages` and use `ace context stop ID --message-id MESSAGE_ID --active-only` to stop only that pass. JSON output keeps IDs and settings usable by scripts. Use `ACE_URL` to select a local host on a different port. Chat processes receive `ACE_CLI`, `ACE_URL` and `ACE_CONTEXT_ID`. Only subagents receive `ACE_TASK_ID`. With `--wait`, the host signals completion when all workers on the request and their optional checks finish. The CLI renews the wait every 20 seconds for longer turns. Older hosts still use polling. Use `--timeout SECONDS` to stop waiting and leave the work running. A `--wait` response includes `task_id` for a single worker or `task_ids` for a split request. Split replies share the original `request_id` and carry their own `task_scope` and `task_id`. Their CLI and sandbox policies still apply.

Register trusted host executables with `ace provider validate ID --file DEFINITION.json` followed by `ace provider add ID --file DEFINITION.json`. The definition is one JSON object. See [setup examples](deploy/START.md#custom-providers-and-swarm) and the [skill](skills/ace-controller/SKILL.md#register-a-provider-on-the-host). The CLI updates the file atomically and triggers a rescan. Keep command definitions private and use each CLI's own credential store. Select the result with `--provider '@ID'`.

## Direct connections

For Android away from home, click **Set up phone** or open [guided phone setup](http://127.0.0.1:7070/?setup=phone) on the computer. Follow Address, Firewall, Pair and Test. The host shows platform-specific instructions and distinguishes a live public connection from a private session. The Android app opens one certificate-pinned TLS connection directly to the computer. Pairing also works across networks. No relay, VPN, shared account or public HTTP endpoint is needed. The daemon needs a reachable public address. Use automatic router mapping, a forwarded TCP port with stable DNS or global IPv6. See [setup, firewall and carrier NAT limits](deploy/START.md#connect-from-mobile-data-or-another-network). Keep HTTP port 7070 private.

On a trusted private network, standard mode uses the host’s HTTP API and WebSocket. Optional peer mode sets up a [WebRTC data channel](https://developer.mozilla.org/en-US/docs/Web/API/WebRTC_API/Using_data_channels) between client and host. Choose it under **Hosts → current host → Chat connection on this device**. The authenticated host handles signaling. There are no third-party relays or signaling services. A private route supporting UDP is required. The client asks before switching back. Provider services and the host control connection are separate from chat transport.

## iPhone and iPad web app

ACE can serve its own Home Screen app over private HTTPS. Leave the desktop dashboard on loopback. Use a dedicated DNS name that resolves to your computer on the phone’s LAN or VPN, a certificate chain trusted by the phone and the matching private key. Keep the key outside workspaces and the web directory. Avoid port forwarding or public tunnels. A paired device can read files and run commands.

If you already use Tailscale, use the computer’s Tailscale IP, full machine name and matching PEM files. [Tailscale’s HTTPS guide](https://tailscale.com/docs/how-to/set-up-https-certificates) explains certificate issuance, public logging of machine names and renewal. ACE reads the files at startup. Renew them before expiry and restart ACE when idle.

Add these options to your existing daemon command, replacing the example values. Use a separate port from the desktop dashboard and Android Direct.

```sh
ace daemon \
  --pwa-bind 100.64.0.8:8443 \
  --pwa-host ace.example.com \
  --pwa-cert /path/fullchain.pem \
  --pwa-key /path/key.pem
```

The equivalent environment variables are `ACE_PWA_BIND`, `ACE_PWA_HOST`, `ACE_PWA_CERT` and `ACE_PWA_KEY`. Omit all four to keep HTTPS off. Use a specific RFC 1918, shared IPv4 (100.64.0.0/10) or unique local IPv6 address. Loopback works for tests on the computer. No `--address` or `--internet` flag is required.

1. On the computer, open [iPhone setup](http://127.0.0.1:7070/?setup=iphone) or **Set up phone → Connect an iPhone or iPad → Create QR code**. The CLI equivalent is `ace pair --pwa`.
2. On the same private network or VPN, scan the code and open the link in Safari. Stop if Safari shows a certificate warning. Each code works once and expires after 15 minutes.
3. Once paired, tap **Share → Add to Home Screen**, enable **Open as Web App** if shown, then tap **Add**. See [Apple’s installation guide](https://support.apple.com/guide/iphone/open-as-web-app-iphea86e5236/ios).
4. Open ACE from its icon. [iOS and iPadOS 17.2 and later](https://webkit.org/blog/14787/webkit-features-in-safari-17-2/) copy Safari’s login cookie at installation. If prompted to pair again, generate a fresh code on the computer and paste its link into the Home Screen app.

Keep the same HTTPS name and port across upgrades. The app caches its interface and reconnects when the host returns. Live work requires a reachable host. Background push is unavailable. Revoke access under **Settings → Hosts → current computer → Paired devices**. Revocation blocks future access. Remove any locally cached data on the device separately.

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

## Local prototypes

- [Browser Handoff](docs/browser-handoff.md) lets a designated local viewer take over an isolated Brave or Chromium tab, complete a simulated sign-in and return control to a waiting task. This Linux demo is off by default. Use only the practice code and keep real credentials out of the demo.
- Open [the Tasks design study](docs/context-prototype/index.html) from a local checkout to try the phone, unfolded and desktop layouts with sample conversations. Run `node docs/context-prototype/verify.cjs` to check the offline interactions.

## Chat verification

Run the commands from the repository root. For the local browser suites, install Chromium and make Playwright available to Node. Build a test host and point the suites at it with the following commands.

```sh
cargo build --locked --bin ace
export ACE_TEST_BIN="$PWD/target/debug/ace"
```

- `cargo test --workspace --locked` runs the Rust tests.
- `node tests/tasks.cjs`, `node tests/orchestrator.cjs` and `node tests/subagent-approvals.cjs` exercise task navigation, consultation, approvals and resuming work.
- `node tests/context-archive.cjs` checks archival and restoration. `node tests/chat-stream.cjs` checks live updates and draft handling.
- `node tests/navigation-cache.cjs` checks cached navigation and recovery over HTTP and WebRTC. The WebRTC checks need a network interface in addition to loopback.
- `node tests/terminal-scroll.cjs` checks scrollback, touch gestures, keyboard paging and live output.
- `node tests/browser-handoff.cjs` checks the isolated practice session, explicit handback, revocation and shutdown. See the [Linux demo prerequisites](docs/browser-handoff.md#try-it-locally).
- `node tests/pwa.cjs` uses temporary loopback HTTPS, OpenSSL and Playwright Chromium to check pairing, Home Screen startup, updates, offline recovery and revocation. Optional `zbarimg` decodes the rendered QR. Set `ACE_TEST_BIN` to select the host binary. Set `ACE_TEST_BEFORE_BIN` to an earlier PWA build to test an upgrade between two releases.
- `node tests/sidebar-status.cjs` checks sidebar indicators, manual and automatic reads, cross-device updates and persistence after restart. Set `ACE_TEST_PEER=1` for WebRTC.
- `node tests/needs-input.cjs` checks the needs-input locator banner, cross-pagination jump, superseded badges, inline and Context details dismissal, cross-device sync and approval replay rejection.
- `tests/direct.sh` places the native Java transport and a real daemon in separate, isolated Linux network namespaces. It exercises the packaged UI, an emulated NAT-PMP gateway with TCP forwarding, lease renewal and removal, reconnects, denial and revocation. Build the APK and `cargo build --bin ace` first. Requires user namespaces, iproute2, nftables, curl, Java 17, unzip, Python, Chromium and Playwright on `NODE_PATH`.
- `node tests/markdown-links.cjs` checks scoped file access, media above the preview limit, streamed downloads, cancellation and changes during a save. Set `ACE_TEST_PEER=1` for WebRTC. The Direct suite also tests Android file staging with a 24 MiB Java heap.
- `node tests/permission-picker.cjs` covers the phone controls for all 11 providers, saved modes, cancellation and custom launchers with simulated providers.
- `node tests/assumed-intent.cjs` uses Chromium and a fixture agent to check repeated choices, overrides, one-time approvals across devices, stale replies and timed continuations across a host restart. Set `ACE_MESH_IP` to an isolated private interface for pairing and `ACE_TEST_PEER=1` for WebRTC.
- `python3 tests/modes.py` verifies provider modes, ACP grants and denials, schedules, loop restart and disabled providers on an isolated host.
- `python3 tests/control.py` tests the installed CLI and skill with isolated data and fixture agents. Set `ACE_TEST_BIN` to select a binary.
- `node tests/desktop-refresh.cjs` checks desktop updates and reconnects with a real service worker, draft, attachment, running terminal and fixture task. Set `ACE_TEST_BIN` to the build under test and optionally `ACE_TEST_BEFORE_BIN` to a refresh-capable build with different web assets.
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
