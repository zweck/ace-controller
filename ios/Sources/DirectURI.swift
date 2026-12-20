import Foundation

struct HostEndpoint: Equatable {
    let raw: String
    let host: String
    let port: UInt16

    static func parse(_ value: String) -> HostEndpoint? {
        let trimmed = value.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty,
              !trimmed.contains(where: { $0.isWhitespace || $0 == "/" || $0 == "@" || $0 == "?" || $0 == "#" }) else {
            return nil
        }

        let host: String
        let portStr: Substring
        if trimmed.hasPrefix("[") {
            guard let closeIdx = trimmed.firstIndex(of: "]") else { return nil }
            let afterBracket = trimmed.index(after: closeIdx)
            guard afterBracket < trimmed.endIndex, trimmed[afterBracket] == ":" else { return nil }
            host = String(trimmed[trimmed.index(after: trimmed.startIndex)..<closeIdx])
            portStr = trimmed[trimmed.index(after: afterBracket)...]
        } else {
            guard let colonIdx = trimmed.lastIndex(of: ":") else { return nil }
            let hostPart = trimmed[..<colonIdx]
            if hostPart.contains(":") { return nil } // Unbracketed IPv6
            host = String(hostPart)
            portStr = trimmed[trimmed.index(after: colonIdx)...]
        }

        guard !host.isEmpty, let port = UInt16(portStr), port >= 1 else {
            return nil
        }
        return HostEndpoint(raw: trimmed, host: host, port: port)
    }
}

/// Validated `ace://direct?endpoint=...&pin=...[&local=...][#pair=...]` target.
struct DirectConfig: Equatable {
    let endpoint: HostEndpoint
    let local: HostEndpoint?
    let pin: String
    let invite: String?

    var originHost: String {
        String(pin.prefix(32)) + ".ace.invalid"
    }

    var savedURLString: String {
        var comps = URLComponents()
        comps.scheme = "ace"
        comps.host = "direct"
        var items = [
            URLQueryItem(name: "endpoint", value: endpoint.raw),
            URLQueryItem(name: "pin", value: pin),
        ]
        if let local {
            items.append(URLQueryItem(name: "local", value: local.raw))
        }
        comps.queryItems = items
        return comps.string ?? "ace://direct?endpoint=\(endpoint.raw)&pin=\(pin)"
    }

    static func parse(_ url: URL) -> DirectConfig? {
        guard url.scheme?.lowercased() == "ace",
              url.host?.lowercased() == "direct",
              let comps = URLComponents(url: url, resolvingAgainstBaseURL: false) else {
            return nil
        }

        let query = Dictionary(
            (comps.queryItems ?? []).compactMap { item -> (String, String)? in
                guard let val = item.value else { return nil }
                return (item.name, val)
            },
            uniquingKeysWith: { _, latest in latest }
        )

        guard let endpointRaw = query["endpoint"],
              let endpoint = HostEndpoint.parse(endpointRaw),
              let pin = query["pin"],
              isLowerHex(pin, length: 64) else {
            return nil
        }

        var local: HostEndpoint? = nil
        if let localRaw = query["local"], !localRaw.isEmpty {
            guard let parsedLocal = HostEndpoint.parse(localRaw) else { return nil }
            local = parsedLocal
        }

        var invite: String? = nil
        if let fragment = comps.fragment, !fragment.isEmpty {
            guard fragment.hasPrefix("pair=") else { return nil }
            let token = String(fragment.dropFirst(5))
            guard isLowerHex(token, length: 48) else { return nil }
            invite = token
        }

        return DirectConfig(endpoint: endpoint, local: local, pin: pin, invite: invite)
    }

    static func parse(_ raw: String) -> DirectConfig? {
        guard let url = URL(string: raw.trimmingCharacters(in: .whitespacesAndNewlines)) else {
            return nil
        }
        return parse(url)
    }

    private static func isLowerHex(_ value: String, length: Int) -> Bool {
        guard value.count == length else { return false }
        return value.unicodeScalars.allSatisfy { scalar in
            (scalar.value >= 48 && scalar.value <= 57) || (scalar.value >= 97 && scalar.value <= 102)
        }
    }
}

enum AceTarget: Equatable {
    case direct(DirectConfig)
    case http(URL)

    var savedURL: String {
        switch self {
        case .direct(let config): return config.savedURLString
        case .http(let url):
            guard var parts = URLComponents(url: url, resolvingAgainstBaseURL: false) else { return "" }
            parts.scheme = url.scheme?.lowercased()
            parts.host = parts.host?.lowercased()
            parts.path = ""
            parts.query = nil
            parts.fragment = nil
            if (parts.scheme == "http" && parts.port == 80) || (parts.scheme == "https" && parts.port == 443) {
                parts.port = nil
            }
            return parts.string ?? ""
        }
    }

    var hostID: String {
        if case .direct(let config) = self { return config.pin }
        return savedURL
    }

    var address: String {
        if case .direct(let config) = self { return config.endpoint.raw }
        return savedURL
    }

    static func parse(_ raw: String) -> AceTarget? {
        let trimmed = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty, let url = URL(string: trimmed) else { return nil }
        if let direct = DirectConfig.parse(url) {
            return .direct(direct)
        }
        guard let scheme = url.scheme?.lowercased(),
              scheme == "http" || scheme == "https",
              url.user == nil, url.password == nil, url.query == nil,
              url.path.isEmpty || url.path == "/",
              let host = url.host, !host.isEmpty else {
            return nil
        }
        return .http(url)
    }
}
