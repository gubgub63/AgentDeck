//! Images and videos open here, over the whole window, never in Preview or another app.
//!
//! Images are drawn by GPUI. Videos are played by macOS's own player view (picture, sound,
//! controls), placed inside our window; so are the few image formats GPUI cannot decode.
//! On Windows a WebView2 view does that part, and says when it cannot read a file.

use crate::i18n::t;
use std::path::{Path, PathBuf};

use gpui_kit::component::StyledExt as _;
#[cfg(all(windows, not(test)))]
use gpui_kit::prelude::FluentBuilder as _;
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
    #[cfg(any(target_os = "macos", all(windows, not(test))))]
    Native(native::Media),
    /// Why Windows cannot show it: another app may.
    #[cfg(all(windows, not(test)))]
    Refused(String),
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
            #[cfg(all(windows, not(test)))]
            _ => self.open_native(&path, kind, window, cx),
            #[cfg(not(any(target_os = "macos", all(windows, not(test)))))]
            _ => Content::Unreadable,
        };
        let focus = match &content {
            // The player takes the keyboard: space plays and pauses.
            #[cfg(any(target_os = "macos", all(windows, not(test))))]
            Content::Native(media) => media.view.focus_handle(cx),
            _ => self.focus.clone(),
        };
        self.shown = Some(Shown { path, content });
        window.focus(&focus, cx);
        cx.notify();
    }

    /// The view of `path`, and the wait for it to say it cannot read it.
    #[cfg(all(windows, not(test)))]
    fn open_native(&mut self, path: &Path, kind: MediaKind, window: &mut Window, cx: &mut Context<Self>) -> Content {
        let (send, mut events) = tokio::sync::mpsc::unbounded_channel();
        let media = match native::Media::open(path, kind, send, window, cx) {
            Ok(media) => media,
            Err(why) => return Content::Refused(why),
        };
        let asked = path.to_path_buf();
        cx.spawn_in(window, async move |this, cx| {
            while let Some(event) = events.recv().await {
                let crate::browser::Event::Failed(why) = event else { continue };
                this.update_in(cx, |this, window, cx| {
                    if let Some(shown) = this.shown.as_mut().filter(|s| s.path == asked) {
                        shown.content = Content::Refused(why);
                        window.focus(&this.focus, cx);
                        cx.notify();
                    }
                })
                .ok();
                break;
            }
        })
        .detach();
        Content::Native(media)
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

/// A file the viewer cannot show: the app Windows has for it can.
#[cfg(all(windows, not(test)))]
fn refused(why: &str, path: &Path) -> AnyElement {
    let file = path.to_path_buf();
    div()
        .size_full()
        .v_flex()
        .items_center()
        .justify_center()
        .gap_3()
        .p_6()
        .child(div().text_center().text_color(theme::text_muted()).child(why.to_string()))
        .when(why == crate::browser::no_runtime(), |d| {
            d.child(ui::outline_button("media-runtime", t("Télécharger WebView2", "Download WebView2")).on_click(|_, _, cx| cx.open_url(crate::browser::RUNTIME_DOWNLOAD)))
        })
        .child(ui::outline_button("media-outside", t("Ouvrir avec l'application par défaut", "Open with the default app")).on_click(move |_, _, _| {
            let _ = agentdeck_core::platform::windows::open(&file);
        }))
        .into_any_element()
}

/// `name` in an address: everything but plain characters is encoded, so that it holds in HTML and in
/// a content security policy too.
#[cfg(any(windows, test))]
fn encoded_name(name: &str) -> String {
    name.bytes()
        .map(|b| if b.is_ascii_alphanumeric() || b"-._~".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") })
        .collect()
}

/// The page that shows the file at `url` and nothing else. It speaks up when it cannot.
#[cfg(any(windows, test))]
fn media_page(url: &str, video: bool, background: &str) -> String {
    let element = if video {
        format!("<video id=m src=\"{url}\" controls autoplay controlslist=\"nodownload\"></video>")
    } else {
        format!("<img id=m src=\"{url}\" alt=\"\">")
    };
    let fit = if video { "contain" } else { "scale-down" };
    // A video without a picture is a codec that Windows lacks.
    let ready = if video { "m.onloadedmetadata = () => { if (!m.videoWidth) { m.pause(); no(); } };" } else { "" };
    format!(
        "<!doctype html><meta charset=\"utf-8\">\
         <meta http-equiv=\"Content-Security-Policy\" content=\"default-src 'none'; media-src {url}; img-src {url}; style-src 'unsafe-inline'; script-src 'nonce-deck'\">\
         <style>html,body{{margin:0;height:100%;overflow:hidden;background:{background}}}#m{{width:100%;height:100%;object-fit:{fit}}}</style>\
         <body>{element}<script nonce=\"deck\">const m = document.getElementById('m'); const no = () => chrome.webview.postMessage('unreadable'); m.onerror = no; {ready} m.focus();\
         if (m.error || (m.complete && m.naturalWidth === 0)) no();</script>"
    )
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
            #[cfg(any(target_os = "macos", all(windows, not(test))))]
            Content::Native(media) => media.view.clone().into_any_element(),
            #[cfg(all(windows, not(test)))]
            Content::Refused(why) => refused(why, &shown.path),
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

#[cfg(all(windows, not(test)))]
mod native {
    use std::path::Path;

    use gpui_kit::{App, Window};
    use tokio::sync::mpsc::UnboundedSender;

    use super::{MediaKind, encoded_name, media_page};
    use crate::webview::{Kind, MEDIA_HOST, WebView};

    /// A WebView2 view showing one file. Dropping it closes it, and the sound with it.
    pub struct Media {
        pub view: WebView,
    }

    impl Media {
        pub fn open(path: &Path, kind: MediaKind, events: UnboundedSender<crate::browser::Event>, window: &mut Window, cx: &mut App) -> Result<Self, String> {
            let unreadable = || crate::i18n::t("Ce fichier ne peut pas être lu.", "This file cannot be read.").to_string();
            let full = std::path::absolute(path).map_err(|_| unreadable())?;
            let folder = full.parent().and_then(Path::to_str).ok_or_else(unreadable)?.to_string();
            let name = full.file_name().and_then(|n| n.to_str()).ok_or_else(unreadable)?;
            let url = format!("https://{MEDIA_HOST}/{}", encoded_name(name));
            let background = if crate::theme::is_dark() { "#1c1c1e" } else { "#ffffff" };
            let html = media_page(&url, kind == MediaKind::Video, background);
            let view = WebView::open(Kind::Media { folder, html }, events, window, cx)?;
            Ok(Self { view })
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::{kind_of, MediaKind};

    #[test]
    fn a_media_page_takes_one_file_and_any_name() {
        let name = super::encoded_name("é \"a\" <b>;'#?%.mp4");
        assert_eq!(name, "%C3%A9%20%22a%22%20%3Cb%3E%3B%27%23%3F%25.mp4");
        let url = format!("https://host/{name}");
        let page = super::media_page(&url, true, "#000");
        assert!(page.contains(&format!("default-src 'none'; media-src {url};")) && page.contains(&format!("<video id=m src=\"{url}\"")));
        assert!(super::media_page(&url, false, "#000").contains("<img id=m"));
    }

    #[test]
    fn media_is_recognized_by_extension() {
        assert_eq!(kind_of(Path::new("/a/Shot.PNG")), Some(MediaKind::Image));
        assert_eq!(kind_of(Path::new("photo.heic")), Some(MediaKind::SystemImage));
        assert_eq!(kind_of(Path::new("clip.MOV")), Some(MediaKind::Video));
        assert_eq!(kind_of(Path::new("notes.md")), None);
        assert_eq!(kind_of(Path::new("png")), None);
    }
}
