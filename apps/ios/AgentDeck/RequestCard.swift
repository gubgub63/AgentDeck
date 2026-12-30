import SwiftUI

/// The agent waits for the user: what it wants, and the answers.
struct RequestCard: View {
    var chat: String
    var request: Item
    var permission: String
    /// Alone in the talk, or a part of the card of its agent.
    var framed = true
    @Environment(Deck.self) private var deck
    @Environment(\.palette) private var palette
    @State private var sent = false
    @State private var refusing = false
    @State private var why = ""

    var body: some View {
        VStack(alignment: .leading, spacing: 14) {
            HStack(spacing: 8) {
                Icon(request.questions != nil ? "message-square" : request.icon ?? "hand", 16).foregroundStyle(palette.amber)
                Text(t("L'agent ", "The agent ") + (request.label ?? "")).font(.subheadline.weight(.semibold)).foregroundStyle(palette.text)
            }
            if let questions = request.questions {
                QuestionForm(questions: questions) { answers in
                    sent = true
                    deck.answer(request.request ?? "", in: chat, answers)
                }
                Button(t("Ne pas répondre", "Do not answer")) { decide("deny") }.buttonStyle(Pill(look: .quiet, wide: true))
            } else {
                if let plan = request.plan {
                    MarkdownView(source: plan).equatable()
                } else {
                    CodeBox(text: request.text ?? "")
                }
                if let why = request.why, !why.isEmpty { Text(why).font(.subheadline).foregroundStyle(palette.muted) }
                buttons
            }
        }
        .padding(framed ? 16 : 0)
        .background(framed ? palette.surface : .clear, in: .rect(cornerRadius: 14))
        .overlay { if framed { RoundedRectangle(cornerRadius: 14).strokeBorder(palette.amber.opacity(0.5)) } }
        .disabled(sent)
        .opacity(sent ? 0.6 : 1)
        .onChange(of: request.request) { sent = false }
        // The Mac never got it: the answer can be given again.
        .onChange(of: deck.link) { sent = false }
        .onChange(of: deck.problem) { _, now in if now != nil { sent = false } }
        .sensoryFeedback(.success, trigger: sent) { _, now in now }
        .alert(t("Refuser avec un motif", "Deny with a reason"), isPresented: $refusing) {
            TextField(t("Motif", "Reason"), text: $why)
            Button(t("Refuser", "Deny"), role: .destructive) { decide("deny", why) }
            Button(t("Annuler", "Cancel"), role: .cancel) {}
        }
    }

    private var buttons: some View {
        let plan = request.plan != nil
        let yes = !plan ? t("Autoriser", "Allow") : permission == "all" ? t("Valider", "Approve") : t("Valider, modifs auto", "Approve, auto edit")
        return VStack(spacing: 8) {
            HStack(spacing: 8) {
                Button(t("Refuser", "Deny")) { decide("deny") }.buttonStyle(Pill(wide: true))
                Button(yes) { decide("allow") }.buttonStyle(Pill(look: .primary, wide: true))
            }
            HStack(spacing: 0) {
                Button(t("Refuser avec motif…", "Deny with a reason…")) { refusing = true }.buttonStyle(Pill(look: .quiet, wide: true))
                Button(plan ? t("Valider, demander à chaque fois", "Approve, ask every time") : t("Pour la session", "For this session")) { decide("session") }
                    .buttonStyle(Pill(look: .quiet, wide: true))
            }
        }
    }

    private func decide(_ decision: String, _ why: String = "") {
        sent = true
        deck.decide(request.request ?? "", in: chat, decision, why: why)
    }
}

private struct QuestionForm: View {
    var questions: [Item.Question]
    var done: ([[String]]) -> Void
    @State private var picked: [Int: [String]] = [:]
    @State private var typed: [Int: String] = [:]
    @State private var picks = 0
    @Environment(\.palette) private var palette

    private var answers: [[String]] {
        questions.indices.map { i in
            let own = (typed[i] ?? "").trimmingCharacters(in: .whitespacesAndNewlines)
            return (picked[i] ?? []) + (own.isEmpty ? [] : [own])
        }
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 20) {
            ForEach(Array(questions.enumerated()), id: \.offset) { i, q in
                VStack(alignment: .leading, spacing: 8) {
                    Text(q.text).foregroundStyle(palette.text)
                    ForEach(Array(q.options.enumerated()), id: \.offset) { _, option in row(i, q, option) }
                    Group {
                        if q.secret { SecureField(t("Ta réponse", "Your answer"), text: own(i, q)) } else {
                            TextField(q.options.isEmpty ? t("Ta réponse", "Your answer") : t("Autre réponse", "Another answer"), text: own(i, q), axis: .vertical)
                        }
                    }
                    .font(.subheadline).padding(12).background(palette.hover, in: .rect(cornerRadius: 12))
                }
            }
            Button(t("Répondre", "Answer")) { done(answers) }.buttonStyle(Pill(look: .primary, wide: true)).disabled(answers.contains(where: \.isEmpty))
        }
        .sensoryFeedback(.impact(weight: .medium), trigger: picks)
    }

    /// Writing an answer replaces the one picked, unless several may be given.
    private func own(_ i: Int, _ q: Item.Question) -> Binding<String> {
        .init(get: { typed[i] ?? "" }, set: { text in
            typed[i] = text
            if !q.multi, !text.isEmpty { picked[i] = [] }
        })
    }

    private func row(_ i: Int, _ q: Item.Question, _ option: Item.Question.Option) -> some View {
        let on = picked[i]?.contains(option.name) == true
        return Button {
            picks += 1
            if q.multi {
                if on { picked[i]?.removeAll { $0 == option.name } } else { picked[i, default: []].append(option.name) }
            } else {
                picked[i] = on ? [] : [option.name]
                typed[i] = ""
            }
        } label: {
            HStack(alignment: .top, spacing: 10) {
                Icon(on ? "circle-check" : "circle-dashed", 17).foregroundStyle(on ? palette.text : palette.faint).padding(.top, 1)
                VStack(alignment: .leading, spacing: 2) {
                    Text(option.name).font(.subheadline.weight(.medium)).foregroundStyle(palette.text)
                    if let note = option.note, !note.isEmpty { Text(note).font(.footnote).foregroundStyle(palette.muted) }
                }
                Spacer(minLength: 0)
            }
            .multilineTextAlignment(.leading)
            .padding(12)
            .background(on ? palette.selected : .clear, in: .rect(cornerRadius: 12))
            .overlay { RoundedRectangle(cornerRadius: 12).strokeBorder(palette.border) }
            .contentShape(.rect)
        }
        .buttonStyle(.plain)
        .accessibilityAddTraits(on ? .isSelected : [])
    }
}
