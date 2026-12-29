//! Flat AgentDeck mini-avatars: six vector planets with asymmetric ovoid eyes,
//! a deterministic key → avatar mapping and a pure, GPUI-free animation state machine.
//!
//! Pseudo-3D: the disc never moves, but its surface markings are projected from a sphere and
//! the face from a frontal cap, both rotated by `(yaw, pitch)`. At rest the planet looks
//! three-quarter up-right; on hover it turns to face the user.

use std::collections::HashMap;
use std::f32::consts::PI;
use std::sync::RwLock;

use gpui_kit::*;

use crate::attention::{self, AttentionState};

pub const AVATAR_SIZE: f32 = 38.0;
/// Compact size of the live-activity avatar beside the chat status line.
pub const ACTIVITY_AVATAR_SIZE: f32 = 19.0;
pub const EYE_COLOR: u32 = 0x191614;

pub const BLINK_MIN_MS: u64 = 3_000;
pub const BLINK_MAX_MS: u64 = 6_000;
pub const BLINK_DURATION_MS: u64 = 140;
pub const GAZE_MAX_PX: f32 = 2.5;
pub const GAZE_SMOOTH_MS: f32 = 120.0;
pub const WINK_DURATION_MS: u64 = 240;
pub const WINK_MAX_TILT_DEG: f32 = 6.0;
pub const IDLE_MIN_MS: u64 = 2_500;
pub const IDLE_MAX_MS: u64 = 5_500;
pub const IDLE_DURATION_MS: u64 = 700;
pub const IDLE_GAZE_X_PX: f32 = 1.6;
pub const IDLE_GAZE_Y_PX: f32 = 0.8;
pub const IDLE_MAX_TILT_DEG: f32 = 2.2;
/// Resting head turn: ~24° to the right.
pub const REST_YAW: f32 = 0.42;
/// Resting head pitch: ~13° up (negative looks up).
pub const REST_PITCH: f32 = -0.22;
pub const TURN_SMOOTH_MS: f32 = 150.0;
pub const IDLE_YAW_RAD: f32 = 0.10;
pub const IDLE_PITCH_RAD: f32 = 0.06;
const HOVER_YAW_MAX: f32 = 0.30;
const HOVER_PITCH_MAX: f32 = 0.20;
/// Planet radius the face is drawn for, fraction of the size; smaller planets scale it down.
const FACE_R: f32 = 0.42;
/// Translucent night side, `0xRRGGBBAA`.
const SHADE: u32 = 0x1A0F3A2E;

const FNV_OFFSET: u64 = 0xcbf29ce484222325;
const FNV_PRIME: u64 = 0x100000001b3;
const GAZE_SNAP_PX: f32 = 0.02;
const TURN_SNAP_RAD: f32 = 0.001;
const EYE_STEPS: usize = 48;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum AvatarKind {
    /// Rust-red, dark plains, craters and a polar cap.
    Mars,
    /// Golden, banded, wide double ring. Also the Master's face.
    Saturn,
    /// Pink, wavy cloud streaks.
    Venus,
    /// Blue oceans, green continents, clouds and a small moon.
    Earth,
    /// Pale teal, one thin steep ring.
    Uranus,
    /// Cream and brown bands, great red spot.
    Jupiter,
}

/// Flat rings around a planet.
struct Rings {
    /// Inner radius, outer radius (fractions of the size) and colour of each ring.
    bands: &'static [(f32, f32, u32)],
    /// How far the ring plane opens toward the viewer when face-on, radians.
    open: f32,
}

impl AvatarKind {
    /// The order is part of the key → avatar mapping (see [`avatar_for_key`]).
    pub const ALL: [AvatarKind; 6] = [
        AvatarKind::Mars,
        AvatarKind::Saturn,
        AvatarKind::Venus,
        AvatarKind::Earth,
        AvatarKind::Uranus,
        AvatarKind::Jupiter,
    ];

    /// Base colour of the globe.
    fn ground(self) -> u32 {
        match self {
            AvatarKind::Mars => 0xE5673F,
            AvatarKind::Saturn => 0xF4C65A,
            AvatarKind::Venus => 0xF29BB4,
            AvatarKind::Earth => 0x4C9BEA,
            AvatarKind::Uranus => 0x8ADDD6,
            AvatarKind::Jupiter => 0xF3DDB8,
        }
    }

    /// Smile colour: a deep shade of the ground.
    fn line(self) -> u32 {
        match self {
            AvatarKind::Mars => 0x6E2413,
            AvatarKind::Saturn => 0x7A4E12,
            AvatarKind::Venus => 0x8A2F52,
            AvatarKind::Earth => 0x12386B,
            AvatarKind::Uranus => 0x1C5F66,
            AvatarKind::Jupiter => 0x6B3A1E,
        }
    }

    /// Globe radius, fraction of the size. Ringed planets leave room for their rings.
    fn radius(self) -> f32 {
        match self {
            AvatarKind::Mars => 0.42,
            AvatarKind::Saturn => 0.335,
            AvatarKind::Venus => 0.43,
            AvatarKind::Earth => 0.41,
            AvatarKind::Uranus => 0.36,
            AvatarKind::Jupiter => 0.44,
        }
    }

    /// Resting tilt of the planet's axis, degrees. The face stays level.
    fn axis_tilt(self) -> f32 {
        match self {
            AvatarKind::Mars => -10.0,
            AvatarKind::Saturn => -16.0,
            AvatarKind::Venus => -14.0,
            AvatarKind::Earth => 12.0,
            AvatarKind::Uranus => 32.0,
            AvatarKind::Jupiter => -8.0,
        }
    }

    /// Resting height of the eye pair, as a fraction of the size from the box center.
    fn eye_y(self) -> f32 {
        match self {
            AvatarKind::Saturn => -0.03,
            AvatarKind::Uranus => -0.02,
            _ => 0.01,
        }
    }

    fn rings(self) -> Option<Rings> {
        match self {
            AvatarKind::Saturn => {
                Some(Rings { bands: &[(0.375, 0.42, 0xE9A66B), (0.43, 0.485, 0xC9794F)], open: 0.40 })
            }
            AvatarKind::Uranus => Some(Rings { bands: &[(0.445, 0.475, 0x5BA6C4)], open: 0.42 }),
            _ => None,
        }
    }
}

/// FNV-1a 64-bit: stable across processes, unlike `DefaultHasher`.
pub fn fnv1a64(bytes: &[u8]) -> u64 {
    bytes.iter().fold(FNV_OFFSET, |h, b| (h ^ u64::from(*b)).wrapping_mul(FNV_PRIME))
}

/// Planets handed out by [`assign`].
static ASSIGNED: RwLock<Option<HashMap<String, AvatarKind>>> = RwLock::new(None);

/// Share the planets out between the projects `keys`, in order: no two get the same one while
/// another is free. Saturn is the Master's, so it goes last. A project added at the end changes
/// nothing for the others.
pub fn assign(keys: &[String]) {
    if let Ok(mut slot) = ASSIGNED.write() {
        *slot = Some(share_out(keys));
    }
}

fn share_out(keys: &[String]) -> HashMap<String, AvatarKind> {
    let mut used = AvatarKind::ALL.map(|kind| usize::from(kind == AvatarKind::Saturn));
    let mut out = HashMap::new();
    for key in keys {
        let first = (fnv1a64(key.as_bytes()) % 6) as usize;
        let least = used.iter().copied().min().unwrap_or(0);
        let ix = (0..6).map(|step| (first + step) % 6).find(|ix| used[*ix] == least).unwrap_or(first);
        used[ix] += 1;
        out.insert(key.clone(), AvatarKind::ALL[ix]);
    }
    out
}

pub fn avatar_for_key(key: &str) -> AvatarKind {
    let assigned = ASSIGNED.read().ok().and_then(|a| a.as_ref()?.get(key).copied());
    assigned.unwrap_or(AvatarKind::ALL[(fnv1a64(key.as_bytes()) % 6) as usize])
}

/// Avatar and animation key of a project: its path, or its name when the path is empty.
pub fn project_avatar_key(path: &str, name: &str) -> String {
    if path.is_empty() { name.to_string() } else { path.to_string() }
}

/// Calm peripheral cue painted on a project's avatar. Same priority as the attention queue.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AvatarCue {
    #[default]
    None,
    Working,
    NeedsApproval,
    Error,
    DoneUnread,
}

impl AvatarCue {
    pub fn from_state(state: AttentionState) -> Self {
        match state {
            AttentionState::Idle => Self::None,
            AttentionState::Working => Self::Working,
            AttentionState::NeedsApproval => Self::NeedsApproval,
            AttentionState::Error => Self::Error,
            AttentionState::DoneUnread => Self::DoneUnread,
        }
    }
}

/// Highest-priority cue among a project's live sessions.
pub fn cue_for_project(states: impl IntoIterator<Item = AttentionState>) -> AvatarCue {
    AvatarCue::from_state(attention::aggregate(states))
}

// ---- geometry ---------------------------------------------------------------------------

type Pt = (f32, f32);

fn rot_pt(p: Pt, c: Pt, deg: f32) -> Pt {
    let (s, co) = deg.to_radians().sin_cos();
    let (dx, dy) = (p.0 - c.0, p.1 - c.1);
    (c.0 + dx * co - dy * s, c.1 + dx * s + dy * co)
}

fn ellipse(c: Pt, rx: f32, ry: f32) -> Vec<Pt> {
    (0..40)
        .map(|i| {
            let (s, co) = (2.0 * PI * i as f32 / 40.0).sin_cos();
            (c.0 + rx * co, c.1 + ry * s)
        })
        .collect()
}

/// Band between two concentric ellipses, along the arc from `from_deg` to `to_deg`.
fn arc_band(c: Pt, outer: Pt, inner: Pt, from_deg: f32, to_deg: f32) -> Vec<Pt> {
    let edge = |i: usize, r: Pt| {
        let (s, co) = (from_deg + (to_deg - from_deg) * i as f32 / 24.0).to_radians().sin_cos();
        (c.0 + r.0 * co, c.1 + r.1 * s)
    };
    (0..=24).map(|i| edge(i, outer)).chain((0..=24).rev().map(|i| edge(i, inner))).collect()
}

/// Same-coloured polygons painted as one path: they must not overlap each other.
/// The colour is `0xRRGGBBAA`.
type Layer = (u32, Vec<Vec<Pt>>);

fn opaque(rgb: u32) -> u32 {
    rgb << 8 | 0xFF
}

/// Point of the unit sphere: x right, y down, z toward the viewer.
type Vec3 = (f32, f32, f32);

/// Longitude (positive: right) and latitude (positive: up), degrees, 0° facing the viewer.
fn on_sphere(lon: f32, lat: f32) -> Vec3 {
    let (slon, clon) = lon.to_radians().sin_cos();
    let (slat, clat) = lat.to_radians().sin_cos();
    (clat * slon, -slat, clat * clon)
}

/// Turns a sphere point by yaw (around the vertical axis, positive turns right) then pitch
/// (positive looks down).
fn turn(p: Vec3, yaw: f32, pitch: f32) -> Vec3 {
    let (sy, cy) = yaw.sin_cos();
    let (x, z) = (p.0 * cy + p.2 * sy, -p.0 * sy + p.2 * cy);
    let (sp, cp) = pitch.sin_cos();
    (x, p.1 * cp + z * sp, -p.1 * sp + z * cp)
}

/// Pushes a point radially onto the limb (the unit circle).
fn to_limb(p: Pt) -> Pt {
    let len = p.0.hypot(p.1).max(1e-4);
    (p.0 / len, p.1 / len)
}

/// Surface marking of a globe. Angles in degrees.
enum Mark {
    /// Oval spot: center longitude and latitude, half width and half height.
    Spot(f32, f32, f32, f32),
    /// Smoothed outline of longitude / latitude vertices.
    Land(&'static [Pt]),
    /// Cloud band between two latitudes, with a wave of the given amplitude.
    Band(f32, f32, f32),
}

impl Mark {
    /// Visible part of the marking on the unit disc, `None` when it is on the far side.
    fn project(&self, yaw: f32, pitch: f32) -> Option<Vec<Pt>> {
        let outline: Vec<Vec3> = match *self {
            Mark::Band(low, high, wave) => return Some(project_band(low, high, wave, yaw, pitch)),
            Mark::Spot(lon, lat, rx, ry) => {
                let around = ellipse((0.0, 0.0), rx, ry);
                // Placed at the front, then carried to its spot, so it keeps its shape anywhere.
                around
                    .into_iter()
                    .map(|(u, v)| {
                        let p = turn(on_sphere(u, v), 0.0, -lat.to_radians());
                        turn(p, lon.to_radians(), 0.0)
                    })
                    .collect()
            }
            Mark::Land(verts) => smooth(verts).into_iter().map(|(lon, lat)| on_sphere(lon, lat)).collect(),
        };
        let turned: Vec<Vec3> = outline.into_iter().map(|p| turn(p, yaw, pitch)).collect();
        turned.iter().any(|p| p.2 > 0.0).then(|| {
            turned.into_iter().map(|(x, y, z)| if z < 0.0 { to_limb((x, y)) } else { (x, y) }).collect()
        })
    }
}

/// Rounds a closed polygon by cutting its corners three times (Chaikin).
fn smooth(verts: &[Pt]) -> Vec<Pt> {
    let mut pts = verts.to_vec();
    for _ in 0..3 {
        let n = pts.len();
        pts = (0..n)
            .flat_map(|i| {
                let (a, b) = (pts[i], pts[(i + 1) % n]);
                let mix = |t: f32| (a.0 + (b.0 - a.0) * t, a.1 + (b.1 - a.1) * t);
                [mix(0.25), mix(0.75)]
            })
            .collect();
    }
    pts
}

/// Front half of a latitude band, limb to limb. Its waves turn with the globe.
fn project_band(low: f32, high: f32, wave: f32, yaw: f32, pitch: f32) -> Vec<Pt> {
    let edge = |lat: f32| -> Vec<Pt> {
        // Longitude, seen from the viewer, where this parallel passes behind the globe.
        let limb = (-lat.to_radians().tan() * pitch.tan()).clamp(-1.0, 1.0).acos().to_degrees();
        (0..=32)
            .map(|i| {
                let lon = limb * (i as f32 / 16.0 - 1.0);
                let lat = lat + wave * (3.0 * (lon.to_radians() - yaw)).sin();
                let (x, y, _) = turn(on_sphere(lon, lat), 0.0, pitch);
                if i == 0 || i == 32 { to_limb((x, y)) } else { (x, y) }
            })
            .collect()
    };
    let (top, bottom) = (edge(high), edge(low));
    let along_limb = |a: Pt, b: Pt| (1..6).map(move |i| {
        let t = i as f32 / 6.0;
        to_limb((a.0 + (b.0 - a.0) * t, a.1 + (b.1 - a.1) * t))
    });
    let right = along_limb(top[32], bottom[32]);
    let left = along_limb(bottom[0], top[0]);
    top.iter().copied().chain(right).chain(bottom.iter().rev().copied()).chain(left).collect()
}

/// Surface of each planet, back to front.
fn markings(kind: AvatarKind) -> Vec<(u32, Vec<Mark>)> {
    use Mark::*;
    match kind {
        AvatarKind::Mars => vec![
            (
                0xC44A2A,
                vec![
                    Land(&[(-75.0, -8.0), (-45.0, 2.0), (-28.0, -18.0), (-38.0, -38.0), (-70.0, -34.0)]),
                    Land(&[(18.0, -34.0), (50.0, -22.0), (72.0, -34.0), (45.0, -52.0), (15.0, -50.0)]),
                    Spot(-42.0, 34.0, 12.0, 10.0),
                    Spot(62.0, 14.0, 9.0, 9.0),
                ],
            ),
            (0xFFE9DC, vec![Spot(0.0, 90.0, 27.0, 27.0)]),
        ],
        AvatarKind::Saturn => vec![
            (0xE2A544, vec![Band(28.0, 42.0, 0.0), Band(-34.0, -18.0, 0.0)]),
            (0xFBE09A, vec![Band(58.0, 89.0, 0.0)]),
        ],
        AvatarKind::Venus => vec![
            (0xFBC4D0, vec![Band(26.0, 42.0, 5.0), Band(-52.0, -36.0, 5.0)]),
            (0xDF7598, vec![Band(56.0, 68.0, 4.0), Band(-28.0, -17.0, 5.0)]),
        ],
        AvatarKind::Earth => vec![
            (
                0x5CC46B,
                vec![
                    Land(&[(-80.0, 52.0), (-40.0, 62.0), (-14.0, 44.0), (-34.0, 26.0), (-50.0, 8.0), (-72.0, 26.0)]),
                    Land(&[(-50.0, -8.0), (-22.0, -16.0), (-30.0, -40.0), (-44.0, -58.0), (-56.0, -30.0)]),
                    Land(&[(22.0, 34.0), (52.0, 44.0), (74.0, 20.0), (58.0, -8.0), (46.0, -36.0), (32.0, -8.0)]),
                ],
            ),
            (0xF4FAFF, vec![Spot(0.0, 90.0, 20.0, 20.0), Spot(4.0, -46.0, 20.0, 5.0), Spot(-62.0, 12.0, 15.0, 4.5)]),
        ],
        AvatarKind::Uranus => vec![(0xB5EFE8, vec![Band(34.0, 52.0, 0.0)]), (0x6CC6C6, vec![Band(-52.0, -32.0, 0.0)])],
        AvatarKind::Jupiter => vec![
            (0xD39A68, vec![Band(24.0, 40.0, 2.0), Band(-30.0, -12.0, 2.5)]),
            (0xE6BE8C, vec![Band(54.0, 66.0, 0.0), Band(-56.0, -44.0, 0.0)]),
            (0xC94B36, vec![Spot(-46.0, -28.0, 15.0, 10.0)]),
        ],
    }
}

/// Everything to paint for a pose, back to front, in local coordinates of a `size` box.
pub fn planet_layers(kind: AvatarKind, size: f32, pose: &AvatarPose) -> Vec<Layer> {
    let r = kind.radius();
    let c = (size / 2.0, size / 2.0);
    // From fractions around the box center to the box, tilted with the planet's axis.
    let place = |poly: Vec<Pt>| -> Vec<Pt> {
        let deg = kind.axis_tilt() + pose.tilt_deg;
        poly.into_iter().map(|p| rot_pt((c.0 + p.0 * size, c.1 + p.1 * size), c, deg)).collect()
    };
    let on_disc = |poly: Vec<Pt>| place(poly.into_iter().map(|p| (p.0 * r, p.1 * r)).collect());
    let half_rings = |from_deg: f32| -> Vec<Layer> {
        let Some(rings) = kind.rings() else { return Vec::new() };
        let flat = (rings.open + 0.5 * pose.pitch).sin();
        rings
            .bands
            .iter()
            .map(|&(inner, outer, color)| {
                let band = arc_band((0.0, 0.0), (outer, outer * flat), (inner, inner * flat), from_deg, from_deg + 180.0);
                (opaque(color), vec![place(band)])
            })
            .collect()
    };

    let mut out = Vec::new();
    if kind == AvatarKind::Earth {
        // The moon keeps its place in the sky, just off the upper left limb.
        let moon = ellipse((size * 0.105, size * 0.135), size * 0.075, size * 0.075);
        out.push((opaque(0xC9CCD6), vec![moon]));
    }
    out.extend(half_rings(180.0));
    out.push((opaque(kind.ground()), vec![ellipse(c, r * size, r * size)]));
    for (color, marks) in markings(kind) {
        let polys = marks.iter().filter_map(|m| m.project(pose.yaw, pose.pitch)).map(on_disc).collect();
        out.push((opaque(color), polys));
    }
    // Night side: from the lower left limb to the terminator, opposite the gaze at rest.
    let night = arc_band(c, (r * size, r * size), (0.62 * r * size, r * size), -90.0, 90.0);
    out.push((SHADE, vec![night.into_iter().map(|p| rot_pt(p, c, 130.0)).collect()]));
    out.push((opaque(kind.line()), vec![smile(kind, size, pose)]));
    out.extend(half_rings(0.0));
    out.push((opaque(EYE_COLOR), eye_polygons(kind, size, pose).into()));
    out
}

/// Small smile under the eyes. It turns with them and follows part of the gaze, so the eyes
/// never slide over it.
fn smile(kind: AvatarKind, size: f32, pose: &AvatarPose) -> Vec<Pt> {
    let r = kind.radius();
    let k = r / FACE_R;
    let follow = 0.7 * k / AVATAR_SIZE;
    arc_band((0.0, 0.115 * k), (0.052 * k, 0.05 * k), (0.034 * k, 0.026 * k), 8.0, 172.0)
        .into_iter()
        .map(|p| {
            let (u, v) = rot_pt(p, (0.0, 0.0), pose.tilt_deg);
            let x = r * (pose.yaw + (u / r).asin()).sin();
            let y = kind.eye_y() + r * pose.pitch.sin() + v;
            ((0.5 + x + pose.look_dx * follow) * size, (0.5 + y + pose.look_dy * follow) * size)
        })
        .collect()
}

/// One eye: ovoid contour at `open = 1.0`, soft dash at `open = 0.0`, linear in between.
fn eye_polygon(c: Pt, rx: f32, ry: f32, open: f32, open_deg: f32, closed_deg: f32) -> Vec<Pt> {
    let open = open.clamp(0.0, 1.0);
    let deg = closed_deg + (open_deg - closed_deg) * open;
    (0..EYE_STEPS)
        .map(|i| {
            let t = 2.0 * PI * i as f32 / EYE_STEPS as f32;
            let (st, ct) = t.sin_cos();
            let taper = 1.0 + 0.13 * st;
            let o = (rx * ct * taper, ry * st);
            let z = (rx * 1.45 * ct, rx * 0.42 * st);
            let p = (c.0 + z.0 + (o.0 - z.0) * open, c.1 + z.1 + (o.1 - z.1) * open);
            rot_pt(p, c, deg)
        })
        .collect()
}

/// Left and right eye polygons for a pose, local coordinates of a `size` box.
pub fn eye_polygons(kind: AvatarKind, size: f32, pose: &AvatarPose) -> [Vec<Pt>; 2] {
    // The whole face shrinks with the globe.
    let s = size * kind.radius() / FACE_R;
    let scale = s / AVATAR_SIZE;
    let tilt = pose.tilt_deg;
    let ecx = size / 2.0 + pose.look_dx * scale;
    let ecy = size / 2.0 + kind.eye_y() * size + pose.look_dy * scale;
    let gap = s * 0.195;
    // Eyes sit on the globe, ±eye_sep apart: they slide across the disc and narrow as they
    // turn away (foreshortening).
    let cap_r = FACE_R * s;
    let eye_sep = (gap * 0.5 / cap_r).asin();
    let (left_a, right_a) = (pose.yaw - eye_sep, pose.yaw + eye_sep);
    let lift = cap_r * pose.pitch.sin();
    let left_c = (ecx + cap_r * left_a.sin(), ecy + lift + s * 0.005);
    let right_c = (ecx + cap_r * right_a.sin(), ecy + lift - s * 0.012);
    let squash = |a: f32| a.cos().clamp(0.45, 1.0);
    let (lrx, lry) = (s * 0.064 * squash(left_a), s * 0.096);
    let (rrx, rry) = (s * 0.056 * squash(right_a), s * 0.084);
    let (left_scale, right_closed_deg) = if pose.winking {
        (1.0 + 0.04 * (1.0 - pose.right_open), 5.0 + tilt)
    } else {
        (1.0, 4.0 + tilt)
    };
    [
        eye_polygon(left_c, lrx * left_scale, lry * left_scale, pose.left_open, -11.0 + 0.6 * tilt, -4.0 + tilt),
        eye_polygon(right_c, rrx, rry, pose.right_open, 7.0 + 0.6 * tilt, right_closed_deg),
    ]
}

// ---- animation --------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AvatarPose {
    pub look_dx: f32,
    pub look_dy: f32,
    pub left_open: f32,
    pub right_open: f32,
    pub tilt_deg: f32,
    pub winking: bool,
    /// Head turn, radians (positive: right).
    pub yaw: f32,
    /// Head pitch, radians (negative: up).
    pub pitch: f32,
}

impl Default for AvatarPose {
    fn default() -> Self {
        Self {
            look_dx: 0.0,
            look_dy: 0.0,
            left_open: 1.0,
            right_open: 1.0,
            tilt_deg: 0.0,
            winking: false,
            yaw: REST_YAW,
            pitch: REST_PITCH,
        }
    }
}

/// Gentle working pose: a small tilt and a glance, still no spin.
pub fn working_activity_pose() -> AvatarPose {
    AvatarPose {
        look_dx: 1.4,
        look_dy: -0.8,
        tilt_deg: 7.0,
        yaw: REST_YAW - 0.06,
        pitch: REST_PITCH + 0.04,
        ..AvatarPose::default()
    }
}

/// Pseudo-random blink interval in `[BLINK_MIN_MS, BLINK_MAX_MS]`, from FNV-1a over key + count.
fn blink_interval_ms(key: &str, count: u64) -> u64 {
    let mut bytes = Vec::with_capacity(key.len() + 8);
    bytes.extend_from_slice(key.as_bytes());
    bytes.extend_from_slice(&count.to_le_bytes());
    BLINK_MIN_MS + fnv1a64(&bytes) % (BLINK_MAX_MS - BLINK_MIN_MS + 1)
}

/// Pseudo-random idle micro-motion interval in `[IDLE_MIN_MS, IDLE_MAX_MS]`,
/// from FNV-1a over key + count, salted apart from the blink sequence.
fn idle_interval_ms(key: &str, count: u64) -> u64 {
    IDLE_MIN_MS + idle_hash(key, count) % (IDLE_MAX_MS - IDLE_MIN_MS + 1)
}

fn idle_hash(key: &str, count: u64) -> u64 {
    let mut bytes = Vec::with_capacity(key.len() + 13);
    bytes.extend_from_slice(key.as_bytes());
    bytes.extend_from_slice(b"#idle");
    bytes.extend_from_slice(&count.to_le_bytes());
    fnv1a64(&bytes)
}

/// Peak of the idle motion `count`: glance `(dx, dy)`, tilt and head `(yaw, pitch)` swing
/// around the rest pose. Signs and a 60–100 % amplitude come from the same hash, so each
/// project moves its own way.
fn idle_peak(key: &str, count: u64) -> IdlePeak {
    let h = idle_hash(key, count).rotate_left(17);
    let sign = |bit: u32| if h >> bit & 1 == 0 { 1.0 } else { -1.0 };
    let amp = 0.6 + 0.4 * ((h >> 8) % 101) as f32 / 100.0;
    IdlePeak {
        dx: sign(0) * IDLE_GAZE_X_PX * amp,
        dy: sign(1) * IDLE_GAZE_Y_PX * amp,
        tilt: sign(2) * IDLE_MAX_TILT_DEG * amp,
        yaw: sign(3) * IDLE_YAW_RAD * amp,
        pitch: sign(4) * IDLE_PITCH_RAD * amp,
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct IdlePeak {
    dx: f32,
    dy: f32,
    tilt: f32,
    yaw: f32,
    pitch: f32,
}

impl IdlePeak {
    fn scaled(self, b: f32) -> Self {
        Self { dx: self.dx * b, dy: self.dy * b, tilt: self.tilt * b, yaw: self.yaw * b, pitch: self.pitch * b }
    }
}

/// `sin(π·t)` bump over `[0, 1)` of an animation started at `start` lasting `dur` ms.
fn bump(now_ms: u64, start: u64, dur: u64) -> Option<f32> {
    let t = now_ms.saturating_sub(start) as f32 / dur as f32;
    (t < 1.0).then(|| (PI * t).sin().clamp(0.0, 1.0))
}

#[derive(Clone, Debug)]
pub struct AvatarAnimState {
    key: String,
    look: (f32, f32),
    target: (f32, f32),
    /// Current head turn / pitch, eased toward `target_yaw` / `target_pitch`.
    pub yaw: f32,
    pub pitch: f32,
    target_yaw: f32,
    target_pitch: f32,
    blink_count: u64,
    pub next_blink_ms: u64,
    blink_start_ms: Option<u64>,
    wink_start_ms: Option<u64>,
    hovering: bool,
    idle_count: u64,
    pub next_idle_ms: u64,
    idle_start_ms: Option<u64>,
    cue: AvatarCue,
}

impl AvatarAnimState {
    pub fn new(key: &str, now_ms: u64) -> Self {
        Self {
            key: key.to_string(),
            look: (0.0, 0.0),
            target: (0.0, 0.0),
            yaw: REST_YAW,
            pitch: REST_PITCH,
            target_yaw: REST_YAW,
            target_pitch: REST_PITCH,
            blink_count: 0,
            next_blink_ms: now_ms + blink_interval_ms(key, 0),
            blink_start_ms: None,
            wink_start_ms: None,
            hovering: false,
            idle_count: 0,
            next_idle_ms: now_ms + idle_interval_ms(key, 0),
            idle_start_ms: None,
            cue: AvatarCue::None,
        }
    }

    pub fn cue(&self) -> AvatarCue {
        self.cue
    }

    /// Apply a project cue. `NeedsApproval` faces the user; other cues restore rest
    /// unless the pointer is hovering. Does not schedule extra frames by itself.
    pub fn set_cue(&mut self, cue: AvatarCue) {
        self.cue = cue;
        if !self.hovering {
            self.apply_rest_or_attentive();
        }
    }

    fn apply_rest_or_attentive(&mut self) {
        if self.cue == AvatarCue::NeedsApproval {
            self.target = (0.0, 0.0);
            self.target_yaw = 0.0;
            self.target_pitch = 0.0;
        } else {
            self.target = (0.0, 0.0);
            self.target_yaw = REST_YAW;
            self.target_pitch = REST_PITCH;
        }
    }

    /// Next instant the ticker must wake at when nothing is moving.
    pub fn next_wake_ms(&self) -> u64 {
        self.next_blink_ms.min(self.next_idle_ms)
    }

    pub fn set_hover_target(&mut self, dx: f32, dy: f32) {
        self.target = (dx.clamp(-GAZE_MAX_PX, GAZE_MAX_PX), dy.clamp(-GAZE_MAX_PX, GAZE_MAX_PX));
        // Face the user, then follow the pointer slightly.
        self.target_yaw = (dx / GAZE_MAX_PX * 0.28).clamp(-HOVER_YAW_MAX, HOVER_YAW_MAX);
        self.target_pitch = (dy / GAZE_MAX_PX * 0.18).clamp(-HOVER_PITCH_MAX, HOVER_PITCH_MAX);
        self.hovering = true;
    }

    pub fn clear_hover(&mut self) {
        self.hovering = false;
        self.apply_rest_or_attentive();
    }

    pub fn trigger_wink(&mut self, now_ms: u64) {
        self.wink_start_ms = Some(now_ms);
    }

    /// Steps the state; `true` while a 60 fps frame is still needed.
    pub fn advance(&mut self, now_ms: u64, dt_ms: f32) -> bool {
        let alpha = 1.0 - (-dt_ms.max(0.0) / GAZE_SMOOTH_MS).exp();
        let step = |v: &mut f32, t: f32| {
            *v += (t - *v) * alpha;
            if (t - *v).abs() < GAZE_SNAP_PX {
                *v = t;
            }
        };
        step(&mut self.look.0, self.target.0);
        step(&mut self.look.1, self.target.1);
        let turn_alpha = 1.0 - (-dt_ms.max(0.0) / TURN_SMOOTH_MS).exp();
        let turn = |v: &mut f32, t: f32| {
            *v += (t - *v) * turn_alpha;
            if (t - *v).abs() < TURN_SNAP_RAD {
                *v = t;
            }
        };
        turn(&mut self.yaw, self.target_yaw);
        turn(&mut self.pitch, self.target_pitch);

        match self.blink_start_ms {
            Some(start) if now_ms >= start + BLINK_DURATION_MS => {
                self.blink_start_ms = None;
                self.blink_count += 1;
                self.next_blink_ms = now_ms + blink_interval_ms(&self.key, self.blink_count);
            }
            None if now_ms >= self.next_blink_ms => self.blink_start_ms = Some(now_ms),
            _ => {}
        }
        if self.wink_start_ms.is_some_and(|start| now_ms >= start + WINK_DURATION_MS) {
            self.wink_start_ms = None;
        }
        match self.idle_start_ms {
            Some(start) if now_ms >= start + IDLE_DURATION_MS => {
                self.idle_start_ms = None;
                self.idle_count += 1;
                self.next_idle_ms = now_ms + idle_interval_ms(&self.key, self.idle_count);
            }
            None if now_ms >= self.next_idle_ms => self.idle_start_ms = Some(now_ms),
            _ => {}
        }

        self.look != self.target
            || self.yaw != self.target_yaw
            || self.pitch != self.target_pitch
            || self.blink_start_ms.is_some()
            || self.wink_start_ms.is_some()
            || self.idle_start_ms.is_some()
    }

    pub fn pose(&self, now_ms: u64) -> AvatarPose {
        let blink_open = self
            .blink_start_ms
            .and_then(|s| bump(now_ms, s, BLINK_DURATION_MS))
            .map_or(1.0, |b| 1.0 - b);
        let wink = self.wink_start_ms.and_then(|s| bump(now_ms, s, WINK_DURATION_MS));
        let idle = self
            .idle_start_ms
            .and_then(|s| bump(now_ms, s, IDLE_DURATION_MS))
            .map_or(IdlePeak::default(), |b| idle_peak(&self.key, self.idle_count).scaled(b));
        // Hover owns the gaze and the head turn; the click/send wink owns the tilt.
        let (glance_dx, glance_dy, swing_yaw, swing_pitch) =
            if self.hovering { (0.0, 0.0, 0.0, 0.0) } else { (idle.dx, idle.dy, idle.yaw, idle.pitch) };
        let idle_tilt = idle.tilt;
        AvatarPose {
            look_dx: (self.look.0 + glance_dx).clamp(-GAZE_MAX_PX, GAZE_MAX_PX),
            look_dy: (self.look.1 + glance_dy).clamp(-GAZE_MAX_PX, GAZE_MAX_PX),
            left_open: blink_open.clamp(0.0, 1.0),
            right_open: wink.map_or(blink_open, |b| blink_open.min(1.0 - b)).clamp(0.0, 1.0),
            tilt_deg: wink.map_or(idle_tilt, |b| WINK_MAX_TILT_DEG * b),
            winking: wink.is_some(),
            yaw: self.yaw + swing_yaw,
            pitch: self.pitch + swing_pitch,
        }
    }
}

// ---- rendering --------------------------------------------------------------------------

/// Fills non-overlapping polygons as a single path.
fn paint_polygons(polys: &[Vec<Pt>], origin: Point<Pixels>, color: Hsla, window: &mut Window) {
    let at = |p: &Pt| point(origin.x + px(p.0), origin.y + px(p.1));
    let mut b = PathBuilder::fill();
    let mut empty = true;
    for pts in polys {
        let Some((first, rest)) = pts.split_first() else { continue };
        empty = false;
        b.move_to(at(first));
        for p in rest {
            b.line_to(at(p));
        }
        b.close();
    }
    if empty {
        return;
    }
    if let Ok(path) = b.build() {
        window.paint_path(path, color);
    }
}

fn paint_circle(origin: Point<Pixels>, c: Pt, r: f32, color: Hsla, window: &mut Window) {
    let steps = 20;
    let pts: Vec<Pt> = (0..steps)
        .map(|i| {
            let a = 2.0 * PI * i as f32 / steps as f32;
            (c.0 + r * a.cos(), c.1 + r * a.sin())
        })
        .collect();
    paint_polygons(&[pts], origin, color, window);
}

fn paint_ring(origin: Point<Pixels>, c: Pt, r: f32, color: Hsla, window: &mut Window) {
    let steps = 28;
    let mut b = PathBuilder::stroke(px(1.6));
    for i in 0..=steps {
        let a = 2.0 * PI * i as f32 / steps as f32;
        let p = point(origin.x + px(c.0 + r * a.cos()), origin.y + px(c.1 + r * a.sin()));
        if i == 0 {
            b.move_to(p);
        } else {
            b.line_to(p);
        }
    }
    if let Ok(path) = b.build() {
        window.paint_path(path, color);
    }
}

fn cue_color(cue: AvatarCue) -> Option<Hsla> {
    match cue {
        AvatarCue::None => None,
        AvatarCue::Working => Some(rgb(0x8A8680).into()),
        AvatarCue::NeedsApproval => Some(rgb(0xE8A04A).into()),
        AvatarCue::Error => Some(rgb(0xE24B55).into()),
        AvatarCue::DoneUnread => Some(rgb(0x3FCB72).into()),
    }
}

/// Flat avatar painted on the GPU (no SVG, no bitmap) into a `size`×`size` box.
pub fn render_at(kind: AvatarKind, pose: AvatarPose, cue: AvatarCue, size: f32) -> impl IntoElement {
    let scale = size / AVATAR_SIZE;
    canvas(
        |_, _, _| {},
        move |bounds, _, window, _| {
            // Scrolled out of sight: its curves are the dearest thing on the page.
            if !bounds.dilate(px(size * 0.3)).intersects(&window.content_mask().bounds) {
                return;
            }
            let origin = bounds.origin;
            if cue == AvatarCue::NeedsApproval {
                let amber: Hsla = rgb(0xE8A04A).into();
                paint_ring(origin, (size / 2.0, size / 2.0), size * 0.50, amber, window);
            }
            for (color, polys) in planet_layers(kind, size, &pose) {
                paint_polygons(&polys, origin, rgba(color).into(), window);
            }
            if let Some(color) = cue_color(cue) {
                // Working: smaller, quieter dot. Attention states: crisp corner mark.
                let r = if cue == AvatarCue::Working { 2.2 * scale } else { 3.2 * scale };
                paint_circle(origin, (size - 5.0 * scale, size - 5.0 * scale), r, color, window);
            }
        },
    )
    .size(px(size))
    .flex_none()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[core::prelude::v1::test]
    fn avatar_for_key_is_deterministic_and_covers_all_six_kinds() {
        let key = "/Users/me/Projects/MyAgentApp";
        let first = avatar_for_key(key);
        for _ in 0..10 {
            assert_eq!(avatar_for_key(key), first);
        }
        assert_eq!(fnv1a64(b""), 0xcbf29ce484222325);
        assert_eq!(fnv1a64(b"a"), 0xaf63dc4c8601ec8c);
        let mut seen = std::collections::HashSet::new();
        for i in 0..64 {
            seen.insert(avatar_for_key(&format!("/projects/p{i}")));
        }
        for kind in AvatarKind::ALL {
            assert!(seen.contains(&kind), "{kind:?} never produced");
        }
    }

    #[core::prelude::v1::test]
    fn projects_share_the_planets_without_twins() {
        let keys: Vec<String> = (0..5).map(|i| format!("/projects/p{i}")).collect();
        let five = share_out(&keys);
        let kinds: std::collections::HashSet<_> = five.values().copied().collect();
        assert_eq!(kinds.len(), 5);
        assert!(!kinds.contains(&AvatarKind::Saturn), "the Master's planet goes last");
        // More projects than planets: the first ones keep theirs.
        let more: Vec<String> = (0..9).map(|i| format!("/projects/p{i}")).collect();
        let nine = share_out(&more);
        assert!(keys.iter().all(|k| nine[k] == five[k]));
    }

    #[core::prelude::v1::test]
    fn project_avatar_key_uses_path_or_falls_back_to_name() {
        let path = "/Users/me/Projects/MyAgentApp";
        assert_eq!(project_avatar_key(path, "MyAgentApp"), path);
        assert_eq!(project_avatar_key(path, "Renamed"), path);
        assert_eq!(project_avatar_key("", "MyAgentApp"), "MyAgentApp");
        assert_eq!(
            avatar_for_key(&project_avatar_key(path, "a")),
            avatar_for_key(&project_avatar_key(path, "b"))
        );
    }

    #[core::prelude::v1::test]
    fn all_six_avatars_are_distinct_planets_with_valid_paths() {
        let grounds: std::collections::HashSet<u32> = AvatarKind::ALL.iter().map(|k| k.ground()).collect();
        assert_eq!(grounds.len(), 6, "every planet has its own colour");
        let face = AvatarPose { yaw: 0.0, pitch: 0.0, ..AvatarPose::default() };
        let hover = |x: f32, y: f32| AvatarPose {
            look_dx: x * GAZE_MAX_PX,
            look_dy: y * GAZE_MAX_PX,
            yaw: x * HOVER_YAW_MAX,
            pitch: y * HOVER_PITCH_MAX,
            ..AvatarPose::default()
        };
        let poses = [
            AvatarPose::default(),
            face,
            working_activity_pose(),
            hover(-1.0, -1.0),
            hover(1.0, -1.0),
            hover(-1.0, 1.0),
            hover(1.0, 1.0),
        ];
        for kind in AvatarKind::ALL {
            for pose in poses {
                let layers = planet_layers(kind, AVATAR_SIZE, &pose);
                // Nothing may cover the eyes: they are painted last.
                let eyes = eye_polygons(kind, AVATAR_SIZE, &pose);
                assert_eq!(layers.last().unwrap().1, eyes, "{kind:?}");
                for p in eyes.iter().flatten() {
                    let from_center = (p.0 - AVATAR_SIZE / 2.0).hypot(p.1 - AVATAR_SIZE / 2.0);
                    assert!(from_center < kind.radius() * AVATAR_SIZE, "{kind:?}: eyes stay on the globe {pose:?}");
                }
                for poly in layers.iter().flat_map(|l| &l.1) {
                    assert!(poly.len() >= 3, "{kind:?}");
                    for p in poly {
                        assert!(p.0 >= 0.0 && p.0 <= AVATAR_SIZE && p.1 >= 0.0 && p.1 <= AVATAR_SIZE, "{kind:?} {p:?}");
                    }
                }
            }
        }
    }

    #[core::prelude::v1::test]
    fn markings_turn_with_the_globe_and_hide_on_the_far_side() {
        let spot = Mark::Spot(0.0, 0.0, 10.0, 10.0);
        let at = |yaw: f32, pitch: f32| centroid(&spot.project(yaw, pitch).unwrap());
        assert!(at(0.3, 0.0).0 > at(0.0, 0.0).0, "yaw turns right");
        assert!(at(0.0, -0.2).1 < at(0.0, 0.0).1, "negative pitch looks up");
        assert!(spot.project(PI, 0.0).is_none());
        for kind in AvatarKind::ALL {
            for (_, marks) in markings(kind) {
                for p in marks.iter().filter_map(|m| m.project(REST_YAW, REST_PITCH)).flatten() {
                    assert!(p.0.hypot(p.1) <= 1.001, "{kind:?}: markings stay on the disc {p:?}");
                }
            }
        }
    }

    #[core::prelude::v1::test]
    fn hover_gaze_clamps_and_smooths_to_target() {
        let mut st = AvatarAnimState::new("conv", 0);
        st.set_hover_target(50.0, -50.0);
        assert_eq!(st.target, (2.5, -2.5));

        let mut now = 0;
        while now < 120 {
            now += 8;
            assert!(st.advance(now, 8.0));
        }
        let mid = st.pose(now);
        assert!(mid.look_dx > 1.4 && mid.look_dx < 2.5, "{mid:?}");
        assert!(mid.look_dy < -1.4 && mid.look_dy > -2.5, "{mid:?}");

        let mut settled = false;
        for _ in 0..200 {
            now += 16;
            if !st.advance(now, 16.0) {
                settled = true;
                break;
            }
        }
        assert!(settled);
        let p = st.pose(now);
        assert_eq!((p.look_dx, p.look_dy), (2.5, -2.5));

        st.clear_hover();
        let mut settled = false;
        for _ in 0..200 {
            now += 16;
            if !st.advance(now, 16.0) {
                settled = true;
                break;
            }
        }
        assert!(settled && now < BLINK_MIN_MS);
        let p = st.pose(now);
        assert_eq!((p.look_dx, p.look_dy), (0.0, 0.0));
        assert!(!st.advance(now + 16, 16.0));
    }

    #[core::prelude::v1::test]
    fn idle_blink_interval_and_140ms_cycle() {
        for i in 0..200u64 {
            let ms = blink_interval_ms(&format!("k{i}"), i);
            assert!((BLINK_MIN_MS..=BLINK_MAX_MS).contains(&ms), "{ms}");
        }
        let mut st = AvatarAnimState::new("conv-blink", 1_000);
        st.next_idle_ms = u64::MAX; // isolate the blink cycle from idle micro-motion
        assert!((1_000 + BLINK_MIN_MS..=1_000 + BLINK_MAX_MS).contains(&st.next_blink_ms));
        assert!(!st.advance(1_016, 16.0), "idle must not request frames");

        let start = st.next_blink_ms;
        assert!(st.advance(start, 16.0));
        let mid = st.pose(start + 70);
        assert!(mid.left_open < 0.2 && mid.right_open < 0.2, "{mid:?}");

        assert!(!st.advance(start + 140, 16.0));
        let end = st.pose(start + 140);
        assert_eq!((end.left_open, end.right_open), (1.0, 1.0));
        assert!((start + 140 + BLINK_MIN_MS..=start + 140 + BLINK_MAX_MS).contains(&st.next_blink_ms));
    }

    /// Runs `key` idle (no hover, no click) at 16 ms frames until its first micro-motion
    /// ends; returns the start instant and the peak pose seen.
    fn run_first_idle(key: &str) -> (u64, AvatarPose) {
        let mut st = AvatarAnimState::new(key, 0);
        assert!((IDLE_MIN_MS..=IDLE_MAX_MS).contains(&st.next_idle_ms));
        let start = st.next_idle_ms;
        assert!(st.next_wake_ms() <= start);
        let mut peak = AvatarPose::default();
        let mut now = 0;
        while now < start + IDLE_DURATION_MS {
            now = if now < start { start } else { now + 16 };
            st.advance(now, 16.0);
            let p = st.pose(now);
            assert!(p.look_dx.abs() <= IDLE_GAZE_X_PX && p.look_dy.abs() <= IDLE_GAZE_Y_PX, "{p:?}");
            if !p.winking {
                assert!(p.tilt_deg.abs() <= IDLE_MAX_TILT_DEG, "{p:?}");
            }
            if p.look_dx.abs() > peak.look_dx.abs() {
                peak = p;
            }
        }
        let end = st.pose(now);
        assert_eq!((end.look_dx, end.look_dy, end.tilt_deg), (0.0, 0.0, 0.0), "{end:?}");
        assert!((now + IDLE_MIN_MS..=now + IDLE_MAX_MS).contains(&st.next_idle_ms));
        (start, peak)
    }

    #[core::prelude::v1::test]
    fn idle_glance_moves_within_bounds_and_desynchronizes_projects() {
        for i in 0..200u64 {
            let ms = idle_interval_ms(&format!("k{i}"), i);
            assert!((IDLE_MIN_MS..=IDLE_MAX_MS).contains(&ms), "{ms}");
        }
        let (start_a, peak_a) = run_first_idle("/Users/me/Projects/MyAgentApp");
        let (start_b, peak_b) = run_first_idle("/Users/me/Projects/Other");
        assert_ne!(start_a, start_b, "projects glance in unison");
        for p in [peak_a, peak_b] {
            assert!(p.look_dx != 0.0 && p.look_dy != 0.0 && p.tilt_deg != 0.0, "{p:?}");
        }

        // Hover owns the gaze immediately; the wink owns the tilt.
        let mut st = AvatarAnimState::new("/Users/me/Projects/MyAgentApp", 0);
        st.advance(start_a, 16.0);
        let mid = start_a + IDLE_DURATION_MS / 2;
        st.set_hover_target(0.0, 0.0);
        let hovered = st.pose(mid);
        assert_eq!((hovered.look_dx, hovered.look_dy), (0.0, 0.0));
        assert!(hovered.tilt_deg != 0.0);
        st.clear_hover();
        st.trigger_wink(mid - WINK_DURATION_MS / 2);
        assert_eq!(st.pose(mid).tilt_deg, WINK_MAX_TILT_DEG);
    }

    #[core::prelude::v1::test]
    fn wink_and_tilt_bounds_over_240ms() {
        let mut st = AvatarAnimState::new("conv-wink", 0);
        st.trigger_wink(100);
        let mut now = 100;
        while now < 100 + WINK_DURATION_MS {
            let p = st.pose(now);
            assert!(p.winking);
            assert_eq!(p.left_open, 1.0);
            assert!(p.tilt_deg.abs() <= WINK_MAX_TILT_DEG);
            assert!(st.advance(now, 16.0));
            now += 16;
        }
        let mid = st.pose(100 + WINK_DURATION_MS / 2);
        assert!(mid.tilt_deg != 0.0 && mid.right_open < 0.2, "{mid:?}");

        assert!(!st.advance(100 + WINK_DURATION_MS, 16.0));
        let end = st.pose(100 + WINK_DURATION_MS);
        assert_eq!(end.tilt_deg, 0.0);
        assert!(!end.winking);
        assert_eq!(end.right_open, 1.0);
    }

    fn width(poly: &[Pt]) -> f32 {
        let (min, max) = poly.iter().fold((f32::MAX, f32::MIN), |(lo, hi), p| (lo.min(p.0), hi.max(p.0)));
        max - min
    }

    fn centroid(poly: &[Pt]) -> Pt {
        let n = poly.len() as f32;
        let (x, y) = poly.iter().fold((0.0, 0.0), |(x, y), p| (x + p.0, y + p.1));
        (x / n, y / n)
    }

    /// Steps 16 ms frames until the state stops requesting frames; returns the end time.
    fn settle(st: &mut AvatarAnimState, mut now: u64) -> u64 {
        for _ in 0..400 {
            now += 16;
            if !st.advance(now, 16.0) {
                return now;
            }
        }
        panic!("avatar never settled: {st:?}");
    }

    #[core::prelude::v1::test]
    fn pseudo_3d_rest_is_top_right_and_hover_turns_face_on() {
        // Rest pose: three-quarter, up and to the right.
        let rest = AvatarPose::default();
        assert_eq!((rest.yaw, rest.pitch), (REST_YAW, REST_PITCH));
        assert!(rest.yaw > 0.0 && rest.pitch < 0.0);
        let face = AvatarPose { yaw: 0.0, pitch: 0.0, ..rest };

        for kind in AvatarKind::ALL {
            let [rl, rr] = eye_polygons(kind, AVATAR_SIZE, &rest);
            let [fl, fr] = eye_polygons(kind, AVATAR_SIZE, &face);
            let (rlc, rrc, flc, frc) = (centroid(&rl), centroid(&rr), centroid(&fl), centroid(&fr));
            // eyes shifted right and up at rest
            assert!(rlc.0 + rrc.0 > flc.0 + frc.0, "{kind:?}");
            assert!(rlc.1 + rrc.1 < flc.1 + frc.1, "{kind:?}");
            // and narrower than face-on
            assert!(width(&rr) < width(&fr), "{kind:?}");
            assert!(width(&rl) + width(&rr) < width(&fl) + width(&fr), "{kind:?}");

        }

        let mut st = AvatarAnimState::new("/Users/me/Projects/MyAgentApp", 0);
        st.next_blink_ms = u64::MAX;
        st.next_idle_ms = u64::MAX;
        let p = st.pose(0);
        assert_eq!((p.yaw, p.pitch), (REST_YAW, REST_PITCH));
        assert!(!st.advance(16, 16.0), "rest must not request frames");

        // Hover with the pointer on the avatar: turn to face the user.
        st.set_hover_target(0.0, 0.0);
        assert!(st.advance(32, 16.0));
        let turning = st.pose(32);
        assert!(turning.yaw < REST_YAW && turning.yaw > 0.0, "{turning:?}");
        let now = settle(&mut st, 32);
        let p = st.pose(now);
        assert_eq!((p.yaw, p.pitch), (0.0, 0.0));
        assert!(!st.advance(now + 16, 16.0), "0-spin once face-on");

        // Pointer tracking stays bounded.
        st.set_hover_target(100.0, -100.0);
        let now = settle(&mut st, now);
        let p = st.pose(now);
        assert_eq!((p.yaw, p.pitch), (0.30, -0.20));

        // Leave: back to the rest pose, then 0-spin.
        st.clear_hover();
        let now = settle(&mut st, now);
        let p = st.pose(now);
        assert_eq!((p.yaw, p.pitch), (REST_YAW, REST_PITCH));
        assert!(!st.advance(now + 16, 16.0));
        assert_eq!(st.next_wake_ms(), u64::MAX);
    }

    #[core::prelude::v1::test]
    fn project_cue_aggregates_highest_priority_state() {
        assert_eq!(cue_for_project([]), AvatarCue::None);
        assert_eq!(cue_for_project([AttentionState::Idle, AttentionState::Working]), AvatarCue::Working);
        assert_eq!(
            cue_for_project([AttentionState::Working, AttentionState::DoneUnread]),
            AvatarCue::DoneUnread
        );
        assert_eq!(cue_for_project([AttentionState::DoneUnread, AttentionState::Error]), AvatarCue::Error);
        assert_eq!(
            cue_for_project([AttentionState::Error, AttentionState::NeedsApproval, AttentionState::Working]),
            AvatarCue::NeedsApproval
        );
    }

    #[core::prelude::v1::test]
    fn idle_scheduler_stays_zero_spin_when_idle() {
        let mut st = AvatarAnimState::new("idle-project", 0);
        st.set_cue(AvatarCue::None);
        assert_eq!(st.cue(), AvatarCue::None);
        assert!(!st.advance(16, 16.0), "idle cue must not request frames");
        let wake = st.next_wake_ms();
        assert!(wake >= BLINK_MIN_MS.min(IDLE_MIN_MS));
        assert!(wake <= BLINK_MAX_MS.max(IDLE_MAX_MS));

        // Working / Error / DoneUnread are static marks: still 0-spin at rest.
        for cue in [AvatarCue::Working, AvatarCue::Error, AvatarCue::DoneUnread] {
            st.set_cue(cue);
            assert!(!st.advance(32, 16.0), "{cue:?} must not spin the idle scheduler");
        }
    }

    #[core::prelude::v1::test]
    fn needs_approval_faces_the_user_then_settles_to_zero_spin() {
        let mut st = AvatarAnimState::new("attn-project", 0);
        st.next_blink_ms = u64::MAX;
        st.next_idle_ms = u64::MAX;
        st.set_cue(AvatarCue::NeedsApproval);
        assert!(st.advance(16, 16.0), "turning toward the user requests frames");
        let now = settle(&mut st, 16);
        let p = st.pose(now);
        assert_eq!((p.yaw, p.pitch), (0.0, 0.0));
        assert!(!st.advance(now + 16, 16.0), "0-spin once facing the user");

        st.set_cue(AvatarCue::None);
        let now = settle(&mut st, now);
        let p = st.pose(now);
        assert_eq!((p.yaw, p.pitch), (REST_YAW, REST_PITCH));
        assert!(!st.advance(now + 16, 16.0));
    }

    #[core::prelude::v1::test]
    fn activity_pose_tilts_while_working_and_stays_flat_when_idle() {
        let idle = AvatarPose::default();
        assert_eq!(idle.tilt_deg, 0.0);
        assert_eq!((idle.look_dx, idle.look_dy), (0.0, 0.0));
        let working = working_activity_pose();
        assert!(working.tilt_deg != 0.0);
        assert!(working.look_dx != 0.0 && working.look_dy != 0.0);
    }
}
