import SwiftUI

/// Items as they are shown: steps in a row share one fold.
struct Turn: Identifiable, Equatable {
    enum Content: Equatable {
        case one(Item)
        case steps([Item])
    }

    var id: Int
    var content: Content

    static func group(_ items: [Item]) -> [Turn] {
        var out: [Turn] = []
        for (ix, item) in items.enumerated() {
            // Shown on its own, under the talk.
            if item.kind == "request", item.state == .asking { continue }
            if item.kind == "tool" {
                if case let .steps(before)? = out.last?.content {
                    out[out.count - 1].content = .steps(before + [item])
                } else {
                    out.append(Turn(id: ix, content: .steps([item])))
                }
            } else {
                out.append(Turn(id: ix, content: .one(item)))
            }
        }
        return out
    }
}

struct TurnView: View {
    var turn: Turn
    @Environment(\.palette) private var palette

    var body: some View {
        switch turn.content {
        case let .steps(steps): StepsView(steps: steps)
        case let .one(item): one(item)
        }
    }

    @ViewBuilder private func one(_ item: Item) -> some View {
        let text = item.text ?? ""
        switch item.kind {
        case "user":
            Text(text)
                .textSelection(.enabled)
                .foregroundStyle(palette.hasBubble ? palette["bubbleText"] : palette.text)
                .padding(.horizontal, 14).padding(.vertical, 10)
                .background(palette.hasBubble ? palette["bubble"] : palette.surface, in: .rect(cornerRadius: 18))
                .frame(maxWidth: .infinity, alignment: .trailing)
                .padding(.leading, 44)
        case "agent": MarkdownView(source: text).equatable()
        case "error":
            HStack(alignment: .top, spacing: 8) {
                Icon("circle-alert", 16).padding(.top, 2)
                Text(text).textSelection(.enabled)
            }
            .font(.subheadline)
            .foregroundStyle(palette.red)
            .padding(12)
            .frame(maxWidth: .infinity, alignment: .leading)
            .background(palette.red.opacity(0.09), in: .rect(cornerRadius: 12))
        case "request": AnsweredRequest(item: item)
        default: Text(text).font(.footnote).foregroundStyle(palette.faint).multilineTextAlignment(.center).frame(maxWidth: .infinity)
        }
    }
}

/// What the agent did. From three steps on, only the last one shows until asked.
struct StepsView: View {
    var steps: [Item]
    @State private var open = false
    @Environment(\.palette) private var palette

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            if steps.count > 2 {
                Button { withAnimation(.snappy) { open.toggle() } } label: {
                    HStack(spacing: 8) {
                        Icon(open ? "chevron-down" : "chevron-right", 12)
                        Text(t("\(steps.count) étapes", "\(steps.count) steps"))
                        let failed = steps.count { $0.state == .error }
                        if failed > 0 { Text(failed == 1 ? t("1 échec", "1 failed") : t("\(failed) échecs", "\(failed) failed")).foregroundStyle(palette.red) }
                        Spacer(minLength: 0)
                    }
                    .font(.footnote.weight(.medium)).foregroundStyle(palette.muted).frame(minHeight: 36).contentShape(.rect)
                }
                .buttonStyle(.plain)
            }
            let shown = steps.count > 2 && !open ? steps.count - 1 : 0
            ForEach(shown..<steps.count, id: \.self) { StepRow(step: steps[$0]) }
        }
        .padding(.leading, 12)
        .overlay(alignment: .leading) { Capsule().fill(palette.border).frame(width: 2) }
        .sensoryFeedback(.impact(weight: .medium), trigger: open)
    }
}

private struct StepRow: View {
    var step: Item
    @State private var open = false
    @Environment(\.palette) private var palette

    var body: some View {
        VStack(alignment: .leading, spacing: 6) {
            Button { if step.output != nil || (step.text ?? "").count > 40 { withAnimation(.snappy) { open.toggle() } } } label: {
                HStack(spacing: 8) {
                    if step.state == .working { Turning(size: 14).foregroundStyle(palette.blue) } else {
                        Icon(step.icon ?? "wrench", 14).foregroundStyle(step.state == .error ? palette.red : palette.faint)
                    }
                    Text(step.text.flatMap { $0.isEmpty ? nil : $0 } ?? step.name ?? "")
                        .font(.system(.footnote, design: .monospaced)).lineLimit(open ? nil : 1).truncationMode(.middle).multilineTextAlignment(.leading)
                        .foregroundStyle(palette.muted)
                    Spacer(minLength: 0)
                    if let added = step.added, let removed = step.removed, added + removed > 0 {
                        HStack(spacing: 4) {
                            Text("+\(added)").foregroundStyle(palette.green)
                            Text("−\(removed)").foregroundStyle(palette.red)
                        }
                        .font(.caption.monospacedDigit())
                    }
                }
                .frame(minHeight: 34)
                .contentShape(.rect)
            }
            .buttonStyle(.plain)
            if open, let output = step.output { CodeBox(text: output).padding(.bottom, 6) }
        }
        .sensoryFeedback(.impact(weight: .medium), trigger: open)
    }
}

/// A request that got its answer.
private struct AnsweredRequest: View {
    var item: Item
    @Environment(\.palette) private var palette

    var body: some View {
        let yes = item.state == .done
        if let questions = item.questions, yes {
            VStack(alignment: .leading, spacing: 10) {
                ForEach(Array(questions.enumerated()), id: \.offset) { _, q in
                    VStack(alignment: .leading, spacing: 3) {
                        Text(q.text).foregroundStyle(palette.muted)
                        Text((q.answers ?? []).joined(separator: ", ")).foregroundStyle(palette.text).fontWeight(.medium)
                    }
                }
            }
            .font(.subheadline).padding(14).frame(maxWidth: .infinity, alignment: .leading).card(palette)
        } else if let plan = item.plan {
            VStack(alignment: .leading, spacing: 10) {
                HStack {
                    Icon("list-checks", 14)
                    Text("Plan")
                    Spacer()
                    Text(yes ? t("Validé", "Approved") : t("Refusé", "Denied")).foregroundStyle(yes ? palette.green : palette.red)
                }
                .font(.subheadline).foregroundStyle(palette.muted)
                MarkdownView(source: plan).equatable()
            }
            .padding(14).card(palette)
        } else {
            HStack(spacing: 8) {
                Icon(yes ? "check" : "x", 13).foregroundStyle(yes ? palette.green : palette.red)
                Text(item.text ?? "").font(.system(.footnote, design: .monospaced)).foregroundStyle(palette.muted).lineLimit(1).truncationMode(.middle)
                Spacer(minLength: 0)
                Text(yes ? t("Autorisé", "Allowed") : t("Refusé", "Denied")).font(.caption).foregroundStyle(palette.faint)
            }
        }
    }
}
