import AVFoundation
import SwiftUI

/// No Mac yet: scan its code.
struct WelcomeScreen: View {
    var join: (PairingLink) async -> String?
    @Environment(Deck.self) private var deck
    @Environment(\.palette) private var palette
    @State private var scanning = false
    @State private var busy = false
    @State private var failure: String?

    var body: some View {
        ScrollView {
            VStack(spacing: 28) {
                HStack(spacing: 10) {
                    PlanetView(planet: "mars", key: "w1", size: 44)
                    PlanetView(planet: "earth", key: "w2", size: 84)
                    PlanetView(planet: "jupiter", key: "w3", size: 44)
                }
                .padding(.top, 44)
                VStack(spacing: 8) {
                    Text("AgentDeck").font(.largeTitle.bold())
                    Text(deck.removed
                        ? t("Cet iPhone a été retiré du Mac. Scanne un nouveau code pour revenir.", "This iPhone was removed from the Mac. Scan a new code to come back.")
                        : t("Suis tes agents depuis l'iPhone, pendant qu'ils travaillent sur ton Mac.", "Follow your agents from the iPhone while they work on your Mac."))
                        .foregroundStyle(palette.muted)
                        .multilineTextAlignment(.center)
                }
                VStack(alignment: .leading, spacing: 14) {
                    step(1, t("Sur le Mac, ouvre les réglages d'AgentDeck, puis Téléphone.", "On the Mac, open the settings of AgentDeck, then Phone."))
                    step(2, t("Active l'accès, puis scanne le code affiché.", "Turn the access on, then scan the code it shows."))
                }
                .padding(18)
                .frame(maxWidth: .infinity, alignment: .leading)
                .card(palette)
                if let failure {
                    Text(failure).font(.subheadline).foregroundStyle(palette.red).multilineTextAlignment(.center)
                }
                VStack(spacing: 10) {
                    Button { scanning = true } label: {
                        if busy { Turning() } else { Text(t("Scanner le code", "Scan the code")) }
                    }
                    .buttonStyle(Pill(look: .primary, wide: true))
                    PasteButton(payloadType: String.self) { said in
                        let text = said.first ?? ""
                        Task { @MainActor in use(text) }
                    }
                    .labelStyle(.titleAndIcon)
                    .buttonBorderShape(.roundedRectangle(radius: 12))
                    .tint(palette.muted)
                    Text(t("ou colle le lien copié sur le Mac", "or paste the link copied on the Mac")).font(.footnote).foregroundStyle(palette.faint)
                }
                .disabled(busy)
            }
            .padding(.horizontal, 24)
            .padding(.bottom, 32)
            .frame(maxWidth: 480)
            .frame(maxWidth: .infinity)
        }
        .foregroundStyle(palette.text)
        .background(palette.list)
        // The code is read, then refused or not. A good one is felt once the Mac lets us in.
        .sensoryFeedback(.impact(weight: .medium), trigger: busy) { _, now in now }
        .sensoryFeedback(.error, trigger: failure) { _, now in now != nil }
        .sheet(isPresented: $scanning) {
            ScanSheet { text in
                scanning = false
                use(text)
            }
        }
    }

    private func step(_ n: Int, _ text: String) -> some View {
        HStack(alignment: .firstTextBaseline, spacing: 12) {
            Text("\(n)").font(.footnote.weight(.semibold)).foregroundStyle(palette.muted)
                .frame(width: 24, height: 24).background(palette.hover, in: .circle)
            Text(text).font(.subheadline)
        }
    }

    private func use(_ text: String) {
        guard let link = PairingLink(text) else {
            failure = t("Ce n'est pas un code d'AgentDeck.", "This is not a code of AgentDeck.")
            return
        }
        busy = true
        failure = nil
        Task {
            failure = await join(link)
            busy = false
        }
    }
}

private struct ScanSheet: View {
    var found: (String) -> Void
    @Environment(\.dismiss) private var dismiss
    @Environment(\.palette) private var palette
    @State private var allowed: Bool?

    var body: some View {
        NavigationStack {
            ZStack {
                Color.black.ignoresSafeArea()
                if allowed == true {
                    Scanner(found: found).ignoresSafeArea()
                    RoundedRectangle(cornerRadius: 28).strokeBorder(.white.opacity(0.9), lineWidth: 3).frame(width: 240, height: 240)
                } else if allowed == false {
                    VStack(spacing: 14) {
                        Text(t("L'appareil photo n'est pas disponible. Autorise-le dans Réglages, ou colle le lien.", "The camera is not available. Allow it in Settings, or paste the link."))
                            .multilineTextAlignment(.center)
                        if let settings = URL(string: UIApplication.openSettingsURLString) {
                            Link(t("Ouvrir Réglages", "Open Settings"), destination: settings).fontWeight(.semibold)
                        }
                    }
                    .foregroundStyle(.white)
                    .tint(.white)
                    .padding(32)
                }
            }
            .toolbar { ToolbarItem(placement: .cancellationAction) { Button(t("Annuler", "Cancel")) { dismiss() }.tint(.white) } }
        }
        .task { allowed = await AVCaptureDevice.requestAccess(for: .video) && AVCaptureDevice.default(for: .video) != nil }
    }
}

private struct Scanner: UIViewRepresentable {
    var found: (String) -> Void

    final class Preview: UIView {
        override class var layerClass: AnyClass { AVCaptureVideoPreviewLayer.self }
        var preview: AVCaptureVideoPreviewLayer { layer as! AVCaptureVideoPreviewLayer }
    }

    final class Reader: NSObject, AVCaptureMetadataOutputObjectsDelegate {
        let session = AVCaptureSession()
        var found: ((String) -> Void)?

        func metadataOutput(_: AVCaptureMetadataOutput, didOutput objects: [AVMetadataObject], from _: AVCaptureConnection) {
            // Other codes around are none of our business.
            guard let text = objects.lazy.compactMap({ ($0 as? AVMetadataMachineReadableCodeObject)?.stringValue }).first(where: { PairingLink($0) != nil }) else { return }
            found?(text)
            found = nil
        }
    }

    func makeCoordinator() -> Reader { Reader() }

    func makeUIView(context: Context) -> Preview {
        let view = Preview()
        let reader = context.coordinator
        reader.found = found
        view.preview.session = reader.session
        view.preview.videoGravity = .resizeAspectFill
        guard let camera = AVCaptureDevice.default(for: .video), let input = try? AVCaptureDeviceInput(device: camera), reader.session.canAddInput(input) else { return view }
        reader.session.addInput(input)
        let output = AVCaptureMetadataOutput()
        reader.session.addOutput(output)
        output.setMetadataObjectsDelegate(reader, queue: .main)
        output.metadataObjectTypes = [.qr]
        DispatchQueue.global(qos: .userInitiated).async { reader.session.startRunning() }
        return view
    }

    func updateUIView(_: Preview, context _: Context) {}

    static func dismantleUIView(_: Preview, coordinator: Reader) {
        DispatchQueue.global().async { coordinator.session.stopRunning() }
    }
}
