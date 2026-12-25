import Foundation
import Network
import SwiftUI
import UIKit
import WebKit

/// Full-bleed WKWebView host for ACE supporting both Direct TLS (`ace-app://` offline bundle)
/// and LAN/Tailscale HTTP(S), exposing synchronous `window.AceNative` and `window.AceDirect` shims.
struct AceWebView: UIViewRepresentable {
    let target: AceTarget
    let onSwitchHost: (AceTarget?) -> Void
    let registerOpenChat: (@escaping (String) -> Void) -> Void

    func makeCoordinator() -> Coordinator {
        Coordinator(target: target, onSwitchHost: onSwitchHost, registerOpenChat: registerOpenChat)
    }

    func makeUIView(context: Context) -> WKWebView {
        let config = WKWebViewConfiguration()
        config.allowsInlineMediaPlayback = true
        config.mediaTypesRequiringUserActionForPlayback = []
        config.websiteDataStore = .default()

        let controller = WKUserContentController()
        controller.add(context.coordinator, name: "aceBridge")
        controller.addScriptMessageHandler(context.coordinator, contentWorld: .page, name: "aceFileSave")
        controller.addUserScript(
            WKUserScript(
                source: context.coordinator.buildBootstrapScript(),
                injectionTime: .atDocumentStart,
                forMainFrameOnly: true
            )
        )
        config.userContentController = controller

        if case .direct(let directCfg) = target {
            config.setURLSchemeHandler(
                AceSchemeHandler(originHost: directCfg.originHost),
                forURLScheme: AceSchemeHandler.scheme
            )
        }

        let webView = WKWebView(frame: .zero, configuration: config)
        webView.isOpaque = false
        webView.backgroundColor = .systemBackground
        webView.scrollView.backgroundColor = .systemBackground
        webView.scrollView.contentInsetAdjustmentBehavior = .never
        webView.navigationDelegate = context.coordinator

        context.coordinator.attach(webView: webView)
        context.coordinator.loadInitialPage()
        return webView
    }

    func updateUIView(_ uiView: WKWebView, context: Context) {}

    static func dismantleUIView(_ uiView: WKWebView, coordinator: Coordinator) {
        coordinator.teardown()
        uiView.configuration.userContentController.removeScriptMessageHandler(forName: "aceBridge")
        uiView.configuration.userContentController.removeScriptMessageHandler(forName: "aceFileSave", contentWorld: .page)
    }

    final class Coordinator: NSObject, WKScriptMessageHandler, WKScriptMessageHandlerWithReply, WKNavigationDelegate, UIDocumentPickerDelegate {
        private struct StagedDownload {
            static let chunkLimit = 384 * 1024
            static let sizeLimit: Int64 = 2 * 1024 * 1024 * 1024
            let id: String
            let dirURL: URL
            let fileURL: URL
            let size: Int64
            let handle: FileHandle
            var written: Int64 = 0
        }

        private let target: AceTarget
        private let onSwitchHost: (AceTarget?) -> Void
        private weak var webView: WKWebView?
        private var voiceBridge: VoiceBridge?
        private var directSession: DirectSessionManager?
        private var pathMonitor: NWPathMonitor?
        private var fgObserver: NSObjectProtocol?
        private var lastNetworkStatus: NWPath.Status?
        private var activeDownload: StagedDownload?
        private var pendingExportDir: URL?

        init(
            target: AceTarget,
            onSwitchHost: @escaping (AceTarget?) -> Void,
            registerOpenChat: (@escaping (String) -> Void) -> Void
        ) {
            self.target = target
            self.onSwitchHost = onSwitchHost
            super.init()
            registerOpenChat { [weak self] chatId in
                self?.openChat(chatId)
            }
        }

        func attach(webView: WKWebView) {
            self.webView = webView
            self.voiceBridge = VoiceBridge { [weak self] js in
                self?.evalJS(js)
            }

            if case .direct(let directCfg) = target {
                self.directSession = DirectSessionManager(config: directCfg) { [weak self] payload, host, isLocal in
                    DispatchQueue.main.async {
                        self?.deliverDirectEvent(payload: payload, host: host, isLocal: isLocal)
                    }
                }
            }

            fgObserver = NotificationCenter.default.addObserver(
                forName: UIApplication.willEnterForegroundNotification,
                object: nil,
                queue: .main
            ) { [weak self] _ in
                self?.evalJS("window.dispatchEvent(new Event('ace-resume'));")
            }

            let monitor = NWPathMonitor()
            monitor.pathUpdateHandler = { [weak self] path in
                DispatchQueue.main.async {
                    guard let self else { return }
                    if let prev = self.lastNetworkStatus, prev != path.status, path.status == .satisfied {
                        self.evalJS("window.dispatchEvent(new Event('ace-resume'));")
                    }
                    self.lastNetworkStatus = path.status
                }
            }
            monitor.start(queue: DispatchQueue(label: "sh.ace.controller.net"))
            pathMonitor = monitor
        }

        func loadInitialPage() {
            guard let webView else { return }
            switch target {
            case .direct(let cfg):
                if let url = URL(string: "\(AceSchemeHandler.scheme)://\(cfg.originHost)/") {
                    webView.load(URLRequest(url: url))
                }
            case .http(let url):
                webView.load(URLRequest(url: url))
            }
        }

        // Only the packaged, network-isolated UI receives directory metadata.
        private func hostRows() -> String {
            var hosts = KeychainStore.shared.savedHosts()
            let pending = !hosts.contains { $0.id == target.hostID }
            if pending { hosts.append(SavedHost(target)) }
            let rows: [[String: Any]] = hosts.compactMap { host in
                let current = target.hostID == host.id
                guard let item = AceTarget.parse(host.url) else { return nil }
                return ["id": host.id, "name": host.name, "current": current,
                        "address": current ? target.address : item.address,
                        "pending": current && pending, "direct": host.url.hasPrefix("ace:")]
            }
            guard let data = try? JSONSerialization.data(withJSONObject: rows) else { return "[]" }
            return String(decoding: data, as: UTF8.self)
        }

        func buildBootstrapScript() -> String {
            let savedHost = Self.jsQuote(target.savedURL)
            let pendingChat = Self.jsQuote(NotificationManager.shared.consumePendingChat(for: target.hostID))
            let isDirect: Bool
            let initialHost: String
            switch target {
            case .direct(let cfg):
                isDirect = true
                initialHost = Self.jsQuote(cfg.endpoint.raw)
            case .http:
                isDirect = false
                initialHost = "\"\""
            }

            return """
            (function() {
              const post = (msg) => {
                try { window.webkit.messageHandlers.aceBridge.postMessage(msg); } catch (_) {}
              };
              window.__aceBridgeState = {
                savedHost: \(savedHost),
                pendingChat: \(pendingChat),
                directOnline: false,
                directHost: \(initialHost),
                directLocal: false
              };
              window.AceNative = {
                isolatedHtmlFrames: true,
                getSavedHost: () => window.__aceBridgeState.savedHost || "",
                suggestedHost: () => "",
                connectHost: () => {},
                switchHost: () => post({ action: "switchHost" }),
                savePairing: () => post({ action: "savePairing" }),
                startListening: () => post({ action: "startListening" }),
                startListeningSession: (id, draft) => post({ action: "startListening", id, draft }),
                stopListening: () => post({ action: "stopListening" }),
                cancelListening: () => post({ action: "cancelListening" }),
                speak: (text) => post({ action: "speak", text: String(text || "") }),
                setSpeechRate: (rate) => post({ action: "setSpeechRate", rate: Number(rate) || 1.04 }),
                stopSpeaking: () => post({ action: "stopSpeaking" }),
                notifyCompletion: (heading, body, chatId, failed) => post({
                  action: "notifyCompletion",
                  heading: String(heading || ""),
                  body: String(body || ""),
                  chatId: String(chatId || ""),
                  failed: Boolean(failed)
                }),
                consumePendingChat: () => {
                  const id = window.__aceBridgeState.pendingChat || "";
                  window.__aceBridgeState.pendingChat = "";
                  if (id) post({ action: "clearPendingChat" });
                  return id;
                },
                haptic: (kind) => post({ action: "haptic", kind: String(kind || "tap") }),
                beginFileSave: (name, size) =>
                  window.webkit.messageHandlers.aceFileSave.postMessage({
                    action: "begin",
                    name: String(name || ""),
                    size: Number(size) || 0
                  }),
                appendFileChunk: (id, offset, data) =>
                  window.webkit.messageHandlers.aceFileSave.postMessage({
                    action: "append",
                    id: String(id || ""),
                    offset: Number(offset) || 0,
                    data: String(data || "")
                  }),
                finishFileSave: (id) =>
                  window.webkit.messageHandlers.aceFileSave.postMessage({
                    action: "finish",
                    id: String(id || "")
                  }),
                cancelFileSave: (id) => {
                  try {
                    window.webkit.messageHandlers.aceFileSave.postMessage({
                      action: "cancel",
                      id: String(id || "")
                    });
                  } catch (_) {}
                }
              };
              \(isDirect ? """
              let hosts = JSON.parse(\(Self.jsQuote(hostRows())));
              window.AceHosts = {
                list: () => JSON.stringify(hosts),
                open: id => post({ action: "openHost", id }),
                rename: (id, name) => {
                  const row = hosts.find(h => h.id === id);
                  if (!row) return false;
                  row.name = name;
                  post({ action: "renameHost", id, name });
                  return true;
                },
                remove: id => {
                  hosts = hosts.filter(h => h.id !== id || h.current);
                  post({ action: "removeHost", id });
                  return true;
                },
                paired: () => { for (const row of hosts) row.pending = false; }
              };
              window.AceDirect = {
                connect: () => post({ action: "directConnect" }),
                disconnect: () => {
                  window.__aceBridgeState.directOnline = false;
                  post({ action: "directDisconnect" });
                },
                send: (payload) => {
                  if (!window.__aceBridgeState.directOnline || typeof payload !== "string" || payload.length > 524288) {
                    return false;
                  }
                  post({ action: "directSend", payload });
                  return true;
                },
                host: () => window.__aceBridgeState.directHost || "",
                isLocal: () => Boolean(window.__aceBridgeState.directLocal)
              };
              """ : "")
            })();
            """
        }

        func openChat(_ chatId: String) {
            let quoted = Self.jsQuote(chatId)
            evalJS("""
            if (window.__aceBridgeState) window.__aceBridgeState.pendingChat = \(quoted);
            if (window.__aceOpenChat) window.__aceOpenChat(\(quoted));
            """)
        }

        private func deliverDirectEvent(payload: String, host: String, isLocal: Bool) {
            let onlineUpdate: String
            if payload == "ready" {
                onlineUpdate = "window.__aceBridgeState.directOnline = true; window.AceHosts.paired();"
            } else if payload == "denied" || payload == "identity" || payload == "offline" {
                onlineUpdate = "window.__aceBridgeState.directOnline = false;"
            } else {
                onlineUpdate = ""
            }
            let js = """
            if (window.__aceBridgeState) {
              window.__aceBridgeState.directHost = \(Self.jsQuote(host));
              window.__aceBridgeState.directLocal = \(isLocal ? "true" : "false");
              \(onlineUpdate)
            }
            window.__aceDirect?.(\(Self.jsQuote(payload)));
            """
            evalJS(js)
        }

        // MARK: - WKScriptMessageHandler

        func userContentController(_ userContentController: WKUserContentController, didReceive message: WKScriptMessage) {
            guard message.frameInfo.isMainFrame,
                  let body = message.body as? [String: Any],
                  let action = body["action"] as? String else { return }

            switch action {
            case "switchHost":
                onSwitchHost(nil)
            case "savePairing":
                if case .http = target { KeychainStore.shared.saveHost(target.savedURL) }
            case "openHost", "renameHost", "removeHost":
                guard case .direct = target,
                      let id = body["id"] as? String,
                      let host = KeychainStore.shared.savedHosts().first(where: { $0.id == id }) else { return }
                if action == "openHost", let next = AceTarget.parse(host.url) {
                    onSwitchHost(next)
                } else if action == "renameHost", let name = body["name"] as? String {
                    KeychainStore.shared.editHost(id, name: name)
                } else if action == "removeHost", id != target.hostID {
                    KeychainStore.shared.editHost(id, name: nil)
                }
            case "startListening":
                voiceBridge?.startListening(id: body["id"] as? Int ?? 0, draft: body["draft"] as? Bool ?? false)
            case "stopListening":
                voiceBridge?.stopListening()
            case "cancelListening":
                voiceBridge?.stopListening(deliverTranscript: false)
            case "speak":
                voiceBridge?.speak(body["text"] as? String ?? "")
            case "setSpeechRate":
                if let rate = body["rate"] as? Double {
                    voiceBridge?.setSpeechRate(Float(rate))
                }
            case "stopSpeaking":
                voiceBridge?.stopSpeaking()
            case "notifyCompletion":
                NotificationManager.shared.postCompletionNotification(
                    heading: body["heading"] as? String ?? "",
                    body: body["body"] as? String ?? "",
                    chatId: body["chatId"] as? String ?? "",
                    failed: body["failed"] as? Bool ?? false,
                    hostID: target.hostID
                )
            case "clearPendingChat":
                _ = NotificationManager.shared.consumePendingChat(for: target.hostID)
            case "haptic":
                voiceBridge?.haptic(body["kind"] as? String ?? "tap")
            case "directConnect":
                directSession?.connect()
            case "directDisconnect":
                directSession?.disconnect()
            case "directSend":
                if let payload = body["payload"] as? String {
                    _ = directSession?.enqueueSend(payload)
                }
            default:
                break
            }
        }

        // MARK: - WKScriptMessageHandlerWithReply (Streamed File Saves)

        private func discardActiveDownload() {
            if let current = activeDownload {
                try? current.handle.close()
                try? FileManager.default.removeItem(at: current.dirURL)
                activeDownload = nil
            }
        }

        private func discardPendingExport() {
            if let dir = pendingExportDir {
                try? FileManager.default.removeItem(at: dir)
                pendingExportDir = nil
            }
        }

        private func topViewController() -> UIViewController? {
            guard var top = webView?.window?.rootViewController else { return nil }
            while let presented = top.presentedViewController {
                top = presented
            }
            return top
        }

        func userContentController(
            _ userContentController: WKUserContentController,
            didReceive message: WKScriptMessage,
            replyHandler: @escaping (Any?, String?) -> Void
        ) {
            guard message.name == "aceFileSave",
                  message.frameInfo.isMainFrame,
                  let body = message.body as? [String: Any],
                  let action = body["action"] as? String else {
                replyHandler(nil, nil)
                return
            }

            switch action {
            case "begin":
                guard pendingExportDir == nil,
                      let name = body["name"] as? String,
                      !name.isEmpty, name.count <= 255,
                      !name.contains("/"), !name.contains("\\"), !name.contains("\0"),
                      let rawSize = body["size"] as? NSNumber else {
                    replyHandler(nil, nil)
                    return
                }
                let size = rawSize.int64Value
                guard size >= 0, size <= StagedDownload.sizeLimit else {
                    replyHandler(nil, nil)
                    return
                }
                let tempRoot = FileManager.default.temporaryDirectory
                if let avail = try? tempRoot.resourceValues(forKeys: [.volumeAvailableCapacityForImportantUsageKey])
                    .volumeAvailableCapacityForImportantUsage, avail < size {
                    replyHandler(nil, nil)
                    return
                }
                discardActiveDownload()
                let id = UUID().uuidString
                let dirURL = tempRoot.appendingPathComponent("ace-save-\(id)", isDirectory: true)
                let fileURL = dirURL.appendingPathComponent(name, isDirectory: false)
                do {
                    try FileManager.default.createDirectory(at: dirURL, withIntermediateDirectories: true)
                    guard FileManager.default.createFile(atPath: fileURL.path, contents: nil) else {
                        try? FileManager.default.removeItem(at: dirURL)
                        replyHandler(nil, nil)
                        return
                    }
                    let handle = try FileHandle(forWritingTo: fileURL)
                    activeDownload = StagedDownload(id: id, dirURL: dirURL, fileURL: fileURL, size: size, handle: handle)
                    replyHandler(id, nil)
                } catch {
                    try? FileManager.default.removeItem(at: dirURL)
                    replyHandler(nil, nil)
                }

            case "append":
                guard var current = activeDownload,
                      let id = body["id"] as? String, current.id == id,
                      let rawOffset = body["offset"] as? NSNumber, rawOffset.int64Value == current.written,
                      current.written < current.size,
                      let encoded = body["data"] as? String,
                      encoded.count <= (StagedDownload.chunkLimit / 3) * 4,
                      let bytes = Data(base64Encoded: encoded) else {
                    discardActiveDownload()
                    replyHandler(false, nil)
                    return
                }
                let expected = Int(min(Int64(StagedDownload.chunkLimit), current.size - current.written))
                guard bytes.count == expected else {
                    discardActiveDownload()
                    replyHandler(false, nil)
                    return
                }
                do {
                    try current.handle.write(contentsOf: bytes)
                    current.written += Int64(bytes.count)
                    activeDownload = current
                    replyHandler(true, nil)
                } catch {
                    discardActiveDownload()
                    replyHandler(false, nil)
                }

            case "cancel":
                if let id = body["id"] as? String, activeDownload?.id == id {
                    discardActiveDownload()
                }
                replyHandler(true, nil)

            case "finish":
                guard let current = activeDownload,
                      let id = body["id"] as? String, current.id == id,
                      current.written == current.size,
                      pendingExportDir == nil,
                      let presenter = topViewController() else {
                    replyHandler(false, nil)
                    return
                }
                activeDownload = nil
                do {
                    try current.handle.close()
                } catch {
                    try? FileManager.default.removeItem(at: current.dirURL)
                    replyHandler(false, nil)
                    return
                }
                pendingExportDir = current.dirURL
                let picker = UIDocumentPickerViewController(forExporting: [current.fileURL], asCopy: true)
                picker.delegate = self
                presenter.present(picker, animated: true)
                replyHandler(true, nil)

            default:
                replyHandler(nil, nil)
            }
        }

        // MARK: - UIDocumentPickerDelegate

        func documentPicker(_ controller: UIDocumentPickerViewController, didPickDocumentsAt urls: [URL]) {
            discardPendingExport()
        }

        func documentPickerWasCancelled(_ controller: UIDocumentPickerViewController) {
            discardPendingExport()
        }

        // MARK: - WKNavigationDelegate

        func webView(
            _ webView: WKWebView,
            decidePolicyFor navigationAction: WKNavigationAction,
            decisionHandler: @escaping (WKNavigationActionPolicy) -> Void
        ) {
            guard let url = navigationAction.request.url else {
                decisionHandler(.cancel)
                return
            }

            if navigationAction.targetFrame?.isMainFrame == false {
                if url.absoluteString == "about:srcdoc" || url.absoluteString == "about:blank" {
                    decisionHandler(.allow)
                    return
                }
                guard navigationAction.sourceFrame.isMainFrame, url.path == "/preview-runner.html" else {
                    decisionHandler(.cancel)
                    return
                }
            }

            if navigationAction.navigationType == .linkActivated,
               navigationAction.sourceFrame.isMainFrame,
               navigationAction.targetFrame?.isMainFrame != false,
               ["http", "https"].contains(url.scheme?.lowercased() ?? ""),
               url.host?.isEmpty == false, url.user == nil, url.password == nil {
                decisionHandler(.cancel)
                UIApplication.shared.open(url)
                return
            }

            switch target {
            case .direct(let cfg):
                if url.scheme == AceSchemeHandler.scheme && url.host == cfg.originHost {
                    decisionHandler(.allow)
                } else {
                    decisionHandler(.cancel)
                }
            case .http(let base):
                if Self.originString(for: url) == Self.originString(for: base) {
                    decisionHandler(.allow)
                } else {
                    decisionHandler(.cancel)
                }
            }
        }

        func webView(_ webView: WKWebView, didFailProvisionalNavigation navigation: WKNavigation!,
                     withError error: Error) {
            if case .http = target, (error as NSError).code != NSURLErrorCancelled {
                onSwitchHost(nil)
            }
        }

        func evalJS(_ script: String) {
            DispatchQueue.main.async { [weak self] in
                self?.webView?.evaluateJavaScript(script, completionHandler: nil)
            }
        }

        func teardown() {
            discardActiveDownload()
            discardPendingExport()
            directSession?.stop()
            directSession = nil
            voiceBridge?.teardown()
            voiceBridge = nil
            pathMonitor?.cancel()
            pathMonitor = nil
            if let fgObserver {
                NotificationCenter.default.removeObserver(fgObserver)
                self.fgObserver = nil
            }
        }

        private static func originString(for url: URL) -> String {
            let scheme = url.scheme?.lowercased() ?? ""
            let host = url.host?.lowercased() ?? ""
            if let port = url.port {
                return "\(scheme)://\(host):\(port)"
            }
            return "\(scheme)://\(host)"
        }

        private static func jsQuote(_ text: String) -> String {
            guard let data = try? JSONSerialization.data(withJSONObject: [text]),
                  let raw = String(data: data, encoding: .utf8),
                  raw.count >= 2 else {
                return "\"\""
            }
            return String(raw.dropFirst().dropLast())
        }
    }
}
