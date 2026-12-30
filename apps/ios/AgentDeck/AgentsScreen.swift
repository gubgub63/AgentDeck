import SwiftUI

/// What the agents are doing right now.
struct AgentsScreen: View {
    @Environment(Deck.self) private var deck
    @Environment(\.palette) private var palette

    var body: some View {
        // The work a chat handed out shows in its card.
        let ids = Set(deck.live.map(\.id))
        let agents = deck.live.filter { $0.state == .asking || !($0.parent.map(ids.contains) ?? false) }
        let busy = agents.filter { $0.busy || $0.members.contains { $0.state == .working } }.sorted { $0.state == .asking && $1.state != .asking }
        let resting = agents.filter { a in !busy.contains { $0.id == a.id } }
        ScrollView {
            LazyVStack(alignment: .leading, spacing: 12) {
                LinkBar().padding(.horizontal, -16)
                if agents.isEmpty, deck.link == .online {
                    Nothing(planet: "saturn", title: t("Aucun agent ouvert", "No agent open"), note: t("Ceux que tu lances ici ou sur le Mac apparaîtront là.", "The ones you start here or on the Mac show up here."))
                }
                ForEach(busy) { AgentCard(live: $0) }
                if !resting.isEmpty {
                    Text(t("Au repos", "Resting")).font(.footnote.weight(.medium)).foregroundStyle(palette.faint).padding(.top, 8).padding(.leading, 4)
                    VStack(spacing: 2) {
                        ForEach(resting) { live in
                            if let chat = deck.chat(live.id) { NavigationLink(value: live.id) { ChatRow(chat: chat) }.buttonStyle(RowStyle()) }
                        }
                    }
                    .padding(.horizontal, -16)
                }
            }
            .padding(.horizontal, 16)
            .padding(.bottom, 20)
        }
        .background(palette.list)
        .navigationTitle("Agents")
        .animation(.snappy, value: busy.map(\.id))
    }
}

private struct AgentCard: View {
    var live: LiveChat
    @Environment(Deck.self) private var deck
    @Environment(\.palette) private var palette
    @State private var stops = 0

    var body: some View {
        let project = deck.project(live.project)
        VStack(alignment: .leading, spacing: 14) {
            NavigationLink(value: live.id) {
                HStack(spacing: 12) {
                    PlanetView(planet: project?.planet ?? "saturn", key: live.id, size: 44, mood: live.state)
                    VStack(alignment: .leading, spacing: 4) {
                        HStack(spacing: 7) {
                            AgentLogo(agent: live.agent, size: 14)
                            Text(live.title).font(.body.weight(.semibold)).foregroundStyle(palette.text).lineLimit(1)
                        }
                        Text([live.model, project?.name, live.branch].compactMap { $0 }.joined(separator: " · ")).font(.footnote).foregroundStyle(palette.muted).lineLimit(1)
                    }
                    Spacer(minLength: 0)
                    Icon("chevron-right", 14).foregroundStyle(palette.faint)
                }
                .contentShape(.rect)
            }
            .buttonStyle(.plain)
            if let request = live.request {
                RequestCard(chat: live.id, request: request, permission: live.permission, framed: false)
            } else if live.busy {
                line
            }
            if !live.tasks.isEmpty { TaskList(tasks: live.tasks) }
            if !live.members.isEmpty {
                VStack(spacing: 0) {
                    ForEach(Array(live.members.enumerated()), id: \.offset) { _, member in
                        if let id = member.chat {
                            NavigationLink(value: id) { helper(member) }.buttonStyle(.plain)
                        } else {
                            helper(member)
                        }
                    }
                }
            }
        }
        .padding(16)
        .card(palette)
        .sensoryFeedback(.impact(weight: .medium), trigger: stops)
    }

    /// The planet is already on the card.
    private var line: some View {
        HStack(spacing: 8) {
            Text(live.doing?.label ?? t("Travaille", "Working")).foregroundStyle(palette[live.doing?.color ?? "textMuted"]).fontWeight(.medium)
            if let detail = live.doing?.detail { Text(detail).foregroundStyle(palette.muted).lineLimit(1).truncationMode(.middle) }
            Spacer(minLength: 4)
            if let since = live.since {
                Text(Date(timeIntervalSince1970: Double(since) / 1000), style: .timer).monospacedDigit().foregroundStyle(palette.faint)
                    .multilineTextAlignment(.trailing).frame(maxWidth: 60, alignment: .trailing)
            }
            Button { if deck.stop(live.id) { stops += 1 } } label: {
                StopMark().foregroundStyle(palette.text).frame(width: 32, height: 32).background(palette.selected, in: .circle).padding(6).contentShape(.rect)
            }
            .buttonStyle(.plain)
            .padding(-6)
            .accessibilityLabel(t("Arrêter", "Stop"))
        }
        .font(.subheadline)
    }

    private func helper(_ member: LiveChat.Member) -> some View {
        HStack(spacing: 8) {
            AgentLogo(agent: member.agent, size: 14)
            Text(member.name).foregroundStyle(palette.text).lineLimit(1)
            if let model = member.model { Text(model).font(.caption).foregroundStyle(palette.faint).lineLimit(1) }
            Spacer(minLength: 4)
            MoodMark(mood: member.state)
        }
        .font(.subheadline)
        .frame(minHeight: 40)
        .contentShape(.rect)
        .overlay(alignment: .top) { Rectangle().fill(palette.border).frame(height: 1) }
    }
}
