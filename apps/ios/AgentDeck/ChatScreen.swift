import SwiftUI

struct ChatScreen: View {
    var chat: String
    @Environment(Deck.self) private var deck
    @Environment(\.palette) private var palette
    @State private var draft = ""
    /// The end of the talk is on screen: new words keep it there.
    @State private var following = true
    /// Where the talk and its window end, and until when growth comes from the Mac or the keyboard, not from a fold opened here.
    @State private var talk = CGRect.zero
    @State private var window = CGRect.zero
    @State private var fresh = Date.distantPast
    @State private var steps = false
    @State private var sends = 0
    @State private var stops = 0
    @FocusState private var typing: Bool

    private var open: Deck.OpenChat? { deck.open?.id == chat ? deck.open : nil }
    private var now: String { open?.now ?? chat }
    private var row: Chat? { deck.chat(now) ?? deck.chat(chat) }
    private var live: LiveChat? { row?.live }
    private var project: Project? { deck.project(row?.project) }

    var body: some View {
        ScrollViewReader { scroll in
            ScrollView {
                VStack(alignment: .leading, spacing: 14) {
                    if let open {
                        if open.earlier {
                            Button(t("Voir les messages d'avant", "Show earlier messages")) { deck.earlier() }.buttonStyle(Pill(look: .quiet, wide: true))
                        }
                        ForEach(Turn.group(open.items)) { TurnView(turn: $0) }
                    }
                    if let live, live.busy { WorkingLine(live: live, planet: project?.planet) }
                    if let request = live?.request {
                        RequestCard(chat: now, request: request, permission: live?.permission ?? "ask")
                    }
                    Color.clear.frame(height: 1).id("end")
                }
                .padding(.horizontal, 16)
                .padding(.vertical, 12)
                .frame(maxWidth: 720)
                .frame(maxWidth: .infinity)
                .onGeometryChange(for: CGRect.self) { $0.frame(in: .global) } action: { new in
                    let old = talk
                    talk = new
                    if new.height != old.height {
                        keepUp(scroll)
                    } else if new.minY > old.minY {
                        // Pulled down by a finger, to read what came before.
                        following = atEnd
                    } else if atEnd {
                        following = true
                    }
                }
            }
            .scrollDismissesKeyboard(.interactively)
            .onGeometryChange(for: CGRect.self) { $0.frame(in: .global) } action: { new in
                let resized = new.height != window.height
                window = new
                guard resized else { return }
                fresh = .now
                keepUp(scroll)
            }
            .onChange(of: open?.items) { fresh = .now }
            .onChange(of: live) { fresh = .now }
            .overlay(alignment: .bottomTrailing) {
                if !following {
                    Button { withAnimation { scroll.scrollTo("end", anchor: .bottom) } } label: {
                        Icon("arrow-down", 16).foregroundStyle(palette.text).frame(width: 40, height: 40)
                            .background(palette.raised, in: .circle).overlay { Circle().strokeBorder(palette.border) }
                    }
                    .padding(12)
                    .accessibilityLabel(t("Aller à la fin", "Go to the end"))
                }
            }
            .overlay {
                if open?.closed == true {
                    Nothing(planet: "uranus", title: t("Conversation fermée", "Chat closed"), note: t("Elle n'est plus sur le Mac.", "It is no longer on the Mac."))
                } else if open?.loaded != true {
                    Turning(size: 20).foregroundStyle(palette.faint)
                }
            }
        }
        .background(palette.chat)
        .safeAreaInset(edge: .top, spacing: 0) { VStack(spacing: 0) { LinkBar(); around }.background(palette.chat) }
        .safeAreaInset(edge: .bottom, spacing: 0) { composer }
        .navigationBarTitleDisplayMode(.inline)
        .toolbar(.hidden, for: .tabBar)
        .toolbarBackground(palette.chat, for: .navigationBar)
        .toolbarBackground(.visible, for: .navigationBar)
        .toolbar { ToolbarItem(placement: .principal) { heading } }
        .onAppear { deck.show(chat) }
        .onDisappear { deck.leave(chat) }
    }

    private var atEnd: Bool { talk.maxY <= window.maxY + 40 }

    private func keepUp(_ scroll: ScrollViewProxy) {
        if following, fresh.timeIntervalSinceNow > -0.6 {
            scroll.scrollTo("end", anchor: .bottom)
        } else {
            following = atEnd
        }
    }

    private var heading: some View {
        HStack(spacing: 9) {
            PlanetView(planet: project?.planet ?? "saturn", key: chat, size: 28, mood: live?.state ?? .idle)
            VStack(alignment: .leading, spacing: 1) {
                Text(row?.title ?? "").font(.subheadline.weight(.semibold)).foregroundStyle(palette.text).lineLimit(1)
                HStack(spacing: 5) {
                    AgentLogo(agent: row?.agent, size: 11)
                    Text([live?.model, row?.branch ?? project?.branch].compactMap { $0 }.joined(separator: " · ")).font(.caption2).foregroundStyle(palette.muted).lineLimit(1)
                }
            }
        }
        .accessibilityElement(children: .combine)
    }

    /// Where it comes from, its helpers, its task list.
    @ViewBuilder private var around: some View {
        let members = live?.members ?? []
        let tasks = live?.tasks ?? []
        if row?.parent != nil || !members.isEmpty || !tasks.isEmpty {
            VStack(alignment: .leading, spacing: 8) {
                ScrollView(.horizontal, showsIndicators: false) {
                    HStack(spacing: 6) {
                        if let parent = row?.parent {
                            NavigationLink(value: parent) { chip { Icon("arrow-left", 12); Text(t("Session principale", "Main session")) } }
                        }
                        if !tasks.isEmpty {
                            Button { withAnimation(.snappy) { steps.toggle() } } label: {
                                chip {
                                    Icon("list-checks", 13)
                                    Text("\(tasks.count { $0.state == .done })/\(tasks.count)").monospacedDigit()
                                    Icon(steps ? "chevron-up" : "chevron-down", 11)
                                }
                            }
                            .accessibilityLabel(t("Liste des tâches", "Task list"))
                        }
                        ForEach(Array(members.enumerated()), id: \.offset) { _, member in
                            if let id = member.chat {
                                NavigationLink(value: id) { MemberChip(member: member) }
                            } else {
                                MemberChip(member: member)
                            }
                        }
                    }
                    .padding(.horizontal, 16)
                }
                if steps { TaskList(tasks: tasks).padding(.horizontal, 18) }
            }
            .buttonStyle(.plain)
            .padding(.vertical, 8)
            .overlay(alignment: .bottom) { Rectangle().fill(palette.border).frame(height: 1) }
        }
    }

    private func chip(@ViewBuilder _ content: () -> some View) -> some View {
        HStack(spacing: 6, content: content).font(.footnote).foregroundStyle(palette.text)
            .padding(.horizontal, 10).frame(height: 34).background(palette.surface, in: .capsule).overlay { Capsule().strokeBorder(palette.border) }
    }

    private var composer: some View {
        let empty = draft.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
        let busy = live?.busy == true
        return VStack(alignment: .leading, spacing: 6) {
            if let queued = live?.queued, queued > 0 {
                HStack(spacing: 6) {
                    Icon("clock-3", 12)
                    Text(queued == 1 ? t("1 message en attente", "1 message waiting") : t("\(queued) messages en attente", "\(queued) messages waiting"))
                }
                .font(.caption).foregroundStyle(palette.muted).padding(.leading, 6)
            }
            HStack(alignment: .bottom, spacing: 8) {
                TextField(busy ? t("Écris la suite…", "Write what comes next…") : t("Écris à l'agent…", "Write to the agent…"), text: $draft, axis: .vertical)
                    .lineLimit(1...7).focused($typing).padding(.vertical, 12).padding(.leading, 16)
                if busy, empty {
                    round("square", t("Arrêter", "Stop"), palette.selected, palette.text) { if deck.stop(now) { stops += 1 } }
                } else {
                    round("arrow-up", t("Envoyer", "Send"), empty ? palette.selected : palette.primary, empty ? palette.faint : palette.onPrimary) {
                        if deck.send(draft, to: now) {
                            draft = ""
                            sends += 1
                            following = true
                        }
                    }
                    .disabled(empty)
                }
            }
            .background(palette.surface, in: .rect(cornerRadius: 22))
            .overlay { RoundedRectangle(cornerRadius: 22).strokeBorder(palette.border) }
        }
        .padding(.horizontal, 12)
        .padding(.top, 6)
        .padding(.bottom, 8)
        .background(palette.chat)
        .disabled(open?.closed == true)
        .sensoryFeedback(.impact(weight: .heavy), trigger: sends)
        .sensoryFeedback(.impact(weight: .heavy), trigger: stops)
        .sensoryFeedback(.impact(weight: .medium), trigger: steps)
    }

    private func round(_ icon: String, _ name: String, _ fill: Color, _ color: Color, _ act: @escaping () -> Void) -> some View {
        Button(action: act) {
            Group { if icon == "square" { StopMark() } else { Icon(icon, 16) } }.foregroundStyle(color).frame(width: 34, height: 34).background(fill, in: .circle).padding(5).contentShape(.rect)
        }
        .buttonStyle(.plain)
        .accessibilityLabel(name)
    }
}

struct TaskList: View {
    var tasks: [LiveChat.Step]
    @Environment(\.palette) private var palette

    var body: some View {
        VStack(alignment: .leading, spacing: 7) {
            ForEach(Array(tasks.enumerated()), id: \.offset) { _, task in
                HStack(alignment: .firstTextBaseline, spacing: 8) {
                    Group {
                        switch task.state {
                        case .done: Icon("circle-check", 14).foregroundStyle(palette.green)
                        case .active: Turning(size: 14).foregroundStyle(palette.text)
                        default: Icon("circle-dashed", 14).foregroundStyle(palette.faint)
                        }
                    }
                    .alignmentGuide(.firstTextBaseline) { $0[.bottom] - 2 }
                    Text(task.text).foregroundStyle(task.state == .active ? palette.text : task.state == .done ? palette.faint : palette.muted)
                }
            }
        }
        .font(.subheadline)
        .frame(maxWidth: .infinity, alignment: .leading)
    }
}

/// A helper: its provider, what it does, how it goes.
struct MemberChip: View {
    var member: LiveChat.Member
    @Environment(\.palette) private var palette

    var body: some View {
        HStack(spacing: 6) {
            AgentLogo(agent: member.agent, size: 13)
            Text(member.name).lineLimit(1).frame(maxWidth: 170).fixedSize(horizontal: true, vertical: false)
            MoodMark(mood: member.state)
        }
        .font(.footnote)
        .foregroundStyle(palette.text)
        .padding(.horizontal, 10)
        .frame(height: 34)
        .background(palette.surface, in: .capsule)
        .overlay { Capsule().strokeBorder(palette.border) }
    }
}

struct MoodMark: View {
    var mood: Mood
    @Environment(\.palette) private var palette

    var body: some View {
        switch mood {
        case .working, .active: Turning(size: 12).foregroundStyle(palette.blue)
        case .asking: Circle().fill(palette.amber).frame(width: 7, height: 7)
        case .done: Icon("check", 12).foregroundStyle(palette.green)
        case .error: Icon("circle-alert", 12).foregroundStyle(palette.red)
        case .waiting, .pending: Icon("clock-3", 12).foregroundStyle(palette.faint)
        case .stopped: Icon("x", 12).foregroundStyle(palette.faint)
        case .idle: EmptyView()
        }
    }
}

/// Planet, provider, then what the agent does and for how long.
struct WorkingLine: View {
    var live: LiveChat
    var planet: String?
    @Environment(\.palette) private var palette

    var body: some View {
        HStack(spacing: 8) {
            PlanetView(planet: planet ?? "saturn", key: live.id + "work", size: 24, busy: true)
            AgentLogo(agent: live.agent, size: 14)
            if let doing = live.doing {
                Text(doing.label).foregroundStyle(palette[doing.color]).fontWeight(.medium)
                if let detail = doing.detail { Text(detail).foregroundStyle(palette.muted).lineLimit(1).truncationMode(.middle) }
            } else {
                Text(t("Travaille", "Working")).foregroundStyle(palette.muted)
            }
            Spacer(minLength: 4)
            if let since = live.since {
                Text(Date(timeIntervalSince1970: Double(since) / 1000), style: .timer).monospacedDigit().foregroundStyle(palette.faint)
                    .multilineTextAlignment(.trailing).frame(maxWidth: 60, alignment: .trailing)
            }
        }
        .font(.subheadline)
    }
}
