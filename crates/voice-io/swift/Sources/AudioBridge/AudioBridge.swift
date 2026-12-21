import AVFoundation
import Foundation

// One AVAudioEngine for the whole call: the microphone (optionally through Apple's voice
// processing, which cancels what the engine itself plays) and an AVAudioPlayerNode for the
// Master's voice and the chimes.
//
// Threading: every method is callable from any thread. `control` serializes what changes the
// engine (play, rebuild, stop); `lock` guards the small state shared with the audio threads and
// is never held while the engine stops. The Rust callbacks run while `lock` is held, so they
// must not call back into the engine. After `ab_engine_stop` returns no callback runs again.
//
// The microphone is watched: when voice processing gives only zeros, the engine is rebuilt
// without it; when a device change stops the engine, it is rebuilt with the new format.

public typealias InputCallback = @convention(c) (UnsafeMutableRawPointer?, UnsafePointer<Float>?, Int32, Double) -> Void
public typealias EventCallback = @convention(c) (UnsafeMutableRawPointer?, Int32, UInt64) -> Void

private let eventPlaybackDone: Int32 = 1
/// The microphone path was rebuilt; id is 1 with voice processing, 0 without.
private let eventInputChanged: Int32 = 2
/// No sound comes from the microphone, whatever was tried.
private let eventInputDead: Int32 = 3

/// A live microphone is never exactly silent: past this delay, zeros mean a dead input.
private let silenceTimeout = 1.5
private let maxRebuilds = 5

private func cString(_ text: String) -> UnsafeMutablePointer<CChar>? {
    return strdup(text)
}

/// Device formats on stderr when `AGENTDECK_AUDIO_DEBUG` is set.
private func debugLog(_ text: @autoclosure () -> String) {
    if ProcessInfo.processInfo.environment["AGENTDECK_AUDIO_DEBUG"] != nil {
        FileHandle.standardError.write(Data("[audio] \(text())\n".utf8))
    }
}

private final class Bridge {
    let engine = AVAudioEngine()
    let player = AVAudioPlayerNode()
    let lock = NSRecursiveLock()
    let control = NSRecursiveLock()
    /// Rebuilds run here, never inside an engine notification.
    let queue = DispatchQueue(label: "agentdeck.audio-bridge")
    var vpActive = false
    var tapFormat: AVAudioFormat?
    /// The input gave a non-zero sample since the last (re)build.
    var heardSignal = false
    var tapChannel = 0
    var inputGeneration: UInt64 = 0
    var rebuildFailures = 0
    var alive = true
    var muted = false
    var playing = false
    /// Bumped by every play and stop: a completion of an older playback is ignored.
    var token: UInt64 = 0
    var playingId: UInt64 = 0
    var connectedRate: Double = 0
    var connectedChannels: AVAudioChannelCount = 0
    var ctx: UnsafeMutableRawPointer?
    var inputCb: InputCallback
    var eventCb: EventCallback
    var observer: NSObjectProtocol?

    init(ctx: UnsafeMutableRawPointer?, inputCb: @escaping InputCallback, eventCb: @escaping EventCallback) {
        self.ctx = ctx
        self.inputCb = inputCb
        self.eventCb = eventCb
    }

    /// Hands one mono channel to Rust. Voice processing can expose several channels: the
    /// first is the processed voice, another one is used only while the first is silent.
    func deliver(_ buffer: AVAudioPCMBuffer) {
        lock.lock()
        defer { lock.unlock() }
        guard alive, let data = buffer.floatChannelData else { return }
        let frames = Int(buffer.frameLength)
        guard frames > 0 else { return }
        var channel = 0
        if !heardSignal {
            guard let live = (0..<Int(buffer.format.channelCount)).first(where: { hasSignal(data[$0], frames) }) else { return }
            heardSignal = true
            tapChannel = live
            debugLog("mic signal on channel \(live) of \(buffer.format.channelCount)")
        }
        channel = min(tapChannel, Int(buffer.format.channelCount) - 1)
        if !muted {
            inputCb(ctx, data[channel], Int32(frames), buffer.format.sampleRate)
        }
    }

    private func hasSignal(_ samples: UnsafePointer<Float>, _ count: Int) -> Bool {
        for i in 0..<count where abs(samples[i]) > 1e-7 { return true }
        return false
    }

    /// Installs the microphone tap and starts the engine. Call with `control` held.
    func startInput(vp: Bool) -> Bool {
        let input = engine.inputNode
        if input.isVoiceProcessingEnabled != vp {
            do {
                try input.setVoiceProcessingEnabled(vp)
            } catch {
                debugLog("voice processing \(vp): \(error)")
                return false
            }
        }
        if vp, #available(macOS 14.0, *) {
            // Keep the user's music and other apps at their own volume.
            input.voiceProcessingOtherAudioDuckingConfiguration =
                AVAudioVoiceProcessingOtherAudioDuckingConfiguration(
                    enableAdvancedDucking: false, duckingLevel: .min)
        }
        let format = input.outputFormat(forBus: 0)
        debugLog("vp=\(vp) hw=\(input.inputFormat(forBus: 0)) tap=\(format) out=\(engine.outputNode.outputFormat(forBus: 0))")
        if format.channelCount == 0 || format.sampleRate <= 0 {
            return false
        }
        lock.lock()
        heardSignal = false
        tapChannel = 0
        inputGeneration &+= 1
        let generation = inputGeneration
        lock.unlock()
        input.installTap(onBus: 0, bufferSize: 1024, format: format) { [weak self] buffer, _ in
            self?.deliver(buffer)
        }
        engine.prepare()
        do {
            try engine.start()
        } catch {
            debugLog("engine start: \(error)")
            input.removeTap(onBus: 0)
            return false
        }
        vpActive = vp
        tapFormat = format
        queue.asyncAfter(deadline: .now() + silenceTimeout) { [weak self] in
            self?.checkSignal(generation)
        }
        return true
    }

    /// Zeros only since the start: do without voice processing, then report a dead input.
    private func checkSignal(_ generation: UInt64) {
        control.lock()
        defer { control.unlock() }
        lock.lock()
        let silent = alive && inputGeneration == generation && !heardSignal
        lock.unlock()
        guard silent else { return }
        debugLog("no mic signal, vp=\(vpActive)")
        if vpActive {
            rebuild(vp: false)
        } else {
            send(eventInputDead, 0)
        }
    }

    /// A device change (headphones, AirPods) stopped the engine or changed its format.
    func configurationChanged() {
        control.lock()
        defer { control.unlock() }
        guard isAlive() else { return }
        let now = engine.inputNode.outputFormat(forBus: 0)
        if engine.isRunning && now == tapFormat {
            return
        }
        rebuild(vp: vpActive)
    }

    /// Call with `control` held.
    private func rebuild(vp: Bool) {
        // What was playing is lost: say it ended, so the call moves on.
        lock.lock()
        let cut = playing ? playingId : nil
        playing = false
        token &+= 1
        lock.unlock()
        tapFormat = nil
        engine.inputNode.removeTap(onBus: 0)
        player.stop()
        engine.stop()
        if let cut = cut {
            send(eventPlaybackDone, cut)
        }
        if startInput(vp: vp) || (vp && startInput(vp: false)) {
            rebuildFailures = 0
            send(eventInputChanged, vpActive ? 1 : 0)
            return
        }
        rebuildFailures += 1
        if rebuildFailures >= maxRebuilds {
            send(eventInputDead, 0)
            return
        }
        // The new device may need a moment.
        queue.asyncAfter(deadline: .now() + 0.4) { [weak self] in
            guard let self = self else { return }
            self.control.lock()
            defer { self.control.unlock() }
            if self.isAlive() && self.tapFormat == nil {
                self.rebuild(vp: vp)
            }
        }
    }

    private func isAlive() -> Bool {
        lock.lock()
        defer { lock.unlock() }
        return alive
    }

    private func send(_ event: Int32, _ id: UInt64) {
        lock.lock()
        defer { lock.unlock() }
        if alive {
            eventCb(ctx, event, id)
        }
    }

    func playbackFinished(token finished: UInt64, id: UInt64) {
        lock.lock()
        defer { lock.unlock() }
        guard alive, token == finished else { return }
        playing = false
        eventCb(ctx, eventPlaybackDone, id)
    }
}

@_cdecl("ab_free_string")
public func ab_free_string(_ p: UnsafeMutablePointer<CChar>?) {
    free(p)
}

/// 1 when the microphone may be used (asks the user the first time), 0 when denied.
@_cdecl("ab_mic_authorize")
public func ab_mic_authorize() -> Int32 {
    switch AVCaptureDevice.authorizationStatus(for: .audio) {
    case .authorized:
        return 1
    case .denied, .restricted:
        return 0
    default:
        let sem = DispatchSemaphore(value: 0)
        var granted = false
        AVCaptureDevice.requestAccess(for: .audio) { ok in
            granted = ok
            sem.signal()
        }
        sem.wait()
        return granted ? 1 : 0
    }
}

/// Starts the engine. Returns an opaque token, or NULL with `*out_err` set (free it with
/// `ab_free_string`). `*out_vp_active` tells whether voice processing is really on.
@_cdecl("ab_engine_start")
public func ab_engine_start(
    _ voiceProcessing: Int32,
    _ ctx: UnsafeMutableRawPointer?,
    _ inputCb: InputCallback?,
    _ eventCb: EventCallback?,
    _ outVpActive: UnsafeMutablePointer<Int32>?,
    _ outErr: UnsafeMutablePointer<UnsafeMutablePointer<CChar>?>?
) -> UnsafeMutableRawPointer? {
    outVpActive?.pointee = 0
    outErr?.pointee = nil
    guard let inputCb = inputCb, let eventCb = eventCb else {
        outErr?.pointee = cString("callbacks manquants")
        return nil
    }

    func attempt(vp: Bool) -> Bridge? {
        let bridge = Bridge(ctx: ctx, inputCb: inputCb, eventCb: eventCb)
        bridge.engine.attach(bridge.player)
        let playFormat = AVAudioFormat(standardFormatWithSampleRate: 22_050, channels: 1)
        bridge.engine.connect(bridge.player, to: bridge.engine.mainMixerNode, format: playFormat)
        bridge.connectedRate = 22_050
        bridge.connectedChannels = 1
        bridge.control.lock()
        defer { bridge.control.unlock() }
        return bridge.startInput(vp: vp) ? bridge : nil
    }

    // Voice processing can fail on odd devices: run without it, the caller is told.
    guard let bridge = (voiceProcessing != 0 ? attempt(vp: true) : nil) ?? attempt(vp: false) else {
        outErr?.pointee = cString("le moteur audio n'a pas démarré (micro indisponible ?)")
        return nil
    }
    outVpActive?.pointee = bridge.vpActive ? 1 : 0
    bridge.observer = NotificationCenter.default.addObserver(
        forName: .AVAudioEngineConfigurationChange, object: bridge.engine, queue: nil
    ) { [weak bridge] _ in
        // Let the devices settle; the engine must not be changed inside its notification.
        guard let queue = bridge?.queue else { return }
        queue.asyncAfter(deadline: .now() + 0.2) { bridge?.configurationChanged() }
    }
    return Unmanaged.passRetained(bridge).toOpaque()
}

private func bridge(_ token: UnsafeMutableRawPointer?) -> Bridge? {
    guard let token = token else { return nil }
    return Unmanaged<Bridge>.fromOpaque(token).takeUnretainedValue()
}

/// Plays `path` (replacing what plays now). `id` comes back in the PlaybackDone event.
@_cdecl("ab_engine_play_file")
public func ab_engine_play_file(_ tok: UnsafeMutableRawPointer?, _ path: UnsafePointer<CChar>?, _ id: UInt64) -> Int32 {
    guard let b = bridge(tok), let path = path else { return -1 }
    let url = URL(fileURLWithPath: String(cString: path))
    guard let file = try? AVAudioFile(forReading: url) else { return -2 }
    let format = file.processingFormat

    b.control.lock()
    defer { b.control.unlock() }
    b.lock.lock()
    defer { b.lock.unlock() }
    guard b.alive else { return -3 }
    b.token &+= 1
    let mine = b.token
    b.player.stop()
    b.player.volume = 1
    if format.sampleRate != b.connectedRate || format.channelCount != b.connectedChannels {
        b.engine.disconnectNodeOutput(b.player)
        b.engine.connect(b.player, to: b.engine.mainMixerNode, format: format)
        b.connectedRate = format.sampleRate
        b.connectedChannels = format.channelCount
    }
    if !b.engine.isRunning {
        try? b.engine.start()
        // `play` on a stopped engine raises an exception: report it instead.
        guard b.engine.isRunning else { return -4 }
    }
    b.player.scheduleFile(file, at: nil, completionCallbackType: .dataPlayedBack) { [weak b] _ in
        b?.playbackFinished(token: mine, id: id)
    }
    b.player.play()
    b.playing = true
    b.playingId = id
    return 0
}

/// Stops what plays, fading out over `fadeMs`. No PlaybackDone follows.
@_cdecl("ab_engine_stop_playback")
public func ab_engine_stop_playback(_ tok: UnsafeMutableRawPointer?, _ fadeMs: UInt32) {
    guard let b = bridge(tok) else { return }
    b.lock.lock()
    guard b.alive else {
        b.lock.unlock()
        return
    }
    b.token &+= 1
    let mine = b.token
    b.playing = false
    if fadeMs == 0 {
        b.player.stop()
        b.lock.unlock()
        return
    }
    b.lock.unlock()
    let steps = 5
    DispatchQueue.global(qos: .userInitiated).async { [weak b] in
        guard let b = b else { return }
        for i in 1...steps {
            b.lock.lock()
            let current = b.alive && b.token == mine
            if current {
                b.player.volume = Float(steps - i) / Float(steps)
            }
            b.lock.unlock()
            if !current { return }
            Thread.sleep(forTimeInterval: Double(fadeMs) / 1000.0 / Double(steps))
        }
        b.lock.lock()
        if b.alive && b.token == mine {
            b.player.stop()
            b.player.volume = 1
        }
        b.lock.unlock()
    }
}

/// Seconds played of the current file, or -1 when nothing plays.
@_cdecl("ab_engine_position")
public func ab_engine_position(_ tok: UnsafeMutableRawPointer?) -> Double {
    guard let b = bridge(tok) else { return -1 }
    b.lock.lock()
    defer { b.lock.unlock() }
    guard b.alive, b.playing, b.player.isPlaying,
        let node = b.player.lastRenderTime,
        let time = b.player.playerTime(forNodeTime: node), time.sampleRate > 0
    else { return -1 }
    return max(0, Double(time.sampleTime) / time.sampleRate)
}

@_cdecl("ab_engine_set_muted")
public func ab_engine_set_muted(_ tok: UnsafeMutableRawPointer?, _ muted: Int32) {
    guard let b = bridge(tok) else { return }
    b.lock.lock()
    b.muted = muted != 0
    b.lock.unlock()
}

/// Stops the engine and releases the token. Waits for a callback in flight; none runs after.
@_cdecl("ab_engine_stop")
public func ab_engine_stop(_ tok: UnsafeMutableRawPointer?) {
    guard let tok = tok else { return }
    let b = Unmanaged<Bridge>.fromOpaque(tok).takeRetainedValue()
    b.lock.lock()
    b.alive = false
    b.lock.unlock()
    if let observer = b.observer {
        NotificationCenter.default.removeObserver(observer)
        b.observer = nil
    }
    // Wait for a rebuild in flight; a later one sees `alive` false.
    b.control.lock()
    b.engine.inputNode.removeTap(onBus: 0)
    b.player.stop()
    b.engine.stop()
    b.control.unlock()
}
