import SwiftUI

@main
struct AgentDeckApp: App {
    @State private var deck = Deck()

    var body: some Scene {
        WindowGroup { RootView().environment(deck) }
    }
}

struct RootView: View {
    @Environment(Deck.self) private var deck
    @Environment(\.colorScheme) private var scheme
    @Environment(\.scenePhase) private var phase
    @State private var link: PairingLink?
    @State private var failure: String?

    private var palette: Palette {
        let dark = scheme == .dark
        return Palette(dark ? deck.home.colors.dark : deck.home.colors.light, dark: dark)
    }

    var body: some View {
        Group {
            // Another Mac starts from its own list.
            if let pairing = deck.pairing { MainScreen().id(pairing.key) } else { WelcomeScreen(join: join) }
        }
        .environment(\.palette, palette)
        .tint(palette.text)
        .overlay(alignment: .top) { ProblemBanner().environment(\.palette, palette) }
        .onChange(of: phase, initial: true) { _, now in
            switch now {
            case .active: deck.wake()
            case .background: deck.rest()
            default: break
            }
        }
        .sensoryFeedback(.success, trigger: deck.pairing?.key) { _, now in now != nil }
        .sensoryFeedback(.error, trigger: failure) { _, now in now != nil }
        .onOpenURL { link = PairingLink($0.absoluteString) }
        // Any page can open such a link: the user has a say.
        .alert(t("Relier ce Mac ?", "Pair this Mac?"), isPresented: .init(get: { link != nil }, set: { if !$0 { link = nil } }), presenting: link) { link in
            Button(t("Relier", "Pair")) { Task { failure = await join(link) } }
            Button(t("Annuler", "Cancel"), role: .cancel) {}
        } message: { _ in
            Text(t("Accepte seulement si tu viens de demander ce code sur ton Mac.", "Only accept if you just asked for this code on your Mac."))
        }
        .alert(failure ?? "", isPresented: .init(get: { failure != nil }, set: { if !$0 { failure = nil } })) { Button("OK") {} }
    }

    /// Why it failed, in words; nil when the Mac let us in.
    private func join(_ link: PairingLink) async -> String? {
        do {
            try await deck.pair(link)
            return nil
        } catch Deck.PairingFailure.refused {
            return t("Ce code a déjà servi ou il est trop vieux. Affiches-en un nouveau sur le Mac.", "This code was already used or is too old. Show a new one on the Mac.")
        } catch {
            return t("Le Mac ne répond pas. Vérifie que l'iPhone est sur le même Wi-Fi, ou que Tailscale est activé sur les deux.", "The Mac does not answer. Check that the iPhone is on the same Wi-Fi, or that Tailscale is on for both.")
        }
    }
}

/// What went wrong, for a moment.
private struct ProblemBanner: View {
    @Environment(Deck.self) private var deck
    @Environment(\.palette) private var palette

    var body: some View {
        ZStack {
            if let problem = deck.problem {
                HStack(alignment: .top, spacing: 10) {
                    Icon("circle-alert", 16).foregroundStyle(palette.red).padding(.top, 2)
                    Text(problem).font(.subheadline).foregroundStyle(palette.text)
                }
                .padding(14)
                .card(palette)
                .shadow(color: .black.opacity(0.15), radius: 14, y: 6)
                .padding(.horizontal, 16)
                .padding(.top, 6)
                .onTapGesture { deck.problem = nil }
                .transition(.move(edge: .top).combined(with: .opacity))
                .task(id: problem) {
                    try? await Task.sleep(for: .seconds(4))
                    if !Task.isCancelled { deck.problem = nil }
                }
            }
        }
        .animation(.snappy, value: deck.problem)
        .sensoryFeedback(.error, trigger: deck.problem) { _, now in now != nil }
    }
}

struct MainScreen: View {
    enum Page: Hashable { case chats, agents, servers }

    @Environment(Deck.self) private var deck
    @Environment(\.palette) private var palette
    @State private var page = Page.chats
    @State private var chats: [String] = []
    @State private var agents: [String] = []

    var body: some View {
        TabView(selection: $page) {
            stack($chats) { ChatsScreen() }
                .tabItem { Label { Text(t("Conversations", "Chats")) } icon: { Self.icon("message-square") } }
                .tag(Page.chats)
            stack($agents) { AgentsScreen() }
                .tabItem { Label { Text("Agents") } icon: { Self.icon("users") } }
                .badge(deck.live.count { $0.state == .asking })
                .tag(Page.agents)
            NavigationStack { ServersScreen() }
                .tabItem { Label { Text(t("Serveurs", "Servers")) } icon: { Self.icon("server") } }
                .tag(Page.servers)
        }
        .onChange(of: deck.started) { _, chat in
            guard let chat else { return }
            deck.started = nil
            page = .chats
            chats = [chat]
        }
        .modifier(Felt(place: .init(page: page, chats: chats, agents: agents), live: deck.live, link: deck.link))
    }

    /// The tab bar draws an image at its own size.
    private static func icon(_ name: String) -> Image {
        let box = CGRect(x: 0, y: 0, width: 25, height: 25)
        let drawn = UIGraphicsImageRenderer(bounds: box).image { _ in UIImage(named: name)?.draw(in: box) }
        return Image(uiImage: drawn.withRenderingMode(.alwaysTemplate))
    }

    private func stack(_ path: Binding<[String]>, @ViewBuilder _ root: () -> some View) -> some View {
        NavigationStack(path: path) {
            root().navigationDestination(for: String.self) { ChatScreen(chat: $0).id($0) }
        }
    }
}

/// What the hand feels, whatever screen is shown.
private struct Felt: ViewModifier {
    var place: Place
    var live: [LiveChat]
    var link: Deck.Link

    func body(content: Content) -> some View {
        content
            .sensoryFeedback(trigger: place) { (old: Place, now: Place) -> SensoryFeedback? in
                old.page != now.page ? .selection : .impact(weight: .light)
            }
            .sensoryFeedback(trigger: live) { (old: [LiveChat], now: [LiveChat]) -> SensoryFeedback? in Self.news(old, now) }
            .sensoryFeedback(.warning, trigger: link) { old, now in old == .online && now == .offline }
    }

    /// Where the user is: one move is felt once, even when it changes both the tab and the screen.
    struct Place: Equatable {
        var page: MainScreen.Page
        var chats: [String]
        var agents: [String]
    }

    /// What an agent has to say to the hand: it needs the user, it failed, or it is done.
    private static func news(_ old: [LiveChat], _ now: [LiveChat]) -> SensoryFeedback? {
        let before = Dictionary(old.map { ($0.id, $0.state) }, uniquingKeysWith: { a, _ in a })
        let changed = now.filter { chat in before[chat.id].map { $0 != chat.state } ?? false }
        if changed.contains(where: { $0.state == .asking }) { return .warning }
        // The work a chat handed out ends without a word: its chat goes on.
        let own = changed.filter { $0.parent == nil }
        if own.contains(where: { $0.state == .error }) { return .error }
        return own.contains { $0.state == .done } ? .success : nil
    }
}

/// Says when the Mac is not there.
struct LinkBar: View {
    @Environment(Deck.self) private var deck
    @Environment(\.palette) private var palette

    var body: some View {
        if deck.link != .online {
            HStack(spacing: 8) {
                if deck.link == .connecting { Turning(size: 13) } else { Circle().fill(palette.amber).frame(width: 7, height: 7) }
                Text(deck.link == .connecting
                    ? t("Connexion à \(deck.pairing?.mac ?? "")…", "Connecting to \(deck.pairing?.mac ?? "")…")
                    : t("Mac injoignable, nouvel essai…", "Mac out of reach, trying again…"))
                    .lineLimit(1)
                Spacer(minLength: 0)
            }
            .font(.footnote)
            .foregroundStyle(palette.muted)
            .padding(.horizontal, 16)
            .padding(.vertical, 8)
        }
    }
}
