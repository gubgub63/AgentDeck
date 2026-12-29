//! Live activity row: the project avatar inside a tinted visor, the mark of the agent at work, a coloured label
//! and a small per-phase motif (dots, scanner, pulse, mark). Each phase has its
//! own colour and its own face animation, so the state reads at a glance.
//!
//! Animations go through GPUI's `with_animation`, which paints one static frame
//! when the system asks for reduced motion. Resting phases (waiting, done, error)
//! only animate softly or not at all. Hidden completely when there is nothing to say.

use std::f32::consts::PI;
use std::time::Duration;

use gpui_kit::component::StyledExt as _;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::activity::{Activity, Phase};
use agentdeck_core::AgentKind;

use crate::avatar::{self, AvatarCue, AvatarKind, AvatarPose, REST_PITCH};
use crate::session::Status;
use crate::theme;
use crate::ui::{self, icon};

const ROW_H: f32 = 30.0;
const VISOR_W: f32 = 32.0;
const VISOR_H: f32 = 26.0;
const LOGO: f32 = 15.0;
const SCANNER_W: f32 = 34.0;
const SCANNER_SEG: f32 = 12.0;

pub struct WorkingIndicator {
    activity: Option<Activity>,
    /// When the running turn began.
    since: Option<i64>,
    agent: Option<AgentKind>,
    avatar_key: String,
}

impl WorkingIndicator {
    pub fn new() -> Self {
        Self { activity: None, since: None, agent: None, avatar_key: String::new() }
    }

    pub fn sync(&mut self, _status: Status, activity: Option<Activity>, since: Option<i64>, agent: Option<AgentKind>, avatar_key: String, cx: &mut Context<Self>) {
        let changed = self.activity != activity || self.since != since || self.agent != agent || self.avatar_key != avatar_key;
        self.activity = activity;
        self.since = since;
        self.agent = agent;
        self.avatar_key = avatar_key;
        if changed {
            cx.notify();
        }
    }
}

/// Accent of a phase: visor tint, label and motif.
pub fn phase_color(phase: Phase) -> Hsla {
    match phase {
        Phase::Thinking => theme::violet(),
        Phase::Reading => theme::cyan(),
        Phase::Coding => theme::blue(),
        Phase::Running => theme::claude_orange(),
        Phase::Writing => theme::text(),
        Phase::Waiting => theme::amber(),
        Phase::Done => theme::green(),
        Phase::Error => theme::red(),
    }
}

/// Length of one loop of the phase animation. Busy phases loop faster.
pub(crate) fn cycle(phase: Phase) -> Duration {
    Duration::from_millis(match phase {
        Phase::Thinking => 2_400,
        Phase::Reading => 1_700,
        Phase::Coding => 1_300,
        Phase::Running => 1_000,
        Phase::Writing => 1_500,
        Phase::Waiting => 2_200,
        Phase::Done | Phase::Error => 1_000,
    })
}

fn cue(phase: Phase) -> AvatarCue {
    match phase {
        Phase::Waiting => AvatarCue::NeedsApproval,
        Phase::Done => AvatarCue::DoneUnread,
        Phase::Error => AvatarCue::Error,
        _ => AvatarCue::None,
    }
}

fn smoothstep(x: f32) -> f32 {
    let x = x.clamp(0.0, 1.0);
    x * x * (3.0 - 2.0 * x)
}

/// Eased `0 → 1` over `[0, turn)`, then a quicker eased return to 0: a line scan.
fn sweep(t: f32, turn: f32) -> f32 {
    if t < turn { smoothstep(t / turn) } else { 1.0 - smoothstep((t - turn) / (1.0 - turn)) }
}

/// `sin` bump over `[start, start + len)`, 0 elsewhere.
fn bump(t: f32, start: f32, len: f32) -> f32 {
    let x = (t - start) / len;
    if (0.0..1.0).contains(&x) { (PI * x).sin() } else { 0.0 }
}

/// Face of the avatar for `phase` at loop time `t` in `[0, 1)`. `t = 0` is the
/// static frame painted under reduced motion: eyes open, pose already telling.
pub fn face_pose(phase: Phase, t: f32) -> AvatarPose {
    let t = t.rem_euclid(1.0);
    let wave = (2.0 * PI * t).sin();
    let rest = AvatarPose::default();
    match phase {
        // Looks up and drifts left / right, slow blink mid-loop.
        Phase::Thinking => {
            let open = 1.0 - bump(t, 0.55, 0.08);
            AvatarPose {
                look_dx: 1.8 * wave,
                look_dy: -1.4,
                left_open: open,
                right_open: open,
                tilt_deg: 4.0 * wave,
                pitch: REST_PITCH - 0.08,
                ..rest
            }
        }
        // Scans a line left → right, then snaps back to the next one.
        Phase::Reading => {
            AvatarPose {
                look_dx: -2.0 + 4.0 * sweep(t, 0.82),
                look_dy: 0.9,
                left_open: 0.85,
                right_open: 0.85,
                pitch: REST_PITCH + 0.10,
                ..rest
            }
        }
        // Focused squint on the code, small typing jitter.
        Phase::Coding => {
            let jitter = (4.0 * PI * t).sin();
            AvatarPose {
                look_dx: -0.6 + 0.7 * jitter,
                look_dy: 1.2,
                left_open: 0.55,
                right_open: 0.55,
                tilt_deg: -3.0 + 1.5 * jitter,
                pitch: REST_PITCH + 0.12,
                ..rest
            }
        }
        // Busy machine: quick head bob around the working pose.
        Phase::Running => {
            let base = avatar::working_activity_pose();
            AvatarPose {
                yaw: base.yaw + 0.08 * wave,
                pitch: base.pitch + 0.05 * (4.0 * PI * t).sin(),
                tilt_deg: base.tilt_deg * (0.6 + 0.4 * wave),
                ..base
            }
        }
        // Follows the words it is writing, with a light nod.
        Phase::Writing => AvatarPose {
            look_dx: -1.2 + 2.2 * sweep(t, 0.85),
            look_dy: 0.6,
            tilt_deg: 2.0 * wave,
            pitch: REST_PITCH + 0.06 + 0.03 * wave,
            ..rest
        },
        // Faces the user, eyes wide, an occasional double blink.
        Phase::Waiting => {
            let open = 1.0 - bump(t, 0.60, 0.06).max(bump(t, 0.70, 0.06));
            AvatarPose { yaw: 0.0, pitch: 0.0, left_open: open, right_open: open, ..rest }
        }
        // Content, eyes half closed.
        Phase::Done => AvatarPose { left_open: 0.4, right_open: 0.4, tilt_deg: 5.0, ..rest },
        // Drooped head, dim eyes.
        Phase::Error => AvatarPose {
            left_open: 0.45,
            right_open: 0.3,
            tilt_deg: -9.0,
            pitch: REST_PITCH + 0.18,
            look_dy: 1.0,
            ..rest
        },
    }
}

/// Visor glow, `[0, 1]`: breathes on busy phases, steady otherwise.
fn glow(phase: Phase, t: f32) -> f32 {
    if phase.is_live() || phase == Phase::Waiting {
        0.5 + 0.5 * (2.0 * PI * t).cos()
    } else {
        1.0
    }
}

/// Opacity of thinking dot `i` (0..3) at loop time `t`: a wave running left → right.
fn dot_opacity(i: usize, t: f32) -> f32 {
    let phase = (t - i as f32 * 0.16).rem_euclid(1.0);
    0.25 + 0.75 * bump(phase, 0.0, 0.5)
}

/// Left offset of the scanner segment: ping-pong, eased at both ends.
fn scanner_x(t: f32) -> f32 {
    let t = t.rem_euclid(1.0);
    let pp = if t < 0.5 { t * 2.0 } else { (1.0 - t) * 2.0 };
    (SCANNER_W - SCANNER_SEG) * smoothstep(pp)
}

fn anim_id(part: &str, phase: Phase) -> ElementId {
    ElementId::Name(SharedString::from(format!("activity-{part}-{phase:?}")))
}

fn visor(kind: AvatarKind, phase: Phase) -> AnyElement {
    let color = phase_color(phase);
    let cue = cue(phase);
    let body = div()
        .flex_none()
        .w(px(VISOR_W))
        .h(px(VISOR_H))
        .rounded(px(9.))
        .border_1()
        .bg(color.opacity(0.12))
        .h_flex()
        .items_center()
        .justify_center();
    let paint = move |el: Div, t: f32| {
        el.border_color(color.opacity(0.18 + 0.32 * glow(phase, t))).child(
            div()
                .size(px(avatar::ACTIVITY_AVATAR_SIZE))
                .child(avatar::render_at(kind, face_pose(phase, t), cue, avatar::ACTIVITY_AVATAR_SIZE)),
        )
    };
    if matches!(phase, Phase::Done | Phase::Error) {
        return paint(body, 0.0).into_any_element();
    }
    body.with_animation(anim_id("face", phase), Animation::new(cycle(phase)).repeat(), paint)
        .into_any_element()
}

pub(crate) fn motif(phase: Phase) -> AnyElement {
    let color = phase_color(phase);
    match phase {
        Phase::Thinking => div()
            .h_flex()
            .items_center()
            .gap(px(3.))
            .with_animation(anim_id("dots", phase), Animation::new(Duration::from_millis(1_200)).repeat(), move |el, t| {
                el.children((0..3).map(|i| div().size(px(4.)).rounded_full().bg(color.opacity(dot_opacity(i, t)))))
            })
            .into_any_element(),
        Phase::Reading | Phase::Coding | Phase::Running | Phase::Writing => div()
            .relative()
            .flex_none()
            .w(px(SCANNER_W))
            .h(px(3.))
            .rounded_full()
            .bg(color.opacity(0.16))
            .with_animation(anim_id("scan", phase), Animation::new(cycle(phase)).repeat(), move |el, t| {
                el.child(
                    div()
                        .absolute()
                        .top_0()
                        .left(px(scanner_x(t)))
                        .w(px(SCANNER_SEG))
                        .h(px(3.))
                        .rounded_full()
                        .bg(color),
                )
            })
            .into_any_element(),
        Phase::Waiting => div()
            .size(px(6.))
            .rounded_full()
            .bg(color)
            .with_animation(
                anim_id("pulse", phase),
                Animation::new(cycle(phase)).repeat().with_easing(pulsating_between(0.35, 1.0)),
                |el, a| el.opacity(a),
            )
            .into_any_element(),
        Phase::Done => icon("check").size_3p5().text_color(color).into_any_element(),
        Phase::Error => icon("circle-alert").size_3p5().text_color(color).into_any_element(),
    }
}

/// `since`: start of the turn, whose length
/// is shown while the agent works (the animation redraws the row).
fn activity_row(kind: AvatarKind, agent: AgentKind, activity: Activity, since: Option<i64>) -> AnyElement {
    let phase = activity.phase;
    let label_color = if phase == Phase::Writing { theme::text() } else { phase_color(phase) };
    let elapsed = since
        .filter(|_| phase.is_live())
        .map(|t| crate::usage::now_ms() - t)
        .filter(|ms| *ms >= 1_000)
        .map(crate::running::duration_label);
    // New label: short fade-in so the change of step is noticed.
    let label_id = ElementId::Name(SharedString::from(format!("activity-label-{}", activity.label)));
    div()
        .h_flex()
        .gap_2p5()
        .items_center()
        .px_6()
        .pb_2()
        .w_full()
        .max_w(px(theme::CONTENT_MAX_W))
        .child(
            div()
                .h_flex()
                .items_center()
                .gap_2p5()
                .h(px(ROW_H))
                .min_w_0()
                .child(visor(kind, phase))
                .child(ui::agent_logo(agent, LOGO))
                .child(
                    div()
                        .h_flex()
                        .items_center()
                        .gap_2()
                        .min_w_0()
                        .child(
                            div()
                                .flex_none()
                                .text_size(px(theme::TEXT_UI))
                                .text_color(label_color)
                                .child(activity.label)
                                .with_animation(
                                    label_id,
                                    Animation::new(Duration::from_millis(220)).with_easing(ease_in_out),
                                    |el, a| el.opacity(0.35 + 0.65 * a),
                                ),
                        )
                        .child(div().flex_none().h_flex().items_center().child(motif(phase)))
                        .when_some(elapsed, |d, elapsed| {
                            d.child(
                                div()
                                    .flex_none()
                                    .text_size(px(theme::TEXT_SMALL))
                                    .text_color(theme::text_faint())
                                    .child(elapsed),
                            )
                        })
                        // The error itself is the transcript's last row, right above.
                        .when_some(activity.detail.filter(|_| phase != Phase::Error), |d, detail| {
                            d.child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .font_family(theme::MONO)
                                    .text_size(px(theme::TEXT_SMALL))
                                    .text_color(theme::text_faint())
                                    .child(detail),
                            )
                        }),
                ),
        )
        .into_any_element()
}

impl Render for WorkingIndicator {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let (Some(activity), Some(agent)) = (self.activity.clone(), self.agent) else {
            return div().into_any_element();
        };
        activity_row(avatar::avatar_for_key(&self.avatar_key), agent, activity, self.since)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ALL: [Phase; 8] = [
        Phase::Thinking,
        Phase::Reading,
        Phase::Coding,
        Phase::Running,
        Phase::Writing,
        Phase::Waiting,
        Phase::Done,
        Phase::Error,
    ];

    #[core::prelude::v1::test]
    fn face_poses_stay_bounded_and_loop_seamlessly() {
        for phase in ALL {
            for step in 0..=100 {
                let p = face_pose(phase, step as f32 / 100.0);
                for v in [p.look_dx, p.look_dy, p.left_open, p.right_open, p.tilt_deg, p.yaw, p.pitch] {
                    assert!(v.is_finite(), "{phase:?} {p:?}");
                }
                assert!(p.look_dx.abs() <= avatar::GAZE_MAX_PX && p.look_dy.abs() <= avatar::GAZE_MAX_PX, "{phase:?} {p:?}");
                assert!((0.0..=1.0).contains(&p.left_open) && (0.0..=1.0).contains(&p.right_open), "{phase:?} {p:?}");
            }
            let (a, b) = (face_pose(phase, 0.0), face_pose(phase, 0.9999));
            assert!((a.look_dx - b.look_dx).abs() < 0.05 && (a.tilt_deg - b.tilt_deg).abs() < 0.05, "{phase:?} jumps at loop end");
        }
    }

    #[core::prelude::v1::test]
    fn reduced_motion_frame_is_eyes_open_and_phases_are_distinct() {
        // t = 0 is the only frame painted under reduced motion.
        for phase in [Phase::Thinking, Phase::Reading, Phase::Running, Phase::Writing, Phase::Waiting] {
            let p = face_pose(phase, 0.0);
            assert!(p.left_open >= 0.8 && p.right_open >= 0.8, "{phase:?} {p:?}");
        }
        assert!(face_pose(Phase::Coding, 0.0).left_open < 0.8, "coding squints");
        let waiting = face_pose(Phase::Waiting, 0.0);
        assert_eq!((waiting.yaw, waiting.pitch), (0.0, 0.0), "waiting faces the user");
        assert!(face_pose(Phase::Thinking, 0.0).look_dy < 0.0, "thinking looks up");
        assert!(face_pose(Phase::Reading, 0.0).look_dy > 0.0, "reading looks down");
        assert!(face_pose(Phase::Error, 0.0).tilt_deg < 0.0);
        assert_eq!(face_pose(Phase::Running, 0.0).yaw, avatar::REST_YAW - 0.06);
    }

    #[core::prelude::v1::test]
    fn reading_sweeps_left_to_right_then_returns() {
        let xs: Vec<f32> = (0..=8).map(|i| face_pose(Phase::Reading, i as f32 * 0.1).look_dx).collect();
        assert!(xs.windows(2).all(|w| w[1] >= w[0]), "{xs:?}");
        assert!(face_pose(Phase::Reading, 0.8).look_dx > 1.5);
        assert!(face_pose(Phase::Reading, 0.999).look_dx < -1.9);
    }

    #[core::prelude::v1::test]
    fn motifs_and_cues() {
        assert_eq!(scanner_x(0.0), 0.0);
        assert!((scanner_x(0.5) - (SCANNER_W - SCANNER_SEG)).abs() < 1e-4);
        for i in 0..=20 {
            let x = scanner_x(i as f32 / 20.0);
            assert!((0.0..=SCANNER_W - SCANNER_SEG).contains(&x));
            for d in 0..3 {
                let o = dot_opacity(d, i as f32 / 20.0);
                assert!((0.25..=1.0).contains(&o));
            }
        }
        // The three dots peak one after the other.
        assert!(dot_opacity(0, 0.25) > dot_opacity(1, 0.25) && dot_opacity(1, 0.41) > dot_opacity(0, 0.41));
        assert_eq!(cue(Phase::Waiting), AvatarCue::NeedsApproval);
        assert_eq!(cue(Phase::Done), AvatarCue::DoneUnread);
        assert_eq!(cue(Phase::Error), AvatarCue::Error);
        assert_eq!(cue(Phase::Thinking), AvatarCue::None);
        assert_eq!(glow(Phase::Done, 0.3), 1.0);
    }
}
