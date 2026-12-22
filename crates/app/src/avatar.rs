//! Flat AgentDeck mini-avatars: six vector cats with asymmetric ovoid eyes,
//! a deterministic key → avatar mapping and a pure, GPUI-free animation state machine.
//!
//! Pseudo-3D: the flat head, its coat and its accessory are projected from a slightly domed
//! shell, the eyes and the muzzle from a virtual frontal cap, both rotated by `(yaw, pitch)`. At rest the head looks
//! three-quarter up-right; on hover it turns to face the user.

use std::f32::consts::PI;

use gpui_kit::*;

use crate::attention::{self, AttentionState};

pub const AVATAR_SIZE: f32 = 38.0;
/// Compact size of the live-activity avatar beside the chat status line.
pub const ACTIVITY_AVATAR_SIZE: f32 = 19.0;
/// Default eye fill; the night cat and the siamese bring their own (see [`Coat::eye`]).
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
/// Depth of the domed shell the head is projected from, fraction of the size.
const BODY_DOME: f32 = 0.18;
/// Perspective distance, fraction of the size.
const PERSPECTIVE_D: f32 = 3.2;
/// Radius of the virtual frontal cap carrying the eyes, fraction of the size.
const EYE_CAP_R: f32 = 0.48;

const FNV_OFFSET: u64 = 0xcbf29ce484222325;
const FNV_PRIME: u64 = 0x100000001b3;
const GAZE_SNAP_PX: f32 = 0.02;
const TURN_SNAP_RAD: f32 = 0.001;
const EYE_STEPS: usize = 48;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum AvatarKind {
    /// Ginger tabby, bold forehead and cheek stripes.
    Ginger,
    /// Golden cat with a small crown. Also the Master's face.
    Royal,
    /// Pale pink cat with a bow on one ear.
    Rosy,
    /// Blue-grey cat, white muzzle, collar and bell.
    Smoky,
    /// Night-coloured cat with green eyes and headphones.
    Midnight,
    /// Cream siamese, dark muzzle and ears, blue eyes, bow tie.
    Siamese,
}

/// Flat colours of a cat.
struct Coat {
    fur: u32,
    ear: u32,
    inner_ear: u32,
    muzzle: u32,
    nose: u32,
    /// Mouth and whiskers.
    line: u32,
    eye: u32,
}

/// Proportions of a cat's head, fractions of the size from the box center.
struct Build {
    /// Head center height, half width, half height above and below that center.
    cy: f32,
    rx: f32,
    top: f32,
    bottom: f32,
    /// Superellipse exponent: 2 is an oval, higher is squarer.
    square: f32,
    /// Right ear: outer base, tip, inner base (the left one is mirrored).
    ear: [Pt; 3],
}

impl AvatarKind {
    /// The order is part of the key → avatar mapping (see [`avatar_for_key`]).
    pub const ALL: [AvatarKind; 6] = [
        AvatarKind::Ginger,
        AvatarKind::Royal,
        AvatarKind::Rosy,
        AvatarKind::Smoky,
        AvatarKind::Midnight,
        AvatarKind::Siamese,
    ];

    fn coat(self) -> Coat {
        match self {
            AvatarKind::Ginger => Coat {
                fur: 0xE8743B,
                ear: 0xE8743B,
                inner_ear: 0xF9C3A0,
                muzzle: 0xFCE3CC,
                nose: 0xB8453A,
                line: 0x7A2E12,
                eye: EYE_COLOR,
            },
            AvatarKind::Royal => Coat {
                fur: 0xF2BE4B,
                ear: 0xF2BE4B,
                inner_ear: 0xFBE3A6,
                muzzle: 0xFDF0CE,
                nose: 0xC9654A,
                line: 0x80541A,
                eye: EYE_COLOR,
            },
            AvatarKind::Rosy => Coat {
                fur: 0xF4B6C6,
                ear: 0xF4B6C6,
                inner_ear: 0xE77C9B,
                muzzle: 0xFDE9EE,
                nose: 0xD9466F,
                line: 0x96405A,
                eye: EYE_COLOR,
            },
            AvatarKind::Smoky => Coat {
                fur: 0x7391CF,
                ear: 0x7391CF,
                inner_ear: 0xB9C9EC,
                muzzle: 0xF1F4FB,
                nose: 0x3E4F7C,
                line: 0x33426B,
                eye: EYE_COLOR,
            },
            AvatarKind::Midnight => Coat {
                fur: 0x4C4A6B,
                ear: 0x4C4A6B,
                inner_ear: 0x8A84B8,
                muzzle: 0x68648F,
                nose: 0xF29BB2,
                line: 0xC9C4E8,
                eye: 0xA6F07A,
            },
            AvatarKind::Siamese => Coat {
                fur: 0xEAD6B4,
                ear: 0x6B4A3A,
                inner_ear: 0xA97F69,
                muzzle: 0x8F6652,
                nose: 0x2E1D16,
                line: 0x2E1D16,
                eye: 0x2456A6,
            },
        }
    }

    fn build(self) -> Build {
        match self {
            AvatarKind::Ginger => Build {
                cy: 0.08,
                rx: 0.41,
                top: 0.34,
                bottom: 0.33,
                square: 2.3,
                ear: [(0.40, 0.02), (0.36, -0.42), (0.06, -0.22)],
            },
            AvatarKind::Royal => Build {
                cy: 0.10,
                rx: 0.42,
                top: 0.31,
                bottom: 0.32,
                square: 2.6,
                ear: [(0.41, 0.06), (0.41, -0.33), (0.14, -0.16)],
            },
            AvatarKind::Rosy => Build {
                cy: 0.08,
                rx: 0.43,
                top: 0.33,
                bottom: 0.33,
                square: 2.0,
                ear: [(0.40, 0.00), (0.32, -0.40), (0.06, -0.22)],
            },
            AvatarKind::Smoky => Build {
                cy: 0.05,
                rx: 0.42,
                top: 0.31,
                bottom: 0.30,
                square: 2.8,
                ear: [(0.41, -0.02), (0.37, -0.40), (0.12, -0.22)],
            },
            AvatarKind::Midnight => Build {
                cy: 0.09,
                rx: 0.38,
                top: 0.33,
                bottom: 0.33,
                square: 2.2,
                ear: [(0.37, 0.00), (0.31, -0.46), (0.05, -0.22)],
            },
            AvatarKind::Siamese => Build {
                cy: 0.04,
                rx: 0.38,
                top: 0.31,
                bottom: 0.33,
                square: 2.0,
                ear: [(0.36, 0.02), (0.42, -0.42), (0.07, -0.24)],
            },
        }
    }

    /// Resting tilt of the head, degrees.
    fn base_tilt(self) -> f32 {
        match self {
            AvatarKind::Ginger => -4.0,
            AvatarKind::Royal => 3.0,
            AvatarKind::Rosy => -5.0,
            AvatarKind::Smoky => -3.0,
            AvatarKind::Midnight => 4.0,
            AvatarKind::Siamese => -2.0,
        }
    }

    /// Resting center of the eye pair, as a fraction of the size from the box center.
    fn eye_center(self) -> (f32, f32) {
        match self {
            AvatarKind::Ginger => (0.01, 0.08),
            AvatarKind::Royal => (0.01, 0.11),
            AvatarKind::Rosy => (0.01, 0.09),
            AvatarKind::Smoky => (0.01, 0.06),
            AvatarKind::Midnight => (0.01, 0.09),
            AvatarKind::Siamese => (0.01, 0.05),
        }
    }
}

/// FNV-1a 64-bit: stable across processes, unlike `DefaultHasher`.
pub fn fnv1a64(bytes: &[u8]) -> u64 {
    bytes.iter().fold(FNV_OFFSET, |h, b| (h ^ u64::from(*b)).wrapping_mul(FNV_PRIME))
}

pub fn avatar_for_key(key: &str) -> AvatarKind {
    AvatarKind::ALL[(fnv1a64(key.as_bytes()) % 6) as usize]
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

/// Rounds every vertex of a convex polygon with a circular arc.
fn rounded_poly(verts: &[Pt], corner_r: f32) -> Vec<Pt> {
    let n = verts.len();
    let mut pts = Vec::with_capacity(n * 13);
    for i in 0..n {
        let prev = verts[(i + n - 1) % n];
        let cur = verts[i];
        let next = verts[(i + 1) % n];
        let (v1x, v1y) = (prev.0 - cur.0, prev.1 - cur.1);
        let (v2x, v2y) = (next.0 - cur.0, next.1 - cur.1);
        let l1 = v1x.hypot(v1y);
        let l2 = v2x.hypot(v2y);
        let (u1x, u1y) = (v1x / l1, v1y / l1);
        let (u2x, u2y) = (v2x / l2, v2y / l2);
        let theta = (u1x * u2x + u1y * u2y).clamp(-1.0, 1.0).acos();
        let tan_half = (theta / 2.0).tan();
        let dist = (corner_r / tan_half.max(1e-4)).min(l1 * 0.45).min(l2 * 0.45);
        let r = dist * tan_half;
        let t1 = (cur.0 + u1x * dist, cur.1 + u1y * dist);
        let t2 = (cur.0 + u2x * dist, cur.1 + u2y * dist);
        let (bx, by) = (u1x + u2x, u1y + u2y);
        let bl = bx.hypot(by);
        let center_dist = r / (theta / 2.0).sin().max(1e-4);
        let cc = (cur.0 + bx / bl * center_dist, cur.1 + by / bl * center_dist);
        let a1 = (t1.1 - cc.1).atan2(t1.0 - cc.0);
        let a2 = (t2.1 - cc.1).atan2(t2.0 - cc.0);
        let diff = (a2 - a1 + PI).rem_euclid(2.0 * PI) - PI;
        for s in 0..=12 {
            let a = a1 + diff * (s as f32 / 12.0);
            pts.push((cc.0 + r * a.cos(), cc.1 + r * a.sin()));
        }
    }
    pts
}

fn mirror(p: Pt) -> Pt {
    (-p.0, p.1)
}

/// `poly` and its left-right mirror image.
fn pair(poly: Vec<Pt>) -> Vec<Vec<Pt>> {
    let other = poly.iter().copied().map(mirror).collect();
    vec![poly, other]
}

fn ellipse(c: Pt, rx: f32, ry: f32) -> Vec<Pt> {
    (0..40)
        .map(|i| {
            let (s, co) = (2.0 * PI * i as f32 / 40.0).sin_cos();
            (c.0 + rx * co, c.1 + ry * s)
        })
        .collect()
}

/// Tapered stroke from `a` to `b`, `w` wide in the middle: a stripe or a whisker.
fn leaf(a: Pt, b: Pt, w: f32) -> Vec<Pt> {
    let (dx, dy) = (b.0 - a.0, b.1 - a.1);
    let len = dx.hypot(dy).max(1e-4);
    let (nx, ny) = (-dy / len, dx / len);
    (0..16)
        .map(|i| {
            let (s, co) = (2.0 * PI * i as f32 / 16.0).sin_cos();
            let (t, off) = (0.5 - 0.5 * co, 0.5 * w * s);
            (a.0 + dx * t + nx * off, a.1 + dy * t + ny * off)
        })
        .collect()
}

/// Constant-width band along the arc of an ellipse, from `from_deg` to `to_deg`.
fn arc_band(c: Pt, rx: f32, ry: f32, w: f32, from_deg: f32, to_deg: f32) -> Vec<Pt> {
    let edge = |i: usize, grow: f32| {
        let (s, co) = (from_deg + (to_deg - from_deg) * i as f32 / 16.0).to_radians().sin_cos();
        (c.0 + (rx + grow) * co, c.1 + (ry + grow) * s)
    };
    (0..=16).map(|i| edge(i, w / 2.0)).chain((0..=16).rev().map(|i| edge(i, -w / 2.0))).collect()
}

/// Head contour in fractions of the size, centered on the box.
fn head_outline(b: &Build) -> Vec<Pt> {
    (0..72)
        .map(|i| {
            let (s, co) = (2.0 * PI * i as f32 / 72.0).sin_cos();
            let round = |v: f32| v.signum() * v.abs().powf(2.0 / b.square);
            (b.rx * round(co), b.cy + if s < 0.0 { b.top } else { b.bottom } * round(s))
        })
        .collect()
}

/// From fractions around the box center to local coordinates, tilted with the head.
fn place(kind: AvatarKind, size: f32, tilt_extra: f32, poly: Vec<Pt>) -> Vec<Pt> {
    let c = (size / 2.0, size / 2.0);
    let deg = kind.base_tilt() + tilt_extra;
    poly.into_iter().map(|p| rot_pt((c.0 + p.0 * size, c.1 + p.1 * size), c, deg)).collect()
}

/// Silhouette polygons in local coordinates (origin top-left of a `size` box):
/// the head, then the right and left ears. Together they form a union.
pub fn shape_polygons(kind: AvatarKind, size: f32, tilt_extra: f32) -> Vec<Vec<Pt>> {
    let b = kind.build();
    let mut out = vec![head_outline(&b)];
    out.extend(pair(rounded_poly(&b.ear, 0.045)));
    out.into_iter().map(|poly| place(kind, size, tilt_extra, poly)).collect()
}

/// Same-coloured polygons painted as one path: they must not overlap each other.
type Layer = (u32, Vec<Vec<Pt>>);

/// Coat pattern painted on the head, under the face. Fractions of the size.
fn markings(kind: AvatarKind) -> Option<Layer> {
    if kind != AvatarKind::Ginger {
        return None;
    }
    let mut stripes = vec![leaf((0.0, -0.25), (0.0, -0.06), 0.065)];
    stripes.extend(pair(leaf((0.115, -0.24), (0.09, -0.10), 0.055)));
    stripes.extend(pair(leaf((0.40, 0.04), (0.28, 0.07), 0.05)));
    Some((0xA8431A, stripes))
}

/// Accessory layers worn behind the head, then those worn in front. Fractions of the size.
fn accessory(kind: AvatarKind) -> (Vec<Layer>, Vec<Layer>) {
    let b = kind.build();
    match kind {
        AvatarKind::Ginger => (Vec::new(), Vec::new()),
        AvatarKind::Royal => {
            let crown = vec![
                (-0.15, -0.17),
                (-0.18, -0.38),
                (-0.08, -0.28),
                (0.0, -0.43),
                (0.08, -0.28),
                (0.18, -0.38),
                (0.15, -0.17),
            ];
            let gems = vec![ellipse((0.0, -0.225), 0.028, 0.028)];
            (Vec::new(), vec![(0xD9483B, vec![crown]), (0xFFF1C2, gems)])
        }
        AvatarKind::Rosy => {
            let at = |p: Pt| rot_pt((0.23 + p.0, -0.21 + p.1), (0.23, -0.21), 24.0);
            let wing = rounded_poly(&[(0.0, 0.0), (0.17, -0.10), (0.17, 0.10)], 0.035);
            let wings = pair(wing).into_iter().map(|w| w.into_iter().map(at).collect()).collect();
            (Vec::new(), vec![(0xD42E62, wings), (0x9E1C46, vec![ellipse((0.23, -0.21), 0.042, 0.05)])])
        }
        AvatarKind::Smoky => {
            let collar = ellipse((0.0, 0.25), 0.29, 0.185);
            let bell = vec![ellipse((0.0, 0.395), 0.062, 0.062)];
            (vec![(0xE5533D, vec![collar])], vec![(0xF6C445, bell), (0x7A5410, vec![ellipse((0.0, 0.415), 0.018, 0.018)])])
        }
        AvatarKind::Midnight => {
            let band = arc_band((0.0, b.cy), b.rx + 0.015, b.top + 0.015, 0.055, 180.0, 360.0);
            let cup = rounded_poly(&[(0.34, -0.02), (0.45, -0.02), (0.45, 0.21), (0.34, 0.21)], 0.05);
            (Vec::new(), vec![(0x2FD0B5, vec![band]), (0x17A08A, pair(cup))])
        }
        AvatarKind::Siamese => {
            let wing = rounded_poly(&[(0.0, 0.385), (0.17, 0.30), (0.17, 0.47)], 0.03);
            (Vec::new(), vec![(0xE0433F, pair(wing)), (0x9C2422, vec![ellipse((0.0, 0.385), 0.042, 0.045)])])
        }
    }
}

/// Projects a head vertex: lifted onto a light dome
/// (`z = 0.18·size·e^(−1.5·r²)`, smooth out to the ear tips), rotated by yaw (around the vertical axis, positive turns
/// right) then pitch (positive looks down), then drawn with perspective `d / (d − z')`.
pub fn project_body_pt(p: Pt, size: f32, yaw: f32, pitch: f32) -> Pt {
    let half = size / 2.0;
    let (x, y) = (p.0 - half, p.1 - half);
    let r2 = (x / half).powi(2) + (y / half).powi(2);
    let z = BODY_DOME * size * (-1.5 * r2).exp();
    let (sy, cy) = yaw.sin_cos();
    let (x1, z1) = (x * cy + z * sy, -x * sy + z * cy);
    let (sp, cp) = pitch.sin_cos();
    let (y2, z2) = (y * cp + z1 * sp, -y * sp + z1 * cp);
    let d = PERSPECTIVE_D * size;
    let f = d / (d - z2);
    (half + x1 * f, half + y2 * f)
}

/// Silhouette polygons turned by the pose's yaw / pitch (still a flat fill).
pub fn body_polygons(kind: AvatarKind, size: f32, pose: &AvatarPose) -> Vec<Vec<Pt>> {
    shape_polygons(kind, size, pose.tilt_deg)
        .into_iter()
        .map(|poly| poly.into_iter().map(|p| project_body_pt(p, size, pose.yaw, pose.pitch)).collect())
        .collect()
}

/// Muzzle, nose, mouth and whiskers. They ride the same frontal cap as the eyes, so the
/// face turns as one, but only the eyes follow the gaze.
fn face_layers(kind: AvatarKind, size: f32, pose: &AvatarPose) -> Vec<Layer> {
    let coat = kind.coat();
    let (bx, by) = kind.eye_center();
    let on_cap = |poly: Vec<Pt>| -> Vec<Pt> {
        poly.into_iter()
            .map(|p| {
                let (u, v) = rot_pt(p, (0.0, 0.0), pose.tilt_deg);
                let a = pose.yaw + (u / EYE_CAP_R).clamp(-1.0, 1.0).asin();
                let x = 0.5 + bx + EYE_CAP_R * a.sin();
                (x * size, (0.5 + by + EYE_CAP_R * pose.pitch.sin() + v) * size)
            })
            .collect()
    };
    let muzzle = match kind {
        AvatarKind::Siamese => ellipse((0.0, 0.125), 0.15, 0.105),
        _ => ellipse((0.0, 0.145), 0.125, 0.078),
    };
    let nose = rounded_poly(&[(-0.042, 0.095), (0.042, 0.095), (0.0, 0.142)], 0.014);
    let mouth = pair(arc_band((0.034, 0.142), 0.034, 0.032, 0.018, 5.0, 175.0));
    let mut whiskers = pair(leaf((0.15, 0.125), (0.31, 0.095), 0.018));
    whiskers.extend(pair(leaf((0.15, 0.16), (0.30, 0.175), 0.018)));
    [
        (coat.muzzle, vec![muzzle]),
        (coat.line, mouth),
        (coat.line, whiskers),
        (coat.nose, vec![nose]),
    ]
    .into_iter()
    .map(|(color, polys)| (color, polys.into_iter().map(&on_cap).collect()))
    .collect()
}

/// Everything to paint for a pose, back to front, in local coordinates of a `size` box.
pub fn cat_layers(kind: AvatarKind, size: f32, pose: &AvatarPose) -> Vec<Layer> {
    let coat = kind.coat();
    let on_head = |polys: Vec<Vec<Pt>>| -> Vec<Vec<Pt>> {
        polys
            .into_iter()
            .map(|poly| {
                place(kind, size, pose.tilt_deg, poly)
                    .into_iter()
                    .map(|p| project_body_pt(p, size, pose.yaw, pose.pitch))
                    .collect()
            })
            .collect()
    };
    let ear = kind.build().ear;
    let mid = ((ear[0].0 + ear[1].0 + ear[2].0) / 3.0, (ear[0].1 + ear[1].1 + ear[2].1) / 3.0);
    let inner = ear.map(|p| (mid.0 + (p.0 - mid.0) * 0.58, mid.1 + (p.1 - mid.1) * 0.58));

    let mut silhouette = body_polygons(kind, size, pose);
    let ears = silhouette.split_off(1);
    let (behind, front) = accessory(kind);
    let worn = |layers: Vec<Layer>| layers.into_iter().map(|(color, polys)| (color, on_head(polys)));

    let mut out: Vec<Layer> = worn(behind).collect();
    out.push((coat.ear, ears));
    out.push((coat.inner_ear, on_head(pair(rounded_poly(&inner, 0.025)))));
    out.push((coat.fur, silhouette));
    out.extend(worn(markings(kind).into_iter().collect()));
    out.extend(face_layers(kind, size, pose));
    out.extend(worn(front));
    out.push((coat.eye, eye_polygons(kind, size, pose).into()));
    out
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
    let s = size;
    let scale = s / AVATAR_SIZE;
    let tilt = pose.tilt_deg;
    let (bx, by) = kind.eye_center();
    let ecx = s / 2.0 + bx * s + pose.look_dx * scale;
    let ecy = s / 2.0 + by * s + pose.look_dy * scale;
    let gap = s * 0.195;
    // Eyes sit on a frontal cap of radius R, ±eye_sep apart: they move faster than the
    // silhouette (parallax) and narrow as they turn away (foreshortening).
    let cap_r = EYE_CAP_R * s;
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

/// 38×38 px flat avatar painted on the GPU (no SVG, no bitmap).
pub fn render(kind: AvatarKind, pose: AvatarPose, cue: AvatarCue) -> impl IntoElement {
    render_at(kind, pose, cue, AVATAR_SIZE)
}

/// Same avatar, painted into a `size`×`size` box.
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
            for (color, polys) in cat_layers(kind, size, &pose) {
                paint_polygons(&polys, origin, rgb(color).into(), window);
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
    fn all_six_avatars_are_distinct_cats_with_valid_paths() {
        let furs: std::collections::HashSet<u32> = AvatarKind::ALL.iter().map(|k| k.coat().fur).collect();
        assert_eq!(furs.len(), 6, "every cat has its own coat");
        let face = AvatarPose { yaw: 0.0, pitch: 0.0, ..AvatarPose::default() };
        for kind in AvatarKind::ALL {
            let shapes = shape_polygons(kind, AVATAR_SIZE, 0.0);
            assert_eq!(shapes.len(), 3, "{kind:?}: a head and two ears");
            let top = |poly: &[Pt]| poly.iter().fold(f32::MAX, |m, p| m.min(p.1));
            for ear in &shapes[1..] {
                assert!(top(ear) < top(&shapes[0]), "{kind:?}: ears rise above the head");
            }
            assert_ne!(kind.coat().eye, kind.coat().fur, "{kind:?}");
            for pose in [AvatarPose::default(), face, working_activity_pose()] {
                let layers = cat_layers(kind, AVATAR_SIZE, &pose);
                // Nothing may cover the eyes: they are painted last.
                assert_eq!(layers.last().unwrap().1, eye_polygons(kind, AVATAR_SIZE, &pose), "{kind:?}");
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

            // the silhouette is foreshortened and shifted right, but stays in the box
            let body_rest = body_polygons(kind, AVATAR_SIZE, &rest);
            let body_face = body_polygons(kind, AVATAR_SIZE, &face);
            assert!(width(&body_rest[0]) < width(&body_face[0]), "{kind:?}");
            assert!(centroid(&body_rest[0]).0 > centroid(&body_face[0]).0, "{kind:?}");
            for p in body_rest.iter().flatten() {
                assert!(p.0 > 0.0 && p.0 < AVATAR_SIZE && p.1 > 0.0 && p.1 < AVATAR_SIZE, "{kind:?} {p:?}");
            }
            // eyes travel farther than the body (parallax)
            let eye_shift = (rlc.0 + rrc.0 - flc.0 - frc.0) / 2.0;
            let body_shift = centroid(&body_rest[0]).0 - centroid(&body_face[0]).0;
            assert!(eye_shift > body_shift, "{kind:?}");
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
        assert_eq!(ACTIVITY_AVATAR_SIZE, 19.0);
    }
}
