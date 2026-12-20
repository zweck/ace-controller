import Foundation
import Security

struct SavedHost: Codable, Identifiable {
    let id: String
    let url: String
    var name: String

    init(_ target: AceTarget, name: String = "") {
        self.id = target.hostID
        self.url = target.savedURL
        self.name = name
    }
}

/// Device-bound Keychain persistence for paired host metadata and direct TLS device secrets.
/// Device secrets remain strictly inside native Swift and are never exposed to the WebView JS bridge.
final class KeychainStore {
    static let shared = KeychainStore()

    private let service = "sh.ace.controller"
    private let savedHostKey = "ace.saved_host"
    private let directoryKey = "ace.hosts.v1"
    private let directoryLock = NSRecursiveLock()

    private init() {}

    func saveHost(_ value: String) {
        guard let target = AceTarget.parse(value), !target.savedURL.isEmpty else { return }
        directoryLock.lock()
        defer { directoryLock.unlock() }
        var hosts = savedHosts()
        let name = hosts.first { $0.id == target.hostID }?.name ?? ""
        hosts.removeAll { $0.id == target.hostID }
        hosts.insert(SavedHost(target, name: name), at: 0)
        saveDirectory(hosts)
        set(target.savedURL, forKey: savedHostKey)
    }

    func savedHost() -> String {
        get(forKey: savedHostKey) ?? ""
    }

    func savedHosts() -> [SavedHost] {
        directoryLock.lock()
        defer { directoryLock.unlock() }
        var hosts = get(forKey: directoryKey).flatMap {
            try? JSONDecoder().decode([SavedHost].self, from: Data($0.utf8))
        } ?? []
        if let last = AceTarget.parse(savedHost()), !hosts.contains(where: { $0.id == last.hostID }) {
            hosts.insert(SavedHost(last), at: 0)
        }
        return hosts
    }

    private func saveDirectory(_ hosts: [SavedHost]) {
        guard let data = try? JSONEncoder().encode(hosts) else { return }
        set(String(decoding: data, as: UTF8.self), forKey: directoryKey)
    }

    func editHost(_ id: String, name: String?) {
        directoryLock.lock()
        defer { directoryLock.unlock() }
        var hosts = savedHosts()
        guard let index = hosts.firstIndex(where: { $0.id == id }) else { return }
        if let name {
            hosts[index].name = String(name.trimmingCharacters(in: .whitespacesAndNewlines).prefix(64))
        } else {
            hosts.remove(at: index)
            if AceTarget.parse(savedHost())?.hostID == id { delete(forKey: savedHostKey) }
        }
        saveDirectory(hosts)
    }

    func deviceSecret(forPin pin: String) -> String? {
        get(forKey: "direct.\(pin)")
    }

    func saveDeviceSecret(_ secret: String, forPin pin: String) {
        set(secret, forKey: "direct.\(pin)")
    }

    static func generateDeviceSecret() -> String {
        var bytes = [UInt8](repeating: 0, count: 32)
        let status = SecRandomCopyBytes(kSecRandomDefault, bytes.count, &bytes)
        precondition(status == errSecSuccess, "Unable to generate cryptographic device secret")
        return bytes.map { String(format: "%02x", $0) }.joined()
    }

    private func baseQuery(forKey key: String) -> [String: Any] {
        [
            kSecClass as String: kSecClassGenericPassword,
            kSecAttrService as String: service,
            kSecAttrAccount as String: key,
        ]
    }

    private func get(forKey key: String) -> String? {
        var query = baseQuery(forKey: key)
        query[kSecReturnData as String] = kCFBooleanTrue
        query[kSecMatchLimit as String] = kSecMatchLimitOne
        var result: AnyObject?
        let status = SecItemCopyMatching(query as CFDictionary, &result)
        guard status == errSecSuccess, let data = result as? Data else {
            return nil
        }
        return String(data: data, encoding: .utf8)
    }

    private func set(_ value: String, forKey key: String) {
        guard let data = value.data(using: .utf8) else { return }
        let query = baseQuery(forKey: key)
        let update: [String: Any] = [
            kSecValueData as String: data,
            kSecAttrAccessible as String: kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly,
        ]
        let status = SecItemUpdate(query as CFDictionary, update as CFDictionary)
        if status == errSecItemNotFound {
            var addQuery = query
            addQuery[kSecValueData as String] = data
            addQuery[kSecAttrAccessible as String] = kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly
            SecItemAdd(addQuery as CFDictionary, nil)
        }
    }

    private func delete(forKey key: String) {
        SecItemDelete(baseQuery(forKey: key) as CFDictionary)
    }
}
