import SwiftUI

struct ChatsScreen: View {
    @Environment(Deck.self) private var deck
    @Environment(\.palette) private var palette
    @State private var project: String?
    @State private var search = ""
    @State private var writing = false
    @State private var settings = false

    /// Work handed out by another chat is found in that chat, unless it needs the user.
    private var chats: [Chat] {
        let known = Set(deck.chats.map(\.id))
        return deck.chats.filter { chat in
            (project == nil || chat.project == project)
                && (chat.parent.map { !known.contains($0) } ?? true || chat.live?.state == .asking)
                && (search.isEmpty || chat.title.localizedCaseInsensitiveContains(search))
        }
    }

    var body: some View {
        let asking = chats.filter { $0.live?.state == .asking }
        let others = chats.filter { $0.live?.state != .asking }
        ScrollView {
            LazyVStack(alignment: .leading, spacing: 2) {
                LinkBar()
                if deck.home.projects.count > 1 { projects }
                if !asking.isEmpty {
                    title(t("À valider", "To approve"))
                    // Under another name: a row that moves between the two lists would keep its old look.
                    ForEach(asking) { row($0).id("asking \($0.id)") }
                    title(t("Conversations", "Chats"))
                }
                ForEach(others) { row($0) }
                if chats.isEmpty, deck.link == .online {
                    Nothing(planet: "venus", title: t("Aucune conversation", "No chats"), note: t("Lance un agent avec le crayon en haut.", "Start an agent with the pencil above."))
                }
            }
            .padding(.bottom, 20)
        }
        .background(palette.list)
        .navigationTitle(t("Conversations", "Chats"))
        .searchable(text: $search, placement: .navigationBarDrawer(displayMode: .always), prompt: t("Rechercher", "Search"))
        .toolbar {
            ToolbarItem(placement: .topBarLeading) {
                Button { settings = true } label: { Icon("settings", 19) }.accessibilityLabel(t("Réglages", "Settings"))
            }
            ToolbarItem(placement: .topBarTrailing) {
                Button { writing = true } label: { Icon("square-pen", 20) }
                    .accessibilityLabel(t("Nouvelle conversation", "New chat"))
                    .disabled(deck.link != .online)
            }
        }
        .sheet(isPresented: $writing) { NewChatSheet(project: project) }
        .sheet(isPresented: $settings) { SettingsSheet() }
        .sensoryFeedback(.impact(weight: .heavy), trigger: writing || settings) { _, now in now }
    }

    private func title(_ text: String) -> some View {
        Text(text).font(.footnote.weight(.medium)).foregroundStyle(palette.faint).padding(.horizontal, 20).padding(.top, 14).padding(.bottom, 4)
    }

    private func row(_ chat: Chat) -> some View {
        NavigationLink(value: chat.id) { ChatRow(chat: chat) }.buttonStyle(RowStyle())
    }

    /// The planets, as at the top of the Mac's sidebar: one shows its project alone.
    private var projects: some View {
        ScrollView(.horizontal, showsIndicators: false) {
            HStack(spacing: 4) {
                ForEach(deck.home.projects) { p in
                    let on = project == p.id
                    Button { withAnimation(.snappy) { project = on ? nil : p.id } } label: {
                        VStack(spacing: 5) {
                            PlanetView(planet: p.planet, key: p.id, size: 42, mood: mood(p.id))
                            Text(p.name).font(.caption2).lineLimit(1).foregroundStyle(on ? palette.text : palette.muted)
                        }
                        .frame(width: 72)
                        .padding(.vertical, 8)
                        .background(on ? palette.selected : .clear, in: .rect(cornerRadius: 12))
                        .opacity(project == nil || on ? 1 : 0.55)
                    }
                    .buttonStyle(.plain)
                    .accessibilityAddTraits(on ? .isSelected : [])
                }
            }
            .padding(.horizontal, 14)
        }
        .sensoryFeedback(.impact(weight: .medium), trigger: project)
    }

    private func mood(_ project: String) -> Mood {
        let states = deck.live.filter { $0.project == project }.map(\.state)
        return [.asking, .error, .working, .done].first(where: states.contains) ?? .idle
    }
}

struct RowStyle: ButtonStyle {
    @Environment(\.palette) private var palette

    func makeBody(configuration: Configuration) -> some View {
        configuration.label
            .background(configuration.isPressed ? palette.hover : .clear, in: .rect(cornerRadius: 12))
            .padding(.horizontal, 8)
    }
}

/// Planet, provider, then the words.
struct ChatRow: View {
    var chat: Chat
    @Environment(Deck.self) private var deck
    @Environment(\.palette) private var palette

    var body: some View {
        let project = deck.project(chat.project)
        let live = chat.live
        HStack(spacing: 12) {
            PlanetView(planet: project?.planet ?? "saturn", key: chat.id, size: 40, mood: live?.state ?? .idle)
            VStack(alignment: .leading, spacing: 4) {
                HStack(spacing: 7) {
                    AgentLogo(agent: chat.agent, size: 14)
                    Text(chat.title).font(.body.weight(.medium)).lineLimit(1).foregroundStyle(palette.text)
                }
                Text(second(live, project)).font(.subheadline).lineLimit(1).foregroundStyle(palette.muted)
            }
            Spacer(minLength: 4)
            status(live)
        }
        .padding(.horizontal, 12)
        .padding(.vertical, 10)
        .contentShape(.rect)
    }

    private func second(_ live: LiveChat?, _ project: Project?) -> String {
        if let live {
            if live.state == .asking, let ask = live.request?.label { return ask.prefix(1).uppercased() + ask.dropFirst() }
            if live.busy, let doing = live.doing { return [doing.label, doing.detail].compactMap { $0 }.joined(separator: " ") }
        }
        return [project?.name, chat.branch].compactMap { $0 }.joined(separator: " · ")
    }

    @ViewBuilder private func status(_ live: LiveChat?) -> some View {
        switch live?.state {
        case .asking: Text(t("À valider", "To approve")).font(.caption.weight(.medium)).foregroundStyle(palette.amber)
        case .error: Icon("circle-alert", 16).foregroundStyle(palette.red).accessibilityHidden(false).accessibilityLabel(t("Erreur", "Error"))
        case _ where live?.busy == true: Turning(size: 15).foregroundStyle(palette.blue).accessibilityHidden(false).accessibilityLabel(t("En cours", "Working"))
        case .done: Icon("check", 15).foregroundStyle(palette.green).accessibilityHidden(false).accessibilityLabel(t("Terminé", "Done"))
        default: if chat.updated > 0 { Text(ago(chat.updated)).font(.caption).foregroundStyle(palette.faint) }
        }
    }
}
