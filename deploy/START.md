# Start ACE

ACE is an Agent Control Environment that runs on the computer holding your projects. Connect from your browser or the Android app. You do not need an ACE account, a gateway or a separate web server.

**Safety note:** Built-in agents default to **Don’t ask** and can run commands as you and edit files outside your project. Use a trusted single-user computer and review agent permissions before your first task.

## Start on Linux or macOS

Install and sign in to at least one coding CLI first. Try it in a terminal on the computer. Keep the computer awake while using the phone.

**Linux** — The x86-64 and ARM64 release bundles target glibc 2.39 or newer. For older distributions, build from the source checkout with Rust stable and a C compiler. The release installer starts the systemd user service from your chosen project folder. For manual setup, extract the archive and follow the foreground or login service instructions below.

**macOS** — Choose the Apple silicon (`arm64`) or Intel (`x86_64`) bundle for macOS 13 or later. The release installer places **ACE.app** in `~/Applications`. You can also copy it there from an extracted bundle. Open it in Finder to start the host and open your dashboard. Use the **ACE** menu bar item to reopen the dashboard or quit the host. Finish tasks and quit before updating. These builds are ad hoc signed without Apple notarisation. If macOS blocks launch, verify the source or build locally. Keep Gatekeeper enabled.

The app checks standard Homebrew, `~/.local/bin` and Cargo paths. If a coding CLI is available only in your terminal, run `./Start-ACE.command` from the extracted bundle or `./deploy/Start-ACE.command` from a source checkout with Rust stable and the Xcode command line tools. This opens phone setup in your browser. Keep Terminal open while connected. Use only one host instance at a time.

## Start a local chat

If the app or login service is running, go straight to the dashboard. For a foreground session, run this from the extracted directory and replace the example path with your project folder.

```sh
./ace daemon --workspace "$HOME/projects"
```

Open [ACE on this computer](http://127.0.0.1:7070/). Use **Workspaces → +** to choose a more specific folder before sending a message. The folder you choose is the agent's working directory. A worktree keeps edits separate from your original checkout. It starts from Git HEAD and needs at least one commit.

On mobile, swipe right across a chat to open the sidebar and left to close it. Select a workspace to see its **Contexts**. Tap the selected workspace again to collapse or expand its list. ACE remembers this choice on your device. Each context has an independent history and draft. Select **+** beside **Scratch** for a quick chat. Scratch is always available. Files persist in `~/.ace/scratch` or `$ACE_HOME/scratch`. All contexts in one workspace share files.

Choose a provider, model and thinking level below the draft. To use ChatGPT, sign in with [Codex](https://developers.openai.com/codex/auth/). Gemini manages thinking in its own model settings. For OpenCode, choose a provider/model before selecting a thinking variant.

Under **Permissions**, **Don’t ask** is the default for new chats, fresh schedules and standalone loops on built-in providers. It requests full access and may allow commands and file changes outside the workspace. Switch to **Ask** for the provider’s review rules (background agents may block actions when they cannot prompt) or **Advanced** for other settings such as Plan, Read only or Codex’s sandboxed **Workspace only**. Pi has no Ask mode; use Advanced to restrict its tools. Existing saved settings stay unchanged until you select a different option.

Use the sliders to save profiles or make one the default. An active response finishes with its original settings. Your next message uses the new selection and includes recent history from the same context.

In Antigravity, choose a model and its **Thinking** level separately. ACE selects the corresponding model ID.

**Auto (sandboxed)** keeps existing saved restrictions. **Native Auto** requests the provider’s Auto mode where available. **Don’t ask** (`full-access`) is the default for built-in Antigravity and lets ACE select **Allow once** on eligible file and command requests, including outside the workspace. Host rules still apply. Switching models, providers or modes applies to the next turn while active turns and subagents keep the settings they started with.

Subagents and loops keep the settings they start with. To change an existing loop’s mode, start a new run with the desired settings. Fresh schedules and standalone loops have their own mode picker. Attached schedules pause if the original chat settings change.

Switch to the **Schedules** tab in the left sidebar and use **Scheduled → +** to send a prompt later in the current chat or a new context. Use a delay, a local date and time, or a five-field cron expression. For example, `0 9 * * 1-5` runs on weekdays at 09:00 in the selected time zone, which defaults to the computer’s zone. The host must be running. Missed occurrences catch up once. Tap a row for results or **…** to edit, pause or delete its schedule. Deleting keeps the conversation. Each run can incur provider costs. Agents can also use `ace schedule`.

When a chat shows the amber **Needs input** icon, open the chat to use the **Needs input** / **Approval needed** banner above the composer to **Show** or step through open prompts (including older ones across earlier pages), or approve live and paused subagent requests directly in the main chat or inside **Tasks**. Tap **Dismiss** on the banner, card, or in **Context details** (`…` beside the context) to clear superseded prompts without replying. Use **Archive context** in **Context details** to hide an idle context across devices while keeping its full history; open **Archived contexts** in the sidebar to read or **Restore** it.

ACE follows your device’s light or dark appearance. The top gear opens **Settings & Ops**. In an idle chat with no pending decision, ACE can send a single job such as “Implement and test offline search” straight to one subagent. For other automatic requests, your model estimates how long the work will take, including verification. It handles work expected to take about 90 seconds or less in chat, including quick commands. It delegates longer requests, including research questions, before starting work. One message can start up to four subagents when the work is independent. Tap each **Sent to subagent** row to see its progress. ACE can also route a follow-up to a matching live task.

Independent requests start immediately. The chip in the top bar lists running subagents. Tap it to view a request, **Adjust**, **Stop**, or **Start a separate task**. Use **Follow up** under an earlier answer to continue that task. Built-in Codex in **Workspace only**, **Don’t ask** or **Auto-review** accepts live corrections. For other modes and providers ACE asks before restarting a running task. Concurrent tasks share the workspace, so use separate worktrees for overlapping edits.

Tap the microphone to dictate in English. ACE includes Parakeet and transcribes on your computer automatically over Direct, HTTPS and localhost. Android and supported browsers fall back to Whisper on the device if the host is unavailable. To keep audio on this device, choose **Whisper Tiny** under **Hosts → current host → Voice & Speech**. ACE respects saved choices.

Mic dictation keeps your line breaks. Tap the mic again to review, or tap Send to finish and send. ACE tells the agent when a message contains speech so it can account for possible transcription errors. Voice Mode still sends automatically when you pause.

New installations prefer **Emma** (`bf_emma`), a British English female voice, when a local Kokoro server is available on port 8880. Otherwise ACE requests an English female voice from the device where available. Installed voices vary. Select **Hosts → current host → Voice & Speech** to detect local servers, choose Qwen3-TTS or save another speaker. Saved choices take precedence.

Under **Model settings → Assumed intent**, choose a timeout or **Off**. Agents use your requests and choices in this chat to recommend a next step. When enabled, ACE automatically starts the countdown for recommended choices—including **Approval required** cards with a single recommendation—and proceeds after the timeout unless you tap an option immediately, reply, snooze or cancel. Tapping an option on an approval card always runs immediately. Turning Assumed intent **Off** (or asking without a recommendation) waits for an explicit reply. Upgrading the host removes previously saved ACE update permissions and keeps your timeouts.

**Auto-check** defaults to on. Each successful subagent response can trigger one extra invocation with the same settings. It can finish incomplete work and then summarizes the outcome. It can use tools and incur additional provider charges. Turn it off under the draft to skip this follow-up. Direct replies and stopped or failed runs skip the check.

In **Hosts → current host → Agent providers**, turn providers on or off for chat and use **Scan for CLIs** after installing one. Detection checks executable availability. Sign in and select a supported model using the CLI if you see an account or model error. Sign-in and model costs depend on the provider.

## Give agents the ACE skill

From the bundle, run `./ace skill` to read the instructions. Install into your agent's skills directory and refresh the agent session. The installer leaves a differing local skill intact. Make sure the agent can run `ace` by putting the binary on its PATH or specifying `ACE_CLI`. Local daemon access is required for workspace and thread commands.

```sh
./ace skill --install "$HOME/.agents/skills"
./ace tools
./ace inspect
./ace activity
./ace workspace list
./ace thread create --workspace scratch --title "Ideas"
./ace context list --workspace scratch
```

Use `./ace workspace create "$PWD"` to register a folder. Use the numeric ID from the result with `./ace context create --workspace ID`. This creates an empty thread. Sending a task is a separate action. Use `./ace context --help` to review message, settings and stop commands.

## Connect from mobile data or another network

Install `ace-controller.apk` from the matching [ACE release](https://github.com/zweck/ace-controller/releases) on Android 8 or newer. The pipeline publishes the APK as a separate asset. Keep the computer running. Both devices can start on different networks. They need no ACE account, VPN, signaling service or relay.

On a new phone, **Set up a P2P connection** opens automatically on the pairing screen. On the computer, click **Set up phone** or open [guided phone setup](http://127.0.0.1:7070/?setup=phone). The setup runs on the host. It never needs your administrator password in a browser.

1. **Address.** On a network you control, select **Enable direct access**. ACE opens a separate TLS listener on TCP 7443. It looks for a public address or requests a temporary mapping via NAT-PMP, PCP or UPnP. If mapping fails, turn access off and expand **Use a public hostname or IP**. Enter the external address and port. For example, `home.example.org:443` needs a router rule forwarding TCP 443 to the computer’s port 7443. For routed IPv6 use your own address in brackets, such as `[2001:db8::10]:7443`, and allow inbound traffic on the router. An address alone does not prove connectivity.
2. **Firewall.** Keep the firewall on. Allow only the encrypted listener. On Linux, review the interface, destination and local port before copying the UFW or firewalld commands into Terminal. Only add a rule if needed. For firewalld select the trusted zone for that interface. On macOS, choose **Allow** if the system asks about incoming connections. Otherwise open **System Settings → Network → Firewall → Options**. Add ACE using the executable path shown in setup and allow incoming connections. Complete any administrator prompt on the computer. Refer to the [Apple firewall guide](https://support.apple.com/guide/mac-help/block-connections-to-your-mac-with-a-firewall-mh34041/mac), [Ubuntu UFW guide](https://documentation.ubuntu.com/server/how-to/security/firewalls/) and [firewalld commands](https://firewalld.org/documentation/man-pages/firewall-cmd.html) if needed.
3. **Pair.** Choose **Continue to pairing → Create internet link**. Scan the QR on your phone or paste the whole `ace://direct?…` link in the Android app. Tap **Connect**. If already connected, choose **Settings → Hosts → Add host**. To return, tap a saved computer and choose **Switch host**. The link works once and expires after 15 minutes. Anyone with the link could pair and run commands as you. Transfer it privately.
4. **Test.** Keep ACE running. Switch off Wi-Fi and any VPN or Meshnet on your phone. Reopen ACE and send a message. **Private · TLS** means the private fallback is in use. **P2P · TLS** indicates the advertised address. The computer shows whether a live authenticated peer has a public or private source address. A reply on cellular with Wi-Fi and VPN off is the end-to-end check.

The app carries its own interface and checks the host certificate fingerprint in the invitation before sending credentials. Messages, events, and controls share one direct TLS connection. The phone keeps its credential in private app storage. A lost connection triggers retries and keeps your draft. A rejected credential or changed host identity requires attention. Revoke a device under **Hosts → current host → Paired devices** on the computer. **Turn off** closes internet connections and the listener. It keeps the device list. Manually configured port forwards and firewall rules are yours to remove.

**When you return to ACE** the app checks the connection and retries automatically after sleep or a network change. You can keep editing your draft while it reconnects. If you lost the connection while sending, check the context history before sending again. ACE never resends a message on its own. A changed computer identity or revoked pairing needs your attention.

**If a connection fails** check that the host is awake, the address still matches, and the port is reachable from the other network. An automatic mapping cannot guarantee external access. Carrier-grade NAT, double NAT and restrictive firewalls can prevent it. A reachable public IPv4 address with a mapped port or usable global IPv6 is required. For changing addresses, use a stable DNS name with a fixed forwarded port. If the public address or mapped port in a numeric link changes, create a new link. There is no relay fallback. A cloud-backed CLI still contacts its model provider.

**Keep HTTP port 7070 private.** Never forward it to the public internet or proxy the trusted loopback listener. Only the dedicated TLS port handles internet connections.

### Command line

The Host setting survives restarts in `$ACE_HOME/internet-endpoint`. The host key in `$ACE_HOME/internet-identity.json` is private. The default directory is `~/.ace`. Keep it safe across upgrades. A launch setting overrides the saved endpoint and is managed from the command line for that session.

```sh
./ace daemon --workspace "$HOME/projects" --internet auto
# In another terminal, after the router reports an address
./ace pair --internet
```

For a fixed address use `--internet home.example.org:7443`. Set a different local port with `--internet-bind "[::]:7443"` and adjust the port number. Start a single host instance. For the login service below, choose **Set up phone** after installation.

## Optional private network and browser pairing

By default ACE listens on localhost. Stop the foreground instance with Ctrl+C before changing how you run it. Find your computer's private LAN or VPN address with `ip -br addr`. Replace the sample address and folder below.

```sh
./ace daemon --workspace "$HOME/projects" --address 192.168.1.20
```

Open ACE on the computer and choose **Hosts → current host → Create pairing link**. Scan the QR with a phone browser, or install `ace-controller.apk` on Android 8 or newer and paste the full link into the connection screen. A link works once and expires after 15 minutes. If the app asks again, issue a fresh link. Revoke access under **Paired devices** on the computer.

A paired device can control agents, read files and run commands with the host user's permissions. Only pair your own trusted devices. Keep this mode on a trusted private network. Private browser pairing, signaling and host controls use HTTP. Do not expose the port on the public internet. Do not forward a reverse proxy to the trusted loopback listener.

### Choose a private connection

The two private connection modes connect directly to the selected ACE computer. **Standard** uses HTTP and WebSocket. For an encrypted WebRTC data channel, choose **Hosts → current host → Chat connection on this device → Peer to peer**. ACE reloads and the top bar shows **P2P** when connected. The host exchanges connection details and keeps the control socket open. Messages, replies, chat history, profiles and workspace actions use the data channel. ACE uses no external STUN or TURN service. Devices need a direct UDP route to the host's dynamically assigned port. If UDP is blocked, retry or explicitly select **Use standard**. Drafts stay on the device.

Your host needs to stay online. A cloud-backed CLI still calls its model service. To keep inference local, configure a local model in a compatible CLI on the computer.

## Local chat storage

ACE creates its data directory (`~/.ace` or `$ACE_HOME`) with mode `0700` on Unix. On startup it restricts the default directory and existing SQLite files before reading chats. The database, write-ahead log, shared memory and rollback journal use mode `0600`. Keep backups private too. These permissions cannot protect data from programs running as you or from clients of the live dashboard.

Only one host can use a data directory at a time. To run another instance, choose a separate `ACE_HOME` and port. ACE releases its lock automatically on exit, including after a crash. Leave `daemon.lock` in place. On Linux and macOS, ACE checks for older hosts using SQLite locks and open database files. Stop older hosts before switching versions, even if you are changing ports. If the database is busy, finish active work and close the older host or any SQLite viewer before retrying.

For a custom `ACE_HOME`, choose a dedicated directory you own. ACE leaves existing custom directory permissions alone. It warns if others have access and refuses a directory others can write to. Use a real directory and ordinary database files without symbolic or hard links. If startup reports unsafe storage, stop ACE and check the owner, links and permissions before retrying. Avoid changing permissions recursively or deleting any SQLite files.

## Optional Linux login service

Stop the foreground instance. From the extracted directory run the installer as your normal user. On a first install, omit `--address` to limit HTTP to localhost. Use an existing folder.

```sh
./install.sh --workspace "$HOME/projects" --address 192.168.1.20
```

The installer copies the executable into `~/.local/bin`, saves the workspace, port, optional network address and executable search path in `~/.config/ace-controller/config.env`, and starts the systemd user service.

The installer requires `ss` from iproute2. It checks storage with the proposed settings using `systemd-run --user` and asks systemd whether the service is running and enabled at login. It uses `/proc` to check for database users other than the service process reported by systemd. If a check fails or the service is changing state, the installer stops before replacing files. It checks again before restarting an active service and restores the files if a viewer has connected during installation. You can also run `./ace check-storage` from the bundle to check the current shell’s `ACE_HOME` without opening SQLite or changing files.

**Upgrading** restarts the service. Finish active turns and close SQLite viewers first, including read-only connections. Keep them closed until the upgrade finishes. If the installer reports that the database is in use, close the other process and rerun the installer.

A plain rerun keeps the file unchanged. With options, the installer saves `config.env.previous` beside it and changes only the requested settings. For example, `./install.sh --port 8080` keeps the workspace, network address, saved `PATH` and voice settings. Omitting `--address` keeps a saved address. Use `--local` to remove the extra HTTP address. Turn off Direct access separately in the host settings. The installer writes one assignment per line. If it detects a multiline setting in a hand-edited file, it stops before applying overrides. Review that file manually.

The startup check verifies that the same service process owns the localhost port before and after `ace status`. If installation or the startup check fails, the installer restores the previous executable, service definition and settings. It restarts and checks the old service if it was running. If recovery fails, keep the folders listed in the error and check the service status below. This rollback covers installation files only. Keep a separate backup of your data before upgrading.

```sh
systemctl --user status ace-controller.service
systemctl --user restart ace-controller.service
systemctl --user disable --now ace-controller.service
```

The last command disables the login service and leaves chats and files intact. ACE keeps its database and worktrees under `~/.ace` by default.

## Optional accounts

To add multiple identities for one provider, copy only the entries you want from `providers.example.json` into `~/.ace/providers.json`. Replace the example values with a configured absolute path or an existing Hermes profile. Run `./ace provider reload`. Each entry becomes a separate choice in the provider menu. The command is an argument list. ACE adds the agent's normal chat arguments and the prompt. Use the CLI's own login storage and keep credentials out of shared files. The browser receives the launcher's name and ID. It cannot supply a command line or environment in a chat request.

## Custom providers and Swarm

Register only trusted, non-interactive CLIs on the host. Every paired device can select an enabled provider. An agent with host access can use the ACE skill to register one for you. Each definition contains one fixed argument list. ACE appends selected settings and the full prompt as separate arguments. Custom CLIs must print reply text to stdout. A service that only speaks HTTP needs a local CLI adapter.

For example, with Ollama and the llama3.2 model already installed, save the following as `local-llama.json`.

```json
{"provider":"custom","label":"Local Llama","command":["ollama","run","llama3.2"]}
```

```sh
./ace provider validate local-llama --file local-llama.json
./ace provider add local-llama --file local-llama.json
./ace provider list
./ace context create --workspace scratch --provider '@local-llama'
```

The first command validates the definition and checks executable availability. Verify the CLI works in your host environment. Registration saves the definition to `$ACE_HOME/providers.json` and asks the local daemon to reload. Commands and environment variables stay on the host. The browser sees the label, ID, supported choices and availability. Use `./ace provider remove local-llama` to unregister it. Use `./ace skill` for the full list of configuration fields.

**Swarm** is off by default. Turn it on in the composer or pass `--swarm on` to context create or set. It also applies to the completion check. Parallel work can increase costs. The provider controls scheduling and tool access. ACE uses [Copilot Fleet](https://docs.github.com/en/copilot/how-tos/copilot-cli/use-copilot-cli/speed-up-task-completion) for Copilot. Codex, Claude Code, OpenCode, Grok and Hermes receive a request to use their subagent tools for independent tasks. Model and tool availability determine whether subagents run. Codex retains a local session when Swarm is selected. A custom provider can declare its native parallel arguments in `swarm_args`. Omit that field if unsupported.
