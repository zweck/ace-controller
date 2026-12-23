# Browser Handoff prototype

This Linux demo lets one designated, paired local viewer take control of an offline practice tab while a scripted ACE task waits. **Use only the practice code 2468.** It cannot open real websites, attach to your daily browser or take control from a remote phone.

## Try it locally

Use a non-root Linux account with unprivileged user namespaces, [Bubblewrap](https://manpages.debian.org/testing/bubblewrap/bwrap.1.en.html) at `/usr/bin/bwrap` with `--disable-userns` support, sandboxed Brave and Chromium at `/usr/bin/brave` and `/usr/bin/chromium`, Node at `/usr/bin/node`, Playwright available to Node, OpenSSL and Rust. Run from the repository root.

```sh
cargo build --bin ace
node tests/browser-handoff.cjs --demo
```

Add `--chromium` for a Chromium practice tab. The viewer uses a disposable Chromium context. Set `ACE_TEST_BIN` to select another compatible local build. The demo creates its own temporary workspace, database, TLS certificate pinned in the viewer and new pairing. It restarts only that disposable daemon to designate the viewer.

1. Choose **Take control** on the paused task.
2. Tap the code field, type **2468** and choose **Sign in**.
3. Choose **Return to agent**. The scripted worker completes a fixed action in the same tab.
4. Close the demo window to stop the temporary host.

**Cancel** ends the handoff. **Stop** in Tasks stops the entire task. Changing the task, revoking the pairing, losing the viewer or reaching the deadline also ends access. Neither a generic approval nor Assumed Intent can return the tab.

## How access is granted

- The feature is off by default. The test harness pairs on loopback HTTPS first. It starts the temporary daemon with `ACE_BROWSER_HANDOFF=1` and `ACE_BROWSER_VIEWER` set to that pairing's device UUID. Missing, unknown and non-HTTPS pairings prevent startup in this mode. Revoke the device to cut off access. Selecting a new pairing requires a new start.
- The host launcher has `"browser_sandbox": true` and a single absolute custom worker executable. ACE rejects extra arguments, environment overrides and ordinary unsandboxed execution of that launcher. It needs a delegated task with an authorized viewer. If isolation fails, the handoff fails.
- The daemon gives that worker an anonymous bidirectional socket as standard input. The CLI inherits it. ACE binds the channel to the running chat, task and message before starting the process. No HTTP route starts or finishes a handoff. Knowing a task ID or copying a notification grants no control.
- Claiming requires the designated pairing cookie, the expected HTTPS origin and a loopback connection. One WebSocket can consume the claim. ACE launches the practice browser only after a successful claim. The daemon watches for device revocation during the request and the follow-up.
- ACE issues a fresh confirmation value on that socket only after the practice page reports success. The viewer sends it back on an explicit **Return to agent** click. The host checks the page again. The worker receives only a fixed outcome, with no confirmation value, keystrokes, images or raw CDP access.

## Worker interface

The worker inherits standard input when it invokes the CLI. It must leave that channel available for browser commands. The reason appears in the chat, so keep it free of personal data.

```sh
"$ACE_CLI" browser handoff --browser brave --reason "Sign in to the practice account"
```

The CLI waits with the agent's idle watchdog suspended for at most five minutes. Continue only for `{"action":"returned","simulated_sign_in":true}`. The same worker can then run one fixed action within 30 seconds.

```sh
"$ACE_CLI" browser finish-demo
```

The host closes the tab when the follow-up finishes, the channel closes or the deadline expires. Each worker channel accepts one handoff. Starting a new handoff requires a new worker pass.

## Security boundary and remaining limits

The worker and browser run in separate Bubblewrap sandboxes with private process trees, network namespaces, temporary homes and filesystems. They see read-only system software. The worker gets the CLI and practice executable, with no mount of the host's home, ACE database, workspace or browser profile. The browser keeps Chromium's own sandbox and communicates with ACE over a private debugging pipe. The embedded page is offline. Neither client can select a URL, arbitrary command, script, profile or CDP endpoint.

The viewer pulls JPEG frames on a dedicated secure WebSocket. The host limits inbound messages to 512 bytes and 120 per second, JPEGs to 128 KiB, and captures to one per 160 ms or 500 ms in Low data mode. Unchanged frames normally get a short acknowledgement. The viewer masks practice digits, blocks pasted input, clears the canvas when hidden and requests a fresh frame on return. An idle socket expires after 30 seconds.

**Trust the host and designated viewer.** The worker still sees its ordinary ACE prompt and can write task output. The isolation applies to this special launcher only. Other local programs and unrestricted agents running as the desktop user may have access to the host, display or pairing data. A compromised viewer could send its own socket messages. A click check cannot prove human presence to the server. Pairing still grants the usual ACE client privileges. Keep real credentials out of the demo. Real sign-ins would require an independently protected browser service and a policy limiting what an agent can do with an authenticated session.

## Verification

Run `node tests/browser-handoff.cjs` for paired-client tests, `cargo test -p ace-daemon isolated_demo_tabs -- --ignored` for the private CDP pipe in both browsers, and `cargo test --workspace` for ordinary regressions. The integration suite uses disposable local data and checks the sandbox processes, viewer restrictions, explicit handback, redaction, background clearing, revocation, expiry and shutdown.
