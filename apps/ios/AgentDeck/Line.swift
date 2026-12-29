import CryptoKit
import Foundation
import Network
import Security

/// What the QR code of the Mac says.
struct PairingLink: Equatable, Identifiable {
    var hosts: [String]
    var port: UInt16
    var fingerprint: String
    var code: String

    var id: String { code }

    init?(_ text: String) {
        guard let parts = URLComponents(string: text.trimmingCharacters(in: .whitespacesAndNewlines)),
              parts.scheme == "agentdeck", parts.host == "pair"
        else { return nil }
        let said = Dictionary((parts.queryItems ?? []).map { ($0.name, $0.value ?? "") }, uniquingKeysWith: { a, _ in a })
        let hosts = (said["h"] ?? "").split(separator: ",").map(String.init)
        guard said["v"] == "1", !hosts.isEmpty,
              let port = UInt16(said["p"] ?? ""),
              let fingerprint = said["f"]?.lowercased(), fingerprint.count == 64, fingerprint.allSatisfy(\.isHexDigit),
              let code = said["c"], !code.isEmpty
        else { return nil }
        self.hosts = hosts
        self.port = port
        self.fingerprint = fingerprint
        self.code = code
    }
}

/// What the phone keeps of a Mac it may talk to.
struct Pairing: Codable, Equatable {
    var hosts: [String]
    var port: UInt16
    var fingerprint: String
    var key: String
    var mac: String
}

/// Calls back the first time only. Used from one queue.
final class Once<Value>: @unchecked Sendable {
    private var call: ((Value) -> Void)?
    init(_ call: @escaping (Value) -> Void) { self.call = call }

    func callAsFunction(_ value: Value) {
        call?(value)
        call = nil
    }
}

/// An encrypted connection to the Mac: one JSON object per line, each way.
final class Line: @unchecked Sendable {
    enum Failure: Error { case unreachable, closed }

    private static let queue = DispatchQueue(label: "dev.agentdeck.line")
    private let connection: NWConnection
    private var buffer = Data()

    private init(_ connection: NWConnection) { self.connection = connection }

    /// TLS 1.3, with the very certificate the QR code named and no other: whoever answers at this
    /// address must be the Mac that was paired.
    static func secured(_ fingerprint: String) -> NWParameters {
        let tls = NWProtocolTLS.Options()
        sec_protocol_options_set_min_tls_protocol_version(tls.securityProtocolOptions, .TLSv13)
        sec_protocol_options_set_verify_block(tls.securityProtocolOptions, { _, trust, answer in
            let trust = sec_trust_copy_ref(trust).takeRetainedValue()
            guard let chain = SecTrustCopyCertificateChain(trust) as? [SecCertificate], let shown = chain.first else {
                return answer(false)
            }
            let hash = SHA256.hash(data: SecCertificateCopyData(shown) as Data)
            answer(hash.map { String(format: "%02x", $0) }.joined() == fingerprint)
        }, queue)
        let tcp = NWProtocolTCP.Options()
        tcp.noDelay = true
        // A Mac that went away without a word is noticed.
        tcp.enableKeepalive = true
        tcp.keepaliveIdle = 10
        tcp.keepaliveInterval = 5
        tcp.keepaliveCount = 3
        return NWParameters(tls: tls, tcp: tcp)
    }

    /// The first of the Mac's addresses that answers: home Wi-Fi, or Tailscale elsewhere.
    static func open(hosts: [String], port: UInt16, fingerprint: String, within seconds: Double) async throws -> Line {
        try await withThrowingTaskGroup(of: Line?.self) { group in
            for host in hosts {
                group.addTask { try? await dial(host, port, fingerprint) }
            }
            group.addTask {
                try await Task.sleep(for: .seconds(seconds))
                throw Failure.unreachable
            }
            defer { group.cancelAll() }
            var left = hosts.count
            while let line = try await group.next() {
                if let line { return line }
                left -= 1
                if left == 0 { break }
            }
            throw Failure.unreachable
        }
    }

    private static func dial(_ host: String, _ port: UInt16, _ fingerprint: String) async throws -> Line {
        let connection = NWConnection(host: .init(host), port: .init(rawValue: port)!, using: secured(fingerprint))
        return try await withTaskCancellationHandler {
            try await withCheckedThrowingContinuation { (next: CheckedContinuation<Line, Error>) in
                let answer = Once<Result<Line, Error>> { next.resume(with: $0) }
                connection.stateUpdateHandler = { state in
                    switch state {
                    case .ready:
                        answer(.success(Line(connection)))
                    case .failed, .waiting(.posix(.ECONNREFUSED)), .waiting(.tls):
                        answer(.failure(Failure.unreachable))
                        connection.cancel()
                    case .cancelled:
                        answer(.failure(CancellationError()))
                    default: break
                    }
                }
                connection.start(queue: queue)
            }
        } onCancel: {
            // Too late for a connection that was picked: it is ready, and belongs to its `Line`.
            queue.async { if connection.state != .ready { connection.cancel() } }
        }
    }

    func say(_ message: [String: Any]) {
        guard var data = try? JSONSerialization.data(withJSONObject: message) else { return }
        data.append(0x0A)
        connection.send(content: data, completion: .contentProcessed { _ in })
    }

    /// Everything the Mac says, until one of the two hangs up.
    func heard() -> AsyncThrowingStream<Data, Error> {
        AsyncThrowingStream { stream in
            stream.onTermination = { [connection] _ in connection.cancel() }
            Self.queue.async { self.listen(stream) }
        }
    }

    private func listen(_ stream: AsyncThrowingStream<Data, Error>.Continuation) {
        connection.receive(minimumIncompleteLength: 1, maximumLength: 1 << 18) { data, _, ended, error in
            if let data {
                var from = self.buffer.count
                self.buffer.append(data)
                while let end = self.buffer[(self.buffer.startIndex + from)...].firstIndex(of: 0x0A) {
                    stream.yield(self.buffer.subdata(in: self.buffer.startIndex..<end))
                    self.buffer = self.buffer.subdata(in: (end + 1)..<self.buffer.endIndex)
                    from = 0
                }
            }
            if ended || error != nil { return stream.finish(throwing: Failure.closed) }
            self.listen(stream)
        }
    }

    func close() { connection.cancel() }
}
