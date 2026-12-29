@testable import AgentDeck
import XCTest

final class AgentDeckTests: XCTestCase {
    private let print = String(repeating: "ab", count: 32)

    func testOnlyALinkOfTheAppPairs() {
        let link = PairingLink(" agentdeck://pair?v=1&h=192.168.1.4,100.64.0.2&p=47620&f=\(print)&c=secret\n")
        XCTAssertEqual(link?.hosts, ["192.168.1.4", "100.64.0.2"])
        XCTAssertEqual(link?.port, 47620)
        XCTAssertEqual(link?.code, "secret")
        for bad in ["", "https://pair?v=1", "agentdeck://pair?v=2&h=a&p=1&f=\(print)&c=x", "agentdeck://pair?v=1&h=a&p=1&f=short&c=x", "agentdeck://pair?v=1&h=&p=1&f=\(print)&c=x", "agentdeck://pair?v=1&h=a&p=99999&f=\(print)&c=x"] {
            XCTAssertNil(PairingLink(bad), bad)
        }
    }

    func testMarkdownIsReadInBlocks() {
        let read = Block.read("# Titre\nUn\ndeux\n\n- a\n  suite\n  - b\n1. c\n\n> dit\n> encore\n```swift\nlet x = 1\n\n```\n| a | b |\n|---|---|\n| 1 |\n---\n**fin**")
        XCTAssertEqual(read, [
            .heading(1, "Titre"), .text("Un\ndeux"),
            .point(depth: 0, mark: "•", "a\nsuite"), .point(depth: 1, mark: "•", "b"), .point(depth: 0, mark: "1.", "c"),
            .quote("dit\nencore"), .code("let x = 1\n"), .table([["a", "b"], ["1", ""]]), .rule, .text("**fin**"),
        ])
        // Still being written.
        XCTAssertEqual(Block.read("```\nla"), [.code("la")])
        XCTAssertEqual(Block.read("#1 et 3.5"), [.text("#1 et 3.5")])
    }

    func testStepsInARowShareAFold() {
        let item = { (kind: String) in Item(kind: kind) }
        let turns = Turn.group([item("user"), item("tool"), item("tool"), item("agent"), Item(kind: "request", state: .asking), item("tool")])
        XCTAssertEqual(turns.map(\.id), [0, 1, 3, 5])
        XCTAssertEqual(turns[1].content, .steps([item("tool"), item("tool")]))
    }

    @MainActor func testAChatGrowsByItsChanges() {
        let deck = Deck()
        deck.show("conv:a")
        let hear = { (line: String) in deck.hear(Data(line.utf8)) }
        hear(#"{"type":"chat","id":"conv:a","now":"conv:a","keep":0,"earlier":false,"items":[{"kind":"user","text":"Salut"},{"kind":"agent","text":"Bon","writing":true}]}"#)
        hear(#"{"type":"chat","id":"conv:a","now":"conv:a","keep":1,"earlier":false,"items":[{"kind":"agent","text":"Bonjour"}]}"#)
        hear(#"{"type":"chat","id":"conv:b","now":"conv:b","keep":0,"earlier":false,"items":[]}"#)
        XCTAssertEqual(deck.open?.items.map(\.text), ["Salut", "Bonjour"])
        XCTAssertNil(deck.problem)
        hear(#"{"type":"live","chats":[{"nope":1}]}"#)
        XCTAssertNotNil(deck.problem)
    }

    /// A chat started from here takes its real name later: coming back from sleep must find it again.
    @MainActor func testAChatKeepsItsScreenAfterACut() {
        let deck = Deck()
        deck.show("new:1")
        let hear = { (line: String) in deck.hear(Data(line.utf8)) }
        hear(#"{"type":"chat","id":"new:1","now":"conv:a","keep":0,"earlier":false,"items":[{"kind":"user","text":"Salut"}]}"#)
        deck.askAgain()
        XCTAssertEqual(deck.open?.id, "new:1")
        XCTAssertEqual(deck.open?.loaded, true)
        hear(#"{"type":"chat","id":"conv:a","now":"conv:a","keep":0,"earlier":false,"items":[{"kind":"user","text":"Salut"},{"kind":"agent","text":"Bonjour"}]}"#)
        XCTAssertEqual(deck.open?.items.count, 2)
        deck.leave("new:1")
        XCTAssertNil(deck.open)
    }
}
