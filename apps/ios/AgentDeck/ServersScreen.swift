import CryptoKit
import SwiftUI
import WebKit

/// The dev servers that run on the Mac, and their pages.
struct ServersScreen: View {
    @Environment(Deck.self) private var deck
    @Environment(\.palette) private var palette
    @State private var shown: DevServer?

    var body: some View {
        ScrollView {
            LazyVStack(alignment: .leading, spacing: 12) {
                LinkBar().padding(.horizontal, -16)
                if deck.servers.isEmpty, deck.link == .online {
                    Nothing(planet: "earth", title: t("Aucun serveur lancé", "No server running"), note: t("Quand un agent lance un site sur le Mac, tu peux l'ouvrir ici.", "When an agent runs a site on the Mac, you can open it here."))
                }
                ForEach(deck.home.projects.filter { p in deck.servers.contains { $0.project == p.id } }) { project in
                    VStack(alignment: .leading, spacing: 0) {
                        HStack(spacing: 10) {
                            PlanetView(planet: project.planet, key: project.id, size: 32)
                            Text(project.name).font(.headline).foregroundStyle(palette.text)
                        }
                        .padding(.bottom, 8)
                        ForEach(deck.servers.filter { $0.project == project.id }) { server in
                            Button { shown = server } label: { row(server) }.buttonStyle(.plain)
                        }
                    }
                    .padding(16)
                    .card(palette)
                }
            }
            .padding(.horizontal, 16)
            .padding(.bottom, 20)
        }
        .background(palette.list)
        .navigationTitle(t("Serveurs", "Servers"))
        .sensoryFeedback(.impact(weight: .heavy), trigger: shown?.id) { _, now in now != nil }
        .fullScreenCover(item: $shown) { server in
            if let pairing = deck.pairing {
                PageScreen(server: server, others: deck.servers.filter { $0.project == server.project && $0.port != server.port }.map(\.port), pairing: pairing)
            }
        }
    }

    private func row(_ server: DevServer) -> some View {
        HStack(spacing: 10) {
            Circle().fill(palette.green).frame(width: 8, height: 8)
            VStack(alignment: .leading, spacing: 2) {
                Text(verbatim: "localhost:\(server.port)").font(.body.monospacedDigit()).foregroundStyle(palette.text)
                Text(server.program).font(.footnote).foregroundStyle(palette.muted)
            }
            Spacer()
            Icon("chevron-right", 14).foregroundStyle(palette.faint)
        }
        .frame(minHeight: 54)
        .contentShape(.rect)
        .overlay(alignment: .top) { Rectangle().fill(palette.border).frame(height: 1) }
    }
}

private struct PageScreen: View {
    var server: DevServer
    var others: [UInt16]
    var pairing: Pairing
    @Environment(\.dismiss) private var dismiss
    @Environment(\.palette) private var palette
    @Environment(\.scenePhase) private var phase
    @State private var page: WebPage
    @State private var tunnels: [Tunnel] = []
    @State private var failed = false
    @State private var moves = 0

    init(server: DevServer, others: [UInt16], pairing: Pairing) {
        self.server = server
        self.others = others
        self.pairing = pairing
        _page = State(initialValue: WebPage(project: server.project))
    }

    var body: some View {
        VStack(spacing: 0) {
            HStack(spacing: 0) {
                button("x", t("Fermer", "Close")) { dismiss() }
                VStack(spacing: 1) {
                    Text(page.title.isEmpty ? server.program : page.title).font(.subheadline.weight(.semibold)).foregroundStyle(palette.text)
                    Text(verbatim: "localhost:\(server.port)\(page.path)").font(.caption).foregroundStyle(palette.muted)
                }
                .lineLimit(1)
                .frame(maxWidth: .infinity)
                button("refresh-cw", t("Recharger", "Reload")) { moves += 1; page.reload() }
            }
            .padding(.horizontal, 6)
            .frame(height: 52)
            Rectangle().fill(palette.border).frame(height: 1)
                .overlay(alignment: .leading) {
                    if page.progress < 1 { GeometryReader { Rectangle().fill(palette.blue).frame(width: $0.size.width * page.progress, height: 2) } }
                }
            ZStack {
                WebView(page: page)
                if failed || page.failure != nil {
                    VStack(spacing: 14) {
                        Nothing(planet: "mars", title: t("La page ne répond pas", "The page does not answer"), note: page.failure ?? t("Vérifie que le Mac est joignable.", "Check that the Mac is in reach."))
                        Button(t("Réessayer", "Try again")) { Task { await open() } }.buttonStyle(Pill(look: .primary))
                    }
                    .frame(maxWidth: .infinity, maxHeight: .infinity)
                    .background(palette.chat)
                }
            }
            HStack {
                button("arrow-left", t("Page précédente", "Back")) { moves += 1; page.view.goBack() }.disabled(!page.canGoBack).opacity(page.canGoBack ? 1 : 0.35)
                button("arrow-right", t("Page suivante", "Forward")) { moves += 1; page.view.goForward() }.disabled(!page.canGoForward).opacity(page.canGoForward ? 1 : 0.35)
                Spacer()
            }
            .padding(.horizontal, 6)
            .frame(height: 48)
        }
        .background(palette.list)
        .sensoryFeedback(.impact(weight: .heavy), trigger: moves)
        .sensoryFeedback(.error, trigger: failed || page.failure != nil) { _, now in now }
        .task { await open() }
        .onDisappear { tunnels.forEach { $0.close() } }
        // iOS closes the ports of an app that sleeps.
        .onChange(of: phase) { before, now in if before == .background, now != .background { Task { await open() } } }
    }

    private func button(_ icon: String, _ name: String, _ act: @escaping () -> Void) -> some View {
        Button(action: act) { Icon(icon, 18).foregroundStyle(palette.text).frame(width: 44, height: 44).contentShape(.rect) }
            .buttonStyle(.plain)
            .accessibilityLabel(name)
    }

    private func open() async {
        tunnels.forEach { $0.close() }
        failed = false
        let main = Tunnel(pairing, port: server.port)
        // The page may call another server of the project, its API for instance.
        let more = others.map { Tunnel(pairing, port: $0) }
        tunnels = [main] + more
        for tunnel in more { _ = await tunnel.open() }
        guard let port = await main.open() else {
            failed = true
            return
        }
        page.load(port: port)
    }
}

@Observable @MainActor
private final class WebPage: NSObject, WKNavigationDelegate, WKUIDelegate {
    let view: WKWebView
    private(set) var title = ""
    private(set) var path = ""
    private(set) var progress = 1.0
    private(set) var canGoBack = false
    private(set) var canGoForward = false
    private(set) var failure: String?
    @ObservationIgnored private var watching: [NSKeyValueObservation] = []

    init(project: String) {
        let config = WKWebViewConfiguration()
        config.allowsInlineMediaPlayback = true
        // Two projects often share a port: what one leaves behind must not reach the other.
        let own = Array(SHA256.hash(data: Data(project.utf8)).prefix(16))
        config.websiteDataStore = WKWebsiteDataStore(forIdentifier: NSUUID(uuidBytes: own) as UUID)
        view = WKWebView(frame: .zero, configuration: config)
        super.init()
        view.navigationDelegate = self
        view.uiDelegate = self
        view.allowsBackForwardNavigationGestures = true
        view.isInspectable = true
        watching = [
            view.observe(\.title) { [weak self] _, _ in self?.follow() },
            view.observe(\.url) { [weak self] _, _ in self?.follow() },
            view.observe(\.estimatedProgress) { [weak self] _, _ in self?.follow() },
            view.observe(\.canGoBack) { [weak self] _, _ in self?.follow() },
            view.observe(\.canGoForward) { [weak self] _, _ in self?.follow() },
        ]
    }

    private nonisolated func follow() {
        Task { @MainActor in
            title = view.title ?? ""
            path = view.url.map { $0.path() == "/" ? "" : $0.path() } ?? ""
            progress = view.isLoading ? view.estimatedProgress : 1
            canGoBack = view.canGoBack
            canGoForward = view.canGoForward
        }
    }

    func load(port: UInt16) {
        failure = nil
        // Back from sleep: the page the user was on, at its new port.
        var parts = view.url.flatMap { URLComponents(url: $0, resolvingAgainstBaseURL: false) } ?? URLComponents()
        if parts.host != "localhost" { parts = URLComponents() }
        parts.scheme = "http"
        parts.host = "localhost"
        parts.port = Int(port)
        if let url = parts.url { view.load(URLRequest(url: url)) }
    }

    func reload() {
        failure = nil
        view.reload()
    }

    func webView(_: WKWebView, didFailProvisionalNavigation _: WKNavigation!, withError error: Error) {
        if (error as NSError).code != NSURLErrorCancelled { failure = error.localizedDescription }
        follow()
    }

    func webView(_: WKWebView, didFinish _: WKNavigation!) { follow() }

    /// A link that asks for another window opens here.
    func webView(_ view: WKWebView, createWebViewWith _: WKWebViewConfiguration, for action: WKNavigationAction, windowFeatures _: WKWindowFeatures) -> WKWebView? {
        view.load(action.request)
        return nil
    }
}

private struct WebView: UIViewRepresentable {
    var page: WebPage
    func makeUIView(context _: Context) -> WKWebView { page.view }
    func updateUIView(_: WKWebView, context _: Context) {}
}
