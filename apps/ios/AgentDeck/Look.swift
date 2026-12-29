import SwiftUI

/// The colors of the app on the Mac, whatever theme it wears.
struct Palette {
    private var colors: [String: String]

    init(_ sent: [String: String?], dark: Bool) {
        let own = dark ? Self.dark : Self.light
        colors = own.merging(sent.compactMapValues { $0 }) { _, new in new }
        hasBubble = sent.isEmpty || colors["bubble"] != nil && sent["bubble"] ?? nil != nil
    }

    let hasBubble: Bool

    subscript(_ name: String) -> Color {
        guard let hex = colors[name], let v = UInt32(hex, radix: 16) else { return .gray }
        let part = { (shift: UInt32) in Double(v >> shift & 0xFF) / 255 }
        return Color(.sRGB, red: part(24), green: part(16), blue: part(8), opacity: part(0))
    }

    var list: Color { self["sidebar"] }
    var chat: Color { self["chat"] }
    var surface: Color { self["surface"] }
    var raised: Color { self["raised"] }
    var hover: Color { self["hover"] }
    var selected: Color { self["selected"] }
    var border: Color { self["border"] }
    var text: Color { self["text"] }
    var muted: Color { self["textMuted"] }
    var faint: Color { self["textFaint"] }
    var primary: Color { self["primary"] }
    var onPrimary: Color { self["onPrimary"] }
    var blue: Color { self["blue"] }
    var green: Color { self["green"] }
    var red: Color { self["red"] }
    var amber: Color { self["amber"] }

    /// Before the Mac has said its colors.
    private static let dark = [
        "sidebar": "0f0f0dff", "chat": "191816ff", "surface": "23221fff", "raised": "2a2926ff", "hover": "ffffff12",
        "selected": "ffffff1f", "border": "ffffff14", "text": "f2f0ebff", "textMuted": "a8a49cff", "textFaint": "78746dff",
        "primary": "f2f0ebff", "onPrimary": "181715ff", "blue": "6ea8feff", "green": "3fcb72ff", "red": "f2555aff",
        "amber": "e8a04aff", "violet": "a78bfaff", "cyan": "5cc8d8ff", "bubble": "b83822ff", "bubbleText": "ffffffff",
    ]
    private static let light = [
        "sidebar": "e4e2ddff", "chat": "f6f5f2ff", "surface": "ffffffff", "raised": "ffffffff", "hover": "0000000d",
        "selected": "00000017", "border": "0000001a", "text": "181715ff", "textMuted": "5f5b54ff", "textFaint": "8a867fff",
        "primary": "181715ff", "onPrimary": "ffffffff", "blue": "1d5bd6ff", "green": "197543ff", "red": "c9302cff",
        "amber": "a65a08ff", "violet": "6338bfff", "cyan": "14788aff", "bubble": "b5331cff", "bubbleText": "ffffffff",
    ]
}

private struct PaletteKey: EnvironmentKey {
    static let defaultValue = Palette([:], dark: false)
}

extension EnvironmentValues {
    var palette: Palette {
        get { self[PaletteKey.self] }
        set { self[PaletteKey.self] = newValue }
    }
}

/// An icon of the Mac's set, that grows with the text around it.
struct Icon: View {
    var name: String
    @ScaledMetric private var size: CGFloat

    init(_ name: String, _ size: CGFloat = 16) {
        self.name = name
        _size = ScaledMetric(wrappedValue: size, relativeTo: .body)
    }

    var body: some View {
        Image(UIImage(named: name) == nil ? "wrench" : name)
            .renderingMode(.template)
            .resizable()
            .scaledToFit()
            .frame(width: size, height: size)
            .accessibilityHidden(true)
    }
}

/// Mark of the provider of an agent.
struct AgentLogo: View {
    var agent: String?
    var size: CGFloat = 14
    @Environment(\.palette) private var palette

    var body: some View {
        if let agent {
            Icon("agent-\(agent)", size)
                .foregroundStyle(agent == "claude" ? Color(red: 0.851, green: 0.467, blue: 0.341) : palette.text)
                .accessibilityHidden(false)
                .accessibilityLabel(agent.capitalized)
        }
    }
}

struct StopMark: View {
    var body: some View { RoundedRectangle(cornerRadius: 2.5).frame(width: 11, height: 11) }
}

/// Turns while something works.
struct Turning: View {
    var size: CGFloat = 14
    @State private var turned = false
    @Environment(\.accessibilityReduceMotion) private var still

    var body: some View {
        Icon("loader-circle", size)
            .rotationEffect(.degrees(turned ? 360 : 0))
            .onAppear {
                guard !still else { return }
                withAnimation(.linear(duration: 1).repeatForever(autoreverses: false)) { turned = true }
            }
    }
}

/// The app's buttons: full, or quiet.
struct Pill: ButtonStyle {
    enum Look { case primary, plain, quiet }
    var look = Look.plain
    var wide = false
    @Environment(\.palette) private var palette
    @Environment(\.isEnabled) private var enabled

    func makeBody(configuration: Configuration) -> some View {
        configuration.label
            .font(.subheadline.weight(look == .primary ? .semibold : .medium))
            .lineLimit(1)
            .minimumScaleFactor(0.8)
            .padding(.horizontal, 14)
            .frame(maxWidth: wide ? .infinity : nil, minHeight: 44)
            .foregroundStyle(look == .primary ? palette.onPrimary : look == .quiet ? palette.muted : palette.text)
            .background(look == .primary ? palette.primary : .clear, in: .rect(cornerRadius: 12))
            .overlay {
                if look == .plain { RoundedRectangle(cornerRadius: 12).strokeBorder(palette.border) }
            }
            .opacity(enabled ? configuration.isPressed ? 0.7 : 1 : 0.4)
            .contentShape(.rect)
    }
}

extension View {
    /// A card, as on the Mac.
    func card(_ palette: Palette) -> some View {
        background(palette.surface, in: .rect(cornerRadius: 14))
            .overlay { RoundedRectangle(cornerRadius: 14).strokeBorder(palette.border) }
    }
}

/// A planet that says there is nothing here.
struct Nothing: View {
    var planet: String
    var title: String
    var note: String
    @Environment(\.palette) private var palette

    var body: some View {
        VStack(spacing: 10) {
            PlanetView(planet: planet, key: title, size: 72)
            Text(title).font(.headline).foregroundStyle(palette.text)
            Text(note).font(.subheadline).foregroundStyle(palette.muted)
        }
        .multilineTextAlignment(.center)
        .padding(.horizontal, 36)
        .padding(.vertical, 60)
        .frame(maxWidth: .infinity)
    }
}
