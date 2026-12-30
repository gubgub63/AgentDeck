//! The crew on screen: the stage (the Master's cat, its agents around it and the light that runs
//! between them), the list with what each one is doing, the progress of the one picked, and the
//! card and strip of the call page.
//!
//! On the written page the planets bring the colour; the rest is neutral, except what needs the
//! user, failed or is done ([`tone`]). A call keeps the phase colours of the chats. Nothing moves
//! when nobody works, and under reduced motion the stage is a still picture.

use crate::i18n::t;
use std::f32::consts::PI;
use std::time::{Duration, Instant};

use gpui_kit::component::StyledExt as _;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::activity::Phase;
use crate::avatar::{self, AvatarCue, AvatarPose};
use crate::crew::{self, Member, Mood, Step, Who};
use crate::master_panel::{agent_number, AVATAR_KIND};
use crate::theme;
use crate::ui::{self, icon};
use crate::voice;
use crate::working::{self, face_pose};
use crate::workspace::Workspace;

/// Refresh while agents work and nobody moves: smooth enough for the light, easy on the machine.
const LIVE_FRAME: Duration = Duration::from_millis(33);
/// How fast things reach their place (time constant).
const EASE_SECS: f32 = 0.16;
/// Arrivals follow each other by this much.
const STAGGER_SECS: f32 = 0.07;
const BURST_SECS: f32 = 0.9;
const DISC: f32 = 52.;
const MASTER_DISC: f32 = 92.;
const NODE_W: f32 = 104.;

/// Height of the band the stage becomes above a conversation.
pub const BAND_H: f32 = 120.;
const BAND_DISC: f32 = 40.;
const BAND_MASTER_DISC: f32 = 66.;
/// Middle of the discs, from the top of the band.
const BAND_CENTER: f32 = 48.;
/// Kept free on each side of the Master.
const BAND_HUB: f32 = 50.;

/// The cat's own gold: the accent of the Master page.
pub fn gold() -> Hsla {
    rgb(if theme::is_dark() { 0xF2BE4B } else { 0xB97A0A }).into()
}

/// Text and icons over [`gold`].
pub fn on_gold() -> Hsla {
    rgb(if theme::is_dark() { 0x1D1503 } else { 0xFFFFFF }).into()
}

pub fn mix(a: Hsla, b: Hsla, t: f32) -> Hsla {
    let (x, y) = (a.to_rgb(), b.to_rgb());
    let l = |p: f32, q: f32| p + (q - p) * t;
    Rgba { r: l(x.r, y.r), g: l(x.g, y.g), b: l(x.b, y.b), a: l(x.a, y.a) }.into()
}

/// `color` for small text: deepened on light themes, where the accents alone are too pale.
pub fn ink(color: Hsla) -> Hsla {
    if theme::is_dark() { color } else { mix(color, theme::text(), 0.32) }
}

/// Card tinted by the state of what it holds.
pub fn tinted(card: Div, color: Hsla) -> Div {
    let base = theme::bg_surface();
    card.border_color(color.opacity(0.32)).bg(linear_gradient(
        115.,
        linear_color_stop(mix(base, color, 0.13), 0.),
        linear_color_stop(base, 0.75),
    ))
}

/// Colour of a mood on the written page: work in progress stays neutral, so that what needs the
/// user stands out.
pub fn tone(mood: Mood) -> Hsla {
    match mood {
        Mood::Waiting | Mood::Review => theme::amber(),
        Mood::Failed => theme::red(),
        Mood::Done => mix(theme::green(), theme::text_muted(), 0.4),
        Mood::Starting | Mood::Live(_) | Mood::Checking => theme::text_muted(),
        Mood::Queued | Mood::Stopped | Mood::Idle => theme::text_faint(),
    }
}

fn glow(color: Hsla, blur: f32) -> Vec<BoxShadow> {
    vec![BoxShadow { color, offset: point(px(0.), px(2.)), blur_radius: px(blur), spread_radius: px(0.), inset: false }]
}

// ---- stage geometry ---------------------------------------------------------------------

/// Place of member `i` of `n` around the Master, in fractions of the stage.
pub fn seat(i: usize, n: usize) -> (f32, f32) {
    let start = match n {
        1 => 90.0,
        2 => 180.0,
        // Nobody right above the Master: the link would run through the label.
        n if n % 2 == 0 => -90.0 + 180.0 / n as f32,
        n => -90.0 + 90.0 / n as f32,
    };
    let a = (start + 360.0 * i as f32 / n.max(1) as f32).to_radians();
    (0.5 + 0.355 * a.cos(), CENTER_Y + 0.345 * a.sin())
}

/// Height of the Master on the stage.
pub const CENTER_Y: f32 = 0.47;

/// Place of member `i` of `n` during a call: on both sides, the middle belongs to the voice.
pub fn side_seat(i: usize, n: usize) -> (f32, f32) {
    let right = i.is_multiple_of(2);
    let rows = if right { n.div_ceil(2) } else { n / 2 };
    let row = (i / 2) as f32;
    let y = match rows {
        0 | 1 => 0.0,
        2 => -0.55 + 1.1 * row,
        _ => -1.0 + 2.0 * row / (rows - 1) as f32,
    };
    let x = 0.375 * (1.0 - 0.3 * y * y).sqrt();
    (if right { 0.5 + x } else { 0.5 - x }, CENTER_Y + 0.36 * y)
}

/// Room of one member in a band `width` wide with `n` of them.
fn band_slot(n: usize, width: f32) -> f32 {
    ((width / 2. - BAND_HUB) / n.div_ceil(2).max(1) as f32).min(96.)
}

/// Place of member `i` of `n` in the band: one line, the first ones next to the Master.
fn band_seat(i: usize, n: usize, width: f32) -> (f32, f32) {
    let x = (BAND_HUB + band_slot(n, width) * ((i / 2) as f32 + 0.5)) / width;
    (if i.is_multiple_of(2) { 0.5 + x } else { 0.5 - x }, BAND_CENTER / BAND_H)
}

pub type Pt = (f32, f32);

/// Curve from the Master to an agent, without the parts under their discs.
fn link(from: Pt, to: Pt, r_from: f32, r_to: f32, bend: f32) -> Vec<Pt> {
    let (dx, dy) = (to.0 - from.0, to.1 - from.1);
    let ctrl = (from.0 + dx * 0.5 - dy * bend, from.1 + dy * 0.5 + dx * bend);
    let dist = |p: Pt, q: Pt| (p.0 - q.0).hypot(p.1 - q.1);
    (0..=40)
        .map(|i| {
            let t = i as f32 / 40.0;
            let u = 1.0 - t;
            (
                u * u * from.0 + 2.0 * u * t * ctrl.0 + t * t * to.0,
                u * u * from.1 + 2.0 * u * t * ctrl.1 + t * t * to.1,
            )
        })
        .filter(|p| dist(*p, from) > r_from && dist(*p, to) > r_to)
        .collect()
}

/// The parts of `pts` that `hidden` leaves in view.
fn visible(pts: &[Pt], hidden: impl Fn(Pt) -> bool) -> Vec<Vec<Pt>> {
    pts.split(|p| hidden(*p)).filter(|run| run.len() > 1).map(<[Pt]>::to_vec).collect()
}

/// Point at `t` in `[0, 1]` along `pts`.
fn along(pts: &[Pt], t: f32) -> Option<Pt> {
    let last = pts.len().checked_sub(1)?;
    let x = t.clamp(0.0, 1.0) * last as f32;
    let i = (x as usize).min(last.saturating_sub(1));
    let (a, b) = (pts[i], pts[(i + 1).min(last)]);
    let f = x - i as f32;
    Some((a.0 + (b.0 - a.0) * f, a.1 + (b.1 - a.1) * f))
}

fn stroke(pts: &[Pt], o: Point<Pixels>, width: f32, color: Hsla, window: &mut Window) {
    let Some((first, rest)) = pts.split_first().filter(|(_, rest)| !rest.is_empty()) else { return };
    let mut b = PathBuilder::stroke(px(width));
    let at = |p: &Pt| point(o.x + px(p.0), o.y + px(p.1));
    b.move_to(at(first));
    for p in rest {
        b.line_to(at(p));
    }
    if let Ok(path) = b.build() {
        window.paint_path(path, color);
    }
}

fn arc(c: Pt, r: f32, from: f32, sweep: f32) -> Vec<Pt> {
    let steps = ((sweep.abs() / (2.0 * PI)) * 56.0).ceil().max(2.0) as usize;
    (0..=steps)
        .map(|i| {
            let a = from + sweep * i as f32 / steps as f32;
            (c.0 + r * a.cos(), c.1 + r * a.sin())
        })
        .collect()
}

/// Same curve as a row of dots, `gap` apart. Quads, unlike dashed paths, cost next to nothing:
/// the stage is drawn again 30 times per second while agents work.
fn dotted(pts: &[Pt], o: Point<Pixels>, width: f32, gap: f32, color: Hsla, window: &mut Window) {
    let mut left = 0.0;
    for w in pts.windows(2) {
        let (dx, dy) = (w[1].0 - w[0].0, w[1].1 - w[0].1);
        let len = dx.hypot(dy);
        while left < len {
            let f = left / len;
            spot((w[0].0 + dx * f, w[0].1 + dy * f), width / 2., o, color, window);
            left += gap;
        }
        left -= len;
    }
}

/// A whole circle, `r` at the middle of its line. A quad too.
pub fn ring(c: Pt, r: f32, o: Point<Pixels>, width: f32, color: Hsla, window: &mut Window) {
    let r = r + width / 2.;
    let bounds = Bounds::new(point(o.x + px(c.0 - r), o.y + px(c.1 - r)), size(px(2. * r), px(2. * r)));
    window.paint_quad(quad(bounds, px(r), transparent_black(), px(width), color, BorderStyle::default()));
}

pub fn spot(c: Pt, r: f32, o: Point<Pixels>, color: Hsla, window: &mut Window) {
    let bounds = Bounds::new(point(o.x + px(c.0 - r), o.y + px(c.1 - r)), size(px(2. * r), px(2. * r)));
    window.paint_quad(fill(bounds, color).corner_radii(px(r)));
}

// ---- stage ------------------------------------------------------------------------------

struct Node {
    member: Member,
    x: f32,
    y: f32,
    scale: f32,
    color: Hsla,
    born: Instant,
    leaving: bool,
    /// Just finished: one ring of light opens around it.
    burst: Option<Instant>,
}

/// What the canvas needs of a node.
#[derive(Clone, Copy)]
struct Dot {
    at: Pt,
    scale: f32,
    color: Hsla,
    mood: Mood,
    subagents: usize,
    burst: Option<f32>,
    selected: bool,
    ix: usize,
}

/// The stage. Its own entity: it keeps where everyone is between two frames.
pub struct CrewStage {
    workspace: WeakEntity<Workspace>,
    nodes: Vec<Node>,
    /// What the Master itself is doing, and its resting pose.
    phase: Option<Phase>,
    pose: AvatarPose,
    selected: Option<Who>,
    started: Option<Instant>,
    last: Option<Instant>,
    tick: Option<Task<()>>,
    /// Names only: the stage is low, or the list below says the rest.
    tight: bool,
    /// During a call: radius of the voice orb, drawn by the call page in place of the Master.
    orb: Option<f32>,
    /// Width of the band above a conversation; `None` for the full stage.
    band: Option<f32>,
    /// No panel beside the stage: a click opens the chat of the agent.
    jump: bool,
    /// Height to reach, and the one shown. Only the band sets its own height.
    height: f32,
    shown_h: f32,
    /// From the full stage (0) to the band (1), and the height of the Master on it.
    low: f32,
    center: f32,
}

/// Sizes of the moment, between the full stage and the band.
#[derive(Clone, Copy)]
struct Look {
    center: f32,
    disc: f32,
    master: f32,
    band: bool,
}

impl CrewStage {
    pub fn new(workspace: WeakEntity<Workspace>) -> Self {
        Self {
            workspace,
            nodes: Vec::new(),
            tight: false,
            orb: None,
            band: None,
            jump: false,
            height: 0.,
            shown_h: 0.,
            low: 0.,
            center: CENTER_Y,
            phase: None,
            pose: AvatarPose::default(),
            selected: None,
            started: None,
            last: None,
            tick: None,
        }
    }

    /// The page opens: everyone walks in again.
    pub fn reset(&mut self) {
        self.nodes.clear();
        self.last = None;
        self.tick = None;
    }

    /// Seat everyone around the voice orb of a call, or around the Master (`None`).
    pub fn around(&mut self, orb: Option<f32>, tight: bool) {
        if self.orb.is_some() != orb.is_some() {
            self.reset();
        }
        self.orb = orb;
        self.tight = tight;
        self.band = None;
        self.jump = false;
    }

    /// After [`Self::around`], on a page without the panel: the full stage, or a band of that
    /// width. Going from one to the other is a movement, not a cut.
    pub fn alone(&mut self, band: Option<f32>, height: f32) {
        self.band = band;
        self.height = height;
        self.jump = true;
    }

    fn paint(&self) -> fn(Mood) -> Hsla {
        if self.orb.is_some() { Mood::color } else { tone }
    }

    fn look(&self) -> Look {
        let l = |a: f32, b: f32| a + (b - a) * self.low;
        Look { center: self.center, disc: l(DISC, BAND_DISC), master: l(MASTER_DISC, BAND_MASTER_DISC), band: self.band.is_some() }
    }

    /// Called while the page renders, so it must not notify.
    pub fn sync(&mut self, members: Vec<Member>, phase: Option<Phase>, pose: AvatarPose, selected: Option<Who>, now: Instant) {
        self.phase = phase;
        self.pose = pose;
        self.selected = selected;
        let paint = self.paint();
        for n in &mut self.nodes {
            n.leaving = !members.iter().any(|m| m.who == n.member.who);
        }
        let mut arrivals = 0;
        for m in members {
            match self.nodes.iter_mut().find(|n| n.member.who == m.who) {
                Some(n) => {
                    if n.member.mood.live() && m.mood == Mood::Done {
                        n.burst = Some(now);
                    }
                    n.member = m;
                }
                None => {
                    let color = paint(m.mood);
                    let born = now + Duration::from_secs_f32(STAGGER_SECS * arrivals as f32);
                    arrivals += 1;
                    self.nodes.push(Node { member: m, x: 0.5, y: self.center, scale: 0.0, color, born, leaving: false, burst: None });
                }
            }
        }
    }

    /// Bring everyone closer to their place. True while someone still moves.
    fn step(&mut self, now: Instant, still: bool) -> bool {
        let dt = self.last.map(|l| now.saturating_duration_since(l).as_secs_f32()).unwrap_or(0.0).min(0.1);
        // Just opened: the page is already in place, only the crew walks in.
        let placed = self.last.is_none() || still;
        self.last = Some(now);
        let k = if still { 1.0 } else { 1.0 - (-dt / EASE_SECS).exp() };
        let mut moving = false;
        let mut go = |v: &mut f32, to: f32, close: f32| {
            *v += (to - *v) * k;
            if (to - *v).abs() < close {
                *v = to;
            } else {
                moving = true;
            }
        };
        let (low, center) = if self.band.is_some() { (1.0, BAND_CENTER / BAND_H) } else { (0.0, CENTER_Y) };
        if placed {
            (self.low, self.center, self.shown_h) = (low, center, self.height);
        }
        go(&mut self.low, low, 0.004);
        go(&mut self.center, center, 0.001);
        if self.band.is_some() {
            go(&mut self.shown_h, self.height, 0.5);
        } else {
            self.shown_h = self.height;
        }
        let seats = self.nodes.iter().filter(|n| !n.leaving).count();
        let paint = self.paint();
        let mut i = 0;
        for n in &mut self.nodes {
            if !n.leaving {
                let (x, y) = match self.band {
                    Some(width) => band_seat(i, seats, width),
                    None if self.orb.is_some() => side_seat(i, seats),
                    None => seat(i, seats),
                };
                i += 1;
                if still || now >= n.born {
                    go(&mut n.x, x, 0.001);
                    go(&mut n.y, y, 0.001);
                    go(&mut n.scale, 1.0, 0.004);
                } else {
                    go(&mut n.scale, 0.0, -1.0);
                }
            } else {
                go(&mut n.scale, 0.0, 0.02);
            }
            n.color = mix(n.color, paint(n.member.mood), k);
            if n.burst.is_some_and(|b| still || now.saturating_duration_since(b).as_secs_f32() >= BURST_SECS) {
                n.burst = None;
            }
        }
        moving |= self.nodes.iter().any(|n| n.burst.is_some() || differs(n.color, paint(n.member.mood)));
        self.nodes.retain(|n| !(n.leaving && n.scale <= 0.0));
        moving
    }

    fn live(&self) -> bool {
        self.phase.is_some_and(Phase::is_live) || self.nodes.iter().any(|n| n.member.mood.live())
    }

    fn node(&self, n: &Node, y: f32, t: f32) -> impl IntoElement + use<> {
        let m = &n.member;
        let project = matches!(m.who, Who::Project(_));
        let s = n.scale;
        let disc = self.look().disc * (0.35 + 0.65 * s);
        let node_w = self.band.map_or(NODE_W, |w| band_slot(self.nodes.iter().filter(|n| !n.leaving).count(), w) - 8.);
        let jump = m.pane.filter(|_| self.jump);
        let selected = self.selected.as_ref() == Some(&m.who);
        let live = m.mood.live();
        let pose = match m.mood.phase() {
            Some(p) => face_pose(p, t / working::cycle(p).as_secs_f32() + seed(&m.who)),
            // Guests look at the Master; an agent with nothing to do sleeps.
            None if project => AvatarPose { yaw: if n.x < 0.5 { avatar::REST_YAW } else { -avatar::REST_YAW }, ..AvatarPose::default() },
            None => AvatarPose { left_open: 0.0, right_open: 0.0, tilt_deg: 6.0, pitch: avatar::REST_PITCH + 0.2, ..AvatarPose::default() },
        };
        let who = m.who.clone();
        let workspace = self.workspace.clone();
        let color = n.color;
        let calm = self.orb.is_none();
        // Not at work yet, and no panel to say so: nothing to open.
        let opens = project || !self.jump || jump.is_some();
        let hint = match (project, opens, jump.is_some()) {
            (true, ..) => crate::i18n::t("Lui confier un travail", "Give it a task"),
            (_, false, _) => crate::i18n::t("Attend son tour", "Waiting its turn"),
            (_, _, true) => crate::i18n::t("Ouvrir la conversation de l'agent", "Open the agent's chat"),
            _ if selected => crate::i18n::t("Revenir à tous les agents", "Back to all agents"),
            _ => crate::i18n::t("Voir l'avancement", "See progress"),
        };
        div()
            .id(ElementId::Name(format!("crew-node-{:?}", m.who).into()))
            .debug_selector(|| match (&m.who, m.pane) {
                (Who::Project(name), _) => format!("crew-guest-{name}"),
                (_, Some(pane)) => format!("crew-node-{}", pane + 1),
                _ => "crew-node-queued".into(),
            })
            .group("crew-node")
            .absolute()
            .left(relative(n.x))
            .top(relative(y))
            .ml(px(-node_w / 2.))
            .mt(px(-disc / 2.))
            .w(px(node_w))
            .v_flex()
            .items_center()
            // Its helpers turn around the disc: the name stays clear of them.
            .gap(px(if m.subagents > 0 { 16. } else { 7. }))
            .opacity(s)
            .tooltip(ui::tip(hint))
            .when(opens, |d| {
                d.cursor_pointer().on_click(move |_, window, cx| {
                    workspace
                        .update(cx, |ws, cx| match jump {
                            Some(pane) => {
                                ws.master_open = false;
                                ws.jump_to_pane(pane, window, cx);
                            }
                            None => ws.crew_pick(who.clone(), window, cx),
                        })
                        .ok();
                })
            })
            .child(
                div()
                    .relative()
                    .flex_none()
                    .size(px(disc))
                    .rounded_full()
                    .h_flex()
                    .items_center()
                    .justify_center()
                    .map(|d| match calm {
                        true => d
                            .bg(theme::white(if selected { 0.12 } else { 0.05 }))
                            .when(opens, |d| d.group_hover("crew-node", |d| d.bg(theme::white(0.16)))),
                        false => d
                            .bg(color.opacity(if live { 0.2 } else { 0.11 }))
                            .when(live, |d| d.shadow(glow(color.opacity(0.35), 20.)))
                            .group_hover("crew-node", |d| d.bg(color.opacity(0.3))),
                    })
                    .child(avatar::render_at(m.cat, pose, AvatarCue::None, disc * 0.72))
                    .when_some(m.pane, |d, pane| {
                        d.child(
                            div()
                                .absolute()
                                .right(px(-4.))
                                .bottom(px(-3.))
                                .min_w(px(18.))
                                .h(px(18.))
                                .px_1()
                                .rounded_full()
                                .h_flex()
                                .items_center()
                                .justify_center()
                                .bg(theme::bg_raised())
                                .border_1()
                                .border_color(if calm { theme::border_strong() } else { color.opacity(0.7) })
                                .font_family(theme::MONO)
                                .text_size(px(10.))
                                .text_color(theme::text())
                                .child((pane + 1).to_string()),
                        )
                    }),
            )
            .child(
                div()
                    .max_w_full()
                    .px_1()
                    .rounded(px(theme::RADIUS_CONTROL))
                    // Links pass behind the name; during a call they come from the side.
                    .when(self.orb.is_none(), |d| d.bg(theme::bg_chat().opacity(0.82)))
                    .v_flex()
                    .items_center()
                    .child(
                        div()
                            .max_w_full()
                            .truncate()
                            .text_size(px(theme::TEXT_TINY))
                            .when(selected, |d| d.font_weight(FontWeight::SEMIBOLD))
                            .text_color(theme::text())
                            .child(m.title.clone()),
                    )
                    .when(!project && !self.tight, |d| {
                        d.child(div().text_size(px(theme::TEXT_TINY)).text_color(ink(mix(color, theme::text_muted(), 0.15))).child(m.mood.short()))
                    }),
            )
    }
}

fn differs(a: Hsla, b: Hsla) -> bool {
    let (a, b) = (a.to_rgb(), b.to_rgb());
    (a.r - b.r).abs() + (a.g - b.g).abs() + (a.b - b.b).abs() + (a.a - b.a).abs() > 0.02
}

/// Phase shift of a member, so that the crew does not move in step.
fn seed(who: &Who) -> f32 {
    (avatar::fnv1a64(format!("{who:?}").as_bytes()) % 1000) as f32 / 1000.0
}

fn paint_stage(bounds: Bounds<Pixels>, dots: &[Dot], look: Look, orb: Option<f32>, master_live: bool, t: f32, window: &mut Window) {
    let o = bounds.origin;
    let (w, h) = (f32::from(bounds.size.width), f32::from(bounds.size.height));
    let abs = |p: Pt| (p.0 * w, p.1 * h);
    let center = abs((0.5, look.center));
    let hub = orb.map(|r| r * 2.0).unwrap_or(look.master / 2. + 8.);
    let faint = theme::text_faint();

    // The orbit everyone sits on.
    if !dots.is_empty() && orb.is_none() && !look.band {
        let orbit: Vec<Pt> = (0..=96)
            .map(|i| {
                let (s, c) = (2.0 * PI * i as f32 / 96.0).sin_cos();
                abs((0.5 + 0.355 * c, 0.47 + 0.345 * s))
            })
            .collect();
        dotted(&orbit, o, 1.5, 6.0, faint.opacity(0.4), window);
    }

    for d in dots {
        let at = abs(d.at);
        let r = look.disc / 2. * d.scale;
        let bend = if look.band {
            // Above the line of cats, higher for those further away; names are below.
            let dx = at.0 - center.0;
            let slots = (dx.abs() - BAND_HUB).max(0.) / look.disc;
            -dx.signum() * 2. * (10. + 5. * slots).min(34.) / dx.abs().max(1.)
        } else if d.ix % 2 == 0 {
            0.14
        } else {
            -0.14
        };
        let line = link(center, at, hub, r + 9., bend);
        // In the band, links pass behind the cats on their way.
        let hidden = |p: Pt| {
            look.band
                && dots.iter().any(|o| {
                    let c = abs(o.at);
                    o.ix != d.ix && (p.0 - c.0).hypot(p.1 - c.1) < look.disc / 2. * o.scale + 8.
                })
        };
        let live = d.mood.live();
        let quiet = matches!(d.mood, Mood::Queued | Mood::Waiting | Mood::Stopped | Mood::Idle);
        let strength = if live { 0.42 } else { 0.24 } * d.scale;
        for part in visible(&line, hidden) {
            if quiet {
                dotted(&part, o, 2.2, 6.0, d.color.opacity((strength * 1.6).min(1.0)), window);
            } else {
                stroke(&part, o, if live { 1.8 } else { 1.2 }, d.color.opacity(strength), window);
            }
        }
        // Orders go out, work comes back.
        if live && d.mood != Mood::Waiting {
            let out = matches!(d.mood, Mood::Starting | Mood::Live(Phase::Thinking));
            for comet in 0..if orb.is_some() { 2 } else { 1 } {
                let head = (t * 0.42 + comet as f32 * 0.5 + d.ix as f32 * 0.17).rem_euclid(1.0);
                for tail in 0..7 {
                    let x = head - tail as f32 * 0.022;
                    if x < 0.0 {
                        break;
                    }
                    // Fades in and out at both ends of the way.
                    let fade = (x * 6.0).min((1.0 - x) * 6.0).min(1.0) * (1.0 - tail as f32 / 7.0);
                    if let Some(p) = along(&line, if out { x } else { 1.0 - x }).filter(|p| !hidden(*p)) {
                        spot(p, 2.6 - tail as f32 * 0.25, o, d.color.opacity(fade * d.scale), window);
                    }
                }
            }
        }

        let around = r + 5.;
        let spin = 2.0 * PI * (t * 0.55 + d.ix as f32 * 0.13);
        match d.mood {
            Mood::Starting | Mood::Live(_) | Mood::Checking => {
                ring(at, around, o, 2.0, d.color.opacity(0.18 * d.scale), window);
                stroke(&arc(at, around, spin, PI * 0.65), o, 2.2, d.color.opacity(d.scale), window);
            }
            Mood::Waiting => {
                let beat = 0.5 + 0.5 * (t * 3.2).cos();
                ring(at, around, o, 2.4, d.color.opacity((0.45 + 0.55 * beat) * d.scale), window);
            }
            Mood::Review | Mood::Done | Mood::Failed => ring(at, around, o, 2.0, d.color.opacity(0.75 * d.scale), window),
            Mood::Queued => dotted(&arc(at, around, 0.0, 2.0 * PI), o, 1.8, 5.0, d.color.opacity(0.8 * d.scale), window),
            Mood::Stopped | Mood::Idle => {}
        }
        if d.selected {
            ring(at, around + 4.5, o, 1.2, theme::text().opacity(0.55 * d.scale), window);
        }
        // Its own helpers, in orbit.
        for s in 0..d.subagents.min(6) {
            let a = spin * 0.5 + 2.0 * PI * s as f32 / d.subagents.min(6) as f32;
            spot((at.0 + (around + 8.) * a.cos(), at.1 + (around + 8.) * a.sin()), 3.0, o, d.color.opacity(d.scale), window);
        }
        if let Some(b) = d.burst {
            let e = 1.0 - (1.0 - b).powi(3);
            ring(at, around + 30. * e, o, 3.0 * (1.0 - b) + 0.5, d.color.opacity((1.0 - b) * 0.8), window);
        }
    }

    if orb.is_some() {
        return;
    }
    // The Master: a quiet ring, and waves leaving it while it thinks or speaks.
    let r = look.master / 2. + 3.;
    let reach = if look.band { 12. } else { 26. };
    let master = theme::text_muted();
    ring(center, r, o, 1.2, master.opacity(0.3), window);
    if master_live {
        for wave in 0..3 {
            let x = (t * 0.45 + wave as f32 / 3.0).rem_euclid(1.0);
            ring(center, r + reach * x, o, 1.5, master.opacity(0.4 * (1.0 - x)), window);
        }
    }
}

impl Render for CrewStage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let still = cx.reduce_motion();
        let now = cx.background_executor().now();
        let moving = self.step(now, still);
        let live = self.live();
        if still {
            self.tick = None;
        } else if moving {
            self.tick = None;
            window.request_animation_frame();
        } else if live {
            self.tick = Some(cx.spawn(async move |this, cx| {
                cx.background_executor().timer(LIVE_FRAME).await;
                this.update(cx, |_, cx| cx.notify()).ok();
            }));
        }
        let started = *self.started.get_or_insert(now);
        let t = if still { 0.0 } else { now.saturating_duration_since(started).as_secs_f32() };

        // Those at work float a little.
        let float = |n: &Node| if n.member.mood.live() && !still { 0.007 * (t * 1.7 + 6.3 * seed(&n.member.who)).sin() } else { 0.0 };
        let dots: Vec<Dot> = self
            .nodes
            .iter()
            .enumerate()
            .map(|(ix, n)| Dot {
                at: (n.x, n.y + float(n)),
                scale: n.scale,
                color: n.color,
                mood: n.member.mood,
                subagents: n.member.subagents,
                burst: n.burst.map(|b| (now.saturating_duration_since(b).as_secs_f32() / BURST_SECS).min(1.0)),
                selected: self.selected.as_ref() == Some(&n.member.who),
                ix,
            })
            .collect();
        let nodes: Vec<_> = self.nodes.iter().map(|n| self.node(n, n.y + float(n), t).into_any_element()).collect();
        let master_live = self.phase.is_some_and(Phase::is_live);
        let orb = self.orb;
        let look = self.look();
        let pose = match self.phase {
            Some(p) => face_pose(p, t / working::cycle(p).as_secs_f32()),
            None => self.pose,
        };
        div()
            .relative()
            .map(|d| match self.band {
                Some(width) => d.flex_none().w(px(width)).h(px(self.shown_h)),
                None => d.size_full(),
            })
            .child(canvas(|_, _, _| {}, move |b, _, window, _| paint_stage(b, &dots, look, orb, master_live, t, window)).absolute().inset_0())
            .when(orb.is_none(), |d| {
                d.child(
                    div()
                        .absolute()
                        .left(relative(0.5))
                        .top(relative(look.center))
                        .ml(px(-look.master / 2.))
                        .mt(px(-look.master / 2.))
                        .size(px(look.master))
                        .rounded_full()
                        .h_flex()
                        .items_center()
                        .justify_center()
                        .bg(theme::white(0.05))
                        .child(avatar::render_at(AVATAR_KIND, pose, AvatarCue::None, look.master * 0.72)),
                )
            })
            .children(nodes)
    }
}

// ---- workspace glue ---------------------------------------------------------------------

impl Workspace {
    /// A click on the stage: show the agent's progress, or start a request about a project.
    pub(crate) fn crew_pick(&mut self, who: Who, window: &mut Window, cx: &mut Context<Self>) {
        if let Who::Project(name) = &who {
            self.master_input.update(cx, |s, cx| {
                s.set_value(tr!("Dans {name}, ", "In {name}, "), window, cx);
                s.focus(window, cx);
            });
            self.master_show_field(window, cx);
        } else {
            self.crew_unfold(who, cx);
        }
        cx.notify();
    }

    fn crew_unfold(&mut self, who: Who, cx: &mut Context<Self>) {
        self.master.crew_open = if self.master.crew_open.as_ref() == Some(&who) { None } else { Some(who) };
        cx.notify();
    }
}

// ---- panel ------------------------------------------------------------------------------

/// "2 au travail", "1 à voir"...; what is zero is left out. True for what needs the user.
fn tally(members: &[Member]) -> Vec<(String, bool)> {
    let count = |f: fn(Mood) -> bool| members.iter().filter(|m| f(m.mood)).count();
    let busy = count(|m| m.live() && m != Mood::Waiting);
    let calls = count(Mood::calls);
    let queued = count(|m| m == Mood::Queued);
    let done = count(|m| m == Mood::Done);
    [
        (calls, t("à voir", "to check"), t("à voir", "to check"), true),
        (busy, t("au travail", "working"), t("au travail", "working"), false),
        (queued, t("en file", "queued"), t("en file", "queued"), false),
        (done, t("terminé", "done"), t("terminés", "done"), false),
    ]
    .into_iter()
    .filter(|(n, ..)| *n > 0)
    .map(|(n, one, many, calls)| (format!("{n} {}", if n == 1 { one } else { many }), calls))
    .collect()
}

fn tally_row(members: &[Member]) -> Div {
    div().h_flex().items_center().gap_3().text_size(px(theme::TEXT_SMALL)).text_color(theme::text_muted()).children(
        tally(members).into_iter().map(|(label, calls)| div().when(calls, |d| d.text_color(ink(theme::amber()))).child(label)),
    )
}

/// Right side of the Master page: the stage, then every agent in a line or two, or the progress
/// of the one picked.
pub fn panel(ws: &Workspace, members: &[Member], width: f32, stage_h: f32, cx: &mut Context<Workspace>) -> impl IntoElement {
    // The list right below says what each one is doing.
    ws.crew_stage.update(cx, |s, _| s.tight = true);
    let picked = members.iter().find(|m| ws.master.crew_open.as_ref() == Some(&m.who));
    let below = match picked {
        Some(m) => {
            let steps = m.pane.and_then(|p| ws.panes.get(p)).map(|p| crew::steps(&p.read(cx).transcript.items)).unwrap_or_default();
            progress(m, &steps, cx).into_any_element()
        }
        None => div()
            .id("crew-list")
            .debug_selector(|| "crew-list".into())
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .v_flex()
            .gap_0p5()
            .px_2()
            .pb_3()
            .children(crew::ranked(members).into_iter().map(|m| row(m, cx).into_any_element()))
            .into_any_element(),
    };
    div()
        .id("crew-panel")
        .debug_selector(|| "crew-panel".into())
        .flex_none()
        .w(px(width))
        .h_full()
        .v_flex()
        .border_l_1()
        .border_color(theme::border())
        .child(
            div()
                .flex_none()
                .h(px(32.))
                .px_4()
                .h_flex()
                .items_center()
                .justify_between()
                .child(div().text_size(px(theme::TEXT_UI)).font_weight(FontWeight::MEDIUM).child(t("Agents", "Agents")))
                .child(tally_row(members)),
        )
        .child(div().flex_none().w_full().h(px(stage_h)).child(ws.crew_stage.clone()))
        .child(below)
}

/// State of an agent as a small sign: a shape of its own, not only a colour.
fn sign(m: &Member) -> Div {
    let color = tone(m.mood);
    let glyph = |name: &str| icon(name).size_3().text_color(color).into_any_element();
    let sign = match m.mood {
        Mood::Starting | Mood::Live(_) | Mood::Checking => ui::dot(theme::text(), 6.)
            .with_animation(
                ElementId::Name(format!("crew-pulse-{:?}", m.who).into()),
                Animation::new(Duration::from_millis(1_600)).repeat().with_max_fps(30.).with_easing(pulsating_between(0.35, 1.0)),
                |el, a| el.opacity(a),
            )
            .into_any_element(),
        Mood::Waiting => ui::dot(color, 6.).into_any_element(),
        Mood::Review => glyph("git-merge"),
        Mood::Done => glyph("check"),
        Mood::Failed => glyph("x"),
        Mood::Stopped => ui::stop_glyph(6., color).into_any_element(),
        Mood::Queued | Mood::Idle => div().size(px(6.)).rounded_full().border_1().border_color(color).into_any_element(),
    };
    div().flex_none().size(px(12.)).h_flex().items_center().justify_center().child(sign)
}

/// What an agent is doing right now, in one line.
fn now_line(m: &Member) -> Div {
    let calls = m.mood.calls();
    div()
        .w_full()
        .min_w_0()
        .h_flex()
        .items_center()
        .gap_1p5()
        .text_size(px(theme::TEXT_SMALL))
        .child(sign(m))
        .child(div().flex_shrink_0().max_w_full().truncate().text_color(if calls { ink(tone(m.mood)) } else { theme::text_muted() }).child(m.label.clone()))
        .when_some(m.detail.clone(), |d, detail| {
            d.child(div().flex_1().min_w_0().truncate().font_family(theme::MONO).text_size(px(theme::TEXT_TINY)).text_color(theme::text_faint()).child(detail))
        })
}

fn timer(m: &Member) -> Option<Div> {
    m.secs.map(|secs| {
        div().flex_none().font_family(theme::MONO).text_size(px(theme::TEXT_TINY)).text_color(theme::text_faint()).child(voice::format_call_timer(secs))
    })
}

/// An agent in the list: who, what it is doing, since when. A click shows its progress.
fn row(m: &Member, cx: &mut Context<Workspace>) -> impl IntoElement {
    let who = m.who.clone();
    let decisions = decisions(m, (theme::primary(), theme::on_primary()), cx);
    let over = matches!(m.mood, Mood::Done | Mood::Stopped | Mood::Idle);
    div()
        .w_full()
        .flex_none()
        .v_flex()
        .child(
            div()
                .id(ElementId::Name(format!("crew-row-{who:?}").into()))
                .debug_selector(|| format!("crew-row-{}", m.pane.map_or("queued".into(), |p| (p + 1).to_string())))
                .w_full()
                .px_2()
                .py_2()
                .rounded(px(theme::RADIUS_CONTROL))
                .h_flex()
                .items_center()
                .gap_2p5()
                .cursor_pointer()
                .hover(|d| d.bg(theme::bg_hover()))
                .active(|d| d.bg(theme::bg_selected()))
                .on_click(cx.listener(move |this, _, _, cx| this.crew_unfold(who.clone(), cx)))
                .child(face(m, 28.))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .v_flex()
                        .gap_0p5()
                        .child(
                            div()
                                .h_flex()
                                .items_center()
                                .gap_1p5()
                                .when_some(m.pane, |d, pane| d.child(agent_number(pane)))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .text_size(px(theme::TEXT_UI))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(if over { theme::text_muted() } else { theme::text() })
                                        .child(m.title.clone()),
                                )
                                .children(timer(m)),
                        )
                        .child(now_line(m)),
                ),
        )
        // Lined up with the text above.
        .when(!decisions.is_empty(), |d| d.child(div().pl(px(46.)).pb_2().h_flex().gap_1().children(decisions)))
}

/// Everything about one agent, in place of the list: where it stands, what it changed, and its
/// latest steps.
fn progress(m: &Member, steps: &[Step], cx: &mut Context<Workspace>) -> impl IntoElement {
    let who = m.who.clone();
    let heading = div()
        .v_flex()
        .gap_1()
        .child(
            div()
                .h_flex()
                .items_center()
                .gap_1p5()
                .when_some(m.pane, |d, pane| d.child(agent_number(pane)))
                .child(div().flex_1().min_w_0().truncate().text_size(px(theme::TEXT_CHAT)).font_weight(FontWeight::MEDIUM).child(m.title.clone()))
                .children(timer(m)),
        )
        .child(
            div()
                .h_flex()
                .items_center()
                .gap_1p5()
                .text_size(px(theme::TEXT_SMALL))
                .text_color(theme::text_muted())
                .child(ui::agent_logo(m.agent, 11.))
                .child(div().min_w_0().truncate().child(m.place.clone())),
        );
    let timeline = steps.iter().map(|s| {
        let color = if s.failed { ink(theme::red()) } else if s.running { theme::text() } else { theme::text_muted() };
        div()
            .w_full()
            .min_h(px(24.))
            .h_flex()
            .items_center()
            .gap_2()
            .text_size(px(theme::TEXT_SMALL))
            .text_color(color)
            .child(icon(s.icon).size_3p5().flex_none().text_color(if s.failed || s.running { color } else { theme::text_faint() }))
            .child(div().flex_1().min_w_0().truncate().child(s.text.clone()))
            .when_some(s.delta, |d, (added, removed)| d.child(lines(added, removed)))
    });
    div()
        .debug_selector(|| "crew-progress".into())
        .flex_1()
        .min_h_0()
        .v_flex()
        .child(
            div().flex_none().px_2().pb_1().h_flex().child(
                div()
                    .id("crew-back")
                    .debug_selector(|| "crew-back".into())
                    .h(px(28.))
                    .pl_1()
                    .pr_2()
                    .rounded(px(theme::RADIUS_CONTROL))
                    .h_flex()
                    .items_center()
                    .gap_1()
                    .cursor_pointer()
                    .text_size(px(theme::TEXT_SMALL))
                    .text_color(theme::text_muted())
                    .hover(|d| d.bg(theme::bg_hover()).text_color(theme::text()))
                    .active(|d| d.bg(theme::bg_selected()))
                    .on_click(cx.listener(move |this, _, _, cx| this.crew_unfold(who.clone(), cx)))
                    .child(icon("chevron-left").size_3p5())
                    .child(t("Tous les agents", "All agents")),
            ),
        )
        .child(
            div()
                .id(ElementId::Name(format!("crew-progress-{:?}", m.who).into()))
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .px_4()
                .pb_3()
                .v_flex()
                .gap_3()
                .child(heading)
                .child(now_line(m))
                .when_some(m.track, |d, (labels, done)| {
                    let color = if matches!(m.mood, Mood::Failed | Mood::Done) { tone(m.mood) } else { theme::text_muted() };
                    d.child(track(labels, done, color))
                })
                .when_some(m.result.clone(), |d, text| {
                    d.child(div().text_size(px(theme::TEXT_SMALL)).line_height(relative(1.5)).text_color(theme::text()).child(crate::session::one_line(&text, 400)))
                })
                .children(figures(m))
                .child(match steps.is_empty() {
                    true => div().text_size(px(theme::TEXT_SMALL)).text_color(theme::text_muted()).child(t("Ses étapes s'afficheront ici dès qu'il aura commencé.", "Its steps will show here once it starts.")),
                    false => div().w_full().v_flex().pt_2().border_t_1().border_color(theme::border_faint()).children(timeline),
                }),
        )
        .child(
            div()
                .flex_none()
                .px_2()
                .py_2()
                .border_t_1()
                .border_color(theme::border_faint())
                .child(actions(m, (theme::primary(), theme::on_primary()), cx)),
        )
}

/// The agent's latest steps, one coloured tick each: what it spent its time on, at a glance.
pub fn ribbon(steps: &[Phase]) -> Div {
    let n = steps.len();
    div().w_full().h(px(12.)).flex_none().overflow_hidden().h_flex().items_center().gap(px(2.)).children(steps.iter().enumerate().map(|(i, p)| {
        // Older steps fade; edits stand taller than the rest.
        let age = (i + 1) as f32 / n as f32;
        let h = match p {
            Phase::Coding => 12.,
            Phase::Running => 9.,
            _ => 6.,
        };
        div().flex_none().w(px(4.)).h(px(h)).rounded(px(1.5)).bg(working::phase_color(*p).opacity(0.35 + 0.65 * age))
    }))
}

/// Stages of a job, from launched to delivered; `color` for those behind it.
fn track(labels: &[&'static str], done: usize, color: Hsla) -> Div {
    div().w_full().h_flex().gap(px(4.)).children(labels.iter().enumerate().map(|(i, label)| {
        let (past, current) = (i < done, i == done && done > 0);
        div()
            .flex_1()
            .min_w_0()
            .v_flex()
            .gap_1()
            .child(div().h(px(3.)).w_full().rounded_full().bg(if past {
                color
            } else if current {
                color.opacity(0.38)
            } else {
                theme::white(0.1)
            }))
            .child(
                div()
                    .truncate()
                    .text_size(px(theme::TEXT_TINY))
                    .text_color(if past || current { theme::text_muted() } else { theme::text_faint() })
                    .child(*label),
            )
    }))
}

fn plural(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n > 1 { many } else { one })
}

/// Lines added and removed.
fn lines(added: u32, removed: u32) -> Div {
    let quiet = |color| ink(mix(color, theme::text_muted(), 0.4));
    div()
        .flex_none()
        .h_flex()
        .gap_1p5()
        .font_family(theme::MONO)
        .text_size(px(theme::TEXT_TINY))
        .child(div().text_color(quiet(theme::green())).child(format!("+{added}")))
        .child(div().text_color(quiet(theme::diff_del())).child(format!("−{removed}")))
}

/// Numbers of the work done: files, lines, commands, helpers.
fn figures(m: &Member) -> Option<Div> {
    let w = &m.work;
    let mut parts: Vec<Div> = Vec::new();
    if w.files > 0 {
        parts.push(div().child(plural(w.files, t("fichier", "file"), t("fichiers", "files"))));
    }
    if w.added + w.removed > 0 {
        parts.push(lines(w.added, w.removed));
    }
    if w.commands > 0 {
        parts.push(div().child(plural(w.commands, t("commande", "command"), t("commandes", "commands"))));
    }
    if m.subagents > 0 {
        parts.push(div().child(plural(m.subagents, t("sous-agent", "subagent"), t("sous-agents", "subagents"))));
    }
    (!parts.is_empty()).then(|| {
        div().h_flex().flex_wrap().items_center().gap_3().text_size(px(theme::TEXT_SMALL)).text_color(theme::text_muted()).children(parts)
    })
}

fn action(id: &'static str, label: &'static str) -> Stateful<Div> {
    ui::ghost_button(id, label).px_2()
}

/// `(fill, text)` of the main button.
type Accent = (Hsla, Hsla);

fn solid(id: &'static str, label: &'static str, (fill, text): Accent) -> Stateful<Div> {
    div()
        .id(id)
        .h(px(28.))
        .px_3()
        .flex_none()
        .rounded(px(theme::RADIUS_CONTROL))
        .h_flex()
        .items_center()
        .cursor_pointer()
        .bg(fill)
        .text_color(text)
        .text_size(px(theme::TEXT_SMALL))
        .font_weight(FontWeight::MEDIUM)
        .hover(|d| d.opacity(0.88))
        .child(label)
}

/// The cat of a member with the face of what it does, still: the stage is where things move.
fn face(m: &Member, size: f32) -> AnyElement {
    let rest = AvatarPose { left_open: 0.0, right_open: 0.0, tilt_deg: 6.0, ..AvatarPose::default() };
    let pose = m.mood.phase().map(|p| face_pose(p, 0.0)).unwrap_or(rest);
    div().flex_none().size(px(size)).child(avatar::render_at(m.cat, pose, AvatarCue::None, size)).into_any_element()
}

/// The cat of a member with the face of what it does, in a tile of the same colour.
fn portrait(m: &Member, size: f32) -> AnyElement {
    let color = m.mood.color();
    let (cat, phase) = (m.cat, m.mood.phase());
    let tile = div().flex_none().size(px(size)).rounded(px(size * 0.28)).bg(color.opacity(0.16)).h_flex().items_center().justify_center();
    let rest = AvatarPose { left_open: 0.0, right_open: 0.0, tilt_deg: 6.0, ..AvatarPose::default() };
    let face = move |el: Div, pose: AvatarPose| el.child(avatar::render_at(cat, pose, AvatarCue::None, size * 0.78));
    match phase.filter(|_| m.mood.live()) {
        Some(p) => tile
            .with_animation("crew-face", Animation::new(working::cycle(p)).repeat().with_max_fps(30.), move |el, t| face(el, face_pose(p, t)))
            .into_any_element(),
        None => face(tile, phase.map(|p| face_pose(p, 0.0)).unwrap_or(rest)).into_any_element(),
    }
}

/// Card of an agent under the voice, during a call.
pub fn card(m: &Member, cx: &mut Context<Workspace>) -> impl IntoElement {
    let color = m.mood.color();
    let who = m.who.clone();
    let base = div().w_full().v_flex().gap_2().p_3().rounded(px(theme::RADIUS_CARD)).border_1();
    let head = div()
        .w_full()
        .h_flex()
        .items_center()
        .gap_2p5()
        .child(portrait(m, 36.))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .v_flex()
                .child(
                    div()
                        .h_flex()
                        .items_center()
                        .gap_1p5()
                        .when_some(m.pane, |d, pane| d.child(agent_number(pane)))
                        .child(div().min_w_0().truncate().text_size(px(theme::TEXT_UI)).font_weight(FontWeight::MEDIUM).child(m.title.clone())),
                )
                .child(
                    div()
                        .h_flex()
                        .items_center()
                        .gap_1p5()
                        .text_size(px(theme::TEXT_TINY))
                        .text_color(theme::text_muted())
                        .child(ui::agent_logo(m.agent, 11.))
                        .child(div().min_w_0().truncate().child(m.place.clone())),
                ),
        )
        .when_some(m.secs, |d, secs| {
            d.child(
                div()
                    .flex_none()
                    .self_start()
                    .font_family(theme::MONO)
                    .text_size(px(theme::TEXT_TINY))
                    .text_color(theme::text_muted())
                    .child(voice::format_call_timer(secs)),
            )
        });
    let label = m.label.clone();
    let status = div()
        .w_full()
        .h_flex()
        .items_center()
        .gap_2()
        .text_size(px(theme::TEXT_SMALL))
        .child(
            div()
                .min_w_0()
                .truncate()
                .text_color(ink(mix(color, theme::text_muted(), 0.15)))
                .child(label.clone())
                // The change of step is noticed.
                .with_animation(
                    ElementId::Name(format!("crew-label-{label}").into()),
                    Animation::new(Duration::from_millis(240)).with_easing(ease_in_out),
                    |el, a| el.opacity(0.3 + 0.7 * a),
                ),
        )
        .when_some(m.mood.phase().filter(|_| m.mood.live()), |d, p| d.child(div().flex_none().child(working::motif(p))))
        .when_some(m.detail.clone(), |d, detail| {
            d.child(
                div().flex_1().min_w_0().truncate().font_family(theme::MONO).text_size(px(theme::TEXT_TINY)).text_color(theme::text_muted()).child(detail),
            )
        });
    let clickable = members_fold(who.clone(), cx);
    tinted(base, color)
        .id(ElementId::Name(format!("crew-card-{who:?}").into()))
        .flex_none()
        .child(clickable.child(head).child(status).when(!m.work.ribbon.is_empty(), |d| d.child(ribbon(&m.work.ribbon))))
        .child(
            div()
                .w_full()
                .v_flex()
                .gap_2p5()
                .overflow_hidden()
                .children(figures(m))
                .when_some(m.result.clone(), |d, text| {
                    d.child(
                        div()
                            .text_size(px(theme::TEXT_SMALL))
                            .line_height(relative(1.5))
                            .text_color(theme::text())
                            .child(crate::session::one_line(&text, 240)),
                    )
                })
                .when_some(m.track, |d, (labels, done)| {
                    let color = match m.mood {
                        Mood::Failed | Mood::Stopped => color,
                        Mood::Done => theme::green(),
                        _ => gold(),
                    };
                    d.child(track(labels, done, color))
                })
                .child(actions(m, (gold(), on_gold()), cx))
                .with_animation("crew-more", Animation::new(Duration::from_millis(280)).with_easing(ease_out_quint()), |el, a| {
                    el.opacity(a).max_h(px(260. * a))
                }),
        )
}

/// Top of a card: a click puts it away.
fn members_fold(who: Who, cx: &mut Context<Workspace>) -> Stateful<Div> {
    div()
        .id("crew-fold")
        .w_full()
        .v_flex()
        .gap_2()
        .cursor_pointer()
        .on_click(cx.listener(move |this, _, _, cx| this.crew_unfold(who.clone(), cx)))
}

fn job_of(m: &Member) -> Option<crate::master_jobs::JobId> {
    match m.who {
        Who::Job(id) => Some(id),
        _ => None,
    }
}

/// What only the user can decide about an agent: allow or refuse, merge or check again.
fn decisions(m: &Member, accent: Accent, cx: &mut Context<Workspace>) -> Vec<Stateful<Div>> {
    let Some(pane) = m.pane else { return Vec::new() };
    let mut out = Vec::new();
    // A question takes an answer, not a yes.
    if m.mood == Mood::Waiting && m.detail.as_deref() != Some(crate::ask::QUESTION) {
        out.push(solid("crew-allow", t("Autoriser", "Allow"), accent).on_click(cx.listener(move |this, _, _, cx| this.decide_approval(pane, true, cx))));
        out.push(action("crew-deny", t("Refuser", "Deny")).on_click(cx.listener(move |this, _, _, cx| this.decide_approval(pane, false, cx))));
    }
    if let (Some(id), Some(label)) = (job_of(m), m.merge) {
        out.push(solid("crew-merge", label, accent).on_click(cx.listener(move |this, _, window, cx| this.master_merge_job(id, window, cx))));
    }
    out
}

fn actions(m: &Member, accent: Accent, cx: &mut Context<Workspace>) -> Div {
    let working = m.mood.live() || m.mood == Mood::Queued;
    let mut row = div().w_full().h_flex().flex_wrap().items_center().gap_1().children(decisions(m, accent, cx));
    if let Some(pane) = m.pane {
        row = row
            .child(action("crew-open", t("Ouvrir", "Open")).on_click(cx.listener(move |this, _, window, cx| {
                this.master_open = false;
                this.jump_to_pane(pane, window, cx);
            })))
            .child(action("crew-write", t("Écrire", "Write")).on_click(cx.listener(move |this, _, window, cx| this.master_answer(pane, window, cx))));
    }
    if let Some(id) = job_of(m).filter(|_| working) {
        row = row.child(
            action("crew-stop", t("Arrêter", "Stop"))
                .debug_selector(|| "crew-stop".into())
                .on_click(cx.listener(move |this, _, window, cx| this.master_stop_job(id, window, cx))),
        );
    }
    row
}

// ---- narrow windows ---------------------------------------------------------------------

/// The crew in one line, above the thread, when there is no room for the panel.
pub fn strip(members: &[Member], cx: &mut Context<Workspace>) -> impl IntoElement {
    let chips = crew::ranked(members).into_iter().map(|m| {
        let color = m.mood.color();
        let pane = m.pane;
        div()
            .id(ElementId::Name(format!("crew-chip-{:?}", m.who).into()))
            .flex_none()
            .h(px(40.))
            .max_w(px(220.))
            .pl(px(5.))
            .pr_3()
            .rounded(px(theme::RADIUS_CARD))
            .border_1()
            .border_color(color.opacity(0.35))
            .bg(color.opacity(0.08))
            .h_flex()
            .items_center()
            .gap_2()
            .when_some(pane, |d, pane| {
                d.cursor_pointer().hover(move |d| d.bg(color.opacity(0.16))).on_click(cx.listener(move |this, _, window, cx| {
                    this.master_open = false;
                    this.jump_to_pane(pane, window, cx);
                }))
            })
            .child(portrait(m, 28.))
            .child(
                div()
                    .min_w_0()
                    .v_flex()
                    .child(div().truncate().text_size(px(theme::TEXT_SMALL)).child(m.title.clone()))
                    .child(div().truncate().text_size(px(theme::TEXT_TINY)).text_color(ink(mix(color, theme::text_muted(), 0.15))).child(m.mood.short())),
            )
            .into_any_element()
    });
    div()
        .id("crew-strip")
        .debug_selector(|| "crew-strip".into())
        .flex_none()
        .w_full()
        .overflow_x_scroll()
        .h_flex()
        .gap_2()
        .px_4()
        .py_2()
        .border_b_1()
        .border_color(theme::border())
        .children(chips)
}

#[cfg(test)]
mod tests {
    use super::{along, band_seat, band_slot, link, seat, tally, visible, CrewStage, BAND_H};
    use crate::crew::{Member, Mood, Who, Work};
    use gpui_kit::WeakEntity;
    use std::time::{Duration, Instant};

    fn member(i: usize, mood: Mood) -> Member {
        Member {
            who: Who::Pane(i),
            pane: Some(i),
            cat: crate::avatar::AvatarKind::Mars,
            agent: agentdeck_core::AgentKind::Claude,
            title: format!("Agent {i}"),
            place: String::new(),
            mood,
            label: String::new(),
            detail: None,
            result: None,
            secs: None,
            subagents: 0,
            work: Work::default(),
            track: None,
            merge: None,
        }
    }

    #[test]
    fn seats_stay_on_stage_and_apart() {
        for (n, place) in (1..=crate::crew::STAGE_MAX).flat_map(|n| [(n, seat as fn(usize, usize) -> (f32, f32)), (n, super::side_seat)]) {
            let seats: Vec<_> = (0..n).map(|i| place(i, n)).collect();
            for (i, a) in seats.iter().enumerate() {
                assert!((0.12..=0.88).contains(&a.0) && (0.1..=0.85).contains(&a.1), "{n}: {a:?}");
                for b in &seats[i + 1..] {
                    assert!((a.0 - b.0).hypot(a.1 - b.1) > 0.2, "{n}: {a:?} {b:?}");
                }
            }
        }
    }

    #[test]
    fn the_band_holds_everyone_in_one_line() {
        for width in [430., 712.] {
            for n in 1..=crate::crew::STAGE_MAX {
                let slot = band_slot(n, width);
                assert!(slot > super::BAND_DISC, "{n} in {width}: {slot}");
                let mut xs: Vec<_> = (0..n).map(|i| band_seat(i, n, width).0 * width).collect();
                xs.sort_by(f32::total_cmp);
                assert!(xs[0] >= slot / 2. - 0.1 && xs[n - 1] <= width - slot / 2. + 0.1, "{n} in {width}: {xs:?}");
                assert!(xs.windows(2).all(|w| w[1] - w[0] >= slot - 0.1), "{n} in {width}: {xs:?}");
            }
        }
    }

    #[test]
    fn a_link_passes_behind_a_disc() {
        let line: Vec<_> = (0..=10).map(|x| (x as f32, 0.)).collect();
        let parts = visible(&line, |p| (4.0..=6.0).contains(&p.0));
        assert_eq!(parts, [line[..4].to_vec(), line[7..].to_vec()]);
    }

    /// The first message turns the full stage into the band, step by step.
    #[test]
    fn the_stage_shrinks_into_the_band() {
        let mut stage = CrewStage::new(WeakEntity::new_invalid());
        let mut now = Instant::now();
        let mut frame = |stage: &mut CrewStage, band: Option<f32>, height: f32| {
            stage.around(None, false);
            stage.alone(band, height);
            stage.sync(vec![member(0, Mood::Idle)], None, crate::avatar::AvatarPose::default(), None, now);
            now += Duration::from_millis(16);
            stage.step(now, false)
        };
        while frame(&mut stage, None, 360.) {}
        assert!(frame(&mut stage, Some(700.), BAND_H));
        assert!(stage.shown_h > BAND_H && stage.shown_h < 360.);
        let mut frames = 0;
        while frame(&mut stage, Some(700.), BAND_H) {
            frames += 1;
            assert!(frames < 200, "never settles");
        }
        assert_eq!((stage.shown_h, stage.low), (BAND_H, 1.0));
        assert_eq!((stage.nodes[0].x, stage.nodes[0].y), band_seat(0, 1, 700.));
        // Opened on a conversation: the band is there at once.
        stage.reset();
        frame(&mut stage, Some(700.), BAND_H);
        assert_eq!(stage.shown_h, BAND_H);
    }

    #[test]
    fn a_link_stops_at_both_discs() {
        let line = link((0., 0.), (200., 0.), 50., 30., 0.14);
        assert!(line.first().unwrap().0 > 45. && line.last().unwrap().0 < 172.);
        assert_eq!(along(&line, 0.0), line.first().copied());
        assert_eq!(along(&line, 1.0), line.last().copied());
        assert_eq!(along(&[], 0.5), None);
        // Discs on top of each other while an agent walks in: nothing to draw.
        assert!(link((0., 0.), (10., 0.), 50., 30., 0.14).is_empty());
    }

    #[test]
    fn the_stage_settles_then_rests() {
        let mut stage = CrewStage::new(WeakEntity::new_invalid());
        let mut now = Instant::now();
        let pose = crate::avatar::AvatarPose::default();
        let mut settle = |stage: &mut CrewStage, members: Vec<Member>| {
            for frame in 0..600 {
                stage.sync(members.clone(), None, pose, None, now);
                if !stage.step(now, false) {
                    return frame;
                }
                now += Duration::from_millis(16);
            }
            panic!("never settles");
        };
        let frames = settle(&mut stage, vec![member(0, Mood::Idle), member(1, Mood::Live(crate::activity::Phase::Coding))]);
        assert!(frames > 5, "they walk in");
        assert!(stage.live());
        // One ends (a burst), the other leaves.
        settle(&mut stage, vec![member(1, Mood::Done)]);
        assert_eq!(stage.nodes.len(), 1);
        assert!(!stage.live());
        assert_eq!((stage.nodes[0].x, stage.nodes[0].y), seat(0, 1));
    }

    #[test]
    fn the_tally_leaves_out_what_is_zero() {
        let labels = |m: &[Member]| tally(m).into_iter().map(|t| t.0).collect::<Vec<_>>();
        assert!(labels(&[member(0, Mood::Idle)]).is_empty());
        let all = [member(0, Mood::Waiting), member(1, Mood::Starting), member(2, Mood::Done), member(3, Mood::Done)];
        assert_eq!(labels(&all), ["1 à voir", "1 au travail", "2 terminés"]);
    }
}
