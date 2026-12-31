# Using ACE

[Start ACE](../deploy/START.md) · [Workspaces](#workspaces-and-contexts) · [Subagents](#parallel-tasks-and-subagents) · [Assumed Intent](#assumed-intent) · [Permissions](#providers-and-permissions) · [Schedules](#schedules-and-heartbeats) · [CLI](#agent-commands) · [Phone setup](#direct-connections)

## Workspaces and contexts

Each workspace has its own **Contexts** list. A context is a saved chat with its own transcript, draft and agent selection. Tap any workspace to show or hide its contexts and terminals without leaving your chat. You can keep several workspaces expanded. ACE remembers each choice on the device. Select a context or use the new context or terminal button under a workspace to work in that folder. On phones, swipe right to open the sidebar and left to close it. The sidebar stays open on wide screens.

The badge on a workspace folder counts **unread chats**, even when the folder is collapsed. Several unread replies in one chat count once. The badge clears across devices when you read the last unread chat or mark it as read. The number on the right shows the total active chats in that workspace.

**Web updates.** After a host update, the desktop tab or HTTPS web app checks whether the interface files changed. It refreshes once visible and idle for 12 seconds. It waits for tasks, running loops, terminals, voice sessions, open editors and unsent attachments. Your context, draft and follow-up recipient are restored without sending anything. If another tab has changed the saved context or draft, the first tab stays open. Tabs from before this feature need one manual reload after installation.

Open **Tasks** with the list icon at the top right or swipe left from the right half of the chat. On a phone the panel fills the screen. Unfold the phone or use a desktop to see the chat and selected task together. Swipe right on the panel to close it. **Settings** is at the bottom of the workspace sidebar. Ctrl+, or ⌘, also opens settings. Model settings under the draft open in place.

### Usage stats

Select the bar chart beside **Settings** in the workspace sidebar. Choose **7 days**, **30 days**, **90 days** or **All time**. Select a provider to isolate its history on the chart. Tap a bar, hover or use the arrow keys to inspect a date. **Show all** restores the comparison. Refresh to include recent activity.

Stats cover the connected computer across paired devices, including archived contexts. Each saved assistant reply, completion check, standalone agent and recorded loop iteration counts as a run. ACE uses the saved provider for each run and the host’s calendar days. A split prompt counts once, and continuing a task keeps its original task ID. Scheduled prompts are included. The scheduled run count covers schedules still on file.

**Tokens** shows counts reported by supported chat sessions in Codex, Claude Code, Gemini CLI and OpenCode. Reporting starts with this host update. A dash means the provider supplied no count for that period. Routing and retry calls can report tokens separately. The totals exclude usage outside ACE and may cover only part of a provider’s activity. ACE reads local history without contacting billing services.

### Switch hosts

**Settings → Hosts** lists the computers saved on this device. Select the current computer for its providers, paired devices, voice and other settings. In the app, choose **Add host**, paste a pairing link from another computer and tap **Connect**. To return, select a saved computer and tap **Switch host**. The app reconnects to the last paired computer on launch. If you use a private HTTP connection, choose **Manage saved hosts** to open the app’s list.

One computer is active at a time in the app. Switching leaves work running on the previous computer. Each host keeps its own chats, workspaces, loops and drafts. Rename a host for easier identification. Removing a shortcut leaves the pairing intact. To revoke access, open **Paired devices** on that computer.

In a browser, **Add host** saves a private HTTP or HTTPS shortcut for this dashboard in the current browser. Open it in a new tab to keep the original dashboard available. A one-time pairing code is used only when opening the link. Use the app for Direct links.

### Monitor host resources

Expand **Settings → Hosts → Host resources** to see CPU, RAM, swap and disk usage for the connected computer. Disk space refers to the volume containing ACE’s data. CPU usage covers all cores and needs two readings. Available RAM includes reclaimable memory on Linux. On macOS, ACE estimates it from free and inactive pages.

The monitor lists the ACE daemon’s RAM separately. **Monitored workloads** adds up memory for running agents and commands with process group readings, including their subprocesses. Both figures are already part of the host total.

After the initial CPU reading, the monitor refreshes every five seconds while visible. Scrolling it offscreen, closing it or putting the app in the background stops requests. ACE keeps a single recent sample in memory for concurrent viewers and saves no resource history.

### Loops and verification

**Settings → Loops** stores named configurations on the host for all paired devices. Choose **New** to set a method, optional verification command, iteration and failure limits, delay and review. Saving starts no work. You can edit, duplicate or delete a configuration without changing existing chats or runs. **Save as configuration** also works on active runs and run history.

To reuse those settings with a new prompt, choose the configuration from the **Loop** menu under the draft. The chat keeps its provider and workspace and asks you to review the loop before launch. For a standalone run, choose **Run** in Settings, check the provider, folder and command, then enter or change the goal and tap **Start loop**. Verification commands run on the host after each iteration. Infinite loops continue until you stop them or they hit the consecutive failure limit.

Choose **Agent time per iteration** in chat loop settings, on the launch card or in a saved configuration. For longer tasks, select **30 min**. The default is 5 minutes for most providers and 30 for Antigravity. This limit covers each execution attempt, including builds and permission reviews, even in infinite loops.

To change an existing run, open **Settings → Loops** and pause it. If the failure limit has already tripped, find the run in its history. Choose a new time limit on the run and then select **Resume** when ready. The change applies only to that run and keeps its history, verification command and failure settings.

The CLI accepts whole minutes from 1 to 120, for example `ace loop --provider codex --iteration-timeout-minutes 30 "Improve test coverage"`. The equivalent configuration field is `iteration_timeout_minutes`. Omit it or use `null` for the provider default.

The agent inactivity check stays separate and normally stops a silent agent after five minutes. The verification command still has its own three-minute limit. An iteration succeeds only when the agent finishes successfully and any configured verification passes. A timeout counts toward the consecutive failure limit even if the tests pass.

### Scratch and worktrees

**Scratch** is always pinned first. Press its plus button for a fresh chat outside your project. Files in Scratch persist in `$ACE_HOME/scratch` (normally `~/.ace/scratch`) and are shared by its contexts.

**Move a Scratch chat** by tapping **Move…** in the top bar once replies finish. Choose a saved workspace or **New workspace…**. For a new workspace, select a folder on the host. To start in an empty folder, enter a workspace name and enable **Create a subfolder with the workspace name**. Confirm the path and move the chat. The same context keeps its history, settings, subagent follow-ups and local draft. Future turns and Bash runs use the destination folder. Shared files stay in Scratch. Stop any chat loop and resolve pending questions before moving.

To reorder workspaces, hold a workspace name and drag it up or down. With a keyboard, focus the name and press **Alt + ↑** or **Alt + ↓**. Pinned workspaces stay below Scratch and above unpinned workspaces. You can reorder each group separately. ACE saves the order on this device.

To hide a workspace, including Scratch, tap **… → Hide from sidebar**. This affects only the sidebar on this device. Your open chat, draft and running tasks stay in place. To bring it back, expand **Hidden workspaces** below the list and tap **Show**.

Use **Workspaces → +** to browse host folders or start an isolated Git worktree. Workspaces can be renamed, pinned, archived and restored. Multiple chats can reuse one checkout. Archiving keeps the files, branch and history. Existing ACE chats are automatically grouped by their working directories.

### Files, previews and terminals

**Open a generated file** by tapping its name in an agent reply. This also works for `sandbox:/mnt/data/` links in older replies if the file is still available on the host. Images and videos linked this way open in the file viewer when tapped.

**Preview HTML** by tapping a linked or uploaded `.html`, `.htm` or `.xhtml` file in chat, or **Preview** on a completed `html` code block. Switch between **Preview** and **Source** or use **Copy HTML**. For files larger than 256 KiB, tap **Preview** after checking the size. Files over 8 MiB are download-only.

Previews open with scripts off. For an interactive page you trust, tap **Run scripts** to start its inline JavaScript and event handlers. **Stop scripts** resets the preview. In the browser, switching to **Source** or closing the preview also stops it. Android opens a separate viewer with no ACE bridges. Use **Stop scripts** or Back to return. Reopening a file always starts with scripts off.

Use self-contained HTML with inline CSS, SVG or embedded images. The script sandbox has no access to ACE’s document or storage. It blocks form submissions, pop-ups, external scripts and fetch requests. Bundle any libraries inline. A script can still read the page and what you enter, or make the preview unresponsive. **Copy HTML** and **Save file** preserve the original source, including scripts. Opening a saved file outside ACE does not apply these restrictions.

**Download a file** by tapping its chat link or the download icon on a media preview, then **Save file**. ACE shows the size before transferring a large file. You can cancel in the dialog. If the connection drops or the source changes, reopen the link to start again.

The Android app and desktop browsers with a writable file picker support downloads up to **2 GiB** per file. Android keeps a temporary copy in private storage until you choose a destination. Allow space for both copies when saving locally. Browsers without a writable picker support up to **128 MiB**. Older Android apps need an update for files over 25 MiB. Uploads still have a 25 MiB limit.

**Run** beside a completed `bash`, `sh` or `shell` block starts the whole script immediately in a new Bash terminal in the chat’s workspace. Review the script before tapping. It runs with your host account’s permissions. The terminal shows the output and exit code. Use **Chat** to return to the conversation.

Scroll back through up to 5,000 lines of terminal output. Choose **Jump to latest output** to resume following the live session.

Use **Paste** in the terminal header to insert clipboard text. If your browser blocks clipboard access, long-press in the text field or use Ctrl+V or ⌘V, then select **Paste into terminal**.

### Providers and permissions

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


### Questions and approvals

**Sidebar icons & Needs-input locator.** A blue dot means **Unread**, a red exclamation mark means a reply failed or was interrupted, and a spinning ring means **Working**. An amber person means **Needs input** and takes priority over other activity. Check the chat for a question, decision or plan, or review a pending permission on a paired device.

When a chat has open questions or approval prompts, an in-chat **Needs input** / **Approval needed** banner above the composer shows the count and summary, flags older prompts that have newer chat activity as **May be superseded**, and lets you **Show** or step (**Next**) straight to the prompt—even across earlier message pages. When a running subagent needs approval and the main agent cannot safely grant it or isn’t sure, ACE pauses the subagent in place and surfaces a live **Subagent approval** card in both the main chat and that subagent’s **Tasks** view so you can **Approve** or **Deny** (with optional guidance) and let it continue immediately without restarting. You can also approve paused subagent decision cards directly inside the **Tasks** view, or dismiss open prompts from the banner, card, or **Context details**. Dismissing an approval card closes it on every device and rejects replays without changing drafts or sidebar order.

Unread and failed indicators clear across devices when the reply is visible in a focused chat. Opening a question leaves it pending. Choosing an option, continuing that same task, replying, or dismissing clears its indicator. Starting a separate task leaves it in place. The icons do not grant permission or change Assumed Intent timers. Read tracking starts with new results after the host update.

**Context details.** Tap **…** beside a context in the sidebar. **Mark as read** clears unread and failed indicators for the whole context, including older replies. **Mark as unread** adds a blue dot until you select the context again or mark it as read. **Dismiss needs input** clears all open input prompts (and any countdown linked to them) for that context. The changes sync across devices. A context already open on another screen keeps an unread dot. Mark as read / unread never answers a question, approves a request or changes a timer.

The same menu lets you rename a context, copy its ID, or **Archive context** when it is idle. Archiving hides a context from active workspace lists across devices, pauses any attached schedules, and keeps its full transcript and files intact. Open **Archived contexts** in the sidebar to read an archived context or tap **Restore** to bring it back. From the CLI, use `ace context rename ID "New name"`, `ace context archive ID`, `ace context restore ID`, and `ace context list --archived`.

### Schedules and heartbeats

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

### Parallel tasks and subagents

**Chat or delegate.** When the chat is idle and no decision is pending, ACE can send a clear job like “Implement and test offline search” or “Run the full test suite” straight to one subagent. This saves a model call. The same agent settings, permissions, Assumed Intent and Auto-check rules apply.

For other automatic requests, your selected model estimates how long the work will take, including tool runs and verification. Quick requests (about 90 seconds or less) usually stay in chat. Longer work goes to a subagent. One message can start up to four subagents for substantial independent requests. Each gets its own part of the message and sees the other parts as context. Dependent steps, edits to the same files and verification of a fix belong together. When a split cannot be verified or there are too few slots, one worker gets the full request. Each worker uses a separate model call and has its own progress, follow-up and stop controls. Direct replies skip auto-check.

### Agent memory on Linux

Open **Tasks** for live memory use, including subprocesses. The main reply and loop cards also show usage. `ace status` separates daemon RSS from each worker’s memory, limit and swap. `ace activity` includes the current measurements for each chat turn. A task consulting the main chat can have two workers at once. The task view adds their usage together.

**Waiting for memory** means ACE has accepted the work and is waiting for enough free RAM to launch the provider. You can stop it while it waits. ACE rechecks once a second and starts queued work in order. Waiting counts toward the eight active replies per chat. A queued loop retains its execution time.

On Linux with a delegated systemd user manager and cgroup v2, each provider pass and loop verification command gets a separate memory limit. If the group runs out of memory, ACE reports the failure, skips automatic retries and pauses the affected loop. Reduce the workload before manually continuing. Stopping a pass also stops its remaining descendants in that group, including detached commands. Successful passes can leave intentional background services running. ACE uses Gradle’s own five-minute idle timeout for new builds when `GRADLE_OPTS` is unset. It does not stop shared daemons by name or guess when an emulator is idle.

ACE reserves one eighth of effective RAM, up to 4 GiB, and accounts for other starting workers. The limit at launch is the smaller of one third of effective RAM and three quarters of the remaining available memory. Swap is capped separately at one eighth of that limit, up to 1 GiB. To lower the ceiling, set `ACE_AGENT_MEMORY_MAX_MIB` to a positive whole number of MiB in the daemon environment.

The limits apply to each group individually. Simultaneous workloads can still put the system under pressure. User terminals, services launched in a different scope and processes already running outside ACE are separate. If delegation is unavailable or moving a process would escape an existing service memory ceiling, Linux retains the launch queue and the original process group. In that case `ace status` shows memory accounting as unavailable. Other operating systems retain their existing process controls.

### Assumed Intent

**Assumed intent.** In **Model settings**, choose the time you want ACE to wait, from 1 to 120 minutes. Choose **Off** to disable it. The host setting applies to new chats. Each chat keeps its own timeout.

The agent does what you ask and uses the conversation to infer routine choices within that request. For example, if you usually choose a compact layout for reports, it can recommend that layout for the next report. The countdown shows the proposed action. Reply to change it, proceed now, snooze for 15 minutes or cancel. If you leave the countdown running, ACE resumes the same task with the displayed choice and asks the agent to verify the result. A timed continuation cannot start another countdown.

The agent sees recent messages, including typed follow-ups and corrections. ACE also looks at up to 48 completed exchanges visible to the task and summarizes repeated answers to cards, including typed option names. A different selection breaks the pattern. Suggestions, scheduled prompts and timer replies do not count as user choices. No separate preference profile is stored. Your current instructions take priority. If you report a failure, the agent can make a safe, reversible repair and verify it. Say “diagnosis only” to limit the investigation.

For Antigravity tool reviews, ACE can recommend the same response after two matching taps in this chat. It keeps up to 48 explicit decisions as local fingerprints scoped to the chat, workspace, action and tool input. Changing your answer resets the pattern. Turning Assumed Intent off clears these fingerprints. These recommendations always wait for an explicit decision from a paired device.

**One-time approvals.** If you ask ACE to “build, test and install this update on my phone”, that request covers the specified update on your phone only. ACE checks for an existing installation or queued job before retrying. A request to build or check the status alone leaves installation up to you.

When permission is still needed, tapping an option on an approval card starts that action **immediately**. When **Assumed intent** is enabled in the chat and an approval card has a single clear recommendation, ACE automatically starts your chat’s countdown for that visible action and carries it out after the timeout unless you choose an option now, reply, snooze or cancel. Approval cards without a recommendation—and all approval cards when Assumed intent is off—wait for an explicit reply. Answering on any device closes the approval on all devices.

During a countdown, you can tap an option on the card or **Go now** on the banner to proceed immediately, snooze by 15 minutes, reply with a correction, or tap **Cancel** to stop auto-proceeding while keeping the card open for manual choice. Only one countdown is active per chat, and a timed continuation never starts another countdown.

When you ask whether an update is installed and it is missing, ACE offers to install it. Upgrading the host removes any earlier saved ACE update permissions and invalidates their outstanding tickets. Your chats, pairings and timeout settings stay intact.

### Steer running tasks

**Send while working.** Each independent request gets its own estimate, even while the main chat is answering. Up to eight replies can run concurrently per chat. Agents share the workspace, so use separate worktrees for changes that may conflict. At the limit, ACE keeps your draft so you can stop a task or send later.

ACE handles short corrections like “Use blue instead” locally. The main chat can also recognize a follow-up by meaning and attach it to a matching running task that supports live adjustments. “Separately, check the docs” gets a fresh estimate. If a correction could refer to several tasks, ACE asks you to pick one. Use **Adjust** or **Stop** in the active list. To request one separate subagent directly, choose **Start a separate task** or begin your message with “New task”. The label above the draft applies to one send. Tap it to return to automatic routing.

**Follow a task.** Each workspace contains contexts. Each context owns its tasks. **Tasks** shows the original goal for each assignment, including the specific part of a split request. Questions needing your input appear first. Select a goal to see the agent, live activity, steering receipts, main-chat replies and results. The sidebar shows which contexts are working or waiting for you. In built-in Codex modes that support live adjustments, the main chat displays reply text as it arrives. Other modes may provide only a completed message.

Expand **Sent to subagent** or **Subagent progress** to follow a task. Open **Thinking** for the provider’s public reasoning summary, when available. **Tool calls** shows each call’s text result, timing, status and exit code. Results appear as calls finish, both here and in **View full task**. Completion checks have a separate timeline. Older calls and tools without text results may have no saved output. Plain-text providers only supply reply text.

ACE saves up to 16 KiB of result text per call for the latest 96 steps per pass. Your device fetches the results when you open **Tool calls**. Results can include sensitive file contents or logs. ACE masks common credentials, but the filter can miss secrets. Only pair devices you trust. ACE excludes raw arguments and private reasoning from the timeline and keeps activity, summaries and tool output out of future prompts.

Choose **View full task** from a progress update or select a goal in **Tasks**. Type directly in the task to steer the assigned agent or continue a finished task. Each task has a separate local draft. Use the back arrow to switch goals or **Show in chat** to jump to the original request.

An agent can ask the main chat for clarification using its read-only consultation channel. The main chat can answer a routine blocker and send the agent back to work. When an agent with live adjustments is waiting for clarification, the main chat can match your answer to the question, even with **Swarm** on. Use **Adjust** to pick the recipient yourself. A correction never grants permission. **Review in chat** opens the original question or approval card. A task notification on a paired phone or supported remote browser opens that task in its own context. Local desktop alerts use the host’s existing notification service.

**Sharing progress.** Running ACE workers can use `ace team status` to see available peers in this chat and read their own incoming notes. For example, a worker can send the location of a finished model with `ace team update "$task_id" "The car is ready at assets/kart.glb"`. This adds no user message and starts no new work. Notes are for coordination only and cannot approve an action. A provider’s own Swarm helpers still coordinate through their provider.

ACE keeps up to 16 notes of 2 KiB each per receiving provider pass. Live Codex workers receive a notification through the current turn. Other workers check their inbox with `ace team status` without restarting. Queuing a note does not confirm the worker read it. The inbox expires when the provider pass ends. Keep sensitive information out of notes because tool results can appear in the task timeline.

Built-in Codex in **Workspace only**, **Don’t ask** or **Auto-review** mode accepts adjustments during the current turn using the Codex app server over private standard I/O. ACE sends changes as soon as Codex is ready. While Codex starts or acknowledges a change, ACE combines any further corrections to that task into one update in send order. Each message stays visible in the chat. Pending changes share the 64 KiB limit. If a turn finishes before accepting the changes, ACE resumes that task once with the outstanding instructions.

When an agent cannot read a change mid-run, choose **Queue update** to let it finish first. ACE saves one follow-up on the host and runs it with the same task’s history and completed result. You can close the app or open **Tasks** and choose **Cancel update** to withdraw the message. Stopping the task also cancels the update. If the task fails, needs a decision, changes agent settings or the host restarts, check the transcript before resending. A skipped update cannot answer a question or grant approval.

For an urgent change, **Restart** stops just this task and passes its earlier request, available progress and your change to a new run. Actions already performed cannot be undone by restarting. **New task** starts independent work. Select the same agent settings to adjust a running task.

Completed, stopped and interrupted tasks stay in **Tasks**. Use **Earlier tasks** for older goals or **Earlier activity** in a long task. **Follow up** under a completed reply also continues its history. A subagent gets recent completed exchanges when it starts and its own work thereafter. A host restart leaves interrupted messages in history for manual retry.

**Auto-check** starts enabled for each context. After a successful subagent reply, ACE sends the same provider one follow-up with the task and the end of the reply. It asks the agent to complete any unfinished authorized work, verify it and summarize the result. This may consume additional tokens and run tools. Checks run independently for each task. A stop, failure or interrupted run skips the check. The follow-up never schedules another check. Turn it off under the draft for one-call replies. An agent waiting for input inside a running process does not count as finished.

Host-only account launchers can be configured in `$ACE_HOME/providers.json` (default `~/.ace/providers.json`). The supported provider IDs are `codex`, `claude_code`, `open_code`, `gemini_cli`, `aider`, `hermes`, `pi`, `grok`, `antigravity`, `copilot` and `muse`. Use [Codex sign-in](https://developers.openai.com/codex/auth/) for ChatGPT. Check `ace catalog` for installed and enabled providers. The browser can toggle providers and save profiles without receiving launcher credentials.

### Voice and dictation

Tap the **microphone** to dictate. ACE shows **Listening…** while you speak and **Transcribing…** while it finishes. Pause as long as you need. Your draft stays unchanged until you tap the microphone again to review the full text or tap **Send** to finish and send in one step. Resuming dictation keeps line breaks and indentation. Leaving the app or hiding the tab ends dictation and keeps the draft.

**Parakeet** comes with the Linux and Mac host packages. On Android and supported browsers, tap the mic and speak English. Dictation, Voice Mode and Prism commands use Parakeet automatically over Direct, HTTPS and localhost. ACE sends each phrase to your connected computer, where it processes the audio in memory and keeps no recording. The first phrase can take longer while the model loads. Android can ask for permission to share audio with a host page.

If the host is unavailable, ACE uses **Whisper Tiny** on your device for the same recording and tries Parakeet again next time. Android includes Whisper. To prepare a browser for offline use, select **Save Whisper for offline use** while connected. Remote plain HTTP connections stay on device by default because they carry audio without encryption.

ACE keeps your previous speech choice. To keep microphone audio on your device, choose **Whisper Tiny** under **Settings → Hosts → your host → Voice & Speech → Speech-to-Text**. **Parakeet (automatic)** restores the host preference.

Tap the **waveform** for hands-free **Voice Mode**. ACE sends your words when you pause. The agent can answer aloud as soon as the first sentence is ready. For longer work it can tell you what it plans to do, then pass the original request to a worker. You can keep talking or ask for a progress update while the worker runs. Its detailed output stays in the chat. Use **Listen** to hear a saved reply.

While ACE is **Listening**, say **“Goodbye”**, **“Bye”**, **“See you later”** or **“End voice mode”** on its own to exit. ACE closes the microphone without sending a message. Your draft and any running tasks stay in place. You can still ask a question like “How do you say goodbye in Spanish?”

**Mute** stops the microphone and discards the unfinished phrase. It stays muted between replies until you tap **Unmute** or exit Voice Mode. Muting leaves speech and submitted work running. **Pause** and **Resume** control playback. If you unmute during playback, the mic waits until the reply ends.

Conversational turns use up to 8 KiB of recent history. When the selected provider or custom launcher supports low reasoning effort, ACE can step a higher thinking level down to low for this short turn (verified per model for Codex and negotiated live for Antigravity ACP) while keeping lower settings unchanged. Your configured model and permissions stay in effect. Workers and ordinary dictation keep their usual settings. If the configured speech server stalls and device speech is available, Voice Mode switches to it after about a second.

In both modes the mic ring responds to your volume when audio levels are available. ACE marks messages containing speech as **Dictated** and asks the agent to consider misheard words and clarify consequential ambiguities. The Prism runs ACE commands.

Desktop Enter sends and Shift+Enter adds a line. Touch keyboards use the send button. Ordinary chat turns receive up to 12 completed exchanges within 32 KiB. Switching providers shares that context with the new provider. Full transcripts stay in SQLite. Unsent drafts stay on the client.

**Swarm** is opt-in, independent of approval mode, and stored with the context or profile. Copilot uses [Fleet](https://docs.github.com/en/copilot/how-tos/copilot-cli/use-copilot-cli/speed-up-task-completion). ACE can request parallel work from [Codex](https://developers.openai.com/codex/subagents/), [Claude Code](https://code.claude.com/docs/en/sub-agents), [OpenCode](https://opencode.ai/docs/agents/), Grok and [Hermes](https://hermesagent.com/docs/user-guide/features/delegation). The provider decides whether to delegate. Custom providers can supply native Swarm switches.

## Agent commands

`ace tools` lists the commands available to agents as JSON, with usage and a read-only flag. ACE chat agents can call `"$ACE_CLI" tools` to discover them. Run any command with `--help` for flags. The [agent guide](../skills/ace-controller/SKILL.md#agent-tools) covers host inspection, live activity, workspaces, contexts, schedules, loop runs, workspace memory and voice settings. Start with `ace inspect` and `ace activity`. The latter omits transcripts and command output.

Fresh installations prefer the British English female voice Emma (`bf_emma`) on local Kokoro. Without a speech server, ACE prefers an installed English female voice where the device identifies one. Saved voice choices take precedence. Use `ace voice show` to check the host’s selection.

The [ACE skill](../skills/ace-controller/SKILL.md) ships inside the executable. Print it with `ace skill` or install it into a directory your agent reads. The installer preserves local changes. The following commands use the local daemon.

```sh
ace skill --install "$HOME/.agents/skills"
ace workspace list
ace workspace create "$PWD" --name "My app"
ace context list --workspace scratch
ace thread create --workspace scratch --title "Release ideas" --provider codex
```

Use `ace context tasks "$id"` to list goals, task IDs and latest pass IDs. Supply `--before` with the returned cursor for older tasks. Use `ace context messages "$id" --task "$task_id"` for one task’s transcript. Both commands are read-only.

`ace thread` and `ace context` are equivalent. Creating a context costs no model call. Use `ace context send ID --wait` with stdin to request work. Inspect `ace context messages ID` to read replies. Pass `--task TASK_ID` to follow up, `--new-task` for independent work, or `--dictated` for speech input. With a one-shot provider, use `--task TASK_ID --queue-after-message-id ACTIVE_ID` to wait for that exact pass to finish. Withdraw the returned update with `ace context stop ID --message-id UPDATE_ID --queued-only` while it is queued. Use `--task TASK_ID --replace-message-id ACTIVE_ID` to confirm an immediate restart instead. Choose a message ID from `active_messages` and use `ace context stop ID --message-id MESSAGE_ID --active-only` to stop only that pass. JSON output keeps IDs and settings usable by scripts. Use `ACE_URL` to select a local host on a different port. Chat processes receive `ACE_CLI`, `ACE_URL` and `ACE_CONTEXT_ID`. Only subagents receive `ACE_TASK_ID`. With `--wait`, the host signals completion when all workers on the request and their optional checks finish. The CLI renews the wait every 20 seconds for longer turns. Older hosts still use polling. Use `--timeout SECONDS` to stop waiting and leave the work running. A `--wait` response includes `task_id` for a single worker or `task_ids` for a split request. Split replies share the original `request_id` and carry their own `task_scope` and `task_id`. Their CLI and sandbox policies still apply.

Register trusted host executables with `ace provider validate ID --file DEFINITION.json` followed by `ace provider add ID --file DEFINITION.json`. The definition is one JSON object. See [setup examples](../deploy/START.md#custom-providers-and-swarm) and the [skill](../skills/ace-controller/SKILL.md#register-a-provider-on-the-host). The CLI updates the file atomically and triggers a rescan. Keep command definitions private and use each CLI's own credential store. Select the result with `--provider '@ID'`.

## Direct connections

For Android away from home, click **Set up phone** or open [guided phone setup](http://127.0.0.1:7070/?setup=phone) on the computer. Follow Address, Firewall, Pair and Test. The host shows platform-specific instructions and distinguishes a live public connection from a private session. The Android app opens one certificate-pinned TLS connection directly to the computer. Pairing also works across networks. No relay, VPN, shared account or public HTTP endpoint is needed. The daemon needs a reachable public address. Use automatic router mapping, a forwarded TCP port with stable DNS or global IPv6. See [setup, firewall and carrier NAT limits](../deploy/START.md#connect-from-mobile-data-or-another-network). Keep HTTP port 7070 private.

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
