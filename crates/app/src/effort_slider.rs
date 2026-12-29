//! Reasoning-effort slider of the session composer: one stop per level of the model, a fill in
//! the agent's colour, and a braid of light that starts at the medium level and
//! gets denser up to the highest one.
//!
//! The braid only moves while the pointer is on the slider, right after a change, or while the
//! agent works, so an idle window never repaints.

use crate::i18n::t;
use std::cell::Cell;
use std::f32::consts::TAU;
use std::rc::Rc;
use std::time::Duration;

use gpui_kit::component::StyledExt as _;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::{theme, ui};

const HEIGHT: f32 = 28.0;
/// Narrower than this, the "Effort" caption gives its room to the stops.
const COMPACT_W: f32 = 230.0;
const LABEL_W: f32 = 118.0;
const LABEL_W_COMPACT: f32 = 80.0;
/// Radius of the round knob, and the constant gap between it and the end of the fill.
const KNOB_R: f32 = 10.0;
const KNOB_GAP: f32 = HEIGHT / 2.0 - KNOB_R;
const END_PAD: f32 = KNOB_R + KNOB_GAP;
/// The braid starts a little before the first stop, so that it shows on the medium level.
const BRAID_LEAD: f32 = 8.0;
const CYCLE: Duration = Duration::from_millis(1_600);
/// Share of the settle animation spent moving the knob to its stop.
const GLIDE: f32 = 0.14;

/// The user picked this level (sent on release, never while dragging).
pub struct EffortPicked(pub String);

impl EventEmitter<EffortPicked> for EffortSlider {}

pub struct EffortSlider {
    levels: Vec<String>,
    current: String,
    enabled: bool,
    busy: bool,
    accent: Hsla,
    hovered: bool,
    /// Pointer position along the stops while dragging.
    drag: Option<f32>,
    /// Where the knob glides from after a change; `generation` restarts the animation.
    from: f32,
    generation: usize,
    bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
}

/// Position of `current` along the stops (0..=1). `None` when no level was picked.
fn level_position(levels: &[String], current: &str) -> Option<f32> {
    let ix = levels.iter().position(|l| l == current)?;
    Some(if levels.len() < 2 { 1.0 } else { ix as f32 / (levels.len() - 1) as f32 })
}

fn nearest_level(count: usize, position: f32) -> usize {
    (position.clamp(0.0, 1.0) * count.saturating_sub(1) as f32).round() as usize
}

/// First level that shows the braid: the medium one, or the second when the model has none.
fn first_braided(levels: &[String]) -> usize {
    levels.iter().position(|l| l == "medium").unwrap_or(1)
}

/// Strands of the braid: three on the highest level, two on the one below, one from level
/// `first` on, none under it.
fn strands(count: usize, first: usize, position: f32) -> usize {
    let ix = nearest_level(count, position);
    match count.saturating_sub(1) - ix {
        _ if count == 0 => 0,
        0 => 3,
        _ if ix < first => 0,
        1 => 2,
        _ => 1,
    }
}

/// Vertical offset (-1..=1) of one strand at `u` (0..=1 along the braid) and time `t`.
/// Loops seamlessly over `t`, and is pinched at both ends.
fn strand_offset(u: f32, t: f32, waves: f32, strand: usize, count: usize) -> f32 {
    let envelope = (u * 3.0).min(1.0) * ((1.0 - u) * 8.0).min(1.0);
    envelope * (TAU * (u * waves - t + strand as f32 / count.max(1) as f32)).sin()
}

fn label_width(track_w: f32) -> f32 {
    if track_w < COMPACT_W { LABEL_W_COMPACT } else { LABEL_W }
}

/// Position along the stops for a pointer `x` pixels into the track (outside 0..=1 off the stops).
fn position_at(x: f32, track_w: f32) -> f32 {
    let start = label_width(track_w);
    (x - start) / (track_w - END_PAD - start).max(1.0)
}

impl EffortSlider {
    pub fn new() -> Self {
        Self {
            levels: Vec::new(),
            current: String::new(),
            enabled: false,
            busy: false,
            accent: theme::violet(),
            hovered: false,
            drag: None,
            from: 0.0,
            generation: 0,
            bounds: Rc::default(),
        }
    }

    /// Copy the pane's state. Called while the pane renders, right before the slider does, so it
    /// needs no notify.
    pub fn sync(&mut self, levels: Vec<String>, current: &str, enabled: bool, busy: bool, accent: Hsla) {
        if self.current != current || self.levels != levels {
            self.from = level_position(&self.levels, &self.current).unwrap_or(0.0);
            self.generation += 1;
            self.current = current.to_string();
            self.levels = levels;
        }
        self.enabled = enabled;
        self.busy = busy;
        self.accent = accent;
        if !enabled {
            self.drag = None;
        }
    }

    /// How far the picked level is along the stops: 0 for the CLI's default, 1 for the maximum.
    pub fn intensity(&self) -> f32 {
        self.drag.or_else(|| level_position(&self.levels, &self.current)).unwrap_or(0.0)
    }

    fn pointer_position(&self, at: Point<Pixels>) -> Option<f32> {
        let bounds = self.bounds.get()?;
        Some(position_at(f32::from(at.x - bounds.left()), f32::from(bounds.size.width)))
    }

    fn press(&mut self, at: Point<Pixels>, cx: &mut Context<Self>) {
        // A click on the caption is not a choice.
        if let Some(p) = self.pointer_position(at).filter(|p| self.enabled && *p > -0.12) {
            self.drag = Some(p.clamp(0.0, 1.0));
            cx.notify();
        }
    }

    fn drag_to(&mut self, at: Point<Pixels>, cx: &mut Context<Self>) {
        if self.drag.is_some()
            && let Some(p) = self.pointer_position(at)
        {
            self.drag = Some(p.clamp(0.0, 1.0));
            cx.notify();
        }
    }

    fn release(&mut self, cx: &mut Context<Self>) {
        let Some(p) = self.drag.take() else { return };
        self.from = p;
        self.generation += 1;
        if let Some(level) = self.levels.get(nearest_level(self.levels.len(), p)).cloned()
            && level != self.current
        {
            self.current = level.clone();
            cx.emit(EffortPicked(level));
        }
        cx.notify();
    }
}

/// Everything one frame of the track needs.
#[derive(Clone, Copy)]
struct Frame {
    count: usize,
    first_braided: usize,
    /// `None`: no level picked, so no knob and no fill.
    knob: Option<f32>,
    phase: f32,
    accent: Hsla,
}

fn paint_track(frame: Frame, bounds: Bounds<Pixels>, window: &mut Window) {
    let width = f32::from(bounds.size.width);
    let start = label_width(width);
    let span = (width - END_PAD - start).max(1.0);
    let x_of = |p: f32| bounds.left() + px(start + span * p);
    let center = bounds.top() + bounds.size.height / 2.0;
    let radius = bounds.size.height / 2.0;

    if let Some(p) = frame.knob {
        let fill_w = x_of(p) - bounds.left() + px(END_PAD);
        window.paint_quad(quad(
            Bounds::new(bounds.origin, size(fill_w, bounds.size.height)),
            radius,
            linear_gradient(
                90.,
                linear_color_stop(frame.accent.opacity(0.10), 0.),
                linear_color_stop(frame.accent.opacity(0.40 + 0.35 * p), 1.),
            ),
            px(0.),
            transparent_black(),
            BorderStyle::default(),
        ));
    }

    for i in 0..frame.count {
        let p = if frame.count < 2 { 1.0 } else { i as f32 / (frame.count - 1) as f32 };
        // Stops under the fill are passed: only the ones ahead stay visible.
        if frame.knob.is_some_and(|k| x_of(p) < x_of(k) + px(END_PAD + 2.0)) {
            continue;
        }
        let dot = px(3.);
        window.paint_quad(fill(
            Bounds::new(point(x_of(p) - dot / 2.0, center - dot / 2.0), size(dot, dot)),
            theme::text_muted(),
        ).corner_radii(dot / 2.0));
    }

    let Some(p) = frame.knob else { return };
    let ink = theme::text();
    let strand_count = strands(frame.count, frame.first_braided, p);
    let braid_w = BRAID_LEAD + span * p - KNOB_R - 2.0;
    if strand_count > 0 && braid_w > 12.0 {
        let waves = braid_w / if strand_count == 3 { 34.0 } else { 52.0 };
        let steps = (braid_w / 2.0) as usize;
        for strand in 0..strand_count {
            let mut path = PathBuilder::stroke(px(1.4));
            for i in 0..=steps {
                let u = i as f32 / steps as f32;
                let y = strand_offset(u, frame.phase, waves, strand, strand_count) * 6.5;
                let at = point(x_of(0.0) + px(braid_w * u - BRAID_LEAD), center + px(y));
                if i == 0 { path.move_to(at) } else { path.line_to(at) }
            }
            if let Ok(path) = path.build() {
                window.paint_path(
                    path,
                    linear_gradient(
                        90.,
                        linear_color_stop(ink.opacity(0.0), 0.),
                        linear_color_stop(ink.opacity(0.9), 0.7),
                    ),
                );
            }
        }
    }
    let r = px(KNOB_R);
    window.paint_quad(
        fill(Bounds::new(point(x_of(p) - r, center - r), size(r * 2.0, r * 2.0)), ink).corner_radii(r),
    );
}

impl Render for EffortSlider {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let count = self.levels.len();
        let first_braided = first_braided(&self.levels);
        let target = self.drag.or_else(|| level_position(&self.levels, &self.current));
        let shown = match self.drag {
            Some(p) => self.levels.get(nearest_level(count, p)).map(String::as_str).unwrap_or(""),
            None => self.current.as_str(),
        };
        let label = crate::chat_pane::effort_label(shown);
        let compact = self.bounds.get().is_some_and(|b| f32::from(b.size.width) < COMPACT_W);
        let dragging = self.drag.is_some();
        let live = target.is_some_and(|p| strands(count, first_braided, p) > 0) && (self.hovered || dragging || self.busy);
        let (from, accent) = (self.from, self.accent);

        let track = move |knob: Option<f32>, phase: f32| {
            canvas(
                |_, _, _| {},
                move |bounds, _, window, _| paint_track(Frame { count, first_braided, knob, phase, accent }, bounds, window),
            )
            .absolute()
            .inset_0()
        };
        let settle = div().absolute().inset_0().with_animation(
            ("effort-settle", self.generation),
            Animation::new(CYCLE),
            move |el, t| {
                let glide = ease_in_out((t / GLIDE).min(1.0));
                let knob = target.map(|to| if dragging { to } else { from + (to - from) * glide });
                if live {
                    el.child(
                        div()
                            .absolute()
                            .inset_0()
                            .with_animation("effort-braid", Animation::new(CYCLE).repeat(), move |el, t| {
                                el.child(track(knob, t))
                            }),
                    )
                } else {
                    el.child(track(knob, t))
                }
            },
        );

        // Remembers the track's size and follows the drag outside of it.
        let entity = cx.entity();
        let cell = self.bounds.clone();
        let tracker = canvas(
            move |bounds, window, _| {
                let was = cell.replace(Some(bounds));
                let is_compact = |b: Bounds<Pixels>| f32::from(b.size.width) < COMPACT_W;
                if was.map(is_compact).unwrap_or(false) != is_compact(bounds) {
                    let entity = entity.clone();
                    window.on_next_frame(move |_, cx| entity.update(cx, |_, cx| cx.notify()));
                }
                entity
            },
            move |_, entity, window, _| {
                if !dragging {
                    return;
                }
                let on_move = entity.clone();
                window.on_mouse_event(move |ev: &MouseMoveEvent, phase, _, cx| {
                    if phase == DispatchPhase::Capture {
                        on_move.update(cx, |this, cx| {
                            // The button went up where the window could not see it.
                            if ev.pressed_button == Some(MouseButton::Left) {
                                this.drag_to(ev.position, cx);
                            } else {
                                this.release(cx);
                            }
                        });
                    }
                });
                window.on_mouse_event(move |ev: &MouseUpEvent, phase, _, cx| {
                    if phase == DispatchPhase::Capture && ev.button == MouseButton::Left {
                        entity.update(cx, |this, cx| this.release(cx));
                    }
                });
            },
        )
        .absolute()
        .inset_0();

        div()
            .id("effort-slider")
            .relative()
            .w_full()
            .h(px(HEIGHT))
            .rounded_full()
            .overflow_hidden()
            .bg(theme::white(0.06))
            .map(|d| if self.enabled { d.cursor_pointer() } else { d.opacity(0.5) })
            .tooltip(ui::tip(if self.enabled {
                t("Effort de réflexion", "Reasoning effort")
            } else {
                t("Choisis un modèle pour régler l'effort", "Pick a model to set the effort")
            }))
            .on_hover(cx.listener(|this, hovered, _, cx| {
                this.hovered = *hovered;
                cx.notify();
            }))
            .on_mouse_down(MouseButton::Left, cx.listener(|this, ev: &MouseDownEvent, _, cx| this.press(ev.position, cx)))
            .child(settle)
            .child(tracker)
            .child(
                div()
                    .h_full()
                    .h_flex()
                    .items_center()
                    .gap_1p5()
                    .pl_3()
                    .text_size(px(theme::TEXT_SMALL))
                    .when(!compact, |d| d.child(div().text_color(theme::text_muted()).child("Effort")))
                    .child(div().text_color(theme::text()).child(label)),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn levels() -> Vec<String> {
        ["low", "medium", "high", "max"].map(String::from).to_vec()
    }

    #[core::prelude::v1::test]
    fn default_effort_has_no_position() {
        assert_eq!(level_position(&levels(), ""), None);
        assert_eq!(level_position(&levels(), "low"), Some(0.0));
        assert_eq!(level_position(&levels(), "max"), Some(1.0));
    }

    #[core::prelude::v1::test]
    fn pointer_snaps_to_the_nearest_level() {
        assert_eq!(nearest_level(4, -0.3), 0);
        assert_eq!(nearest_level(4, 0.4), 1);
        assert_eq!(nearest_level(4, 0.6), 2);
        assert_eq!(nearest_level(4, 1.4), 3);
        assert_eq!(nearest_level(0, 0.5), 0);
    }

    #[core::prelude::v1::test]
    fn stops_match_the_pointer_at_both_widths() {
        for w in [160.0, 300.0] {
            assert_eq!(position_at(label_width(w), w), 0.0);
            assert!((position_at(w - END_PAD, w) - 1.0).abs() < 1e-5);
        }
    }

    #[core::prelude::v1::test]
    fn braid_starts_at_medium_and_gets_denser() {
        let counts = |names: &[&str]| {
            let levels: Vec<String> = names.iter().map(|l| l.to_string()).collect();
            let n = levels.len();
            (0..n).map(|ix| strands(n, first_braided(&levels), ix as f32 / (n - 1) as f32)).collect::<Vec<_>>()
        };
        assert_eq!(counts(&["low", "medium", "high", "max"]), [0, 1, 2, 3]);
        assert_eq!(counts(&["minimal", "low", "medium", "high", "xhigh"]), [0, 0, 1, 2, 3]);
        assert_eq!(strands(0, 1, 0.0), 0);
    }

    #[core::prelude::v1::test]
    fn braid_loops_and_stays_inside_the_track() {
        for i in 0..=50 {
            let u = i as f32 / 50.0;
            assert!((strand_offset(u, 0.0, 4.0, 1, 3) - strand_offset(u, 1.0, 4.0, 1, 3)).abs() < 1e-3);
            assert!(strand_offset(u, 0.3, 4.0, 2, 3).abs() <= 1.0);
        }
        assert_eq!(strand_offset(0.0, 0.2, 4.0, 0, 3), 0.0);
    }
}
