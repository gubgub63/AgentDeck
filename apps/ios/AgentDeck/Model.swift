import Foundation

// What the Mac says. The words come written, in its language.

struct Home: Decodable {
    var language = "fr"
    var colors = Colors()
    var projects: [Project] = []
    var chats: [PastChat] = []
    var agents: [Agent] = []
    var permissions: [Permission] = []
    var project: String?
    var agent: String?
    var hosts: [String] = []

    struct Colors: Decodable {
        var dark: [String: String?] = [:]
        var light: [String: String?] = [:]
    }
}

struct Project: Decodable, Identifiable, Equatable {
    var id: String
    var name: String
    var planet: String
    var branch: String?
}

struct PastChat: Decodable {
    var id: String
    var project: String
    var title: String
    var agent: String
    var updated: Int64
    var branch: String?
    var parent: String?
}

struct Agent: Decodable, Identifiable {
    var id: String
    var name: String
    var model: String?
    var models: [Model]

    struct Model: Decodable, Identifiable {
        var id: String
        var name: String
    }
}

struct Permission: Decodable, Identifiable {
    var id: String
    var icon: String
    var name: String
    var note: String
}

enum Mood: String, Decodable {
    case idle, working, asking, error, done, waiting, stopped, pending, active
}

struct LiveChat: Decodable, Identifiable, Equatable {
    var id: String
    var project: String?
    var title: String
    var agent: String?
    var model: String?
    var updated: Int64
    var branch: String?
    var parent: String?
    var state: Mood
    var snippet: String
    var doing: Doing?
    var since: Int64?
    var members: [Member]
    var tasks: [Step]
    var request: Item?
    var permission: String
    var queued: Int

    struct Doing: Decodable, Equatable {
        var label: String
        var detail: String?
        var live: Bool
        var color: String
    }

    struct Member: Decodable, Equatable {
        var agent: String
        var model: String?
        var name: String
        var state: Mood
        var since: Int64?
        var chat: String?
    }

    struct Step: Decodable, Equatable {
        var text: String
        var state: Mood
    }

    /// Something happens in it, or waits for the user.
    var busy: Bool { since != nil || state == .working || state == .asking }
}

struct DevServer: Decodable, Identifiable, Equatable, Hashable {
    var project: String
    var port: UInt16
    var program: String
    var id: UInt16 { port }
}

/// One thing in a conversation.
struct Item: Decodable, Equatable {
    var kind: String
    var text: String?
    var writing: Bool?
    // A step of the agent.
    var icon: String?
    var name: String?
    var state: Mood?
    var output: String?
    var added: Int?
    var removed: Int?
    // Something it asks.
    var request: String?
    var label: String?
    var why: String?
    var plan: String?
    var questions: [Question]?

    struct Question: Decodable, Equatable {
        var text: String
        var options: [Option]
        var multi: Bool
        var secret: Bool
        var answers: [String]?

        struct Option: Decodable, Equatable {
            var name: String
            var note: String?
        }
    }
}

/// A row of the list: a conversation, with its agent if it has one.
struct Chat: Identifiable, Equatable {
    var id: String
    var project: String?
    var title: String
    var agent: String?
    var updated: Int64
    var branch: String?
    var parent: String?
    var live: LiveChat?
}
