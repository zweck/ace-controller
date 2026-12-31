# Developing ACE

[Build from source](#build-from-source) · [Android](#android) · [Packaging and releases](releases.md) · [Test suites](#chat-verification)

## Build from source

Install a current stable Rust toolchain and a C compiler. Install and sign in to at least one supported CLI. ACE detects Codex, Claude Code, OpenCode, Gemini CLI, Aider, Hermes, Pi, Grok, Antigravity, GitHub Copilot and Muse Code. You can also register a local provider.

```sh
cargo build --locked --profile release-min --bin ace
./target/release-min/ace daemon
```

Open [localhost](http://127.0.0.1:7070/). The daemon defaults to the current directory and listens only on loopback. Use `--workspace PATH` to select a project or `--address PRIVATE_IP` to additionally listen on a trusted interface. Linux users can run `./deploy/install.sh --workspace "$PWD"` to build, install and start a user service. See [setup and network precautions](../deploy/START.md) before pairing. On macOS run `./deploy/Start-ACE.command` to start the host and open setup. `deploy/package.sh` builds a native Linux or macOS archive in `target/dist` with the APK if available. Build on the target OS and architecture.

On Unix, ACE creates a private data directory and restricts the SQLite chat files to their owner. Use a dedicated folder for `ACE_HOME`. The [storage and upgrade notes](../deploy/START.md#local-chat-storage) cover existing directories and Linux service settings. Use a trusted computer because the dashboard accepts local connections without a login.

## Android

For signed distribution builds and Mac app packaging, see [Releases](releases.md). These local commands use a development key.

Run `android/build-apk.sh` with Android SDK 35, build-tools 35.0.0, JDK 17 or newer and zip. The signing key stays under `~/.local/share/ace-controller` by default. Keep it for upgrades. Install `android/ace-controller.apk`, then paste a single-use link from the current computer’s settings. The APK bundles the full direct interface. Private HTTP sessions load their interface from the daemon. Rebuild the APK and Rust binary after changing web assets.

## Architecture

- **`ace-protocol`**: Compact shared wire types for agents, perpetual loops, hardware profiles, voice states, and real-time 16-band prism spectrum frames.
- **`ace-core`**: Cross-platform hardware prober (`CUDA` / `Metal` / `Vulkan` / `CPU` + adaptive memory tier), byte-budgeted bounded ring buffers (`BoundedRing`), low-RSS SQLite WAL persistence, live `/proc/self/statm` RSS telemetry, and LAN/Tailscale QR pairing.
- **`ace-voice`**: Zero-allocation 16-band Goertzel DSP + adaptive Voice Activity Detector (VAD), 24kHz WAV encoder, automatic idle ML weight eviction, and pluggable **Qwen3-TTS** / **Kokoro** / **OpenAI-compatible** speech synthesis.
- **`ace-agents`**: Auto-discovers installed coding CLIs (`claude`, `codex`, `opencode`, `gemini`, `aider`), isolates runs in dedicated `git worktree`s, and fronts everything with an instant **Voice Conductor**.
- **`ace-loops`**: Opinionated **Perpetual Loop & Methodology Engine** implementing Ralph fresh-context loops, deterministic verification gates, adversarial review passes, context hygiene handoffs, circuit breakers, and compounding repository memory (`.ace/MEMORY.md` + SQLite).
- **`ace-daemon` & `ace-cli`** ship as a single Rust binary embedding the mobile-first **Prism PWA** (`rust-embed`). The host package includes a separate Parakeet worker that uses its bundled Node.js runtime only while active.

## Host speech recognition

Standard host packages include the English [Parakeet TDT 0.6B v2](https://huggingface.co/nvidia/parakeet-tdt-0.6b-v2) model from NVIDIA, exported to int8 ONNX by sherpa-onnx, plus Node.js and the CPU runtime. [Dictation](guide.md#voice-and-dictation) works without installing another app or choosing an engine. The model card and third-party notices ship in `ace-speech`.

[The packaging script](../deploy/bundle-speech.sh) fetches SHA-256 pinned files at build time. The host does no runtime downloads. Linux finds `ace-speech` beside the extracted executable or in `~/.local/lib/ace-controller/` after service installation. The Mac app contains it in `Contents/Resources`. The Linux source installer builds the same bundle. Bare Cargo builds omit the downloads. For a standalone development build, run `deploy/bundle-speech.sh target/release-min/ace-speech` once beside the binary. Without a bundle ACE can reuse the Linux Paseo model and runtime if already installed.

For development, `ACE_PARAKEET_MODEL_DIR` and `ACE_SHERPA_ONNX_DIR` override the absolute model and sherpa-onnx-node package paths. Keep external encoder weights beside the graph. `ACE_NO_VOICE_DISCOVERY=1` disables automatic lookup. Explicit model and runtime paths still work with Node.js on the daemon’s `PATH`.

The client checks `GET /api/voice/transcribe` during capture before sending audio. Only a non-silent `POST` loads weights. Each request carries at most 12 seconds of base64 little-endian mono 16 kHz PCM16 in `pcm16`. Clients split longer turns near a quiet point. A single worker handles requests in order and exits after the host's voice idle timeout.

## Hardware Feature Flags (`ace-voice`)

```bash
cargo build --release --features ace-voice/cuda,ace-voice/qwen-tts   # NVIDIA GPUs
cargo build --release --features ace-voice/metal,ace-voice/qwen-tts  # Apple Silicon
cargo build --release --features ace-voice/vulkan                    # AMD / Intel / Cross-vendor GPUs
cargo build --release                                                # Universal lean build (CPU + remote/local TTS bridge)
```

## Local prototypes

- [Browser Handoff](browser-handoff.md) lets a designated local viewer take over an isolated Brave or Chromium tab, complete a simulated sign-in and return control to a waiting task. This Linux demo is off by default. Use only the practice code and keep real credentials out of the demo.
- Open [the Tasks design study](context-prototype/index.html) from a local checkout to try the phone, unfolded and desktop layouts with sample conversations. Run `node docs/context-prototype/verify.cjs` to check the offline interactions.

## Chat verification

Run the commands from the repository root. For the local browser suites, install Chromium and make Playwright available to Node. Build a test host and point the suites at it with the following commands.

```sh
cargo build --locked --bin ace
export ACE_TEST_BIN="$PWD/target/debug/ace"
```

- `cargo test --workspace --locked` runs the Rust tests.
- `node tests/practice.cjs` checks the Linux practice launcher after packaging. Set `ACE_PRACTICE_BIN` to the extracted executable and `CHROMIUM` to a native Chromium-family executable. It checks launch, chat, reload, access controls and cleanup.
- `python3 tests/storage.py` checks duplicate launches during a reply, storage preflight, Unix permissions, unsafe links and chat recovery. It also forces a final write to roll back while a second worker runs. ACE keeps the first worker's outcome in memory and retries the write every two seconds. If the host exits before saving, startup recovery marks the unsaved pass interrupted. Set `ACE_TEST_BEFORE_BIN` to run the live reply and recovery checks against an older host. The default run simulates an older host by moving its lock file in a disposable directory.
- `python3 tests/release_installer.py` tests the release bootstrap with mock downloads, both host architectures, damaged files and simulated Mac upgrades.
- `python3 tests/installer.py` tests Linux service upgrades and rollback in a disposable home with simulated systemd and socket ownership. It covers failed state queries, a different host listening on the target port and a process change during the health check.
- `node tests/tasks.cjs`, `node tests/orchestrator.cjs` and `node tests/subagent-approvals.cjs` exercise task navigation, consultation, approvals and resuming work.
- `node tests/context-archive.cjs` checks archival and restoration. `node tests/chat-stream.cjs` checks live updates and draft handling.
- `node tests/navigation-cache.cjs` checks cached navigation and recovery over HTTP and WebRTC. The WebRTC checks need a network interface in addition to loopback.
- `node tests/terminal-scroll.cjs` checks scrollback, touch gestures, keyboard paging and live output.
- `node tests/browser-handoff.cjs` checks the isolated practice session, explicit handback, revocation and shutdown. See the [Linux demo prerequisites](browser-handoff.md#try-it-locally).
- `node tests/pwa.cjs` uses temporary loopback HTTPS, OpenSSL and Playwright Chromium to check pairing, Home Screen startup, updates, offline recovery and revocation. Optional `zbarimg` decodes the rendered QR. Set `ACE_TEST_BIN` to select the host binary. Set `ACE_TEST_BEFORE_BIN` to an earlier PWA build to test an upgrade between two releases.
- `node tests/sidebar-status.cjs` checks sidebar indicators, manual and automatic reads, cross-device updates and persistence after restart. Set `ACE_TEST_PEER=1` for WebRTC.
- `node tests/stats.cjs` checks usage ranges, provider selection, token reporting, phone and desktop layouts, keyboard navigation and draft preservation using a temporary host and Python 3 fixtures. Set `ACE_TEST_PEER=1` for WebRTC.
- `node tests/needs-input.cjs` checks the needs-input locator banner, cross-pagination jump, superseded badges, inline and Context details dismissal, cross-device sync and approval replay rejection.
- `tests/direct.sh` places the native Java transport and a real daemon in separate, isolated Linux network namespaces. It exercises the packaged UI, an emulated NAT-PMP gateway with TCP forwarding, lease renewal and removal, reconnects, denial and revocation. Build the APK and `cargo build --bin ace` first. Requires user namespaces, iproute2, nftables, curl, Java 17, unzip, Python, Chromium and Playwright on `NODE_PATH`.
- `node tests/markdown-links.cjs` checks message-scoped `sandbox:/mnt/data/` links, the 8 MiB HTML preview limit, script isolation, stopping and source switching, large media, streamed downloads, cancellation and changes during a transfer. Set `ACE_TEST_PEER=1` for WebRTC. The Direct suite also checks the packaged HTML viewer in a separate browser page and Android file staging with a 24 MiB Java heap.
- `node tests/permission-picker.cjs` covers the phone controls for all 11 providers, saved modes, cancellation and custom launchers with simulated providers.
- `node tests/assumed-intent.cjs` uses Chromium and a fixture agent to check repeated choices, overrides, one-time approvals across devices, stale replies and timed continuations across a host restart. Set `ACE_MESH_IP` to an isolated private interface for pairing and `ACE_TEST_PEER=1` for WebRTC.
- `python3 tests/modes.py` verifies provider modes, ACP grants and denials, schedules, loop restart and disabled providers on an isolated host.
- `python3 tests/control.py` tests the installed CLI and skill with isolated data and fixture agents. Set `ACE_TEST_BIN` to select a binary.
- `node tests/desktop-refresh.cjs` checks desktop updates and reconnects with a real service worker, draft, attachment, running terminal and fixture task. Set `ACE_TEST_BIN` to the build under test and optionally `ACE_TEST_BEFORE_BIN` to a refresh-capable build with different web assets.
- `node tests/hosts.cjs` checks on-demand resource monitoring, the nested host menu, saved shortcuts and draft isolation with two temporary loopback hosts. Set `ACE_TEST_BIN` to choose the build and `ACE_TEST_PEER=1` to check the monitor over WebRTC.
- `node tests/whisper-stt.cjs` exercises bundled recognition, host dictation, the Android bridge, long recordings and fallback. Set `ACE_WHISPER_TEST_WAV` to the whisper.cpp `samples/jfk.wav` file. The test uses a fixture host recognizer unless `ACE_PARAKEET_MODEL_DIR` points to real weights. Set `ACE_TEST_BUNDLED_STT=1` and `ACE_TEST_BIN` to test a packaged host with no overrides. Use `ACE_TEST_PEER=1` for WebRTC.
- `node tests/voice-chat.cjs` checks the first spoken sentence, background handoff and status questions, microphone mute, late capture callbacks, speech fallback, ordinary dictation and provider-agnostic low-effort step-down across local fixture providers (Claude Code, Antigravity ACP, Codex, OpenCode, Copilot, Gemini CLI and custom launchers). Set `ACE_TEST_PEER=1` for WebRTC.
- `node tests/chat-smoke.cjs` uses Playwright, Chromium and fixture CLIs with a temporary Git repository.
  Set `ACE_TEST_PEER=1` to exercise the WebRTC data channel, assert no chat traffic travels on HTTP or WebSocket, and test blocked UDP. Set `ACE_MESH_IP` to an assigned private address to include remote pairing and revocation checks.
- `python3 tests/agent-memory.py` checks per-worker limits, memory accounting, cancellation, low-memory queuing, recovery and loop pauses on a disposable Linux host. It needs cgroup v2, a delegated systemd user session and Python 3. The fixture allocates at most 96 MiB per worker and simulates low memory inside a separate 256 MiB scope. Run `ACE_TEST_MEMORY=1 node tests/tasks.cjs` to require live RAM readings in the browser tests.
- `python3 tests/chat-memory.py` checks release daemon RSS over 1,280 simulated turns. This measures the
  Rust service separately from CLI subprocesses. Set `ACE_TEST_BIN` for either test to use another build.
- `node tests/live-handoff.mjs` is an opt-in live test using real CLI accounts. It expects an isolated
  daemon at `http://127.0.0.1:17071` with a workspace containing `marker.txt` whose contents are `jade-73`.
  It sends the test prompts through Codex, Claude Code and OpenCode, and reports unavailable logins.

## Earlier interface screenshots

[Contexts](screenshots/contexts.png) · [Composer](screenshots/controls.png) · [Profiles](screenshots/review-v3.png) · [Direct chat](screenshots/desktop-v3.png) · [Phone](screenshots/phone-v3.png) · [Launcher mask preview](screenshots/icon-v3.png)
