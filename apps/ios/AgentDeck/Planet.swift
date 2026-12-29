import SwiftUI

// The planets of the app on the Mac (crates/app/src/avatar.rs), drawn the same way: surface marks
// projected from a sphere, and a face that turns with it.

private typealias Pt = CGPoint

enum Planet: String {
    case mars, saturn, venus, earth, uranus, jupiter

    fileprivate var ground: UInt32 {
        switch self {
        case .mars: 0xE5673F
        case .saturn: 0xF4C65A
        case .venus: 0xF29BB4
        case .earth: 0x4C9BEA
        case .uranus: 0x8ADDD6
        case .jupiter: 0xF3DDB8
        }
    }

    fileprivate var line: UInt32 {
        switch self {
        case .mars: 0x6E2413
        case .saturn: 0x7A4E12
        case .venus: 0x8A2F52
        case .earth: 0x12386B
        case .uranus: 0x1C5F66
        case .jupiter: 0x6B3A1E
        }
    }

    /// Radius of the globe, fraction of the size. Ringed planets leave room for their rings.
    fileprivate var radius: Double {
        switch self {
        case .mars: 0.42
        case .saturn: 0.335
        case .venus: 0.43
        case .earth: 0.41
        case .uranus: 0.36
        case .jupiter: 0.44
        }
    }

    fileprivate var axis: Double {
        switch self {
        case .mars: -10
        case .saturn: -16
        case .venus: -14
        case .earth: 12
        case .uranus: 32
        case .jupiter: -8
        }
    }

    fileprivate var eyeY: Double {
        switch self {
        case .saturn: -0.03
        case .uranus: -0.02
        default: 0.01
        }
    }

    /// Inner and outer radius of each ring, its color, and how far the plane opens.
    fileprivate var rings: (bands: [(Double, Double, UInt32)], open: Double)? {
        switch self {
        case .saturn: ([(0.375, 0.42, 0xE9A66B), (0.43, 0.485, 0xC9794F)], 0.40)
        case .uranus: ([(0.445, 0.475, 0x5BA6C4)], 0.42)
        default: nil
        }
    }

    fileprivate var marks: [(UInt32, [Mark])] {
        switch self {
        case .mars: Self.marsMarks
        case .saturn: Self.saturnMarks
        case .venus: Self.venusMarks
        case .earth: Self.earthMarks
        case .uranus: Self.uranusMarks
        case .jupiter: Self.jupiterMarks
        }
    }

    private static let marsMarks: [(UInt32, [Mark])] = [
        (0xC44A2A, [
            .land([Pt(x: -75, y: -8), Pt(x: -45, y: 2), Pt(x: -28, y: -18), Pt(x: -38, y: -38), Pt(x: -70, y: -34)]),
            .land([Pt(x: 18, y: -34), Pt(x: 50, y: -22), Pt(x: 72, y: -34), Pt(x: 45, y: -52), Pt(x: 15, y: -50)]),
            .spot(-42, 34, 12, 10), .spot(62, 14, 9, 9),
        ]),
        (0xFFE9DC, [.spot(0, 90, 27, 27)]),
    ]
    private static let saturnMarks: [(UInt32, [Mark])] = [
        (0xE2A544, [.band(28, 42, 0), .band(-34, -18, 0)]), (0xFBE09A, [.band(58, 89, 0)]),
    ]
    private static let venusMarks: [(UInt32, [Mark])] = [
        (0xFBC4D0, [.band(26, 42, 5), .band(-52, -36, 5)]), (0xDF7598, [.band(56, 68, 4), .band(-28, -17, 5)]),
    ]
    private static let earthMarks: [(UInt32, [Mark])] = [
        (0x5CC46B, [
            .land([Pt(x: -80, y: 52), Pt(x: -40, y: 62), Pt(x: -14, y: 44), Pt(x: -34, y: 26), Pt(x: -50, y: 8), Pt(x: -72, y: 26)]),
            .land([Pt(x: -50, y: -8), Pt(x: -22, y: -16), Pt(x: -30, y: -40), Pt(x: -44, y: -58), Pt(x: -56, y: -30)]),
            .land([Pt(x: 22, y: 34), Pt(x: 52, y: 44), Pt(x: 74, y: 20), Pt(x: 58, y: -8), Pt(x: 46, y: -36), Pt(x: 32, y: -8)]),
        ]),
        (0xF4FAFF, [.spot(0, 90, 20, 20), .spot(4, -46, 20, 5), .spot(-62, 12, 15, 4.5)]),
    ]
    private static let uranusMarks: [(UInt32, [Mark])] = [(0xB5EFE8, [.band(34, 52, 0)]), (0x6CC6C6, [.band(-52, -32, 0)])]
    private static let jupiterMarks: [(UInt32, [Mark])] = [
        (0xD39A68, [.band(24, 40, 2), .band(-30, -12, 2.5)]),
        (0xE6BE8C, [.band(54, 66, 0), .band(-56, -44, 0)]),
        (0xC94B36, [.spot(-46, -28, 15, 10)]),
    ]
}

// MARK: geometry

private let rad = Double.pi / 180

private func rotated(_ p: Pt, _ c: Pt, _ deg: Double) -> Pt {
    let (s, co) = (sin(deg * rad), cos(deg * rad))
    let (dx, dy) = (p.x - c.x, p.y - c.y)
    return Pt(x: c.x + dx * co - dy * s, y: c.y + dx * s + dy * co)
}

private func ellipse(_ c: Pt, _ rx: Double, _ ry: Double) -> [Pt] {
    (0..<40).map { i in
        let a = 2 * Double.pi * Double(i) / 40
        return Pt(x: c.x + rx * cos(a), y: c.y + ry * sin(a))
    }
}

/// Between two ellipses with one center, along an arc.
private func arcBand(_ c: Pt, _ outer: Pt, _ inner: Pt, _ from: Double, _ to: Double) -> [Pt] {
    let edge = { (i: Int, r: Pt) -> Pt in
        let a = (from + (to - from) * Double(i) / 24) * rad
        return Pt(x: c.x + r.x * cos(a), y: c.y + r.y * sin(a))
    }
    return (0...24).map { edge($0, outer) } + (0...24).reversed().map { edge($0, inner) }
}

private typealias Vec = (x: Double, y: Double, z: Double)

/// Longitude and latitude in degrees, 0 facing the viewer.
private func onSphere(_ lon: Double, _ lat: Double) -> Vec {
    (cos(lat * rad) * sin(lon * rad), -sin(lat * rad), cos(lat * rad) * cos(lon * rad))
}

private func turn(_ p: Vec, _ yaw: Double, _ pitch: Double) -> Vec {
    let x = p.x * cos(yaw) + p.z * sin(yaw)
    let z = -p.x * sin(yaw) + p.z * cos(yaw)
    return (x, p.y * cos(pitch) + z * sin(pitch), -p.y * sin(pitch) + z * cos(pitch))
}

private func toLimb(_ p: Pt) -> Pt {
    let len = max(hypot(p.x, p.y), 1e-4)
    return Pt(x: p.x / len, y: p.y / len)
}

/// Something on the surface. Degrees.
private enum Mark {
    case spot(Double, Double, Double, Double)
    case land([Pt])
    case band(Double, Double, Double)

    /// The part one sees, on the unit disc.
    func seen(_ yaw: Double, _ pitch: Double) -> [Pt]? {
        let outline: [Vec]
        switch self {
        case let .band(low, high, wave): return projectBand(low, high, wave, yaw, pitch)
        case let .spot(lon, lat, rx, ry):
            outline = ellipse(.zero, rx, ry).map { turn(turn(onSphere($0.x, $0.y), 0, -lat * rad), lon * rad, 0) }
        case let .land(corners): outline = smooth(corners).map { onSphere($0.x, $0.y) }
        }
        let turned = outline.map { turn($0, yaw, pitch) }
        guard turned.contains(where: { $0.z > 0 }) else { return nil }
        return turned.map { $0.z < 0 ? toLimb(Pt(x: $0.x, y: $0.y)) : Pt(x: $0.x, y: $0.y) }
    }
}

private func smooth(_ corners: [Pt]) -> [Pt] {
    var pts = corners
    for _ in 0..<3 {
        pts = pts.indices.flatMap { i -> [Pt] in
            let (a, b) = (pts[i], pts[(i + 1) % pts.count])
            return [0.25, 0.75].map { Pt(x: a.x + (b.x - a.x) * $0, y: a.y + (b.y - a.y) * $0) }
        }
    }
    return pts
}

private func projectBand(_ low: Double, _ high: Double, _ wave: Double, _ yaw: Double, _ pitch: Double) -> [Pt] {
    let edge = { (lat: Double) -> [Pt] in
        let limb = acos(min(1, max(-1, -tan(lat * rad) * tan(pitch)))) / rad
        return (0...32).map { i in
            let lon = limb * (Double(i) / 16 - 1)
            let p = turn(onSphere(lon, lat + wave * sin(3 * (lon * rad - yaw))), 0, pitch)
            let flat = Pt(x: p.x, y: p.y)
            return i == 0 || i == 32 ? toLimb(flat) : flat
        }
    }
    let (top, bottom) = (edge(high), edge(low))
    let along = { (a: Pt, b: Pt) -> [Pt] in
        (1..<6).map { toLimb(Pt(x: a.x + (b.x - a.x) * Double($0) / 6, y: a.y + (b.y - a.y) * Double($0) / 6)) }
    }
    return top + along(top[32], bottom[32]) + bottom.reversed() + along(bottom[0], top[0])
}

// MARK: pose

struct PlanetPose: Equatable {
    var dx = 0.0
    var dy = 0.0
    var open = 1.0
    var tilt = 0.0
    var yaw = 0.42
    var pitch = -0.22

    static let rest = PlanetPose()
    static let working = PlanetPose(dx: 1.4, dy: -0.8, tilt: 7, yaw: 0.36, pitch: -0.18)
    /// It looks at the user: something waits for them.
    static let facing = PlanetPose(yaw: 0, pitch: 0)
}

private let faceRadius = 0.42
private let drawnFor = 38.0

private func layers(_ planet: Planet, _ size: Double, _ pose: PlanetPose) -> [(UInt32, Double, [[Pt]])] {
    let r = planet.radius
    let c = Pt(x: size / 2, y: size / 2)
    let place = { (poly: [Pt], k: Double) -> [Pt] in
        poly.map { rotated(Pt(x: c.x + $0.x * k * size, y: c.y + $0.y * k * size), c, planet.axis + pose.tilt) }
    }
    let halfRings = { (from: Double) -> [(UInt32, Double, [[Pt]])] in
        guard let rings = planet.rings else { return [] }
        let flat = sin(rings.open + 0.5 * pose.pitch)
        return rings.bands.map { inner, outer, color in
            (color, 1, [place(arcBand(.zero, Pt(x: outer, y: outer * flat), Pt(x: inner, y: inner * flat), from, from + 180), 1)])
        }
    }
    var out: [(UInt32, Double, [[Pt]])] = []
    if planet == .earth {
        out.append((0xC9CCD6, 1, [ellipse(Pt(x: size * 0.105, y: size * 0.135), size * 0.075, size * 0.075)]))
    }
    out += halfRings(180)
    out.append((planet.ground, 1, [ellipse(c, r * size, r * size)]))
    for (color, marks) in planet.marks {
        out.append((color, 1, marks.compactMap { $0.seen(pose.yaw, pose.pitch) }.map { place($0, r) }))
    }
    let night = arcBand(c, Pt(x: r * size, y: r * size), Pt(x: 0.62 * r * size, y: r * size), -90, 90)
    out.append((0x1A0F3A, 0.18, [night.map { rotated($0, c, 130) }]))
    out.append((planet.line, 1, [smile(planet, size, pose)]))
    out += halfRings(0)
    out.append((0x191614, 1, eyes(planet, size, pose)))
    return out
}

private func smile(_ planet: Planet, _ size: Double, _ pose: PlanetPose) -> [Pt] {
    let r = planet.radius
    let k = r / faceRadius
    let follow = 0.7 * k / drawnFor
    return arcBand(Pt(x: 0, y: 0.115 * k), Pt(x: 0.052 * k, y: 0.05 * k), Pt(x: 0.034 * k, y: 0.026 * k), 8, 172).map {
        let p = rotated($0, .zero, pose.tilt)
        let x = r * sin(pose.yaw + asin(p.x / r))
        let y = planet.eyeY + r * sin(pose.pitch) + p.y
        return Pt(x: (0.5 + x + pose.dx * follow) * size, y: (0.5 + y + pose.dy * follow) * size)
    }
}

private func eye(_ c: Pt, _ rx: Double, _ ry: Double, _ open: Double, _ openDeg: Double, _ closedDeg: Double) -> [Pt] {
    (0..<48).map { i in
        let a = 2 * Double.pi * Double(i) / 48
        let o = Pt(x: rx * cos(a) * (1 + 0.13 * sin(a)), y: ry * sin(a))
        let z = Pt(x: rx * 1.45 * cos(a), y: rx * 0.42 * sin(a))
        let p = Pt(x: c.x + z.x + (o.x - z.x) * open, y: c.y + z.y + (o.y - z.y) * open)
        return rotated(p, c, closedDeg + (openDeg - closedDeg) * open)
    }
}

private func eyes(_ planet: Planet, _ size: Double, _ pose: PlanetPose) -> [[Pt]] {
    let s = size * planet.radius / faceRadius
    let x = size / 2 + pose.dx * s / drawnFor
    let y = size / 2 + planet.eyeY * size + pose.dy * s / drawnFor
    let cap = faceRadius * s
    let apart = asin(s * 0.195 * 0.5 / cap)
    let (left, right) = (pose.yaw - apart, pose.yaw + apart)
    let lift = cap * sin(pose.pitch)
    let squash = { (a: Double) in min(1, max(0.45, cos(a))) }
    let open = min(1, max(0, pose.open))
    return [
        eye(Pt(x: x + cap * sin(left), y: y + lift + s * 0.005), s * 0.064 * squash(left), s * 0.096, open, -11 + 0.6 * pose.tilt, -4 + pose.tilt),
        eye(Pt(x: x + cap * sin(right), y: y + lift - s * 0.012), s * 0.056 * squash(right), s * 0.084, open, 7 + 0.6 * pose.tilt, 4 + pose.tilt),
    ]
}

// MARK: view

private func rgb(_ hex: UInt32, _ alpha: Double = 1) -> Color {
    Color(.sRGB, red: Double(hex >> 16 & 0xFF) / 255, green: Double(hex >> 8 & 0xFF) / 255, blue: Double(hex & 0xFF) / 255, opacity: alpha)
}

/// One pose of a planet; SwiftUI draws the poses in between.
private struct PlanetDrawing: View, Animatable {
    var planet: Planet
    var pose: PlanetPose
    var mood: Mood

    typealias Pair = AnimatablePair<Double, Double>
    var animatableData: AnimatablePair<Pair, AnimatablePair<Pair, Pair>> {
        get { .init(.init(pose.dx, pose.dy), .init(.init(pose.open, pose.tilt), .init(pose.yaw, pose.pitch))) }
        set {
            pose = PlanetPose(
                dx: newValue.first.first, dy: newValue.first.second,
                open: newValue.second.first.first, tilt: newValue.second.first.second,
                yaw: newValue.second.second.first, pitch: newValue.second.second.second)
        }
    }

    var body: some View {
        Canvas { context, box in
            let size = box.width
            if mood == .asking {
                let ring = CGRect(origin: .zero, size: box).insetBy(dx: 0.8, dy: 0.8)
                context.stroke(Path(ellipseIn: ring), with: .color(rgb(0xE8A04A)), lineWidth: 1.6)
            }
            for (color, alpha, polys) in layers(planet, size, pose) {
                var path = Path()
                for poly in polys { path.addLines(poly); path.closeSubpath() }
                context.fill(path, with: .color(rgb(color, alpha)))
            }
            if let mark {
                let k = size / drawnFor
                let r = (mood == .working ? 2.6 : 3.4) * k
                let at = CGPoint(x: size - 5 * k, y: size - 5 * k)
                context.fill(Path(ellipseIn: CGRect(x: at.x - r, y: at.y - r, width: 2 * r, height: 2 * r)), with: .color(rgb(mark)))
            }
        }
    }

    private var mark: UInt32? {
        switch mood {
        case .working: 0x8A8680
        case .asking: 0xE8A04A
        case .error: 0xE24B55
        case .done: 0x3FCB72
        default: nil
        }
    }
}

/// The planet of a project. It blinks and looks around now and then.
struct PlanetView: View {
    var planet: String
    var key: String
    var size: CGFloat
    var mood = Mood.idle
    /// At work, head tilted, on the line that says what its agent does.
    var busy = false

    @State private var closed = false
    @State private var glance = PlanetPose(open: 0, yaw: 0, pitch: 0)
    @Environment(\.accessibilityReduceMotion) private var still

    private var pose: PlanetPose {
        var pose = mood == .asking ? PlanetPose.facing : busy ? .working : .rest
        pose.dx += glance.dx
        pose.dy += glance.dy
        pose.tilt += glance.tilt
        pose.yaw += glance.yaw
        pose.pitch += glance.pitch
        pose.open = closed ? 0 : 1
        return pose
    }

    var body: some View {
        PlanetDrawing(planet: Planet(rawValue: planet) ?? .saturn, pose: pose, mood: mood)
            .frame(width: size, height: size)
            .animation(.easeOut(duration: 0.35), value: mood)
            .accessibilityHidden(true)
            .task(id: key) {
                guard !still else { return }
                async let blinking: Void = blink()
                async let looking: Void = look()
                _ = await (blinking, looking)
            }
    }

    private func blink() async {
        while (try? await Task.sleep(for: .milliseconds(.random(in: 3000...6000)))) != nil {
            withAnimation(.easeIn(duration: 0.07)) { closed = true }
            try? await Task.sleep(for: .milliseconds(80))
            withAnimation(.easeOut(duration: 0.08)) { closed = false }
        }
        closed = false
    }

    private func look() async {
        while (try? await Task.sleep(for: .milliseconds(.random(in: 2500...5500)))) != nil {
            let way = { (most: Double) in most * .random(in: 0.6...1) * (Bool.random() ? 1 : -1) }
            withAnimation(.easeInOut(duration: 0.35)) {
                glance = PlanetPose(dx: way(1.6), dy: way(0.8), open: 0, tilt: way(2.2), yaw: way(0.10), pitch: way(0.06))
            }
            try? await Task.sleep(for: .milliseconds(360))
            withAnimation(.easeInOut(duration: 0.35)) { glance = PlanetPose(open: 0, yaw: 0, pitch: 0) }
        }
    }
}
