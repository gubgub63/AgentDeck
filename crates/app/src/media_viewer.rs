//! Images and videos open here, over the whole window, never in Preview or another app.
//!
//! Images are drawn by GPUI. Videos are played by macOS's own player view (picture, sound,
//! controls), placed inside our window; so are the few image formats GPUI cannot decode.

use crate::i18n::t;
use std::path::{Path, PathBuf};

use gpui_kit::component::StyledExt as _;
use gpui_kit::*;

use crate::theme;
use crate::ui::{self, icon};

actions!(media_viewer, [CloseMedia]);

const CONTEXT: &str = "MediaViewer";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MediaKind {
    Image,
    /// An image only macOS can decode.
    SystemImage,
    Video,
}

/// What `path` is, from its extension, or `None` when it is neither an image nor a video.
pub fn kind_of(path: &Path) -> Option<MediaKind> {
    match path.extension()?.to_str()?.to_ascii_lowercase().as_str() {
        "png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp" | "svg" | "tif" | "tiff" | "ico" => Some(MediaKind::Image),
        "heic" | "heif" | "avif" | "icns" => Some(MediaKind::SystemImage),
        "mp4" | "m4v" | "mov" | "webm" | "mkv" | "avi" | "mpg" | "mpeg" => Some(MediaKind::Video),
        _ => None,
    }
}

enum Content {
    Image,
    #[cfg(target_os = "macos")]
    Native(native::Media),
    Unreadable,
}

struct Shown {
    path: PathBuf,
    content: Content,
}

pub struct MediaViewer {
    shown: Option<Shown>,
    focus: FocusHandle,
    /// What had the keyboard before the viewer opened.
    focus_before: Option<FocusHandle>,
}

struct Current(WeakEntity<MediaViewer>);
impl Global for Current {}

/// Show the image or video at `path` in the window's viewer.
pub fn open(path: &Path, window: &mut Window, cx: &mut App) {
    let Some(viewer) = cx.try_global::<Current>().and_then(|c| c.0.upgrade()) else { return };
    viewer.update(cx, |v, cx| v.show(path.to_path_buf(), window, cx));
}

impl MediaViewer {
    /// The viewer that [`open`] uses from now on.
    pub fn new(cx: &mut App) -> Entity<Self> {
        cx.bind_keys([KeyBinding::new("escape", CloseMedia, Some(CONTEXT))]);
        let viewer = cx.new(|cx| Self { shown: None, focus: cx.focus_handle(), focus_before: None });
        cx.set_global(Current(viewer.downgrade()));
        viewer
    }

    fn show(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let Some(kind) = kind_of(&path) else { return };
        if self.shown.is_none() {
            self.focus_before = window.focused(cx);
        }
        let content = match kind {
            _ if !path.is_file() => Content::Unreadable,
            MediaKind::Image => Content::Image,
            #[cfg(target_os = "macos")]
            _ => native::Media::open(&path, kind, window, cx).map_or(Content::Unreadable, Content::Native),
            #[cfg(not(target_os = "macos"))]
            _ => Content::Unreadable,
        };
        let focus = match &content {
            // The player takes the keyboard: space plays and pauses.
            #[cfg(target_os = "macos")]
            Content::Native(media) => media.view.focus_handle(cx),
            _ => self.focus.clone(),
        };
        self.shown = Some(Shown { path, content });
        window.focus(&focus, cx);
        cx.notify();
    }

    fn close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // Dropping a video stops it.
        self.shown = None;
        if let Some(focus) = self.focus_before.take() {
            window.focus(&focus, cx);
        }
        cx.notify();
    }
}

fn unreadable() -> AnyElement {
    div()
        .debug_selector(|| "media-unreadable".into())
        .size_full()
        .h_flex()
        .items_center()
        .justify_center()
        .text_color(theme::text_muted())
        .child(t("Ce fichier est introuvable ou son format ne peut pas être lu.", "This file was not found or its format cannot be read."))
        .into_any_element()
}

impl Render for MediaViewer {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(shown) = &self.shown else { return div().into_any_element() };
        let name = shown.path.file_name().unwrap_or_default().to_string_lossy().into_owned();
        let content = match &shown.content {
            // Out of the layout, or a tall image would stretch the card instead of shrinking.
            Content::Image => img(shown.path.clone())
                .absolute()
                .inset_0()
                .size_full()
                .object_fit(ObjectFit::ScaleDown)
                .with_fallback(unreadable)
                .into_any_element(),
            #[cfg(target_os = "macos")]
            Content::Native(media) => media.view.clone().into_any_element(),
            Content::Unreadable => unreadable(),
        };
        ui::backdrop("media-viewer")
            // Clear of the window buttons.
            .pt(px(44.))
            .debug_selector(|| "media-viewer".into())
            .track_focus(&self.focus)
            .key_context(CONTEXT)
            .on_action(cx.listener(|this, _: &CloseMedia, window, cx| this.close(window, cx)))
            // Listeners of the app below must not see these clicks.
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(cx.listener(|this, _, window, cx| this.close(window, cx)))
            .child(
                ui::floating(div())
                    .size_full()
                    .v_flex()
                    .overflow_hidden()
                    .child(
                        div()
                            .flex_none()
                            .h(px(40.))
                            .pl_4()
                            .pr_2()
                            .h_flex()
                            .items_center()
                            .gap_2()
                            .child(div().flex_1().min_w_0().truncate().text_color(theme::text_muted()).child(name))
                            .child(
                                ui::icon_button("media-close", "x", t("Fermer", "Close"))
                                    .debug_selector(|| "media-close".into())
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        cx.stop_propagation();
                                        this.close(window, cx);
                                    })),
                            ),
                    )
                    .child(
                        div()
                            .id("media-content")
                            .relative()
                            .flex_1()
                            .min_h_0()
                            .w_full()
                            .on_click(|_, _, cx| cx.stop_propagation())
                            .child(content),
                    ),
            )
            .into_any_element()
    }
}

/// Tile for a file that cannot be drawn as a thumbnail: its name beside an icon.
pub fn tile(path: &Path, kind: MediaKind) -> Div {
    let name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
    div()
        .h_flex()
        .items_center()
        .gap_2()
        .max_w(px(360.))
        .h(px(44.))
        .px_3()
        .rounded(px(8.))
        .bg(theme::bg_field())
        .text_size(px(theme::TEXT_UI))
        .text_color(theme::text())
        .child(icon(if kind == MediaKind::Video { "play" } else { "image" }).size_4().flex_none())
        .child(div().min_w_0().truncate().child(name))
}

#[cfg(target_os = "macos")]
mod native {
    use std::path::Path;
    use std::ptr::NonNull;

    use gpui_kit::{App, NativeView, Window};
    use objc2::rc::Retained;
    use objc2::runtime::AnyObject;
    use objc2::{class, msg_send, MainThreadMarker};
    use objc2_foundation::{NSString, NSURL};

    use super::MediaKind;

    #[link(name = "AVFoundation", kind = "framework")]
    unsafe extern "C" {}
    #[link(name = "AVKit", kind = "framework")]
    unsafe extern "C" {}

    /// `AVPlayerViewControlsStyleFloating`.
    const FLOATING_CONTROLS: isize = 2;

    /// A macOS view showing one file, and its player when it is a video.
    pub struct Media {
        pub view: NativeView,
        player: Option<Retained<AnyObject>>,
    }

    impl Media {
        /// `None` when macOS cannot read the file.
        pub fn open(path: &Path, kind: MediaKind, window: &mut Window, cx: &mut App) -> Option<Self> {
            // AppKit views exist on the main thread only; tests run on others.
            MainThreadMarker::new()?;
            let path = NSString::from_str(path.to_str()?);
            // SAFETY: documented AppKit, AVFoundation and AVKit calls with their documented types,
            // on the main thread. The new view is in no hierarchy, and only GPUI places it.
            unsafe {
                let (view, player) = if kind == MediaKind::Video { player_view(&path)? } else { (image_view(&path)?, None) };
                let view = NativeView::new(NonNull::from(&*view).cast(), window, cx).ok()?;
                Some(Self { view, player })
            }
        }
    }

    impl Drop for Media {
        fn drop(&mut self) {
            if let Some(player) = &self.player {
                // SAFETY: `player` is an `AVPlayer`. Without this the sound can outlive the view.
                let _: () = unsafe { msg_send![player, pause] };
            }
        }
    }

    /// An `AVPlayerView` already playing the file.
    unsafe fn player_view(path: &NSString) -> Option<(Retained<AnyObject>, Option<Retained<AnyObject>>)> {
        unsafe {
            let url = NSURL::fileURLWithPath(path);
            let asset: Retained<AnyObject> =
                msg_send![class!(AVURLAsset), URLAssetWithURL: &*url, options: None::<&AnyObject>];
            let playable: bool = msg_send![&asset, isPlayable];
            if !playable {
                return None;
            }
            let item: Retained<AnyObject> = msg_send![class!(AVPlayerItem), playerItemWithAsset: &*asset];
            let player: Retained<AnyObject> = msg_send![class!(AVPlayer), playerWithPlayerItem: &*item];
            let view: Retained<AnyObject> = msg_send![class!(AVPlayerView), new];
            let _: () = msg_send![&view, setControlsStyle: FLOATING_CONTROLS];
            let _: () = msg_send![&view, setPlayer: &*player];
            let _: () = msg_send![&player, play];
            Some((view, Some(player)))
        }
    }

    /// An `NSImageView`, which shrinks large images to fit.
    unsafe fn image_view(path: &NSString) -> Option<Retained<AnyObject>> {
        unsafe {
            let image: Option<Retained<AnyObject>> =
                msg_send![msg_send![class!(NSImage), alloc], initWithContentsOfFile: path];
            let view: Retained<AnyObject> = msg_send![class!(NSImageView), imageViewWithImage: &*image?];
            Some(view)
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::{kind_of, MediaKind};

    #[test]
    fn media_is_recognized_by_extension() {
        assert_eq!(kind_of(Path::new("/a/Shot.PNG")), Some(MediaKind::Image));
        assert_eq!(kind_of(Path::new("photo.heic")), Some(MediaKind::SystemImage));
        assert_eq!(kind_of(Path::new("clip.MOV")), Some(MediaKind::Video));
        assert_eq!(kind_of(Path::new("notes.md")), None);
        assert_eq!(kind_of(Path::new("png")), None);
    }
}
