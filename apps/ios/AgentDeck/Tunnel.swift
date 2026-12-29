import Foundation
import Network

/// A port of the Mac, on this phone: what connects to it here talks to the dev server there,
/// through the encrypted link. Pages, their scripts and their live reload work as on the Mac.
final class Tunnel: @unchecked Sendable {
    private let pairing: Pairing
    private let port: UInt16
    private let queue = DispatchQueue(label: "dev.agentdeck.tunnel")
    private var listener: NWListener?
    private var pipes: [ObjectIdentifier: (NWConnection, NWConnection)] = [:]
    private var closed = false

    init(_ pairing: Pairing, port: UInt16) {
        self.pairing = pairing
        self.port = port
    }

    /// Port to use on this phone: the same one when it is free, so that a page finds its other
    /// servers where it expects them.
    func open() async -> UInt16? {
        for local in [port, 0] where local == 0 || local >= 1024 {
            if let got = await listen(on: local) { return got }
        }
        return nil
    }

    private func listen(on local: UInt16) async -> UInt16? {
        let parameters = NWParameters.tcp
        // Only this phone, never the network it is on.
        parameters.requiredLocalEndpoint = .hostPort(host: "127.0.0.1", port: .init(rawValue: local) ?? .any)
        guard let listener = try? NWListener(using: parameters) else { return nil }
        listener.newConnectionHandler = { [weak self] in self?.join($0) }
        return await withCheckedContinuation { next in
            let answer = Once<UInt16?> { next.resume(returning: $0) }
            listener.stateUpdateHandler = { [weak self] state in
                switch state {
                case .ready:
                    if self?.closed == true { listener.cancel() } else { self?.listener = listener }
                    answer(listener.port?.rawValue)
                case .failed, .waiting, .cancelled:
                    answer(nil)
                    listener.stateUpdateHandler = nil
                    listener.cancel()
                default: break
                }
            }
            listener.start(queue: queue)
        }
    }

    func close() {
        queue.async { [self] in
            closed = true
            listener?.cancel()
            for (page, mac) in pipes.values {
                page.cancel()
                mac.cancel()
            }
            pipes = [:]
        }
    }

    /// One connection of the page, joined to one with the Mac.
    private func join(_ page: NWConnection) {
        dial(pairing.hosts) { [self] mac in
            guard let mac, !closed else {
                page.cancel()
                mac?.cancel()
                return
            }
            let id = ObjectIdentifier(page)
            pipes[id] = (page, mac)
            var ends = 0
            let done = { [self] (broken: Bool) in
                ends += 1
                if broken || ends == 2 {
                    page.cancel()
                    mac.cancel()
                    pipes[id] = nil
                }
            }
            page.start(queue: queue)
            hello(mac) { [self] rest in
                guard let rest else { return done(true) }
                if !rest.isEmpty { page.send(content: rest, completion: .idempotent) }
                pump(page, mac, done)
                pump(mac, page, done)
            }
        }
    }

    /// The first address that answers.
    private func dial(_ hosts: [String], _ found: @escaping (NWConnection?) -> Void) {
        let all = hosts.map { NWConnection(host: .init($0), port: .init(rawValue: pairing.port)!, using: Line.secured(pairing.fingerprint)) }
        var answer: ((NWConnection?) -> Void)? = found
        let settle = { (won: NWConnection?) in
            guard let tell = answer else { return }
            answer = nil
            for other in all where other !== won {
                other.stateUpdateHandler = nil
                other.cancel()
            }
            won?.stateUpdateHandler = nil
            tell(won)
        }
        for connection in all {
            connection.stateUpdateHandler = { if case .ready = $0 { settle(connection) } }
            connection.start(queue: queue)
        }
        queue.asyncAfter(deadline: .now() + 8) { settle(nil) }
    }

    /// Say who we are and which port; what follows the answer already belongs to the page.
    private func hello(_ mac: NWConnection, _ then: @escaping (Data?) -> Void) {
        let line = try! JSONSerialization.data(withJSONObject: ["key": pairing.key, "tunnel": Int(port)]) + [0x0A]
        mac.send(content: line, completion: .contentProcessed { _ in })
        var got = Data()
        func read() {
            mac.receive(minimumIncompleteLength: 1, maximumLength: 1 << 16) { data, _, ended, error in
                got.append(data ?? Data())
                if let end = got.firstIndex(of: 0x0A) {
                    let answer = (try? JSONSerialization.jsonObject(with: got[..<end])) as? [String: Any]
                    return then(answer?["tunnel"] == nil ? nil : got.subdata(in: (end + 1)..<got.endIndex))
                }
                if ended || error != nil || got.count > 4096 { return then(nil) }
                read()
            }
        }
        read()
    }

    private func pump(_ from: NWConnection, _ to: NWConnection, _ done: @escaping (Bool) -> Void) {
        from.receive(minimumIncompleteLength: 1, maximumLength: 1 << 16) { [self] data, _, ended, error in
            if error != nil { return done(true) }
            if ended {
                to.send(content: data, contentContext: .finalMessage, isComplete: true, completion: .contentProcessed { done($0 != nil) })
                return
            }
            // The next piece once this one has left: a slow side slows the other, memory stays flat.
            to.send(content: data, completion: .contentProcessed { [self] failed in
                if failed != nil { done(true) } else { pump(from, to, done) }
            })
        }
    }
}
