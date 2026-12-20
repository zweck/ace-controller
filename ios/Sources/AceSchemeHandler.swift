import Foundation
import WebKit

/// Serves bundled `Resources/ui` assets over `ace-app://<pin-prefix>.ace.invalid/`
/// so Direct TLS sessions start offline with zero third-party or cleartext network loads.
final class AceSchemeHandler: NSObject, WKURLSchemeHandler {
    static let scheme = "ace-app"

    private let originHost: String
    private let uiRoot: URL?

    init(originHost: String) {
        self.originHost = originHost
        self.uiRoot = Bundle.main.url(forResource: "ui", withExtension: nil)
    }

    func webView(_ webView: WKWebView, start urlSchemeTask: WKURLSchemeTask) {
        guard let url = urlSchemeTask.request.url,
              url.scheme == Self.scheme,
              url.host == originHost else {
            respond(urlSchemeTask, status: 404, mime: "text/plain", data: Data())
            return
        }

        var path = url.path
        if path.isEmpty || path == "/" {
            path = "/index.html"
        }

        guard isSafeAssetPath(path),
              let uiRoot,
              let fileURL = resolveFile(uiRoot: uiRoot, path: path),
              let data = try? Data(contentsOf: fileURL) else {
            respond(urlSchemeTask, status: 404, mime: "text/plain", data: Data())
            return
        }

        respond(urlSchemeTask, status: 200, mime: mimeType(for: path), data: data)
    }

    func webView(_ webView: WKWebView, stop urlSchemeTask: WKURLSchemeTask) {}

    private func isSafeAssetPath(_ path: String) -> Bool {
        guard path.hasPrefix("/"), !path.contains("..") else { return false }
        let stripped = String(path.dropFirst())
        let parts = stripped.split(separator: "/")
        guard parts.count == 1 || (parts.count == 2 && parts[0] == "vendor") else {
            return false
        }
        return parts.allSatisfy { segment in
            !segment.isEmpty && segment.unicodeScalars.allSatisfy { scalar in
                CharacterSet.alphanumerics.contains(scalar) || scalar == "." || scalar == "_" || scalar == "-"
            }
        }
    }

    private func resolveFile(uiRoot: URL, path: String) -> URL? {
        let candidate = uiRoot.appendingPathComponent(String(path.dropFirst())).standardizedFileURL
        guard candidate.path.hasPrefix(uiRoot.standardizedFileURL.path + "/") else {
            return nil
        }
        return candidate
    }

    private func mimeType(for path: String) -> String {
        switch (path as NSString).pathExtension.lowercased() {
        case "js", "mjs": return "application/javascript; charset=utf-8"
        case "css": return "text/css; charset=utf-8"
        case "html": return "text/html; charset=utf-8"
        case "svg": return "image/svg+xml"
        case "png": return "image/png"
        case "jpg", "jpeg": return "image/jpeg"
        case "json": return "application/json; charset=utf-8"
        default: return "application/octet-stream"
        }
    }

    private func respond(_ task: WKURLSchemeTask, status: Int, mime: String, data: Data) {
        guard let url = task.request.url else { return }
        let headers: [String: String] = [
            "Content-Type": mime,
            "Content-Length": "\(data.count)",
            "Cache-Control": "no-store",
        ]
        if let response = HTTPURLResponse(url: url, statusCode: status, httpVersion: "HTTP/1.1", headerFields: headers) {
            task.didReceive(response)
            task.didReceive(data)
            task.didFinish()
        }
    }
}
