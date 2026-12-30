import Foundation
import Observation
import UIKit

/// The Mac, as this phone knows it.
@Observable @MainActor
final class Deck {
    enum Link: Equatable { case connecting, online, offline }

    private(set) var pairing: Pairing?
    private(set) var link = Link.connecting
    /// The Mac does not know this phone any more.
    private(set) var removed = false
    private(set) var home = Home()
    private(set) var live: [LiveChat] = []
    private(set) var servers: [DevServer] = []
    private(set) var chats: [Chat] = []
    private(set) var open: OpenChat?
    /// A chat started from here, to show.
    var started: String?
    var problem: String?

    struct OpenChat {
        /// What the screen calls it, for as long as it shows it.
        var id: String
        /// What the Mac was asked for: it names its messages with it.
        var asked: String
        /// What the conversation is called now.
        var now: String
        var items: [Item] = []
        var earlier = false
        var loaded = false
        var closed = false
    }

    @ObservationIgnored private var line: Line?
    @ObservationIgnored private var work: Task<Void, Never>?

    init() { pairing = Keychain.load() }

    // MARK: connection

    /// The app is on screen: be connected as long as it is.
    func wake() {
        guard pairing != nil, work == nil else { return }
        link = .connecting
        work = Task { await stayConnected() }
    }

    func rest() {
        work?.cancel()
        work = nil
        line?.close()
        line = nil
    }

    private func stayConnected() async {
        var pause = 1.0
        while !Task.isCancelled, let pairing {
            if let line = try? await Line.open(hosts: pairing.hosts, port: pairing.port, fingerprint: pairing.fingerprint, within: 8) {
                line.say(["key": pairing.key])
                if await talk(line) { pause = 1 }
                line.close()
            }
            if Task.isCancelled || self.pairing == nil { return }
            link = .offline
            try? await Task.sleep(for: .seconds(pause))
            pause = min(pause * 2, 10)
        }
    }

    /// Listen until the connection ends. True when the Mac let us in.
    private func talk(_ line: Line) async -> Bool {
        var welcome = false
        let pulse = Task {
            while !Task.isCancelled {
                try? await Task.sleep(for: .seconds(20))
                line.say(["ping": 1])
            }
        }
        defer {
            pulse.cancel()
            if self.line === line { self.line = nil }
        }
        do {
            for try await data in line.heard() {
                if Task.isCancelled { break }
                if welcome {
                    hear(data)
                    continue
                }
                let answer = try JSONDecoder().decode(Answer.self, from: data)
                if answer.refused == "key" {
                    forget()
                    removed = true
                }
                guard answer.refused == nil else { break }
                welcome = true
                self.line = line
                link = .online
                askAgain()
            }
        } catch {}
        return welcome
    }

    private struct Answer: Decodable {
        var key: String?
        var mac: String?
        var refused: String?
    }

    enum PairingFailure: Error { case unreachable, refused }

    /// Use a QR code: the Mac gives a key in exchange, and this phone keeps it.
    func pair(_ code: PairingLink) async throws {
        // Long enough to answer iOS when it asks for the local network.
        guard let line = try? await Line.open(hosts: code.hosts, port: code.port, fingerprint: code.fingerprint, within: 25) else {
            throw PairingFailure.unreachable
        }
        defer { line.close() }
        line.say(["pair": code.code, "name": UIDevice.current.name])
        for try await data in line.heard() {
            let answer = try JSONDecoder().decode(Answer.self, from: data)
            guard let key = answer.key else { throw PairingFailure.refused }
            rest()
            let new = Pairing(hosts: code.hosts, port: code.port, fingerprint: code.fingerprint, key: key, mac: answer.mac ?? "Mac")
            forget()
            Keychain.save(new)
            pairing = new
            removed = false
            wake()
            return
        }
        throw PairingFailure.unreachable
    }

    func forget() {
        rest()
        Keychain.save(nil)
        pairing = nil
        home = Home()
        live = []
        servers = []
        chats = []
        open = nil
    }

    // MARK: what the Mac says

    private struct Kind: Decodable { var type: String }
    private struct Live: Decodable { var chats: [LiveChat] }
    private struct Servers: Decodable { var servers: [DevServer] }
    private struct Started: Decodable { var chat: String }
    private struct Problem: Decodable { var text: String }
    private struct News: Decodable {
        var id: String
        var now: String
        var keep: Int
        var items: [Item]
        var earlier: Bool
    }

    func hear(_ data: Data) {
        let read = JSONDecoder()
        guard let kind = try? read.decode(Kind.self, from: data).type else { return }
        do {
            switch kind {
            case "home":
                let new = try read.decode(Home.self, from: data)
                Words.english = new.language == "en"
                home = new
                keepAddresses(new.hosts)
                sortChats()
            case "live":
                live = try read.decode(Live.self, from: data).chats
                sortChats()
            case "servers":
                servers = try read.decode(Servers.self, from: data).servers
            case "chat":
                let news = try read.decode(News.self, from: data)
                guard var chat = open, chat.asked == news.id else { return }
                chat.items = Array(chat.items.prefix(news.keep)) + news.items
                chat.now = news.now
                chat.earlier = news.earlier
                chat.loaded = true
                open = chat
            case "closed": open?.closed = true
            case "started": started = try read.decode(Started.self, from: data).chat
            case "problem": problem = try read.decode(Problem.self, from: data).text
            default: break
            }
        } catch {
            problem = t("Le Mac et l'iPhone n'ont pas la même version d'AgentDeck.", "The Mac and the iPhone run different versions of AgentDeck.")
        }
    }

    /// The Mac's addresses change with the network it is on.
    private func keepAddresses(_ hosts: [String]) {
        guard var known = pairing, !hosts.isEmpty else { return }
        known.hosts = hosts + known.hosts.filter { !hosts.contains($0) }.prefix(6)
        if known != pairing {
            pairing = known
            Keychain.save(known)
        }
    }

    private func sortChats() {
        var rows = live.map {
            Chat(id: $0.id, project: $0.project, title: $0.title, agent: $0.agent, updated: $0.updated, branch: $0.branch, parent: $0.parent, live: $0)
        }
        let here = Set(rows.map(\.id))
        rows += home.chats.filter { !here.contains($0.id) }.map {
            Chat(id: $0.id, project: $0.project, title: $0.title, agent: $0.agent, updated: $0.updated, branch: $0.branch, parent: $0.parent)
        }
        rows.sort { $0.updated > $1.updated }
        if rows != chats { chats = rows }
    }

    func project(_ id: String?) -> Project? { home.projects.first { $0.id == id } }
    func chat(_ id: String?) -> Chat? { chats.first { $0.id == id } }

    // MARK: what the user asks

    @discardableResult
    private func ask(_ op: String, _ more: [String: Any] = [:]) -> Bool {
        guard let line, link == .online else {
            problem = t("Pas connecté au Mac.", "Not connected to the Mac.")
            return false
        }
        line.say(more.merging(["op": op]) { a, _ in a })
        return true
    }

    func show(_ chat: String) {
        open = OpenChat(id: chat, asked: chat, now: chat)
        if link == .online { ask("open", ["chat": chat]) }
    }

    /// After a cut: the chat may have another name since, and what is on screen stays until the Mac answers.
    func askAgain() {
        guard let now = open?.now else { return }
        open?.asked = now
        ask("open", ["chat": now])
    }

    func leave(_ chat: String) {
        guard open?.id == chat else { return }
        self.open = nil
        if link == .online { ask("close") }
    }

    func earlier() { ask("more") }
    func send(_ text: String, to chat: String) -> Bool { ask("send", ["chat": chat, "text": text]) }
    func stop(_ chat: String) -> Bool { ask("stop", ["chat": chat]) }

    func start(project: String, agent: String, model: String?, permission: String, text: String) -> Bool {
        ask("new", ["project": project, "agent": agent, "model": model ?? "", "permission": permission, "text": text])
    }

    func decide(_ request: String, in chat: String, _ decision: String, why: String = "") {
        ask("decide", ["chat": chat, "request": request, "decision": decision, "why": why])
    }

    func answer(_ request: String, in chat: String, _ answers: [[String]]) {
        ask("answer", ["chat": chat, "request": request, "answers": answers])
    }
}
