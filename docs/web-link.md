# ACE Web over WebRTC

The desktop sends its web interface on the same authenticated WebRTC
channel that handles chat. A shared HTTPS launcher supplies the initial
pairing screen, connection code and service worker. Both endpoints use
that origin for signalling. The user needs no personal domain, DNS entry,
certificate or VPN. The isolated build uses a trusted lab origin and a
disposable host. There is no public launcher in this package.

## Pair a browser

1. Join the phone and computer to the same local network with direct UDP
   access. On the computer open **Set up phone → ACE Web**. Check the shared
   address. **Signalling ready** means the launcher can reach ACE. The
   phone still needs a direct UDP path to this computer. Choose **Create QR code**.
2. Scan the code with the phone’s camera. Check the HTTPS origin before
   tapping **Pair device**. A code works once for up to five minutes.
   **Hide code** clears the screen. **Cancel code** invalidates the link,
   even when the signalling service is offline. **New QR code** replaces
   the previous link for this host and origin. Keep each link private.
   A paired browser can read files and run commands.
3. If Android or the browser asks about local network access, check the
   site and device first. Android’s app permission covers the whole browser.
   See [Connection help](#connection-help) if the connection stalls.
4. Wait for ACE to receive and verify the interface. Choose **Install ACE**
   when offered, use the browser’s **Add to Home screen** menu, or choose
   **Continue in browser**. If the installed app has isolated storage, stay
   on the same network and paste a fresh pairing link into the app.
5. Find the device label in the current host’s settings. To revoke it,
   use **Paired devices → Revoke** on the computer. Cancellation only
   affects pending invitations. If pairing already finished, revoke the
   device instead.
6. **Forget pairing** on the browser signs out tabs that share the pairing
   and deletes its key, drafts, pending sends, decision state and workspace
   preferences. Saving a replacement key clears the previous pairing's data
   too. Copy any unsent text first. Revoke the previous grant on the
   computer as well, especially if the phone changes hands.

There is one saved pairing per browser storage partition. The separate
browser handoff demo requires the original private HTTPS transport.

## Write a draft offline

After the first successful download, you can reopen ACE without reaching
the computer or launcher. Keep the pairing and site data intact. ACE
opens the saved interface and restores the local text draft. It fetches
transcripts and workspace lists from the computer when it reconnects.

- **Offline · Reconnecting…** appears above the draft when the connection
  drops. You can keep typing while ACE retries. Send and file uploads are
  unavailable until the connection and chat are ready. Reconnecting never
  submits the draft. Review the destination and choose **Send** yourself.
- **Details** shows connection help. Close it to keep writing, or choose
  **Retry** to try now. ACE retries automatically while visible, with delays
  up to 15 seconds between attempts. It also checks when you return to the
  app or the browser reports that the network is back.
- A working direct connection can continue through a signalling outage.
  A fresh connection still needs signalling. Invalid pairing responses,
  failed verification and revoked access have separate warnings. Removing
  or replacing a pairing clears its drafts.

## Connection help

On the computer, open **Set up phone → ACE Web → Having trouble connecting?**
The dashboard shows the preferred local address at the time you open it.
Check again after a network change. Automatic mode selects the operating
system’s default interface first, then common wireless interface names, and
puts common container bridges last. These hints only rank eligible addresses.
ACE checks the current networks again on every connection and advertises up to
12 successful host socket bindings. The first choice is a hint. The two
endpoints select the working WebRTC path.

- **No local network** means the host could not find a usable private IPv4
  address. Join the same trusted network. Guest Wi-Fi can prevent two
  devices from reaching each other.
- **A UDP timeout** can have several causes. Check the phone and network,
  then the computer’s inbound UDP policy for the phone. ACE cannot tell
  from a timeout which setting blocked the connection. It never changes
  network policy, opens router ports or requests Android app permissions.
- **On Android**, check this site’s [Local network access in Chrome](https://support.google.com/chrome/answer/114662?co=GENIE.Platform%3DAndroid&hl=en).
  Separately, under **Settings → Apps → your browser → Permissions**, look
  for **Nearby devices**. Labels vary. [Android 17](https://developer.android.com/privacy-and-security/local-network-permission)
  can require this for a browser targeting API 37. [Changing the app permission](https://support.google.com/android/answer/9431959?hl=en)
  affects the entire browser. Only allow access for a site, browser and
  network you trust. ACE does not assume the permission is denied.
- **Busy UDP ports** in LAN-only mode mean all configured ports were in use.
  Close an unused ACE session or wait for a previous attempt to release its
  socket. Then choose **Retry**. The host reports a specific setup problem
  to a verified peer inside its encrypted answer. A failed bind or failed
  ICE check leaves the code usable until it expires or is cancelled.
- If the browser closed or the invitation expired, scan a new code. If the
  pairing was already saved, reopen ACE before creating a new code. A
  saved pairing works in the same browser storage partition.

## How delivery works

- The shared HTTPS service serves only the pairing document, boot script,
  peer and credential modules, and the launcher worker. The host registers
  by outbound WSS. The local dashboard and the transfer RPC are absent from
  the service. The phone makes no inbound HTTP request to the desktop.
- For an invitation the host advertises directly attached private IPv4
  subnets and checks both endpoints of every UDP packet against actual
  interface prefixes. It disables STUN for this connection. A different
  routed subnet cannot redeem the QR. The check cannot identify a physical
  Wi-Fi network. An overlay or an address-translating gateway can look
  local, and client isolation or IPv6-only networks may prevent setup.
- After the storage receipt and authenticated host greeting the launcher
  requests `web-ui` once on the ordered `ace-chat` channel. ACE streams
  the response in bounded frames. The first chat RPC uses that same
  channel. This is per-device delivery. There is no network broadcast.
- The build script bundles the project [license](../LICENSE) as `ACE.LICENSE`
  alongside the web assets listed in `launcher/assets.txt`.
  It embeds a sorted map of paths to base64 file contents in the host.
  The HTTPS worker independently pins the expected length and SHA-256
  digest of the complete map. A different release, damaged file or changed
  path fails before use. A host cannot supply arbitrary JavaScript to the
  shared origin. Release and launcher must be built together.
- The worker stores the verified map as one Cache Storage response, reads
  it back and verifies it again on a cold start. It supplies the UI, PWA
  manifest and icons locally. Both connection modules are already present
  from the launcher. The dashboard worker inside the package is inert.
  The HTML preview stays sandboxed. No credential, transcript, draft,
  signalling packet or API response is added to this static cache.
- A failed UI download may leave a confirmed device grant. Use **Retry**
  with the saved key, or revoke the device on the computer. If the cache
  is missing or corrupt, ACE asks the authenticated computer for another
  copy. Losing the device key requires a new local pairing. While offline,
  the app needs intact browser storage for its shell and unsent drafts.
- A saved device uses ordinary signalling and ICE on later connections.
  Leaving the network requires a reachable launcher for renegotiation
  and a working direct route. The lab listener only accepts private clients.
  Real internet reachability and multi-version updates remain untested.

## Operator setup for an isolated lab

Build both binaries from this source tree. Run the matching versions together.
Use a fresh test origin and profile. Close all old tabs before switching
worker builds. A different worker release may need to download the UI again.

```sh
cargo build --locked -p ace-cli --bin ace -p ace-daemon --bin ace-web
```

The service process takes the following settings. Use an existing test
identity with a trusted chain and matching DNS name. The listener in this
prototype only accepts loopback or private clients. Use a dedicated origin
with no third-party scripts, analytics, other sites or pre-existing workers.
Keep the service separate from the ACE database and dashboard.

```sh
ACE_WEB_HOST=web.example.org ACE_WEB_BIND=10.21.53.1:8443 \
ACE_WEB_CERT=/path/to/fullchain.pem ACE_WEB_KEY=/path/to/key.pem \
  ./target/debug/ace-web
```

On the disposable ACE computer, point a fresh host at that service. Use a
clean test account and an empty workspace with no live credentials.

```sh
lab=$(mktemp -d)
mkdir -m 700 "$lab/data" "$lab/work"
ACE_HOME="$lab/data" ACE_WEB_ORIGIN=https://web.example.org:8443 \
ACE_NO_VOICE_DISCOVERY=1 ACE_NO_DESKTOP_NOTIFY=1 \
  ./target/debug/ace daemon --host 127.0.0.1 --port 17431 --workspace "$lab/work" --no-qr
```

Visit `http://127.0.0.1:17431/?setup=web` on that computer. With
`ACE_WEB_ORIGIN` unset there is no shared service connection. No public
service is bundled or configured by default. Do not reuse an active
host’s data directory for this test.

For a saved device on a routed network, WebRTC uses the host’s own interface addresses. An
operator with a separate [STUN service](https://www.rfc-editor.org/rfc/rfc8489.html#section-14.2)
on the same service address can set `ACE_WEB_STUN_PORT` on the web process
to its UDP port. This enables full ICE and mapped address discovery.
The web binary does not start a STUN server. There is no TURN relay or
HTTP chat fallback. Networks that block direct UDP or require a relay may
fail to connect. A blocked attempt does not redeem the invitation.

## LAN-only mode

**Optional for restricted networks.** Leave these settings unset for ordinary
pairing and later reconnection over other networks. If random UDP ports are
blocked, a test operator can select an existing permitted UDP path on a
particular private interface. Use only unused ports dedicated to this test.
The example addresses and ports are illustrative. No phone or desktop address
is built into either binary.

Set these variables on the disposable **ace daemon** process only, alongside
its existing lab settings. Use the host’s private address on the first line.
The second line optionally limits both directions to the phone’s private IPv4.

```sh
ACE_WEB_LAN_UDP=192.168.7.2:25110-25111
ACE_WEB_LAN_PEER=192.168.7.3
```

Use inline environment assignments on the daemon command or export them
in a disposable subshell. A single port such as `192.168.7.2:25110` is valid.
Ranges may cover up to 16 consecutive ports between 1024 and 65535.
Each simultaneous WebRTC session needs one available port. The host tries
the next port only when the previous one is already bound. If every port
is busy, the interface is down or the addresses no longer match the LAN,
ACE returns a retryable error. It never silently switches to an unrelated
address or port. Invalid settings fail at startup.

While enabled, this mode restricts **both pairing and saved connections** to
the selected LAN and disables STUN for that host and its returning browser.
The optional peer address is an additional packet filter. The usual one-time
invitation and saved key checks still apply. An IP address can change or be
reassigned. Stop the test daemon and restart without both variables to
restore automatic mode. Keep the same lab origin and test data for a saved
device. No firewall, DNS or VPN changes are made by these settings.

## Trust boundaries

- The browser application and its delivery origin are trusted. A compromised
  release or same-origin script could use an enrolled key or read displayed
  data. Review and protect deployment, service worker updates and access
  to the origin. This prototype has no production abuse controls beyond
  connection, request, queue and time limits.
- Only the local dashboard issues invitations. Each fragment contains a room,
  invitation ID and 256-bit key, and the app strips it before pairing.
  Avoid sharing, logging, screenshotting or retaining links. A scanner,
  clipboard or browser history sync may still see the original URL.
- Each host has a random seed in its private ACE database. HMAC-SHA-256
  derives distinct registration, invitation and device secrets scoped to
  the origin. Treat the database and backups as sensitive. A room name
  is the hash of the registration secret. It cannot register the host.
- The browser posts opaque packets to the same origin. The host connects by
  outbound WSS with WebPKI verification. The broker sees IP addresses,
  opaque identifiers, timing and message sizes. It holds routing state in
  memory. It has no ACE user or admin API.
- The endpoints authenticate the complete SDP, including the
  [WebRTC fingerprints](https://www.rfc-editor.org/rfc/rfc8827.html#section-7.5).
  Both use [HKDF-SHA-256](https://developer.mozilla.org/en-US/docs/Web/API/SubtleCrypto/deriveKey#hkdf)
  with a fresh host connection epoch, version, origin, room, credential ID,
  type, random request ID and direction. [AES-256-GCM](https://developer.mozilla.org/en-US/docs/Web/API/AesGcmParams)
  uses a random 96-bit IV and a 128-bit tag. Offers are single-use within an
  epoch. A new WSS connection changes the epoch, invalidating old offers.
- The authenticated data channel spends the code and receives a provisional
  device secret over DTLS. The browser requests [strict IndexedDB durability](https://developer.mozilla.org/en-US/docs/Web/API/IDBDatabase/transaction),
  waits for commit and reads back its non-extractable key before confirming
  on the same channel. This acknowledges the client’s save operation.
  It cannot prove that a browser will retain the key indefinitely.
- Until that receipt arrives, the host withholds all user access and events.
  Cancellation or replacement before the database commit blocks enrolment.
  The reservation expires after at most 15 seconds. If a save fails, check
  browser storage, then create a new code. Never reuse a spent link.
- Desktop revocation blocks host access. A browser that receives an
  authenticated denial deletes the key and its associated local data.
  A temporary outage preserves local drafts. A submitted clarification
  leaves an acknowledgement in place of the answer text. Other tabs
  [receive a notification](https://developer.mozilla.org/en-US/docs/Web/API/Broadcast_Channel_API)
  and recheck the saved pairing when they wake or reconnect.
- Revocation cannot remotely wipe an offline browser, downloads or other
  storage partitions. Clear site data on devices that change hands.
  The dashboard [denies framing](https://developer.mozilla.org/en-US/docs/Web/HTTP/Reference/Headers/Content-Security-Policy/frame-ancestors).
  Only the fixed sandboxed preview runner permits a same-origin parent.
  Arrange an independent review before public use.

## Reproduce the test

On Linux with user and network namespaces, Chromium, Node and Playwright,
set `ACE_TEST_HOST`, `ACE_TEST_CERT` and `ACE_TEST_KEY` for an existing
trusted lab identity. Run `tests/web-link.sh` from this tree. The wrapper
creates temporary browser and database directories and a private network
with a namespace-local hostname mapping. Set `ACE_TEST_BIN` and
`ACE_TEST_WEB` to select alternate builds. With zbarimg, the test also
decodes the rendered QR pixels. The security suite covers invitation races,
browser write failure, tab suspension, revocation, data cleanup and framing.
The offline suite stops the service and desktop separately, closes an active
channel, edits drafts in a compact viewport and checks automatic recovery
with no extra pairing, interface transfer or message submission.
The delivery suite checks hashes against the source, changes one byte
before verification, and checks Chromium’s install offer without accepting
it. The network suite creates independent host and browser namespaces.
It needs iproute2, util-linux, curl, ping and routing inside the isolated
test network. It adds 16 virtual adapters, checks the advertised addresses,
and exercises off-subnet refusal, local pairing, browser restart with the
service stopped, routed reconnection and cache recovery. The UDP suite
also tests an absent interface, port contention, same-subnet peer filtering,
a single pinned port and bounded range, and the absence of STUN in LAN-only
mode. The phone simulation uses Chromium with mobile emulation. It does
not manipulate Android permissions or test a physical handset.
Nothing is installed or deployed.
