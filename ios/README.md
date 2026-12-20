# ACE Controller for iOS

Native SwiftUI + `WKWebView` iOS client for ACE with full protocol parity with the Android app and zero third-party dependencies.

## Features

- **Direct TLS 1.3 (`Network.framework`)**: Certificate-pinned SHA-256 leaf verification (`DirectTransport.swift`), 4-byte big-endian framed JSON protocol matching `DirectTransport.java` and `crates/ace-daemon/src/internet.rs`, automatic `endpoint` → `local` fallback, and Keychain-protected device secrets.
- **Offline Embedded Web UI (`WKURLSchemeHandler`)**: Serves ACE's `web/` bundle over `ace-app://<pin-prefix>.ace.invalid/` with zero cleartext or third-party fetches in Direct mode.
- **Native Voice & Haptics (`VoiceBridge.swift`)**: `SFSpeechRecognizer` + `AVAudioEngine` live RMS meter + `AVSpeechSynthesizer` with dynamic speech rate + UIKit haptics.
- **Completion Notifications (`NotificationManager.swift`)**: `UNUserNotificationCenter` banners triggered natively on `chat_finished` events (tapping opens the finished chat directly).
- **QR Code Pairing & Deep Links (`QRScannerView.swift`)**: Built-in `AVCaptureSession` QR scanner and `ace://direct?...` URL scheme support.
- **Native File Uploads**: `<input type="file" multiple>` uses the native iOS Files & Photos picker directly inside `WKWebView`, uploading chunked files over Direct TLS, WebRTC, or LAN HTTP.

## Building on macOS / Xcode

1. Sync the shared web UI assets (also runs automatically as an Xcode pre-build phase):

   ```bash
   bash ios/sync-web-assets.sh
   ```

2. Generate the Xcode project with [XcodeGen](https://github.com/yonaskolb/XcodeGen):

   ```bash
   cd ios
   xcodegen generate
   open AceController.xcodeproj
   ```

3. Select your Apple Development Team under **Signing & Capabilities** in Xcode and run on your iPhone or iPad (iOS 16.0+).
