//! Isolated "Working Ns" indicator. Ticks once a second without notifying the
//! transcript or the composer.

use std::time::{Duration, Instant};

use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::{Sizable as _, StyledExt as _};
use gpui_kit::*;

use crate::session::Status;
use crate::theme;

pub struct WorkingIndicator {
    status: Status,
    started: Option<Instant>,
    empty: bool,
    _ticker: Option<Task<()>>,
}

impl WorkingIndicator {
    pub fn new() -> Self {
        Self { status: Status::Empty, started: None, empty: true, _ticker: None }
    }

    pub fn sync(&mut self, status: Status, empty: bool, cx: &mut Context<Self>) {
        let was_working = self.status == Status::Working;
        self.status = status;
        self.empty = empty;
        if status == Status::Working {
            if self.started.is_none() {
                self.started = Some(Instant::now());
            }
            if self._ticker.is_none() {
                self._ticker = Some(cx.spawn(async move |this, cx| {
                    loop {
                        cx.background_executor().timer(Duration::from_secs(1)).await;
                        let alive = this.update(cx, |w, cx| {
                            if w.status == Status::Working {
                                cx.notify();
                                true
                            } else {
                                false
                            }
                        });
                        if !alive.unwrap_or(false) {
                            break;
                        }
                    }
                }));
            }
        } else if status != Status::WaitingApproval {
            self.started = None;
            self._ticker = None;
        }
        if was_working || status == Status::Working || status == Status::Starting {
            cx.notify();
        }
    }
}

impl Render for WorkingIndicator {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let show = matches!(self.status, Status::Working)
            || (self.status == Status::Starting && self.empty);
        if !show {
            return div().into_any_element();
        }
        let text = match (self.status, self.started) {
            (Status::Working, Some(t)) if t.elapsed().as_secs() > 0 => {
                format!("Working {}s", t.elapsed().as_secs())
            }
            (Status::Starting, _) => "Starting".to_string(),
            _ => "Working".to_string(),
        };
        div()
            .h_flex()
            .gap_2()
            .items_center()
            .px_6()
            .pb_2()
            .w_full()
            .max_w(px(theme::CONTENT_MAX_W))
            .text_size(px(theme::TEXT_UI))
            .text_color(theme::text_faint())
            .child(div().size(px(12.)).child(Spinner::new().xsmall().color(theme::text_faint())))
            .child(text)
            .into_any_element()
    }
}
