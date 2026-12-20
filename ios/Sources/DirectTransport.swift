import CryptoKit
import Foundation
import Network
import Security

enum DirectTransportError: Error {
    case denied
    case identityChanged
    case offline(String)
    case frameTooLarge
}

private final class PinMismatchFlag: @unchecked Sendable {
    private let lock = NSLock()
    private var mismatched = false

    func markMismatch() {
        lock.lock()
        mismatched = true
        lock.unlock()
    }

    var isMismatched: Bool {
        lock.lock()
        defer { lock.unlock() }
        return mismatched
    }
}

private func constantTimeHexEqual(_ a: String, _ b: String) -> Bool {
    let ab = Array(a.utf8)
    let bb = Array(b.utf8)
    guard ab.count == bb.count else { return false }
    var diff: UInt8 = 0
    for i in 0..<ab.count {
        diff |= ab[i] ^ bb[i]
    }
    return diff == 0
}

/// Low-level pinned TLS 1.3 connection implementing ACE's 4-byte big-endian
/// length-delimited JSON wire protocol (matching `DirectTransport.java` and `internet.rs`).
final class DirectConnection: @unchecked Sendable {
    static let maxOutgoingBytes = 512 * 1024
    static let maxIncomingBytes = 16 * 1024 * 1024

    private let connection: NWConnection
    private let queue: DispatchQueue

    private init(connection: NWConnection, queue: DispatchQueue) {
        self.connection = connection
        self.queue = queue
    }

    static func connect(
        endpoint: HostEndpoint,
        pin: String,
        deviceSecret: String,
        invite: String?
    ) async throws -> DirectConnection {
        let queue = DispatchQueue(label: "sh.ace.controller.direct.tls", qos: .userInitiated)
        let pinFlag = PinMismatchFlag()

        let tlsOptions = NWProtocolTLS.Options()
        sec_protocol_options_set_min_tls_protocol_version(tlsOptions.securityProtocolOptions, .TLSv12)
        sec_protocol_options_set_verify_block(
            tlsOptions.securityProtocolOptions,
            { _, trust, completion in
                let secTrust = sec_trust_copy_ref(trust).takeRetainedValue()
                guard let chain = SecTrustCopyCertificateChain(secTrust) as? [SecCertificate],
                      let leaf = chain.first else {
                    pinFlag.markMismatch()
                    completion(false)
                    return
                }
                let der = SecCertificateCopyData(leaf) as Data
                let digest = SHA256.hash(data: der).map { String(format: "%02x", $0) }.joined()
                if constantTimeHexEqual(digest, pin) {
                    completion(true)
                } else {
                    pinFlag.markMismatch()
                    completion(false)
                }
            },
            queue
        )

        let tcpOptions = NWProtocolTCP.Options()
        tcpOptions.noDelay = true
        tcpOptions.connectionTimeout = 5

        let params = NWParameters(tls: tlsOptions, tcp: tcpOptions)
        guard let nwPort = NWEndpoint.Port(rawValue: endpoint.port) else {
            throw DirectTransportError.offline("Invalid port")
        }
        let nwHost = NWEndpoint.Host(endpoint.host)
        let conn = NWConnection(host: nwHost, port: nwPort, using: params)

        try await waitForReady(conn, queue: queue, pinFlag: pinFlag, timeoutSeconds: 5.5)

        let transport = DirectConnection(connection: conn, queue: queue)
        do {
            // Send credentials ONLY after pinned TLS certificate verification succeeded.
            var handshake: [String: Any] = ["v": 1, "device": deviceSecret]
            if let invite {
                handshake["invite"] = invite
            }
            let data = try JSONSerialization.data(withJSONObject: handshake)
            guard let json = String(data: data, encoding: .utf8) else {
                throw DirectTransportError.offline("Handshake encoding failed")
            }
            try await transport.writeFrame(json)

            let reply = try await transport.readFrame()
            if reply == "{\"denied\":true}" {
                transport.close()
                throw DirectTransportError.denied
            }
            guard reply == "{\"ready\":true}" else {
                transport.close()
                throw DirectTransportError.offline("Unexpected handshake reply")
            }
            return transport
        } catch {
            transport.close()
            if pinFlag.isMismatched {
                throw DirectTransportError.identityChanged
            }
            throw error
        }
    }

    private static func waitForReady(
        _ conn: NWConnection,
        queue: DispatchQueue,
        pinFlag: PinMismatchFlag,
        timeoutSeconds: Double
    ) async throws {
        try await withCheckedThrowingContinuation { (cont: CheckedContinuation<Void, Error>) in
            let lock = NSLock()
            var settled = false

            let finish: (Result<Void, Error>) -> Void = { result in
                lock.lock()
                guard !settled else {
                    lock.unlock()
                    return
                }
                settled = true
                lock.unlock()
                conn.stateUpdateHandler = nil
                switch result {
                case .success:
                    cont.resume()
                case .failure(let err):
                    conn.cancel()
                    cont.resume(throwing: err)
                }
            }

            conn.stateUpdateHandler = { state in
                switch state {
                case .ready:
                    finish(.success(()))
                case .failed(let nwErr):
                    if pinFlag.isMismatched {
                        finish(.failure(DirectTransportError.identityChanged))
                    } else {
                        finish(.failure(DirectTransportError.offline(nwErr.localizedDescription)))
                    }
                case .waiting(let nwErr):
                    if pinFlag.isMismatched {
                        finish(.failure(DirectTransportError.identityChanged))
                    } else {
                        finish(.failure(DirectTransportError.offline(nwErr.localizedDescription)))
                    }
                case .cancelled:
                    finish(.failure(DirectTransportError.offline("Connection cancelled")))
                default:
                    break
                }
            }

            conn.start(queue: queue)

            queue.asyncAfter(deadline: .now() + timeoutSeconds) {
                finish(.failure(DirectTransportError.offline("Connection timed out")))
            }
        }
    }

    func writeFrame(_ json: String) async throws {
        let payload = Data(json.utf8)
        guard payload.count <= Self.maxOutgoingBytes else {
            throw DirectTransportError.frameTooLarge
        }
        var header = UInt32(payload.count).bigEndian
        var framed = Data(capacity: 4 + payload.count)
        withUnsafeBytes(of: &header) { framed.append(contentsOf: $0) }
        framed.append(payload)

        try await withCheckedThrowingContinuation { (cont: CheckedContinuation<Void, Error>) in
            connection.send(content: framed, completion: .contentProcessed { error in
                if let error {
                    cont.resume(throwing: DirectTransportError.offline(error.localizedDescription))
                } else {
                    cont.resume()
                }
            })
        }
    }

    func readFrame() async throws -> String {
        let headerData = try await receiveExact(4)
        let length = headerData.withUnsafeBytes { raw -> UInt32 in
            let b0 = UInt32(raw[0]) << 24
            let b1 = UInt32(raw[1]) << 16
            let b2 = UInt32(raw[2]) << 8
            let b3 = UInt32(raw[3])
            return b0 | b1 | b2 | b3
        }
        guard length >= 1, Int(length) <= Self.maxIncomingBytes else {
            throw DirectTransportError.offline("Invalid frame size \(length)")
        }
        let bodyData = try await receiveExact(Int(length))
        guard let text = String(data: bodyData, encoding: .utf8) else {
            throw DirectTransportError.offline("Invalid UTF-8 frame")
        }
        return text
    }

    private func receiveExact(_ count: Int) async throws -> Data {
        var buffer = Data(capacity: count)
        while buffer.count < count {
            let remaining = count - buffer.count
            let chunk: Data = try await withCheckedThrowingContinuation { cont in
                connection.receive(minimumIncompleteLength: 1, maximumLength: remaining) { data, _, isComplete, error in
                    if let error {
                        cont.resume(throwing: DirectTransportError.offline(error.localizedDescription))
                    } else if let data, !data.isEmpty {
                        cont.resume(returning: data)
                    } else if isComplete {
                        cont.resume(throwing: DirectTransportError.offline("EOF"))
                    } else {
                        cont.resume(throwing: DirectTransportError.offline("Empty read"))
                    }
                }
            }
            buffer.append(chunk)
        }
        return buffer
    }

    func close() {
        connection.cancel()
    }
}

/// Manages a Direct TLS session with endpoint -> local fallback, bounded send queue,
/// and Swift-side completion notifications for backgrounded turns.
final class DirectSessionManager: @unchecked Sendable {
    private let config: DirectConfig
    private let onStateAndFrame: @Sendable (_ payload: String, _ host: String, _ isLocal: Bool) -> Void

    private let stateLock = NSLock()
    private var stopped = false
    private var connecting = false
    private var usingLocal = false
    private var invite: String?
    private var secret: String
    private var activeConnection: DirectConnection?
    private var sendQueue: [String] = []
    private var flushing = false

    init(
        config: DirectConfig,
        onStateAndFrame: @escaping @Sendable (_ payload: String, _ host: String, _ isLocal: Bool) -> Void
    ) {
        self.config = config
        self.invite = config.invite
        if let existing = KeychainStore.shared.deviceSecret(forPin: config.pin), config.invite == nil {
            self.secret = existing
        } else {
            self.secret = KeychainStore.generateDeviceSecret()
        }
        self.onStateAndFrame = onStateAndFrame
    }

    var currentHost: String {
        stateLock.lock()
        defer { stateLock.unlock() }
        return (usingLocal ? config.local?.raw : nil) ?? config.endpoint.raw
    }

    var isLocal: Bool {
        stateLock.lock()
        defer { stateLock.unlock() }
        return usingLocal
    }

    func connect() {
        stateLock.lock()
        if stopped || connecting {
            stateLock.unlock()
            return
        }
        connecting = true
        stateLock.unlock()

        Task.detached(priority: .userInitiated) { [weak self] in
            await self?.runSession()
        }
    }

    func disconnect() {
        stateLock.lock()
        let conn = activeConnection
        activeConnection = nil
        sendQueue.removeAll()
        stateLock.unlock()
        conn?.close()
    }

    func stop() {
        stateLock.lock()
        stopped = true
        let conn = activeConnection
        activeConnection = nil
        sendQueue.removeAll()
        stateLock.unlock()
        conn?.close()
    }

    func enqueueSend(_ payload: String) -> Bool {
        guard payload.utf8.count <= DirectConnection.maxOutgoingBytes else { return false }
        stateLock.lock()
        guard !stopped, activeConnection != nil, sendQueue.count < 32 else {
            stateLock.unlock()
            return false
        }
        sendQueue.append(payload)
        let shouldStartFlush = !flushing
        if shouldStartFlush {
            flushing = true
        }
        stateLock.unlock()

        if shouldStartFlush {
            Task.detached(priority: .userInitiated) { [weak self] in
                await self?.flushOutgoing()
            }
        }
        return true
    }

    private func flushOutgoing() async {
        while true {
            stateLock.lock()
            guard !stopped, let conn = activeConnection, !sendQueue.isEmpty else {
                flushing = false
                stateLock.unlock()
                return
            }
            let next = sendQueue.removeFirst()
            stateLock.unlock()

            do {
                try await conn.writeFrame(next)
            } catch {
                conn.close()
                stateLock.lock()
                flushing = false
                sendQueue.removeAll()
                stateLock.unlock()
                return
            }
        }
    }

    private func dial() async throws -> (DirectConnection, Bool) {
        let currentSecret: String
        let currentInvite: String?
        stateLock.lock()
        currentSecret = secret
        currentInvite = invite
        stateLock.unlock()

        do {
            let conn = try await DirectConnection.connect(
                endpoint: config.endpoint,
                pin: config.pin,
                deviceSecret: currentSecret,
                invite: currentInvite
            )
            return (conn, false)
        } catch DirectTransportError.denied {
            throw DirectTransportError.denied
        } catch DirectTransportError.identityChanged {
            throw DirectTransportError.identityChanged
        } catch {
            guard let local = config.local else { throw error }
            let conn = try await DirectConnection.connect(
                endpoint: local,
                pin: config.pin,
                deviceSecret: currentSecret,
                invite: currentInvite
            )
            return (conn, true)
        }
    }

    private func runSession() async {
        var reason = "offline"
        var conn: DirectConnection? = nil
        do {
            let (established, local) = try await dial()
            conn = established

            stateLock.lock()
            if stopped {
                stateLock.unlock()
                established.close()
                return
            }
            usingLocal = local
            invite = nil
            activeConnection = established
            sendQueue.removeAll()
            let persistedSecret = secret
            let host = (local ? config.local?.raw : nil) ?? config.endpoint.raw
            KeychainStore.shared.saveDeviceSecret(persistedSecret, forPin: config.pin)
            KeychainStore.shared.saveHost(config.savedURLString)
            stateLock.unlock()

            onStateAndFrame("ready", host, local)

            while true {
                stateLock.lock()
                let isStopped = stopped
                stateLock.unlock()
                if isStopped { break }

                let line = try await established.readFrame()
                NotificationManager.shared.maybeNotifyDirectEvent(line, hostID: config.pin)
                onStateAndFrame(line, host, local)
            }
        } catch DirectTransportError.denied {
            reason = "denied"
        } catch DirectTransportError.identityChanged {
            reason = "identity"
        } catch {
            reason = "offline"
        }

        conn?.close()
        stateLock.lock()
        activeConnection = nil
        sendQueue.removeAll()
        connecting = false
        let isStopped = stopped
        let host = (usingLocal ? config.local?.raw : nil) ?? config.endpoint.raw
        let local = usingLocal
        stateLock.unlock()

        if !isStopped {
            onStateAndFrame(reason, host, local)
        }
    }
}
