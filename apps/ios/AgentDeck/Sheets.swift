import SwiftUI

/// Start an agent on the Mac.
struct NewChatSheet: View {
    var project: String?
    @Environment(Deck.self) private var deck
    @Environment(\.dismiss) private var dismiss
    @Environment(\.palette) private var palette
    @AppStorage("project") private var lastProject = ""
    @AppStorage("agent") private var lastAgent = ""
    @State private var chosen: String?
    @State private var agent: String?
    @State private var model: String?
    @State private var permission = "ask"
    @State private var text = ""
    @FocusState private var typing: Bool

    private var current: Agent? { deck.home.agents.first { $0.id == agent } }

    var body: some View {
        NavigationStack {
            ScrollView {
                VStack(alignment: .leading, spacing: 22) {
                    part(t("Projet", "Project")) {
                        ScrollView(.horizontal, showsIndicators: false) {
                            HStack(spacing: 6) {
                                ForEach(deck.home.projects) { p in
                                    choice(chosen == p.id) { chosen = p.id } label: {
                                        PlanetView(planet: p.planet, key: p.id, size: 26)
                                        Text(p.name)
                                    }
                                }
                            }
                        }
                        .scrollClipDisabled()
                    }
                    part("Agent") {
                        ScrollView(.horizontal, showsIndicators: false) {
                            HStack(spacing: 6) {
                                ForEach(deck.home.agents) { a in
                                    choice(agent == a.id) { agent = a.id; model = a.model } label: {
                                        AgentLogo(agent: a.id, size: 16)
                                        Text(a.name)
                                    }
                                }
                            }
                        }
                        .scrollClipDisabled()
                    }
                    HStack(spacing: 8) {
                        if let current, !current.models.isEmpty {
                            menu("cpu", current.models.first { $0.id == model }?.name ?? t("Modèle par défaut", "Default model")) {
                                Picker("", selection: $model) { ForEach(current.models) { Text($0.name).tag(Optional($0.id)) } }
                            }
                        }
                        let level = deck.home.permissions.first { $0.id == permission }
                        menu(level?.icon ?? "hand", level?.name ?? "") {
                            Picker("", selection: $permission) {
                                ForEach(deck.home.permissions) { p in Text(p.name + "\n" + p.note).tag(p.id) }
                            }
                        }
                    }
                    TextField(t("Que doit faire l'agent ?", "What should the agent do?"), text: $text, axis: .vertical)
                        .lineLimit(4...14).focused($typing).padding(16).frame(maxWidth: .infinity, alignment: .leading)
                        .background(palette.surface, in: .rect(cornerRadius: 20)).overlay { RoundedRectangle(cornerRadius: 20).strokeBorder(palette.border) }
                }
                .padding(20)
            }
            .scrollDismissesKeyboard(.interactively)
            .background(palette.list)
            .navigationTitle(t("Nouvelle conversation", "New chat"))
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) { Button { dismiss() } label: { Icon("x", 17) }.accessibilityLabel(t("Annuler", "Cancel")) }
                ToolbarItem(placement: .confirmationAction) { Button(t("Lancer", "Start")) { start() }.fontWeight(.semibold).disabled(!ready) }
            }
        }
        .onAppear {
            let projects = deck.home.projects.map(\.id)
            chosen = [project, lastProject, deck.home.project].compactMap { $0 }.first(where: projects.contains) ?? projects.first
            let agents = deck.home.agents.map(\.id)
            agent = [lastAgent, deck.home.agent].compactMap { $0 }.first(where: agents.contains) ?? agents.first
            model = current?.model
        }
        // Not for the choices made as the sheet opens.
        .sensoryFeedback(.impact(weight: .medium), trigger: [chosen, agent, model, permission]) { old, _ in old[0] != nil || old[1] != nil }
    }

    private var ready: Bool { chosen != nil && agent != nil && !text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty }

    private func start() {
        guard let chosen, let agent, deck.start(project: chosen, agent: agent, model: model, permission: permission, text: text) else { return }
        lastProject = chosen
        lastAgent = agent
        dismiss()
    }

    private func part(_ title: String, @ViewBuilder _ content: () -> some View) -> some View {
        VStack(alignment: .leading, spacing: 10) {
            Text(title).font(.footnote.weight(.medium)).foregroundStyle(palette.muted)
            content()
        }
    }

    private func choice(_ on: Bool, _ act: @escaping () -> Void, @ViewBuilder label: () -> some View) -> some View {
        Button(action: act) {
            HStack(spacing: 8, content: label).font(.subheadline.weight(.medium)).foregroundStyle(palette.text).padding(.horizontal, 12).frame(height: 44)
                .background(on ? palette.selected : .clear, in: .rect(cornerRadius: 12))
                .overlay { RoundedRectangle(cornerRadius: 12).strokeBorder(on ? palette.muted : palette.border) }
                .contentShape(.rect)
        }
        .buttonStyle(.plain)
        .accessibilityAddTraits(on ? .isSelected : [])
    }

    private func menu(_ icon: String, _ name: String, @ViewBuilder _ content: () -> some View) -> some View {
        Menu(content: content) {
            HStack(spacing: 7) {
                Icon(icon, 14)
                Text(name).lineLimit(1)
                Icon("chevron-down", 11).foregroundStyle(palette.faint)
            }
            .font(.subheadline).foregroundStyle(palette.text).padding(.horizontal, 12).frame(height: 44)
            .overlay { RoundedRectangle(cornerRadius: 12).strokeBorder(palette.border) }
        }
    }
}

struct SettingsSheet: View {
    @Environment(Deck.self) private var deck
    @Environment(\.dismiss) private var dismiss
    @Environment(\.palette) private var palette
    @State private var leaving = false

    var body: some View {
        NavigationStack {
            ScrollView {
                VStack(alignment: .leading, spacing: 16) {
                    HStack(spacing: 14) {
                        PlanetView(planet: "earth", key: "settings", size: 48)
                        VStack(alignment: .leading, spacing: 3) {
                            Text(deck.pairing?.mac ?? "Mac").font(.headline).foregroundStyle(palette.text)
                            HStack(spacing: 6) {
                                Circle().fill(deck.link == .online ? palette.green : palette.amber).frame(width: 7, height: 7)
                                Text(deck.link == .online ? t("Connecté", "Connected") : t("Pas connecté", "Not connected"))
                            }
                            .font(.subheadline).foregroundStyle(palette.muted)
                        }
                        Spacer(minLength: 0)
                    }
                    .padding(16)
                    .card(palette)
                    Text(t("La langue et les couleurs suivent celles d'AgentDeck sur le Mac. Hors de chez toi, active Tailscale sur les deux appareils.", "The language and the colors follow AgentDeck on the Mac. Away from home, turn Tailscale on for both devices."))
                        .font(.footnote).foregroundStyle(palette.muted)
                    Button(t("Oublier ce Mac", "Forget this Mac")) { leaving = true }.buttonStyle(Pill(wide: true))
                }
                .padding(20)
            }
            .background(palette.list)
            .navigationTitle(t("Réglages", "Settings"))
            .navigationBarTitleDisplayMode(.inline)
            .toolbar { ToolbarItem(placement: .confirmationAction) { Button("OK") { dismiss() } } }
        }
        .presentationDetents([.medium, .large])
        .sensoryFeedback(.warning, trigger: leaving) { _, now in now }
        .confirmationDialog(t("Il faudra scanner un nouveau code pour revenir.", "You will need to scan a new code to come back."), isPresented: $leaving, titleVisibility: .visible) {
            Button(t("Oublier ce Mac", "Forget this Mac"), role: .destructive) {
                dismiss()
                deck.forget()
            }
        }
    }
}
