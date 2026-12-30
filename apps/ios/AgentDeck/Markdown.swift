import SwiftUI

/// What an agent writes, in blocks.
enum Block: Equatable {
    case text(String)
    case heading(Int, String)
    case point(depth: Int, mark: String, String)
    case quote(String)
    case code(String)
    case table([[String]])
    case rule

    static func read(_ source: String) -> [Block] {
        var out: [Block] = []
        var words: [String] = []
        let flush = {
            if !words.isEmpty { out.append(.text(words.joined(separator: "\n"))) }
            words = []
        }
        var lines = source.components(separatedBy: "\n")[...]
        while let line = lines.popFirst() {
            let bare = line.trimmingCharacters(in: .whitespaces)
            if let fence = ["```", "~~~"].first(where: bare.hasPrefix) {
                flush()
                var code: [String] = []
                while let next = lines.popFirst(), !next.trimmingCharacters(in: .whitespaces).hasPrefix(fence) { code.append(next) }
                out.append(.code(code.joined(separator: "\n")))
            } else if bare.isEmpty {
                flush()
            } else if let level = heading(bare) {
                flush()
                out.append(.heading(level, bare.drop { $0 == "#" }.trimmingCharacters(in: .whitespaces)))
            } else if bare.count >= 3, let c = bare.first, "-*_".contains(c), bare.allSatisfy({ $0 == c || $0 == " " }) {
                flush()
                out.append(.rule)
            } else if bare.hasPrefix("|"), let under = lines.first, isDivider(under) {
                flush()
                lines.removeFirst()
                var rows = [cells(bare)]
                while let next = lines.first?.trimmingCharacters(in: .whitespaces), next.hasPrefix("|") {
                    rows.append(cells(next))
                    lines.removeFirst()
                }
                let width = rows.map(\.count).max() ?? 0
                out.append(.table(rows.map { $0 + Array(repeating: "", count: width - $0.count) }))
            } else if bare.hasPrefix(">") {
                flush()
                let said = bare.dropFirst().trimmingCharacters(in: .whitespaces)
                if case let .quote(before)? = out.last {
                    out[out.count - 1] = .quote(before + "\n" + said)
                } else {
                    out.append(.quote(said))
                }
            } else if let (mark, rest) = point(bare) {
                flush()
                let indent = line.prefix { $0 == " " || $0 == "\t" }.reduce(0) { $0 + ($1 == "\t" ? 4 : 1) }
                out.append(.point(depth: min(indent / 2, 4), mark: mark, rest))
            } else if case let .point(depth, mark, before)? = out.last, words.isEmpty, line.hasPrefix("  ") {
                out[out.count - 1] = .point(depth: depth, mark: mark, before + "\n" + bare)
            } else {
                words.append(bare)
            }
        }
        flush()
        return out
    }

    private static func heading(_ line: String) -> Int? {
        let level = line.prefix { $0 == "#" }.count
        return (1...6).contains(level) && line.dropFirst(level).hasPrefix(" ") ? level : nil
    }

    private static func point(_ line: String) -> (String, String)? {
        for (box, mark) in [("- [ ] ", "☐"), ("- [x] ", "☑"), ("- [X] ", "☑")] where line.hasPrefix(box) {
            return (mark, String(line.dropFirst(box.count)))
        }
        if let c = line.first, "-*+".contains(c), line.dropFirst().hasPrefix(" ") {
            return ("•", line.dropFirst(2).trimmingCharacters(in: .whitespaces))
        }
        let number = line.prefix { $0.isNumber }
        let after = line.dropFirst(number.count)
        guard (1...3).contains(number.count), after.hasPrefix(". ") || after.hasPrefix(") ") else { return nil }
        return ("\(number).", after.dropFirst(2).trimmingCharacters(in: .whitespaces))
    }

    private static func isDivider(_ line: String) -> Bool {
        let bare = line.trimmingCharacters(in: .whitespaces)
        return bare.hasPrefix("|") && bare.contains("-") && bare.allSatisfy { "|-: ".contains($0) }
    }

    private static func cells(_ line: String) -> [String] {
        var line = line[...]
        if line.hasPrefix("|") { line = line.dropFirst() }
        if line.hasSuffix("|") { line = line.dropLast() }
        return line.split(separator: "|", omittingEmptySubsequences: false).map { $0.trimmingCharacters(in: .whitespaces) }
    }
}

struct MarkdownView: View, Equatable {
    var source: String
    @Environment(\.palette) private var palette

    nonisolated static func == (a: Self, b: Self) -> Bool { a.source == b.source }

    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            ForEach(Array(Block.read(source).enumerated()), id: \.offset) { _, block in view(block) }
        }
        .font(.body)
        .foregroundStyle(palette.text)
        .lineSpacing(3)
        .frame(maxWidth: .infinity, alignment: .leading)
        .textSelection(.enabled)
    }

    @ViewBuilder private func view(_ block: Block) -> some View {
        switch block {
        case let .text(text): inline(text)
        case let .heading(level, text):
            inline(text).font(level == 1 ? .title2.bold() : level == 2 ? .title3.bold() : .headline).padding(.top, 4)
        case let .point(depth, mark, text):
            HStack(alignment: .firstTextBaseline, spacing: 8) {
                Text(mark).foregroundStyle(palette.faint).monospacedDigit()
                inline(text)
            }
            .padding(.leading, CGFloat(depth) * 14)
        case let .quote(text):
            inline(text).foregroundStyle(palette.muted).padding(.leading, 12)
                .overlay(alignment: .leading) { Capsule().fill(palette.border).frame(width: 3) }
        case let .code(text): CodeBox(text: text)
        case let .table(rows): table(rows)
        case .rule: Rectangle().fill(palette.border).frame(height: 1)
        }
    }

    private func table(_ rows: [[String]]) -> some View {
        ScrollView(.horizontal, showsIndicators: false) {
            Grid(alignment: .topLeading, horizontalSpacing: 16, verticalSpacing: 8) {
                ForEach(Array(rows.enumerated()), id: \.offset) { i, row in
                    GridRow {
                        ForEach(Array(row.enumerated()), id: \.offset) { _, cell in
                            inline(cell).frame(maxWidth: 220, alignment: .leading).fontWeight(i == 0 ? .semibold : nil)
                        }
                    }
                    if i == 0 { Rectangle().fill(palette.border).frame(height: 1) }
                }
            }
            .font(.subheadline)
            .padding(12)
        }
        .card(palette)
    }

    private func inline(_ text: String) -> Text {
        let options = AttributedString.MarkdownParsingOptions(interpretedSyntax: .inlineOnlyPreservingWhitespace)
        guard var said = try? AttributedString(markdown: text, options: options) else { return Text(text) }
        for run in said.runs {
            if run.inlinePresentationIntent?.contains(.code) == true {
                said[run.range].font = .system(.callout, design: .monospaced)
                said[run.range].backgroundColor = palette.hover
            }
            if let link = run.link {
                // A file of the Mac opens nothing here.
                if link.scheme?.hasPrefix("http") == true { said[run.range].foregroundColor = palette.blue } else { said[run.range].link = nil }
            }
        }
        return Text(said)
    }
}

struct CodeBox: View {
    var text: String
    var lines: Int?
    @State private var copied = false
    @Environment(\.palette) private var palette

    var body: some View {
        ScrollView(.horizontal, showsIndicators: false) {
            Text(text).font(.system(.footnote, design: .monospaced)).lineLimit(lines).fixedSize(horizontal: true, vertical: false)
                .foregroundStyle(palette.text).textSelection(.enabled).padding(12).padding(.trailing, 30)
        }
        .frame(maxWidth: .infinity, alignment: .leading)
        .card(palette)
        .sensoryFeedback(.success, trigger: copied) { _, now in now }
        .overlay(alignment: .topTrailing) {
            Button {
                UIPasteboard.general.string = text
                copied = true
                Task { try? await Task.sleep(for: .seconds(1.5)); copied = false }
            } label: {
                Icon(copied ? "check" : "copy", 14).foregroundStyle(copied ? palette.green : palette.faint)
                    .frame(width: 30, height: 30).background(palette.raised, in: .rect(cornerRadius: 8)).padding(5).contentShape(.rect)
            }
            .accessibilityLabel(t("Copier", "Copy"))
        }
    }
}
