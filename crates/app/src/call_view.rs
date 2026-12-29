//! The page of a voice call. In the middle a liquid orb holds the Master's cat: its colours tell
//! the state of the call, its rays and waves are the real sound levels. The agents sit on both
//! sides, tied to it by light; captions follow the voice word by word.
//!
//! What moves lives in `CallMeter`, an entity of its own. The call itself is in `master_call`.

use crate::i18n::t;
use std::f32::consts::PI;
use std::ops::Range;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui_kit::component::input::Textarea;
use gpui_kit::component::StyledExt as _;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::activity::Phase;
use crate::audio_dsp::{self, LevelRing};
use crate::avatar::{self, AvatarCue, AvatarPose};
use crate::call::{CallPhase, CallSession, Speaker, Turn};
use crate::call_audio::CallLevels;
use crate::crew::{self, Member, Mood};
use crate::crew_view::{self, gold, ink, mix, ring, CrewStage, Pt, CENTER_Y};
use crate::master_panel::{self, FeedItem, AVATAR_KIND};
use crate::theme;
use crate::ui::{self, icon};
use crate::voice;
use crate::working::face_pose;
use crate::workspace::Workspace;

/// The meter takes one level this often.
const METER_STEP: Duration = Duration::from_millis(25);
/// Under reduced motion the meter only refreshes this often.
const CALM_REFRESH: Duration = Duration::from_millis(250);
/// How fast colours and sizes reach their target (time constant).
const EASE_SECS: f32 = 0.22;
/// Rays around the orb, on each side of the vertical axis.
const RAYS: usize = 40;
const CAPTION_H: f32 = 118.;
/// Longest piece of a spoken text shown at once.
const CAPTION_CHARS: usize = 112;
const DOCK_H: f32 = 132.;
const DRAWER_W: f32 = 340.;
/// Below this the agents do not fit around the orb: they become a row of chips.
const SIDES_MIN_W: f32 = 560.;

// ---- state ------------------------------------------------------------------------------

/// What the call is doing, as the user sees it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CallMood {
    Connecting,
    Listening,
    Muted,
    /// The microphone is open and gives nothing.
    NoSound,
    Thinking,
    Speaking,
    Ended,
}

impl CallMood {
    pub fn label(self) -> &'static str {
        match self {
            CallMood::Connecting => t("Connexion…", "Connecting…"),
            CallMood::Listening => t("À l'écoute", "Listening"),
            CallMood::Muted => t("Micro coupé", "Mic muted"),
            CallMood::NoSound => t("Micro sans son", "Mic is silent"),
            CallMood::Thinking => t("Réfléchit", "Thinking"),
            CallMood::Speaking => t("Parle", "Speaking"),
            CallMood::Ended => t("Appel terminé", "Call ended"),
        }
    }

    /// Three colours that flow into each other in the orb; the first one names the state.
    pub fn palette(self) -> [Hsla; 3] {
        // Brighter than the gold of the texts: it fills large shapes.
        let gold: Hsla = rgb(0xF2BE4B).into();
        let pink: Hsla = rgb(if theme::is_dark() { 0xF472B6 } else { 0xD9468F }).into();
        match self {
            CallMood::Listening => [theme::cyan(), theme::blue(), theme::green()],
            CallMood::Thinking => [theme::violet(), pink, theme::blue()],
            CallMood::Speaking => [gold, theme::claude_orange(), pink],
            CallMood::Muted | CallMood::NoSound => [theme::red(), theme::text_faint(), theme::text_faint()],
            CallMood::Connecting => [gold, theme::violet(), theme::cyan()],
            CallMood::Ended => [theme::text_faint(), theme::text_faint(), theme::text_muted()],
        }
    }

    /// For texts and small marks.
    pub fn color(self) -> Hsla {
        if matches!(self, CallMood::Speaking | CallMood::Connecting) { gold() } else { self.palette()[0] }
    }

    /// What can be done now, in a few words. Nothing while the Master speaks: a button is there.
    fn hint(self) -> Option<&'static str> {
        match self {
            CallMood::Listening => Some(t("Parle normalement, il répond quand tu t'arrêtes", "Talk normally, it answers when you stop")),
            CallMood::Thinking => Some(t("Reprends la parole pour compléter ta demande", "Speak again to add to your request")),
            CallMood::Muted => Some(t("Réactive le micro pour lui parler", "Unmute your mic to talk")),
            CallMood::NoSound => Some(t("Écris-lui depuis la transcription", "Type from the transcript")),
            CallMood::Connecting | CallMood::Speaking | CallMood::Ended => None,
        }
    }
}

pub fn call_mood(ws: &Workspace) -> CallMood {
    let m = &ws.master;
    let muted = m.call.as_ref().is_some_and(|c| c.muted);
    match m.call_phase() {
        Some(CallPhase::Thinking) => CallMood::Thinking,
        // Between two sentences of a reply that is still being written.
        Some(CallPhase::Speaking) if !ws.master_is_speaking() => CallMood::Thinking,
        Some(CallPhase::Speaking) => CallMood::Speaking,
        Some(CallPhase::Listening) if muted => CallMood::Muted,
        Some(CallPhase::Listening) if m.cv.mic_dead => CallMood::NoSound,
        Some(CallPhase::Listening) => CallMood::Listening,
        Some(CallPhase::Ended) => CallMood::Ended,
        _ => CallMood::Connecting,
    }
}

// ---- captions ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
pub enum Caption {
    /// Nothing said yet.
    Hint(&'static str),
    /// The user's words as they are recognized.
    Heard(String),
    /// The Master's voice: when it started and how long it lasts.
    Said { text: String, since: Instant, secs: f32 },
    /// The last line of the call.
    Last { text: String, who: Speaker },
}

/// The end of a text that keeps growing, cut on a word.
fn tail(text: &str, max: usize) -> String {
    let skip = text.chars().count().saturating_sub(max);
    if skip == 0 {
        return text.to_string();
    }
    let cut: String = text.chars().skip(skip).collect();
    format!("…{}", cut.split_once(' ').map(|(_, rest)| rest).unwrap_or(&cut))
}

/// The word being said after `part` (0..1) of the voice, as a byte range.
fn word_at(text: &str, part: f32) -> Range<usize> {
    let total = text.chars().count();
    let at = ((total as f32 * part.clamp(0.0, 1.0)) as usize).min(total.saturating_sub(1));
    let byte = text.char_indices().nth(at).map(|(i, _)| i).unwrap_or(0);
    let start = text[..byte].rfind(char::is_whitespace).map(|i| i + text[i..].chars().next().map_or(1, char::len_utf8)).unwrap_or(0);
    let end = text[byte..].find(char::is_whitespace).map(|i| byte + i).unwrap_or(text.len());
    start..end.max(start)
}

/// A long text is shown piece by piece: the piece of at most `max` characters holding byte `at`.
fn piece_at(text: &str, at: usize, max: usize) -> Range<usize> {
    let mut start = 0;
    let mut len = 0;
    let mut end = 0;
    for word in text.split_inclusive(char::is_whitespace) {
        let n = word.chars().count();
        if len > 0 && len + n > max {
            if at < end {
                break;
            }
            start = end;
            len = 0;
        }
        len += n;
        end += word.len();
    }
    start..end
}

/// What to write under the orb, and the request being answered above it.
fn caption(ws: &Workspace) -> (Caption, Option<String>) {
    let m = &ws.master;
    let Some(call) = m.call.as_ref() else { return (Caption::Hint(""), None) };
    if call.phase == CallPhase::Listening && !call.partial.is_empty() {
        return (Caption::Heard(tail(&call.partial, CAPTION_CHARS)), None);
    }
    let asked = || call.transcript.iter().rev().find(|t| t.who == Speaker::User).map(|t| crate::session::one_line(&t.text, 90));
    if let Some(play) = m.cv.playing.as_ref() {
        return (Caption::Said { text: play.wav.text.trim().to_string(), since: play.since, secs: play.wav.secs as f32 }, asked());
    }
    match call.transcript.last() {
        Some(t) => (Caption::Last { text: tail(&t.text, 220), who: t.who }, (t.who == Speaker::Master).then(asked).flatten()),
        // Nothing is heard yet: do not invite to talk.
        None if matches!(call.phase, CallPhase::Idle | CallPhase::Ringing) => (Caption::Hint(t("Un instant…", "One moment…")), None),
        None => (Caption::Hint(t("Dis-lui ce que tu veux faire.", "Tell it what you want to do.")), None),
    }
}

// ---- orb --------------------------------------------------------------------------------

/// What the page tells the meter at each of its renders.
pub struct Scene {
    pub mood: CallMood,
    pub caption: Caption,
    pub asked: Option<String>,
    /// Radius of the orb.
    pub orb: f32,
    pub crew: Entity<CrewStage>,
}

/// The live part of the call page, driven by the real sound levels.
pub struct CallMeter {
    /// Start of the call while one is up.
    started: Option<Instant>,
    levels: Option<Arc<CallLevels>>,
    ring: LevelRing,
    last_push: Instant,
    calm_tick: Option<Task<()>>,
    scene: Option<Scene>,
    look: Look,
    last_frame: Option<Instant>,
}

/// Everything that slides from one state to the next.
#[derive(Clone, Copy)]
struct Look {
    palette: [Hsla; 3],
    /// Size of the orb: grows when the call starts, shrinks when it ends.
    presence: f32,
    /// Light turning around the orb: the Master thinks, or the line is opening.
    swirl: f32,
    /// Way of the waves: 1 leaves the orb, -1 comes to it.
    flow: f32,
    /// How much of its shape the orb keeps moving.
    life: f32,
}

impl Look {
    fn target(mood: CallMood) -> Self {
        let (presence, swirl, flow, life) = match mood {
            CallMood::Connecting => (0.86, 0.6, 0.0, 0.6),
            CallMood::Listening => (1.0, 0.0, -1.0, 0.75),
            CallMood::Thinking => (0.94, 1.0, 0.0, 1.0),
            CallMood::Speaking => (1.0, 0.0, 1.0, 1.0),
            CallMood::Muted | CallMood::NoSound => (0.86, 0.0, 0.0, 0.2),
            CallMood::Ended => (0.55, 0.0, 0.0, 0.1),
        };
        Self { palette: mood.palette(), presence, swirl, flow, life }
    }

    fn approach(&mut self, to: Self, k: f32) {
        for (c, t) in self.palette.iter_mut().zip(to.palette) {
            *c = mix(*c, t, k);
        }
        for (v, t) in [
            (&mut self.presence, to.presence),
            (&mut self.swirl, to.swirl),
            (&mut self.flow, to.flow),
            (&mut self.life, to.life),
        ] {
            *v += (t - *v) * k;
        }
    }
}

impl CallMeter {
    pub fn new() -> Self {
        Self {
            started: None,
            levels: None,
            ring: LevelRing::new(),
            last_push: Instant::now(),
            calm_tick: None,
            scene: None,
            look: Look { presence: 0.0, ..Look::target(CallMood::Connecting) },
            last_frame: None,
        }
    }

    /// `started` is `None` once the call is over: the animation stops.
    pub fn set(&mut self, started: Option<Instant>, levels: Option<Arc<CallLevels>>, cx: &mut Context<Self>) {
        if started.is_none() {
            *self = Self::new();
        } else if self.started.is_none() {
            self.last_push = Instant::now();
        }
        // The clock of the call starts again once connected: not the movement.
        self.started = started.map(|s| self.started.unwrap_or(s));
        self.levels = levels;
        cx.notify();
    }

    /// Called while the page renders, so it must not notify.
    pub fn show(&mut self, scene: Scene) {
        self.scene = Some(scene);
    }

    /// Level to show and whether it is the Master's voice (else the user's mic).
    fn current(&self) -> (f32, bool) {
        let Some(levels) = self.levels.as_ref() else { return (0.0, false) };
        let (out, mic) = (levels.out(), levels.mic());
        match levels.phase() {
            CallPhase::Ringing | CallPhase::Speaking => (out, true),
            CallPhase::Listening if out > 0.02 => (out, true),
            CallPhase::Listening if !levels.muted() => (mic, false),
            _ => (0.0, false),
        }
    }

    fn face(mood: CallMood, level: f32, secs: f32) -> AvatarPose {
        match mood {
            CallMood::Thinking | CallMood::Connecting => face_pose(Phase::Thinking, secs / 2.4),
            CallMood::Speaking => {
                let pose = face_pose(Phase::Writing, secs / 3.2);
                AvatarPose { pitch: pose.pitch - 0.16 * level, ..pose }
            }
            // Not hearing anything: it dozes.
            CallMood::Muted | CallMood::NoSound | CallMood::Ended => {
                AvatarPose { left_open: 0.0, right_open: 0.0, tilt_deg: 6.0, ..AvatarPose::default() }
            }
            // Faces the user, nods with the voice.
            CallMood::Listening => {
                let pose = face_pose(Phase::Waiting, secs / 4.0);
                AvatarPose { pitch: pose.pitch + 0.12 * level, ..pose }
            }
        }
    }
}

impl Default for CallMeter {
    fn default() -> Self {
        Self::new()
    }
}

/// Outline of a drop of radius `r` that never stops changing shape.
fn blob(c: Pt, r: f32, wobble: f32, t: f32, seed: f32) -> Vec<Pt> {
    const STEPS: usize = 72;
    (0..STEPS)
        .map(|i| {
            let a = 2.0 * PI * i as f32 / STEPS as f32;
            let w = 0.5 * (2.0 * a + 0.9 * t + seed).sin() + 0.3 * (3.0 * a - 1.3 * t + 2.1 * seed).sin() + 0.2 * (5.0 * a + 1.7 * t + 3.7 * seed).sin();
            let r = r * (1.0 + wobble * w);
            (c.0 + r * a.cos(), c.1 + r * a.sin())
        })
        .collect()
}

/// Length (0..1) of the ray at `i` of `RAYS` from the bottom of the orb: the voice enters or
/// leaves there and climbs both sides.
fn ray(bars: &[f32], i: usize) -> f32 {
    let last = bars.len().saturating_sub(1);
    let x = i as f32 / (RAYS - 1) as f32;
    let at = ((1.0 - x) * last as f32).round() as usize;
    bars.get(at).copied().unwrap_or(0.0) * (1.0 - 0.45 * x)
}

fn paint_orb(bounds: Bounds<Pixels>, look: Look, bars: &[f32], level: f32, r: f32, t: f32, window: &mut Window) {
    let o = bounds.origin;
    let c = (f32::from(bounds.size.width) * 0.5, f32::from(bounds.size.height) * CENTER_Y);
    let at = |p: Pt| point(o.x + px(p.0), o.y + px(p.1));
    let r = r * look.presence;
    let [a, b, d] = look.palette;
    let two = |angle: f32, from: Hsla, to: Hsla, alpha: f32| {
        linear_gradient(angle.rem_euclid(360.0), linear_color_stop(from.opacity(alpha), 0.), linear_color_stop(to.opacity(alpha), 1.))
    };

    // Waves: out of the orb with the Master's voice, into it with the user's.
    let force = look.flow.abs() * (0.12 + 0.88 * level.min(1.0));
    for i in 0..4 {
        let x = (t * 0.32 * look.flow.signum() + i as f32 / 4.0).rem_euclid(1.0);
        let alpha = (x * 5.0).min(1.0) * (1.0 - x) * 0.5 * force;
        ring(c, r * (1.5 + 0.95 * x), o, 1.6, mix(a, b, x).opacity(alpha), window);
    }

    // Rays: a quiet dial at rest, the voice when there is one, a turning light while it thinks.
    let mut rays = PathBuilder::stroke(px((r * 0.028).max(2.0)));
    let inner = r * 1.36;
    for side in [1.0f32, -1.0] {
        for i in 0..RAYS {
            let angle = PI / 2.0 + side * PI * (i as f32 + 0.5) / RAYS as f32;
            let turn = |shift: f32| ((angle - t * 2.4 + shift).cos().max(0.0)).powi(7);
            let len = ray(bars, i).max(look.swirl * (0.75 * turn(0.0) + 0.4 * turn(PI)));
            let end = inner + 2.5 + len * r * 0.52;
            let (s, k) = angle.sin_cos();
            rays.move_to(at((c.0 + inner * k, c.1 + inner * s)));
            rays.line_to(at((c.0 + end * k, c.1 + end * s)));
        }
    }
    if let Ok(path) = rays.build() {
        window.paint_path(path, two(t * 20.0, a, d, 0.85));
    }

    // The drop itself: layers of different colours, out of step with each other.
    let wobble = look.life * (0.05 + 0.13 * level);
    let swell = 1.0 + 0.1 * level;
    for (k, size, from, to, alpha) in [(0, 1.24, b, a, 0.2), (1, 1.15, d, b, 0.45), (2, 1.07, a, d, 0.65), (3, 0.99, b, a, 0.95)] {
        let k = k as f32;
        let mut path = PathBuilder::fill();
        let line = blob(c, r * size * swell, wobble * (1.5 - 0.3 * k), t * (1.0 + 0.16 * k), k * 1.9);
        path.move_to(at(line[0]));
        for p in &line[1..] {
            path.line_to(at(*p));
        }
        path.close();
        if let Ok(path) = path.build() {
            window.paint_path(path, two(40.0 + 90.0 * k + t * (14.0 + 6.0 * k), from, to, alpha));
        }
    }
    // The lens the cat sits behind.
    let lens = r * 0.8;
    crew_view::spot(c, lens, o, theme::bg_chat().opacity(0.8), window);
    ring(c, lens, o, 1.2, theme::white(0.28), window);
}

impl Render for CallMeter {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (Some(started), Some(mood)) = (self.started, self.scene.as_ref().map(|s| s.mood)) else {
            return div().into_any_element();
        };
        let calm = cx.reduce_motion();
        if !calm {
            window.request_animation_frame();
        } else {
            self.calm_tick = Some(cx.spawn(async move |this, cx| {
                cx.background_executor().timer(CALM_REFRESH).await;
                this.update(cx, |_, cx| cx.notify()).ok();
            }));
        }
        let (level, _) = self.current();
        let now = Instant::now();
        let mut steps = 0;
        while now.duration_since(self.last_push) >= METER_STEP && steps < audio_dsp::BARS {
            self.ring.push(level);
            self.last_push += METER_STEP;
            steps += 1;
        }
        if steps == audio_dsp::BARS {
            self.last_push = now;
        }
        let dt = self.last_frame.map(|l| now.duration_since(l).as_secs_f32()).unwrap_or(0.0).min(0.1);
        self.last_frame = Some(now);
        self.look.approach(Look::target(mood), if calm { 1.0 } else { 1.0 - (-dt / EASE_SECS).exp() });

        let look = self.look;
        let mut bars: Vec<f32> = self.ring.bars().collect();
        let newest = bars.last().copied().unwrap_or(0.0);
        if calm {
            bars.fill(newest);
        }
        let secs = if calm { 0.0 } else { started.elapsed().as_secs_f32() };
        let Some(scene) = self.scene.as_ref() else { return div().into_any_element() };
        let r = scene.orb;
        let cat = r * 1.12 * look.presence.max(0.1);
        let halo = r * 1.5 * look.presence;
        let light = |color: Hsla, x: f32, y: f32| BoxShadow {
            color,
            offset: point(px(x), px(y)),
            blur_radius: px(r * 1.1),
            spread_radius: px(r * 0.12 * newest),
            inset: false,
        };
        let sway = secs * 0.6;
        let in_middle = |size: f32| div().absolute().left(relative(0.5)).top(relative(CENTER_Y)).ml(px(-size / 2.)).mt(px(-size / 2.)).size(px(size));
        div()
            .size_full()
            .v_flex()
            .bg(linear_gradient(180., linear_color_stop(look.palette[0].opacity(0.13 + 0.05 * newest), 0.), linear_color_stop(look.palette[1].opacity(0.0), 0.9)))
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .pt(px(theme::TOPBAR_H))
                    .child(
                        div()
                            .relative()
                            .size_full()
                            .child(in_middle(halo).rounded_full().shadow(vec![
                                light(look.palette[0].opacity(0.3 + 0.25 * newest), r * 0.3 * sway.cos(), r * 0.3 * sway.sin()),
                                light(look.palette[2].opacity(0.24 + 0.2 * newest), -r * 0.35 * sway.cos(), -r * 0.25 * sway.sin()),
                            ]))
                            .child(div().absolute().inset_0().child(scene.crew.clone()))
                            .child(
                                canvas(|_, _, _| {}, move |b, _, window, _| paint_orb(b, look, &bars, newest, r, secs, window)).absolute().inset_0(),
                            )
                            .child(in_middle(cat).child(avatar::render_at(AVATAR_KIND, Self::face(mood, newest, secs), AvatarCue::None, cat))),
                    ),
            )
            .child(caption_view(&scene.caption, scene.asked.as_deref(), mood.color(), now))
            .into_any_element()
    }
}

/// The words, under the orb: what is heard or said right now stands out.
fn caption_view(caption: &Caption, asked: Option<&str>, color: Hsla, now: Instant) -> impl IntoElement {
    let accent = |range: Range<usize>| (range, HighlightStyle { color: Some(ink(color)), ..Default::default() });
    let (key, tone, text) = match caption {
        Caption::Hint(text) => ("hint".to_string(), theme::text_muted(), StyledText::new(*text)),
        Caption::Heard(text) => {
            let last = word_at(text, 1.0);
            ("heard".to_string(), theme::text(), StyledText::new(text.clone()).with_highlights([accent(last)]))
        }
        Caption::Said { text, since, secs } => {
            let word = word_at(text, now.saturating_duration_since(*since).as_secs_f32() / secs.max(0.1));
            let piece = piece_at(text, word.start, CAPTION_CHARS);
            let said = 0..word.start.saturating_sub(piece.start);
            let current = said.end..(word.end.min(piece.end)).saturating_sub(piece.start).max(said.end);
            let shown = StyledText::new(text[piece.clone()].to_string()).with_highlights([
                (said, HighlightStyle { color: Some(theme::text()), ..Default::default() }),
                accent(current),
            ]);
            (format!("said-{}-{}", crate::avatar::fnv1a64(text.as_bytes()), piece.start), theme::text_faint(), shown)
        }
        Caption::Last { text, who } => {
            let tone = if *who == Speaker::User { theme::text() } else { theme::text_muted() };
            // Same key whoever spoke: the end of the voice does not make the text blink.
            ("last".to_string(), tone, StyledText::new(text.clone()))
        }
    };
    div()
        .flex_none()
        .w_full()
        .h(px(CAPTION_H))
        .px_6()
        .overflow_hidden()
        .v_flex()
        .items_center()
        .gap_1p5()
        .child(
            div()
                .flex_none()
                .h(px(18.))
                .max_w(px(620.))
                .truncate()
                .text_size(px(theme::TEXT_SMALL))
                .text_color(theme::text_faint())
                .children(asked.map(|a| tr!("« {a} »", "“{a}”"))),
        )
        .child(
            div()
                .max_w(px(620.))
                .text_center()
                .text_size(px(20.))
                .line_height(relative(1.4))
                .text_color(tone)
                .child(text)
                .with_animation(
                    ElementId::Name(format!("call-caption-{key}").into()),
                    Animation::new(Duration::from_millis(260)).with_easing(ease_out_quint()),
                    |el, a| el.opacity(0.2 + 0.8 * a).pt(px(6. * (1. - a))),
                ),
        )
}

// ---- page -------------------------------------------------------------------------------

/// The agents whose card is open under the orb: those who need the user, else the one picked.
fn in_focus<'a>(members: &'a [Member], picked: Option<&crew::Who>) -> Vec<&'a Member> {
    let waiting: Vec<_> = members.iter().filter(|m| m.mood == Mood::Waiting).take(1).collect();
    match members.iter().find(|m| Some(&m.who) == picked) {
        Some(m) => vec![m],
        None => waiting,
    }
}

/// The whole page during a call.
pub fn call_page(ws: &Workspace, window: &Window, cx: &mut Context<Workspace>) -> impl IntoElement {
    let m = &ws.master;
    let mood = call_mood(ws);
    let members = ws.crew(cx);
    let view = window.viewport_size();
    let w = f32::from(view.width) - if ws.sidebar_visible { ws.sidebar_width } else { 0. } - if m.transcript_open { DRAWER_W } else { 0. };
    let focus = in_focus(&members, m.crew_open.as_ref());
    let sides = w >= SIDES_MIN_W;
    let chips = !sides && !members.is_empty();
    // Room left for the orb, to size it before anything is laid out.
    let below = if focus.is_empty() { 0. } else { 190. } + if chips { 52. } else { 0. };
    let stage_h = f32::from(view.height) - theme::TOPBAR_H - CAPTION_H - DOCK_H - below;
    let orb = (stage_h * 0.225).min(w * 0.17).clamp(40., 124.);

    let now = cx.background_executor().now();
    let (crew, picked) = match (sides, members.is_empty()) {
        (false, _) => (Vec::new(), None),
        (true, true) => (ws.crew_guests(), None),
        (true, false) => (crew::on_stage(&members), m.crew_open.clone()),
    };
    ws.crew_stage.update(cx, |s, _| {
        s.around(Some(orb), stage_h < 400.);
        s.sync(crew, None, AvatarPose::default(), picked, now);
    });
    let (caption, asked) = caption(ws);
    let scene = Scene { mood, caption, asked, orb, crew: ws.crew_stage.clone() };
    ws.master_meter.update(cx, |s, _| s.show(scene));

    let trouble = m.blocked.as_deref().map(crate::i18n::relocalize).or_else(|| match m.feed.get(m.cv.feed_from..).and_then(|f| f.last()) {
        Some(FeedItem::Error(e)) => Some(e.clone()),
        _ => None,
    });
    let cards: Vec<_> = focus.into_iter().map(|m| crew_view::card(m, cx).into_any_element()).collect();
    let stage = div()
        .id("master-call-stage")
        .debug_selector(|| "master-call-stage".into())
        .flex_1()
        .min_w_0()
        .h_full()
        .v_flex()
        .items_center()
        .child(div().flex_1().min_h_0().w_full().child(ws.master_meter.clone()))
        .when_some(trouble, |d, message| {
            d.child(
                div()
                    .flex_none()
                    .max_w(px(560.))
                    .mb_2()
                    .px_3()
                    .py_1p5()
                    .rounded(px(theme::RADIUS_CARD))
                    .bg(theme::red().opacity(0.12))
                    .h_flex()
                    .items_center()
                    .gap_2()
                    .text_size(px(theme::TEXT_SMALL))
                    .text_color(ink(theme::red()))
                    .child(icon("triangle-alert").size_3p5().flex_none())
                    .child(div().min_w_0().child(message)),
            )
        })
        .when_some(m.pending_proposal(), |d, ix| {
            d.child(div().flex_none().mb_2().child(master_panel::proposal_buttons(ix, t("ou dis « oui »", "or say “yes”"), cx)))
        })
        .when(chips, |d| d.child(crew_view::strip(&members, cx)))
        .when(!cards.is_empty(), |d| {
            d.child(
                div()
                    .id("master-call-focus")
                    .debug_selector(|| "master-call-focus".into())
                    .flex_none()
                    .w_full()
                    .max_w(px(480.))
                    .max_h(relative(0.42))
                    .overflow_y_scroll()
                    .px_4()
                    .py_2()
                    .v_flex()
                    .gap_2()
                    .children(cards),
            )
        })
        .child(dock(ws, mood, cx));

    div()
        .size_full()
        .relative()
        .flex()
        .child(stage)
        .when(m.transcript_open, |d| d.child(transcript_panel(ws)))
        .child(header(ws, mood, w, cx))
}

/// Over the page: what the call is doing and for how long.
fn header(ws: &Workspace, mood: CallMood, w: f32, cx: &mut Context<Workspace>) -> impl IntoElement {
    let secs = ws.master.call.as_ref().map(CallSession::secs).unwrap_or(0);
    let color = mood.color();
    let state = div()
        .debug_selector(|| "master-call-state".into())
        .flex_none()
        .h(px(30.))
        .pl_3()
        .pr_3()
        .rounded_full()
        .h_flex()
        .items_center()
        .gap_2()
        .bg(mix(theme::bg_raised(), color, 0.14))
        .border_1()
        .border_color(color.opacity(0.4))
        .shadow_md()
        .text_size(px(theme::TEXT_UI))
        .child(
            div().size(px(8.)).rounded_full().bg(color).with_animation(
                "call-state-dot",
                Animation::new(Duration::from_millis(1600)).repeat().with_max_fps(30.),
                |el, t| el.opacity(0.7 + 0.3 * (2.0 * PI * t).cos()),
            ),
        )
        .child(div().font_weight(FontWeight::MEDIUM).text_color(ink(color)).child(mood.label()).with_animation(
            ElementId::Name(format!("call-state-{}", mood.label()).into()),
            Animation::new(Duration::from_millis(240)).with_easing(ease_in_out),
            |el, a| el.opacity(0.2 + 0.8 * a),
        ))
        .child(div().font_family(theme::MONO).text_size(px(theme::TEXT_SMALL)).text_color(theme::text_muted()).child(voice::format_call_timer(secs)));
    div()
        .absolute()
        .top_0()
        .left_0()
        .w(px(w))
        .h(px(theme::TOPBAR_H))
        .px_3()
        .h_flex()
        .items_center()
        .when(!cfg!(windows), |d| d.window_control_area(WindowControlArea::Drag))
        .child(div().flex_1().h_flex().when(!ws.sidebar_visible, |d| {
            d.pl(px(if cfg!(windows) { theme::TRAFFIC_LIGHTS_W } else { 66. })).child(
                ui::icon_button("master-show-sidebar", "panel-left", t("Afficher la barre latérale  ⌘B", "Show sidebar  ⌘B"))
                    .on_click(cx.listener(|this, _, _, cx| this.toggle_sidebar(cx))),
            )
        }))
        .child(state)
        .child(
            div().flex_1().h_flex().justify_end().child(
                ui::icon_button("master-call-minimize", "minimize-2", t("Réduire l'appel", "Minimize call"))
                    .on_click(cx.listener(|this, _, window, cx| this.toggle_master(window, cx))),
            ),
        )
}

fn round_button(id: &'static str, glyph: &'static str, tip_text: &'static str, size: f32) -> Stateful<Div> {
    div()
        .id(id)
        .debug_selector(move || id.into())
        .tooltip(ui::tip(tip_text))
        .cursor_pointer()
        .size(px(size))
        .flex_none()
        .rounded_full()
        .text_color(theme::text())
        .h_flex()
        .items_center()
        .justify_center()
        .hover(|d| d.opacity(0.8))
        .child(icon(glyph).size(px(size * 0.38)))
}

/// The controls, and right above them what can be done now.
fn dock(ws: &Workspace, mood: CallMood, cx: &mut Context<Workspace>) -> impl IntoElement {
    let m = &ws.master;
    let muted = m.call.as_ref().is_some_and(|c| c.muted);
    let color = mood.color();
    let speaking = m.call_phase() == Some(CallPhase::Speaking);
    let mic = if muted { theme::red() } else { CallMood::Listening.color() };
    let now = div()
        // Same height for the words and the button: nothing moves when they swap.
        .h(px(32.))
        .h_flex()
        .items_center()
        .text_size(px(theme::TEXT_SMALL))
        .text_color(theme::text_muted())
        .when_some(mood.hint().filter(|_| !speaking), |d, hint| d.child(hint))
        .when(speaking, |d| {
            d.child(
                div()
                    .id("master-call-cut")
                    .debug_selector(|| "master-call-cut".into())
                    .h(px(30.))
                    .px_3()
                    .rounded_full()
                    .h_flex()
                    .items_center()
                    .gap_2()
                    .cursor_pointer()
                    .bg(color.opacity(0.16))
                    .border_1()
                    .border_color(color.opacity(0.45))
                    .text_color(ink(color))
                    .font_weight(FontWeight::MEDIUM)
                    .hover(move |d| d.bg(color.opacity(0.28)))
                    .on_click(cx.listener(|this, _, window, cx| this.master_cut_voice(window, cx)))
                    .child(ui::stop_glyph(9., ink(color)))
                    .child(t("Interrompre", "Interrupt")),
            )
        });
    div()
        .flex_none()
        .h(px(DOCK_H))
        .v_flex()
        .items_center()
        .gap_2()
        .child(now)
        .child(
            div()
                .h_flex()
                .items_center()
                .gap_2()
                .p_2()
                .rounded_full()
                .bg(theme::bg_raised())
                .border_1()
                .border_color(theme::border())
                .shadow_lg()
                .child(round_button("master-call-settings", "settings", t("Réglages du Master", "Master settings"), 44.).on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| {
                        this.master.popover_open = !this.master.popover_open;
                        cx.stop_propagation();
                        cx.notify();
                    }),
                ))
                .child(
                    round_button(
                        "master-call-transcript",
                        "message-square",
                        if m.transcript_open { t("Masquer la transcription", "Hide transcript") } else { t("Transcription et clavier", "Transcript and keyboard") },
                        44.,
                    )
                    .when(m.transcript_open, |d| d.bg(theme::bg_selected()))
                    .on_click(cx.listener(|this, _, window, cx| this.toggle_master_call_transcript(window, cx))),
                )
                .child(
                    round_button(
                        "master-call-mute",
                        if muted { "mic-off" } else { "mic" },
                        if muted { t("Réactiver le micro", "Unmute mic") } else { t("Couper le micro", "Mute mic") },
                        56.,
                    )
                    .bg(linear_gradient(
                        135.,
                        linear_color_stop(mic.opacity(0.34), 0.),
                        linear_color_stop(if muted { mic } else { theme::blue() }.opacity(0.18), 1.),
                    ))
                    .border_1()
                    .border_color(mic.opacity(0.55))
                    .text_color(ink(mic))
                    .on_click(cx.listener(|this, _, window, cx| this.toggle_master_mute(window, cx))),
                )
                .child(
                    round_button("master-call-hangup", "phone-off", t("Raccrocher", "Hang up"), 44.)
                        .bg(theme::red())
                        .text_color(rgb(0xFFFFFF))
                        .on_click(cx.listener(|this, _, window, cx| this.hangup_master_call(window, cx))),
                ),
        )
}

// ---- transcript -------------------------------------------------------------------------

fn bubble(who: Speaker, text: impl IntoElement) -> Div {
    let color = if who == Speaker::User { CallMood::Listening.color() } else { gold() };
    div()
        .min_w_0()
        .max_w(relative(0.88))
        .px_3()
        .py_2()
        .rounded(px(theme::RADIUS_CARD))
        .bg(color.opacity(0.12))
        .text_size(px(theme::TEXT_SMALL))
        .line_height(relative(1.5))
        .text_color(theme::text())
        .child(text)
}

/// One line of the transcript, in the call panel and in the card left in the chat.
pub fn turn_line(turn: &Turn) -> Div {
    let row = div().w_full().v_flex().gap_1();
    let cut = turn.interrupted.then(|| div().px_1().text_size(px(theme::TEXT_TINY)).text_color(theme::text_faint()).child(t("coupé", "cut off")));
    match turn.who {
        Speaker::User => row.items_end().child(bubble(turn.who, turn.text.clone())).children(cut),
        Speaker::Master => row.items_start().child(
            div()
                .w_full()
                .h_flex()
                .items_start()
                .gap_2()
                .child(div().flex_none().pt_1().child(avatar::render_at(AVATAR_KIND, AvatarPose::default(), AvatarCue::None, 22.)))
                .child(bubble(turn.who, turn.text.clone())),
        ).children(cut.map(|c| c.ml(px(30.)))),
    }
}

/// Right panel: the turns, the live recognition and a field to type instead.
fn transcript_panel(ws: &Workspace) -> impl IntoElement {
    let m = &ws.master;
    let mut col = div().v_flex().gap_3().p_3();
    if let Some(call) = m.call.as_ref() {
        col = col.children(call.transcript.iter().map(turn_line));
        if !call.partial.is_empty() {
            col = col.child(div().w_full().v_flex().items_end().child(bubble(Speaker::User, format!("{}…", call.partial)).italic().opacity(0.7)));
        } else if call.transcript.is_empty() {
            col = col.child(div().text_size(px(theme::TEXT_SMALL)).text_color(theme::text_faint()).child(t("Ce que tu dis s'écrit ici.", "What you say shows up here.")));
        }
    }
    let inside = div()
        .w(px(DRAWER_W))
        .h_full()
        .v_flex()
        .border_l_1()
        .border_color(theme::border())
        .bg(theme::bg_surface().opacity(0.5))
        .child(
            div()
                .flex_none()
                .h(px(theme::TOPBAR_H))
                .px_4()
                .h_flex()
                .items_center()
                .text_size(px(theme::TEXT_UI))
                .font_weight(FontWeight::MEDIUM)
                .child(t("Transcription", "Transcript")),
        )
        .child(
            div()
                .id("master-call-drawer-scroll")
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .track_scroll(&m.drawer_scroll)
                .child(col),
        )
        .child(
            div().flex_none().p_3().child(
                ui::composer_card(false)
                    .child(div().w_full().min_h(px(32.)).child(Textarea::new(&ws.master_input).appearance(false).bordered(false))),
            ),
        );
    div().id("master-call-drawer").flex_none().h_full().overflow_hidden().child(inside).with_animation(
        "call-drawer",
        Animation::new(Duration::from_millis(280)).with_easing(ease_out_quint()),
        |el, a| el.w(px(DRAWER_W * a)).opacity(a),
    )
}

/// Sidebar reminder of a call that goes on behind another page.
pub fn call_pill(ws: &Workspace, cx: &mut Context<Workspace>) -> impl IntoElement {
    let secs = ws.master.call.as_ref().map(CallSession::secs).unwrap_or(0);
    let mood = call_mood(ws);
    let [color, other, _] = mood.palette();
    let muted = ws.master.call.as_ref().is_some_and(|c| c.muted);
    div()
        .id("sidebar-call-pill")
        .h_flex()
        .items_center()
        .gap_2()
        .h(px(34.))
        .mb_1()
        .px(px(10.))
        .rounded_full()
        .bg(linear_gradient(100., linear_color_stop(color.opacity(0.26), 0.), linear_color_stop(other.opacity(0.12), 1.)))
        .cursor_pointer()
        .hover(|d| d.opacity(0.85))
        .text_size(px(theme::TEXT_SMALL))
        .text_color(theme::text())
        .on_click(cx.listener(|this, _, window, cx| this.toggle_master(window, cx)))
        .child(icon(if muted { "mic-off" } else { "phone" }).size_3p5().text_color(ink(color)))
        .child(div().flex_1().min_w_0().truncate().child(tr!("Appel · {}", "Call · {}", mood.label())))
        .child(div().font_family(theme::MONO).text_size(px(theme::TEXT_TINY)).child(voice::format_call_timer(secs)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[core::prelude::v1::test]
    fn the_waves_follow_whoever_speaks() {
        let levels = Arc::new(CallLevels::default());
        let meter = CallMeter { levels: Some(levels.clone()), ..CallMeter::new() };
        levels.set_mic(0.6);
        levels.set_phase(CallPhase::Listening);
        assert_eq!(meter.current(), (0.6, false), "the user's voice");
        levels.set_muted(true);
        assert_eq!(meter.current(), (0.0, false), "flat when muted");
        levels.set_out(0.8);
        levels.set_phase(CallPhase::Speaking);
        assert_eq!(meter.current(), (0.8, true), "the Master's voice");
        levels.set_phase(CallPhase::Thinking);
        assert_eq!(meter.current().0, 0.0, "flat while thinking");
    }

    #[core::prelude::v1::test]
    fn a_long_subtitle_keeps_its_end() {
        assert_eq!(tail("bonjour", 20), "bonjour");
        assert_eq!(tail("un deux trois quatre", 11), "…quatre");
    }

    #[core::prelude::v1::test]
    fn the_caption_follows_the_voice() {
        let text = "Été à venir : deux agents";
        assert_eq!(&text[word_at(text, 0.0)], "Été");
        assert_eq!(&text[word_at(text, 0.65)], "deux");
        assert_eq!(&text[word_at(text, 7.0)], "agents");
        assert_eq!(word_at("", 0.5), 0..0);
        // Every word is shown, each piece starting where the previous one ends.
        let long = "mot ".repeat(100);
        let (mut at, mut pieces) = (0, 0);
        while at < long.len() {
            let p = piece_at(&long, at, 60);
            assert_eq!(p.start, at);
            assert!(p.len() <= 60 && p.contains(&at));
            at = p.end;
            pieces += 1;
        }
        assert_eq!(pieces, 7);
        assert_eq!(piece_at("court", 3, 60), 0..5);
    }

    #[core::prelude::v1::test]
    fn the_voice_climbs_both_sides_of_the_orb() {
        let mut bars = vec![0.0; audio_dsp::BARS];
        *bars.last_mut().unwrap() = 1.0;
        assert_eq!(ray(&bars, 0), 1.0, "the newest level is at the bottom");
        assert_eq!(ray(&bars, RAYS - 1), 0.0);
        assert_eq!(ray(&[], 3), 0.0);
    }

    #[core::prelude::v1::test]
    fn the_orb_slides_to_the_look_of_its_state() {
        let mut look = Look { presence: 0.0, ..Look::target(CallMood::Connecting) };
        let to = Look::target(CallMood::Speaking);
        look.approach(to, 0.5);
        assert!(look.presence > 0.0 && look.presence < to.presence);
        for _ in 0..40 {
            look.approach(to, 0.5);
        }
        assert!((look.presence - to.presence).abs() < 0.01 && look.swirl < 0.01 && look.flow > 0.99);
    }
}
