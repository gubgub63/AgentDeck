//! Live activity row: the project avatar beside a muted line of what the chat is doing.
//! Hidden completely when the turn is idle or canceled.

use gpui_kit::component::StyledExt as _;
use gpui_kit::*;

use crate::avatar::{self, AvatarCue};
use crate::session::Status;
use crate::theme;

pub struct WorkingIndicator {
    label: Option<String>,
    avatar_key: String,
}

impl WorkingIndicator {
    pub fn new() -> Self {
        Self { label: None, avatar_key: String::new() }
    }

    pub fn sync(&mut self, _status: Status, label: Option<String>, avatar_key: String, cx: &mut Context<Self>) {
        let changed = self.label != label || self.avatar_key != avatar_key;
        self.label = label;
        self.avatar_key = avatar_key;
        if changed {
            cx.notify();
        }
    }
}

/// Tilted 19px avatar beside a muted live status line. Shared by chat panes and Master.
pub fn activity_row(kind: avatar::AvatarKind, label: impl Into<SharedString>) -> impl IntoElement {
    div()
        .h_flex()
        .gap_2()
        .items_center()
        .px_6()
        .pb_2()
        .w_full()
        .max_w(px(theme::CONTENT_MAX_W))
        .child(
            div()
                .flex_none()
                .size(px(avatar::ACTIVITY_AVATAR_SIZE))
                .child(avatar::render_at(
                    kind,
                    avatar::working_activity_pose(),
                    AvatarCue::Working,
                    avatar::ACTIVITY_AVATAR_SIZE,
                )),
        )
        .child(
            div()
                .min_w_0()
                .truncate()
                .text_size(px(theme::TEXT_UI))
                .text_color(theme::text_muted())
                .child(label.into()),
        )
}

impl Render for WorkingIndicator {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let Some(label) = self.label.clone() else {
            return div().into_any_element();
        };
        let kind = avatar::avatar_for_key(&self.avatar_key);
        activity_row(kind, label).into_any_element()
    }
}
