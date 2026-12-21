import AVFoundation
import Foundation

// One AVAudioEngine for the whole call: the microphone (optionally through Apple's voice
// processing, which cancels what the engine itself plays) and an AVAudioPlayerNode for the
// Master's voice and the chimes.
//
// Threading: every method is callable from any thread. The Rust callbacks run on audio
// threads while `lock` is held, so they must not call back into the engine. After
// `ab_engine_stop` returns no callback runs again.

public typealias InputCallback = @convention(c) (UnsafeMutableRawPointer?, UnsafePointer<Float>?, Int32, Double) -> Void
public typealias EventCallback = @convention(c) (UnsafeMutableRawPointer?, Int32, UInt64) -> Void

private let eventPlaybackDone: Int32 = 1

private func cString(_ text: String) -> UnsafeMutablePointer<CChar>? {
    return strdup(text)
}

private final class Bridge {
    let engine = AVAudioEngine()
    let player = AVAudioPlayerNode()
    let lock = NSRecursiveLock()
    var alive = true
    var muted = false
    var playing = false
    /// Bumped by every play and stop: a completion of an older playback is ignored.
    var token: UInt64 = 0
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

    func deliver(_ buffer: AVAudioPCMBuffer) {
        lock.lock()
        defer { lock.unlock() }
        guard alive, !muted, let data = buffer.floatChannelData else { return }
        let frames = Int32(buffer.frameLength)
        if frames > 0 {
            inputCb(ctx, data[0], frames, buffer.format.sampleRate)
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

    func attempt(vp: Bool) -> (Bridge, Bool)? {
        let bridge = Bridge(ctx: ctx, inputCb: inputCb, eventCb: eventCb)
        let input = bridge.engine.inputNode
        var vpActive = false
        if vp {
            do {
                try input.setVoiceProcessingEnabled(true)
                vpActive = true
                if #available(macOS 14.0, *) {
                    // Keep the user's music and other apps at their own volume.
                    input.voiceProcessingOtherAudioDuckingConfiguration =
                        AVAudioVoiceProcessingOtherAudioDuckingConfiguration(
                            enableAdvancedDucking: false, duckingLevel: .min)
                }
            } catch {
                return nil
            }
        }
        let format = input.outputFormat(forBus: 0)
        if format.channelCount == 0 || format.sampleRate <= 0 {
            return nil
        }
        bridge.engine.attach(bridge.player)
        let mixer = bridge.engine.mainMixerNode
        let playFormat = AVAudioFormat(standardFormatWithSampleRate: 22_050, channels: 1)
        bridge.engine.connect(bridge.player, to: mixer, format: playFormat)
        bridge.connectedRate = 22_050
        bridge.connectedChannels = 1
        input.installTap(onBus: 0, bufferSize: 1024, format: format) { [weak bridge] buffer, _ in
            bridge?.deliver(buffer)
        }
        bridge.engine.prepare()
        do {
            try bridge.engine.start()
        } catch {
            input.removeTap(onBus: 0)
            return nil
        }
        return (bridge, vpActive)
    }

    var result: (Bridge, Bool)?
    if voiceProcessing != 0 {
        result = attempt(vp: true)
        // Voice processing can fail on odd devices: run without it, the caller is told.
        if result == nil {
            result = attempt(vp: false)
        }
    } else {
        result = attempt(vp: false)
    }
    guard let (bridge, vpActive) = result else {
        outErr?.pointee = cString("le moteur audio n'a pas démarré (micro indisponible ?)")
        return nil
    }
    outVpActive?.pointee = vpActive ? 1 : 0
    bridge.observer = NotificationCenter.default.addObserver(
        forName: .AVAudioEngineConfigurationChange, object: bridge.engine, queue: nil
    ) { [weak bridge] _ in
        // A device change (headphones, AirPods) stops the engine: bring it back.
        guard let bridge = bridge else { return }
        bridge.lock.lock()
        let alive = bridge.alive
        bridge.lock.unlock()
        if alive && !bridge.engine.isRunning {
            try? bridge.engine.start()
        }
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
    }
    b.player.scheduleFile(file, at: nil, completionCallbackType: .dataPlayedBack) { [weak b] _ in
        b?.playbackFinished(token: mine, id: id)
    }
    b.player.play()
    b.playing = true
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
    b.engine.inputNode.removeTap(onBus: 0)
    b.player.stop()
    b.engine.stop()
}
