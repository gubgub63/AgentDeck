//! A WebView2 view inside the GPUI window: the browser panel and the media viewer of Windows.
//!
//! GPUI draws through DirectComposition under its child windows, so a WebView2 child window is above
//! everything GPUI draws. While something else covers its place (menu, dialog, palette, viewer), the
//! child window is parked out of sight and a picture of it is drawn by GPUI instead.
//!
//! WebView2 is only called from a task of the main thread that holds no GPUI borrow: the rest sends
//! it commands, which wait there until the view is ready.

use std::cell::{Cell, RefCell};
use std::ffi::c_void;
use std::rc::Rc;
use std::result::Result;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui_kit::*;
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use serde_json::{Value, json};
use tokio::sync::{mpsc, oneshot};
use webview2_com::Microsoft::Web::WebView2::Win32::*;
use webview2_com::*;
use windows::Win32::Foundation::{HWND, LPARAM, RECT, WPARAM};
use windows::Win32::System::Com::{STATFLAG_NONAME, STATSTG, STREAM_SEEK_SET};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, GetKeyState, MAPVK_VK_TO_CHAR, MapVirtualKeyW, SetFocus, VK_CONTROL, VK_ESCAPE, VK_LBUTTON, VK_MBUTTON, VK_MENU, VK_RBUTTON, VK_SHIFT};
use windows::Win32::UI::Shell::SHCreateMemStream;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{HSTRING, Interface as _, PCWSTR, PWSTR};

use crate::browser::{Event, PageState, World};
use crate::i18n::t;

const HELPERS: &str = include_str!("browser/helpers.js");
const CONSOLE: &str = include_str!("browser/console.js");
/// What `console.js` and `helpers.js` call to reach the app.
const CONSOLE_SHIM: &str = "if (window.chrome?.webview) { const post = chrome.webview.postMessage.bind(chrome.webview); Object.defineProperty(window, 'webkit', { configurable: true, value: { messageHandlers: { deckConsole: { postMessage: post } } } }); }\n";
const PICK_SHIM: &str = "globalThis.webkit = { messageHandlers: { deckPick: { postMessage: (s) => globalThis.deckPick(s) } } };\n";
/// Name of the isolated world of `helpers.js`: the page sees neither it nor its binding.
const WORLD: &str = "agentdeck";
pub const MEDIA_HOST: &str = "media.agentdeck.example";
/// The same for every view, as they share one user data folder. Autoplay as in WebKit on macOS; a
/// parked view must go on drawing for its pictures.
const ARGUMENTS: &str = "--autoplay-policy=no-user-gesture-required --disable-features=CalculateNativeWinOcclusion";
const PATIENCE: Duration = Duration::from_secs(30);

pub enum Kind {
    Page,
    /// One file of `folder`, shown by the page `html`.
    Media { folder: String, html: String },
}

enum Command {
    Load(String),
    Back,
    Forward,
    Reload,
    Stop,
    Zoom(f32),
    Run(String, World, oneshot::Sender<Result<String, String>>),
    Picture(oneshot::Sender<Result<Vec<u8>, String>>),
    AgentActs(Duration),
    /// Where GPUI drew the view in the last frame.
    Place { rect: RECT, covered: bool, focused: bool },
    Hide,
    Moved,
    GotFocus,
    Key(Keystroke),
    Dialog(ICoreWebView2ScriptDialogOpeningEventArgs, ICoreWebView2Deferral),
    Close,
}

/// What the callbacks of WebView2 and the handles of the app read and write.
struct Shared {
    events: mpsc::UnboundedSender<Event>,
    commands: mpsc::UnboundedSender<Command>,
    state: RefCell<PageState>,
    /// Width of the view, in GPUI pixels.
    width: Cell<f32>,
    agent_until: Cell<Option<Instant>>,
    has_focus: Cell<bool>,
    /// Execution context of the isolated world in the current document.
    own: Cell<Option<i64>>,
    /// The browser process is gone: the next address needs a new view.
    dead: Cell<bool>,
    /// Stands for the view while it is parked.
    picture: RefCell<Option<Arc<Image>>>,
    /// Top left of the app window on screen.
    origin: Cell<(i32, i32)>,
}

impl Shared {
    fn agent(&self) -> bool {
        self.agent_until.get().is_some_and(|until| until > Instant::now())
    }

    fn warn(&self, text: String) {
        self.events.send(Event::Console(json!({"level": "warn", "text": text}).to_string())).ok();
    }
}

struct Inner {
    shared: Rc<Shared>,
    focus: FocusHandle,
    parent: HWND,
}

impl Drop for Inner {
    fn drop(&mut self) {
        self.shared.commands.send(Command::Close).ok();
    }
}

/// A handle on one view. The view closes when the last one is dropped.
#[derive(Clone)]
pub struct WebView(Rc<Inner>);

/// Whether the WebView2 Runtime is installed.
pub fn installed() -> bool {
    let mut version = PWSTR::null();
    // SAFETY: a plain query of the loader; the string it gives is freed by `take_pwstr`.
    let found = unsafe { GetAvailableCoreWebView2BrowserVersionString(PCWSTR::null(), &mut version) }.is_ok();
    found && !take_pwstr(version).is_empty()
}

impl WebView {
    /// A web page of the browser panel.
    pub fn new(events: mpsc::UnboundedSender<Event>, window: &mut Window, cx: &mut App) -> Result<Self, String> {
        Self::open(Kind::Page, events, window, cx)
    }

    pub fn open(kind: Kind, events: mpsc::UnboundedSender<Event>, window: &mut Window, cx: &mut App) -> Result<Self, String> {
        if !installed() {
            return Err(crate::browser::no_runtime().into());
        }
        let handle = HasWindowHandle::window_handle(&*window).map_err(|e| e.to_string())?;
        let RawWindowHandle::Win32(handle) = handle.as_raw() else { return Err("not a Windows window".into()) };
        let parent = HWND(handle.hwnd.get() as *mut c_void);
        let (commands, receiver) = mpsc::unbounded_channel();
        let shared = Rc::new(Shared {
            events,
            commands,
            state: RefCell::default(),
            width: Cell::new(1280.0),
            agent_until: Cell::default(),
            has_focus: Cell::default(),
            own: Cell::default(),
            dead: Cell::default(),
            picture: RefCell::default(),
            origin: Cell::default(),
        });
        let focus = cx.focus_handle();
        let driven = Driven {
            kind,
            shared: shared.clone(),
            parent,
            scale: window.scale_factor(),
            window: Window::window_handle(window),
            focus: focus.clone(),
        };
        cx.spawn(async move |cx| driven.run(receiver, cx).await).detach();
        Ok(Self(Rc::new(Inner { shared, focus, parent })))
    }

    fn send(&self, command: Command) {
        self.0.shared.commands.send(command).ok();
    }

    pub fn native(&self) -> Self {
        self.clone()
    }

    pub fn width(&self) -> f32 {
        self.0.shared.width.get()
    }

    pub fn load(&self, url: &str) -> bool {
        if url.contains(char::is_whitespace) || !url.contains(':') {
            return false;
        }
        self.0.shared.state.borrow_mut().loading = true;
        self.send(Command::Load(url.to_string()));
        true
    }

    pub fn back(&self) {
        self.send(Command::Back);
    }

    pub fn forward(&self) {
        self.send(Command::Forward);
    }

    pub fn reload(&self) {
        self.send(Command::Reload);
    }

    pub fn stop(&self) {
        self.send(Command::Stop);
    }

    pub fn zoom(&self, zoom: f32) {
        self.send(Command::Zoom(zoom));
    }

    pub fn state(&self) -> PageState {
        // Asked often: the moment to notice that the window moved, which WebView2 has to be told.
        let mut rect = RECT::default();
        // SAFETY: reads the place of our own window into a local.
        if unsafe { GetWindowRect(self.0.parent, &mut rect) }.is_ok() && self.0.shared.origin.replace((rect.left, rect.top)) != (rect.left, rect.top) {
            self.send(Command::Moved);
        }
        self.0.shared.state.borrow().clone()
    }

    pub fn agent_acts(&self, time: Duration) {
        self.0.shared.agent_until.set(Some(Instant::now() + time));
        self.send(Command::AgentActs(time));
    }

    pub fn run(&self, body: &str, world: World) -> oneshot::Receiver<Result<String, String>> {
        let (send, answer) = oneshot::channel();
        self.send(Command::Run(body.to_string(), world, send));
        answer
    }

    pub fn picture(&self) -> oneshot::Receiver<Result<Vec<u8>, String>> {
        let (send, answer) = oneshot::channel();
        self.send(Command::Picture(send));
        answer
    }
}

impl Focusable for WebView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.0.focus.clone()
    }
}

impl IntoElement for WebView {
    type Element = Div;

    fn into_element(self) -> Div {
        let picture = self.0.shared.picture.borrow().clone();
        div()
            .track_focus(&self.0.focus)
            .size_full()
            .relative()
            .bg(white())
            .children(picture.map(|p| img(p).absolute().inset_0().size_full().object_fit(ObjectFit::Fill)))
            .child(div().absolute().inset_0().child(Place(self)))
    }
}

/// Follows where the view is drawn, and whether something is drawn over it.
struct Place(WebView);

/// Kept by GPUI as long as the view is drawn: its end parks the view.
struct Drawn(mpsc::UnboundedSender<Command>);

impl Drop for Drawn {
    fn drop(&mut self) {
        self.0.send(Command::Hide).ok();
    }
}

impl Element for Place {
    type RequestLayoutState = ();
    type PrepaintState = Hitbox;

    fn id(&self) -> Option<ElementId> {
        Some(ElementId::Name(format!("webview-{:p}", Rc::as_ptr(&self.0.0)).into()))
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(&mut self, _: Option<&GlobalElementId>, _: Option<&InspectorElementId>, window: &mut Window, cx: &mut App) -> (LayoutId, ()) {
        let mut style = Style::default();
        style.size.width = relative(1.).into();
        style.size.height = relative(1.).into();
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(&mut self, _: Option<&GlobalElementId>, _: Option<&InspectorElementId>, bounds: Bounds<Pixels>, _: &mut (), window: &mut Window, _: &mut App) -> Hitbox {
        window.insert_hitbox(bounds, HitboxBehavior::BlockMouse)
    }

    fn paint(&mut self, id: Option<&GlobalElementId>, _: Option<&InspectorElementId>, _: Bounds<Pixels>, _: &mut (), hitbox: &mut Hitbox, window: &mut Window, _: &mut App) {
        let commands = self.0.0.shared.commands.clone();
        let Some(id) = id else { return };
        window.with_element_state(id, |drawn: Option<Drawn>, _| ((), drawn.unwrap_or_else(|| Drawn(commands.clone()))));
        let (hitbox, focus, shared) = (hitbox.clone(), self.0.0.focus.clone(), self.0.0.shared.clone());
        let shown = hitbox.bounds.intersect(&window.content_mask().bounds);
        // Once this frame is whole, what was drawn over the view is known.
        window.on_next_frame(move |window, cx| {
            let scale = window.scale_factor();
            let (left, top) = (f32::from(shown.origin.x), f32::from(shown.origin.y));
            let (width, height) = (f32::from(shown.size.width), f32::from(shown.size.height));
            if width < 1.0 || height < 1.0 {
                commands.send(Command::Hide).ok();
                return;
            }
            shared.width.set(width);
            // Inset: the handle that resizes the panel reaches a few pixels into it.
            let samples = |from: f32, size: f32| {
                let inner = (size - 12.0).max(0.0);
                let steps = (inner / 20.0).ceil().max(1.0) as usize;
                (0..=steps).map(move |i| from + 6.0_f32.min(size / 2.0) + inner * i as f32 / steps as f32)
            };
            let covered = cx.has_active_drag()
                || samples(left, width).any(|x| samples(top, height).any(|y| !hitbox.is_hovered_at(point(px(x), px(y)), window)));
            let at = |v: f32| (v * scale).round() as i32;
            let rect = RECT { left: at(left), top: at(top), right: at(left + width), bottom: at(top + height) };
            commands.send(Command::Place { rect, covered, focused: focus.is_focused(window) }).ok();
        });
    }
}

// ---- the task that owns the view ------------------------------------------------------------

struct Driven {
    kind: Kind,
    shared: Rc<Shared>,
    parent: HWND,
    scale: f32,
    window: AnyWindowHandle,
    focus: FocusHandle,
}

#[derive(Clone)]
struct Host {
    controller: ICoreWebView2Controller,
    view: ICoreWebView2,
}

fn error(e: windows::core::Error) -> String {
    e.message()
}

/// Wait for a callback of WebView2, without pumping anything.
async fn answered<T>(answer: oneshot::Receiver<T>, cx: &AsyncApp) -> Result<T, String> {
    let timer = cx.background_executor().timer(PATIENCE);
    tokio::select! {
        value = answer => value.map_err(|_| "WebView2 did not answer".to_string()),
        _ = timer => Err("WebView2 did not answer in time".to_string()),
    }
}

/// A string WebView2 allocates for us.
fn text(read: impl FnOnce(*mut PWSTR) -> windows::core::Result<()>) -> String {
    let mut value = PWSTR::null();
    let _ = read(&mut value);
    take_pwstr(value)
}

impl Driven {
    async fn run(self, mut commands: mpsc::UnboundedReceiver<Command>, cx: &mut AsyncApp) {
        let mut host = self.create(cx).await;
        if let Err(why) = &host {
            self.shared.events.send(Event::Failed(why.clone())).ok();
        }
        let size = (1280.0 * self.scale, 800.0 * self.scale);
        let mut size = (size.0 as i32, size.1 as i32);
        // Where the view is when on screen.
        let mut shown: Option<RECT> = None;
        let mut gpui_focused = false;
        let mut zoomed = 1.0;
        if let Ok(host) = &host {
            park(host, size);
        }
        while let Some(command) = commands.recv().await {
            if matches!(command, Command::Load(_)) && self.shared.dead.replace(false) {
                host = self.create(cx).await;
                shown = None;
                zoomed = 1.0;
            }
            let host = match &host {
                Ok(host) => host,
                Err(why) => match command {
                    Command::Load(_) => {
                        self.shared.state.borrow_mut().loading = false;
                        self.shared.events.send(Event::Failed(why.clone())).ok();
                        continue;
                    }
                    Command::Run(_, _, answer) => {
                        answer.send(Err(why.clone())).ok();
                        continue;
                    }
                    Command::Picture(answer) => {
                        answer.send(Err(why.clone())).ok();
                        continue;
                    }
                    Command::Close => break,
                    _ => continue,
                },
            };
            // SAFETY: calls on live objects of WebView2, on the thread that made them.
            unsafe {
                match command {
                    Command::Load(url) => {
                        if let Err(e) = host.view.Navigate(&HSTRING::from(url)) {
                            self.shared.state.borrow_mut().loading = false;
                            self.shared.events.send(Event::Failed(error(e))).ok();
                        }
                    }
                    Command::Back => drop(host.view.GoBack()),
                    Command::Forward => drop(host.view.GoForward()),
                    Command::Reload => drop(host.view.Reload()),
                    Command::Stop => drop(host.view.Stop()),
                    Command::Zoom(zoom) => {
                        // Asked at each drawing.
                        if zoom != zoomed && host.controller.SetZoomFactor(f64::from(zoom)).is_ok() {
                            zoomed = zoom;
                        }
                    }
                    Command::Run(body, world, answer) => {
                        let (host, shared) = (host.clone(), self.shared.clone());
                        cx.spawn(async move |_| {
                            answer.send(evaluate(&host, &shared, &body, world).await).ok();
                        })
                        .detach();
                    }
                    Command::Picture(answer) => {
                        let view = host.view.clone();
                        cx.spawn(async move |cx| {
                            answer.send(capture(&view, cx).await).ok();
                        })
                        .detach();
                    }
                    Command::AgentActs(time) => {
                        intercept_files(host, true);
                        let (host, shared) = (host.clone(), self.shared.clone());
                        cx.spawn(async move |cx| {
                            cx.background_executor().timer(time).await;
                            if !shared.agent() {
                                intercept_files(&host, false);
                            }
                        })
                        .detach();
                    }
                    Command::Place { rect, covered, focused } => {
                        size = (rect.right - rect.left, rect.bottom - rect.top);
                        if !covered {
                            if shown != Some(rect) {
                                let _ = host.controller.SetBounds(rect);
                                let _ = host.controller.NotifyParentWindowPositionChanged();
                                shown = Some(rect);
                            }
                            self.forget_picture(cx);
                        } else if shown.take().is_some() {
                            park(host, size);
                            self.take_picture(host, cx);
                        }
                        if focused != gpui_focused {
                            gpui_focused = focused;
                            if focused && !self.shared.has_focus.get() && shown.is_some() {
                                let _ = host.controller.MoveFocus(COREWEBVIEW2_MOVE_FOCUS_REASON_PROGRAMMATIC);
                            } else if !focused && self.shared.has_focus.get() {
                                self.focus_app();
                            }
                        }
                    }
                    Command::Hide => {
                        if shown.take().is_some() {
                            park(host, size);
                        }
                        gpui_focused = false;
                        if self.shared.has_focus.get() {
                            self.focus_app();
                        }
                    }
                    Command::Moved => drop(host.controller.NotifyParentWindowPositionChanged()),
                    Command::GotFocus => {
                        // A page that takes the keyboard by itself, out of sight or under the agent.
                        let pressed = [VK_LBUTTON, VK_RBUTTON, VK_MBUTTON].iter().any(|k| GetAsyncKeyState(i32::from(k.0)) < 0);
                        if shown.is_none() || (self.shared.agent() && !pressed) {
                            self.focus_app();
                        } else {
                            let focus = self.focus.clone();
                            self.window.update(cx, |_, window, cx| window.focus(&focus, cx)).ok();
                            gpui_focused = true;
                        }
                    }
                    Command::Key(keystroke) => {
                        self.window.update(cx, |_, window, cx| window.dispatch_keystroke(keystroke, cx)).ok();
                    }
                    Command::Dialog(args, deferral) => {
                        let (parent, shared) = (self.parent, self.shared.clone());
                        cx.spawn(async move |_| dialog(parent, &shared, args, deferral)).detach();
                    }
                    Command::Close => break,
                }
            }
        }
        self.forget_picture(cx);
        if let Ok(host) = host {
            // SAFETY: the controller is ours and is not used after this.
            unsafe {
                if self.shared.has_focus.get() {
                    self.focus_app();
                }
                let _ = host.controller.Close();
            }
        }
    }

    fn focus_app(&self) {
        // SAFETY: our own window.
        unsafe { SetFocus(Some(self.parent)).ok() };
    }

    fn forget_picture(&self, cx: &mut AsyncApp) {
        let old = self.shared.picture.borrow_mut().take();
        replace_picture(self.window, old, cx);
    }

    fn take_picture(&self, host: &Host, cx: &mut AsyncApp) {
        let (view, shared, window) = (host.view.clone(), self.shared.clone(), self.window);
        cx.spawn(async move |cx| {
            if let Ok(png) = capture(&view, cx).await {
                let old = shared.picture.borrow_mut().replace(Arc::new(Image::from_bytes(ImageFormat::Png, png)));
                replace_picture(window, old, cx);
            }
        })
        .detach();
    }

    async fn create(&self, cx: &mut AsyncApp) -> Result<Host, String> {
        let folder = agentdeck_core::platform::data_dir().ok_or("no %LOCALAPPDATA% folder")?.join("webview2");
        std::fs::create_dir_all(&folder).map_err(|e| e.to_string())?;
        let options = CoreWebView2EnvironmentOptions::default();
        // SAFETY: set before the options are shared.
        unsafe { options.set_additional_browser_arguments(ARGUMENTS.into()) };
        let options: ICoreWebView2EnvironmentOptions = options.into();

        let (send, answer) = oneshot::channel();
        let done = CreateCoreWebView2EnvironmentCompletedHandler::create(Box::new(move |result, environment| {
            send.send(result.map(|()| environment)).ok();
            Ok(())
        }));
        // SAFETY: the strings outlive the call, and the handler is kept by WebView2.
        unsafe { CreateCoreWebView2EnvironmentWithOptions(PCWSTR::null(), &HSTRING::from(folder.as_os_str()), &options, &done) }.map_err(error)?;
        let environment = answered(answer, cx).await?.map_err(error)?.ok_or("no WebView2 environment")?;

        let (send, answer) = oneshot::channel();
        let done = CreateCoreWebView2ControllerCompletedHandler::create(Box::new(move |result, controller| {
            send.send(result.map(|()| controller)).ok();
            Ok(())
        }));
        // SAFETY: `parent` is the live window of the app.
        unsafe { environment.CreateCoreWebView2Controller(self.parent, &done) }.map_err(error)?;
        let controller = answered(answer, cx).await?.map_err(error)?.ok_or("no WebView2 view")?;
        // SAFETY: a live controller.
        let view = unsafe { controller.CoreWebView2() }.map_err(error)?;
        let host = Host { controller, view };
        self.set_up(&host, cx).await.map_err(error)?;
        Ok(host)
    }

    async fn set_up(&self, host: &Host, cx: &mut AsyncApp) -> windows::core::Result<()> {
        let page = matches!(self.kind, Kind::Page);
        let view = &host.view;
        let mut token = 0;
        // SAFETY: calls on live objects of WebView2; the handlers are kept by it.
        unsafe {
            let settings = view.Settings()?;
            settings.SetIsStatusBarEnabled(false)?;
            settings.SetIsZoomControlEnabled(false)?;
            settings.SetIsBuiltInErrorPageEnabled(false)?;
            settings.SetAreDefaultScriptDialogsEnabled(false)?;
            settings.SetAreDevToolsEnabled(page)?;
            settings.SetAreDefaultContextMenusEnabled(page)?;
            if let Ok(s) = settings.cast::<ICoreWebView2Settings3>() {
                s.SetAreBrowserAcceleratorKeysEnabled(false)?;
            }
            if let Ok(s) = settings.cast::<ICoreWebView2Settings4>() {
                s.SetIsPasswordAutosaveEnabled(false)?;
                s.SetIsGeneralAutofillEnabled(false)?;
            }
            if let Ok(s) = settings.cast::<ICoreWebView2Settings5>() {
                s.SetIsPinchZoomEnabled(false)?;
            }

            let shared = self.shared.clone();
            host.controller.add_GotFocus(
                &FocusChangedEventHandler::create(Box::new(move |_, _| {
                    shared.has_focus.set(true);
                    shared.commands.send(Command::GotFocus).ok();
                    Ok(())
                })),
                &mut token,
            )?;
            let shared = self.shared.clone();
            host.controller.add_LostFocus(
                &FocusChangedEventHandler::create(Box::new(move |_, _| {
                    shared.has_focus.set(false);
                    Ok(())
                })),
                &mut token,
            )?;
            let shared = self.shared.clone();
            host.controller.add_AcceleratorKeyPressed(
                &AcceleratorKeyPressedEventHandler::create(Box::new(move |_, args| {
                    let Some(args) = args else { return Ok(()) };
                    let mut kind = COREWEBVIEW2_KEY_EVENT_KIND_KEY_DOWN;
                    args.KeyEventKind(&mut kind)?;
                    if kind != COREWEBVIEW2_KEY_EVENT_KIND_KEY_DOWN && kind != COREWEBVIEW2_KEY_EVENT_KIND_SYSTEM_KEY_DOWN {
                        return Ok(());
                    }
                    let mut key = 0;
                    args.VirtualKey(&mut key)?;
                    if let Some(keystroke) = app_keystroke(key, page) {
                        args.SetHandled(true)?;
                        shared.commands.send(Command::Key(keystroke)).ok();
                    }
                    Ok(())
                })),
                &mut token,
            )?;

            let shared = self.shared.clone();
            view.add_NavigationStarting(
                &NavigationStartingEventHandler::create(Box::new(move |_, args| {
                    let Some(args) = args else { return Ok(()) };
                    let url = text(|out| args.Uri(out));
                    if !allowed(&url, page) {
                        args.SetCancel(true)?;
                    } else {
                        shared.state.borrow_mut().loading = true;
                    }
                    Ok(())
                })),
                &mut token,
            )?;
            view.add_FrameNavigationStarting(
                &NavigationStartingEventHandler::create(Box::new(move |_, args| {
                    let Some(args) = args else { return Ok(()) };
                    if !allowed(&text(|out| args.Uri(out)), page) {
                        args.SetCancel(true)?;
                    }
                    Ok(())
                })),
                &mut token,
            )?;
            // The last document that came, to tell an empty error answer apart.
            let arrived = Rc::new(Cell::new(0u64));
            let (shared, came) = (self.shared.clone(), arrived.clone());
            view.add_ContentLoading(
                &ContentLoadingEventHandler::create(Box::new(move |_, args| {
                    let Some(args) = args else { return Ok(()) };
                    let mut failed = Default::default();
                    args.IsErrorPage(&mut failed)?;
                    let mut id = 0;
                    args.NavigationId(&mut id)?;
                    shared.own.set(None);
                    if !failed.as_bool() {
                        came.set(id);
                        shared.events.send(Event::Arrived).ok();
                    }
                    Ok(())
                })),
                &mut token,
            )?;
            let downloaded = Rc::new(Cell::new(false));
            let (shared, download) = (self.shared.clone(), downloaded.clone());
            view.add_NavigationCompleted(
                &NavigationCompletedEventHandler::create(Box::new(move |_, args| {
                    let Some(args) = args else { return Ok(()) };
                    shared.state.borrow_mut().loading = false;
                    let mut success = Default::default();
                    args.IsSuccess(&mut success)?;
                    let download = download.replace(false);
                    if success.as_bool() {
                        return Ok(());
                    }
                    let mut status = COREWEBVIEW2_WEB_ERROR_STATUS_UNKNOWN;
                    args.WebErrorStatus(&mut status)?;
                    let mut code = 0;
                    if let Ok(args) = args.cast::<ICoreWebView2NavigationCompletedEventArgs2>() {
                        args.HttpStatusCode(&mut code)?;
                    }
                    // An answer with nothing to show leaves the page as it is.
                    if code == 204 {
                        return Ok(());
                    }
                    if code >= 400 {
                        // The page of an error is a page; an empty one too.
                        let mut id = 0;
                        args.NavigationId(&mut id)?;
                        if arrived.get() != id {
                            shared.events.send(Event::Arrived).ok();
                        }
                        return Ok(());
                    }
                    let why = if download {
                        t("Les téléchargements ne sont pas pris en charge ici.", "Downloads are not supported here.").to_string()
                    } else if status == COREWEBVIEW2_WEB_ERROR_STATUS_OPERATION_CANCELED {
                        return Ok(());
                    } else {
                        failure(status)
                    };
                    shared.events.send(Event::Failed(why)).ok();
                    Ok(())
                })),
                &mut token,
            )?;

            let shared = self.shared.clone();
            let read = move |view: &ICoreWebView2| {
                let mut state = shared.state.borrow_mut();
                state.url = text(|out| view.Source(out));
                state.title = text(|out| view.DocumentTitle(out));
                let (mut back, mut forward) = Default::default();
                let _ = view.CanGoBack(&mut back);
                let _ = view.CanGoForward(&mut forward);
                state.can_back = back.as_bool();
                state.can_forward = forward.as_bool();
            };
            let read = Rc::new(read);
            let now = read.clone();
            view.add_SourceChanged(
                &SourceChangedEventHandler::create(Box::new(move |view, _| {
                    view.iter().for_each(|v| now(v));
                    Ok(())
                })),
                &mut token,
            )?;
            let now = read.clone();
            view.add_HistoryChanged(
                &HistoryChangedEventHandler::create(Box::new(move |view, _| {
                    view.iter().for_each(|v| now(v));
                    Ok(())
                })),
                &mut token,
            )?;
            view.add_DocumentTitleChanged(
                &DocumentTitleChangedEventHandler::create(Box::new(move |view, _| {
                    view.iter().for_each(|v| read(v));
                    Ok(())
                })),
                &mut token,
            )?;

            // A link to a new window opens in this one.
            let shared = self.shared.clone();
            view.add_NewWindowRequested(
                &NewWindowRequestedEventHandler::create(Box::new(move |_, args| {
                    let Some(args) = args else { return Ok(()) };
                    args.SetHandled(true)?;
                    let url = text(|out| args.Uri(out));
                    if page && allowed(&url, page) {
                        shared.commands.send(Command::Load(url)).ok();
                    }
                    Ok(())
                })),
                &mut token,
            )?;
            // As on macOS: the microphone is asked to the user, the rest of the sensors is refused.
            view.add_PermissionRequested(
                &PermissionRequestedEventHandler::create(Box::new(move |_, args| {
                    let Some(args) = args else { return Ok(()) };
                    let mut kind = COREWEBVIEW2_PERMISSION_KIND_UNKNOWN_PERMISSION;
                    args.PermissionKind(&mut kind)?;
                    let asked = page && (kind == COREWEBVIEW2_PERMISSION_KIND_MICROPHONE || kind == COREWEBVIEW2_PERMISSION_KIND_CLIPBOARD_READ);
                    if !asked {
                        args.SetState(COREWEBVIEW2_PERMISSION_STATE_DENY)?;
                    }
                    Ok(())
                })),
                &mut token,
            )?;
            if let Ok(view) = view.cast::<ICoreWebView2_4>() {
                view.add_DownloadStarting(
                    &DownloadStartingEventHandler::create(Box::new(move |_, args| {
                        let Some(args) = args else { return Ok(()) };
                        downloaded.set(true);
                        args.SetCancel(true)?;
                        args.SetHandled(true)
                    })),
                    &mut token,
                )?;
            }
            // `mailto:` and the like start no other program.
            if let Ok(view) = view.cast::<ICoreWebView2_18>() {
                view.add_LaunchingExternalUriScheme(
                    &LaunchingExternalUriSchemeEventHandler::create(Box::new(move |_, args| {
                        let Some(args) = args else { return Ok(()) };
                        args.SetCancel(true)
                    })),
                    &mut token,
                )?;
            }
            let shared = self.shared.clone();
            view.add_ProcessFailed(
                &ProcessFailedEventHandler::create(Box::new(move |_, args| {
                    let Some(args) = args else { return Ok(()) };
                    let mut kind = COREWEBVIEW2_PROCESS_FAILED_KIND_BROWSER_PROCESS_EXITED;
                    args.ProcessFailedKind(&mut kind)?;
                    let browser = kind == COREWEBVIEW2_PROCESS_FAILED_KIND_BROWSER_PROCESS_EXITED;
                    if browser || kind == COREWEBVIEW2_PROCESS_FAILED_KIND_RENDER_PROCESS_EXITED {
                        shared.dead.set(browser);
                        shared.state.borrow_mut().loading = false;
                        shared.events.send(Event::Failed(t("La page s'est arrêtée.", "The page stopped.").into())).ok();
                    }
                    Ok(())
                })),
                &mut token,
            )?;
        }
        match &self.kind {
            Kind::Page => self.set_up_page(host, cx).await,
            Kind::Media { folder, html } => {
                let shared = self.shared.clone();
                // SAFETY: as above; the strings outlive the calls.
                unsafe {
                    view.add_WebMessageReceived(
                        &WebMessageReceivedEventHandler::create(Box::new(move |_, _| {
                            let why = t("Ce format ne peut pas être lu ici.", "This format cannot be played here.");
                            shared.events.send(Event::Failed(why.into())).ok();
                            Ok(())
                        })),
                        &mut token,
                    )?;
                    view.cast::<ICoreWebView2_3>()?.SetVirtualHostNameToFolderMapping(
                        &HSTRING::from(MEDIA_HOST),
                        &HSTRING::from(folder.as_str()),
                        COREWEBVIEW2_HOST_RESOURCE_ACCESS_KIND_DENY_CORS,
                    )?;
                    view.NavigateToString(&HSTRING::from(html.as_str()))
                }
            }
        }
    }

    /// The console of the page, and the way into the isolated world.
    async fn set_up_page(&self, host: &Host, cx: &mut AsyncApp) -> windows::core::Result<()> {
        let view = &host.view;
        let mut token = 0;
        let message = |shared: &Shared, value: String| {
            shared.events.send(Event::Console(value)).ok();
        };
        // SAFETY: calls on live objects of WebView2; the handlers are kept by it.
        unsafe {
            // Anything the page sends is a line of its console, and nothing more.
            let shared = self.shared.clone();
            view.add_WebMessageReceived(
                &WebMessageReceivedEventHandler::create(Box::new(move |_, args| {
                    let Some(args) = args else { return Ok(()) };
                    message(&shared, text(|out| args.TryGetWebMessageAsString(out)));
                    Ok(())
                })),
                &mut token,
            )?;
            if let Ok(view) = view.cast::<ICoreWebView2_4>() {
                let shared = self.shared.clone();
                view.add_FrameCreated(
                    &FrameCreatedEventHandler::create(Box::new(move |_, args| {
                        let Some(args) = args else { return Ok(()) };
                        let shared = shared.clone();
                        let mut token = 0;
                        args.Frame()?.cast::<ICoreWebView2Frame2>()?.add_WebMessageReceived(
                            &FrameWebMessageReceivedEventHandler::create(Box::new(move |_, args| {
                                let Some(args) = args else { return Ok(()) };
                                message(&shared, text(|out| args.TryGetWebMessageAsString(out)));
                                Ok(())
                            })),
                            &mut token,
                        )
                    })),
                    &mut token,
                )?;
            }
            let shared = self.shared.clone();
            view.GetDevToolsProtocolEventReceiver(&HSTRING::from("Runtime.bindingCalled"))?.add_DevToolsProtocolEventReceived(
                &DevToolsProtocolEventReceivedEventHandler::create(Box::new(move |_, args| {
                    let Some(args) = args else { return Ok(()) };
                    let called: Value = serde_json::from_str(&text(|out| args.ParameterObjectAsJson(out))).unwrap_or_default();
                    if called["name"] == "deckPick" && called["executionContextId"].as_i64() == shared.own.get() {
                        shared.events.send(Event::Picked(called["payload"].as_str().unwrap_or_default().to_string())).ok();
                    }
                    Ok(())
                })),
                &mut token,
            )?;
            // A file chooser the agent opened: none is shown, and the log says so.
            let shared = self.shared.clone();
            view.GetDevToolsProtocolEventReceiver(&HSTRING::from("Page.fileChooserOpened"))?.add_DevToolsProtocolEventReceived(
                &DevToolsProtocolEventReceivedEventHandler::create(Box::new(move |_, _| {
                    shared.warn("The page opened a file chooser \"\": it was dismissed.".into());
                    Ok(())
                })),
                &mut token,
            )?;
            let shared = self.shared.clone();
            view.add_ScriptDialogOpening(
                &ScriptDialogOpeningEventHandler::create(Box::new(move |_, args| {
                    let Some(args) = args else { return Ok(()) };
                    let deferral = args.GetDeferral()?;
                    shared.commands.send(Command::Dialog(args, deferral)).ok();
                    Ok(())
                })),
                &mut token,
            )?;

            let (send, answer) = oneshot::channel();
            let done = AddScriptToExecuteOnDocumentCreatedCompletedHandler::create(Box::new(move |result, _| {
                send.send(result).ok();
                Ok(())
            }));
            view.AddScriptToExecuteOnDocumentCreated(&HSTRING::from(format!("{CONSOLE_SHIM}{CONSOLE}")), &done)?;
            let _ = answered(answer, cx).await;
        }
        for (method, params) in [
            ("Page.enable", json!({})),
            ("Runtime.enable", json!({})),
            ("Runtime.addBinding", json!({"name": "deckPick", "executionContextName": WORLD})),
        ] {
            let timer = cx.background_executor().timer(PATIENCE);
            let done = tokio::select! {
                done = protocol(view, method, params) => done,
                _ = timer => Err("WebView2 did not answer in time".to_string()),
            };
            if let Err(why) = done {
                return Err(windows::core::Error::new(windows::Win32::Foundation::E_FAIL, why));
            }
        }
        Ok(())
    }
}

/// Draw again, and give back the memory of the picture that was drawn: GPUI keeps each one.
fn replace_picture(window: AnyWindowHandle, old: Option<Arc<Image>>, cx: &mut AsyncApp) {
    window
        .update(cx, |_, window, cx| {
            if let Some(old) = old {
                if let Some(drawn) = old.clone().get_render_image(window, cx) {
                    cx.drop_image(drawn, Some(window));
                }
                old.remove_asset(cx);
            }
            window.refresh();
        })
        .ok();
}

/// Out of sight, at the same size: it goes on drawing, so it can still be pictured.
fn park(host: &Host, (width, height): (i32, i32)) {
    let rect = RECT { left: -width - 100, top: 0, right: -100, bottom: height };
    // SAFETY: a live controller.
    let _ = unsafe { host.controller.SetBounds(rect) };
}

/// The web, and what a page makes itself. A media view shows its own page only.
fn allowed(url: &str, page: bool) -> bool {
    let scheme = url.split(':').next().unwrap_or_default().to_ascii_lowercase();
    match scheme.as_str() {
        "data" | "about" => true,
        "http" | "https" | "blob" => page,
        _ => false,
    }
}

fn failure(status: COREWEBVIEW2_WEB_ERROR_STATUS) -> String {
    match status {
        COREWEBVIEW2_WEB_ERROR_STATUS_TIMEOUT => t("Le site met trop de temps à répondre.", "The site takes too long to respond.").into(),
        COREWEBVIEW2_WEB_ERROR_STATUS_HOST_NAME_NOT_RESOLVED => t("Aucun site à cette adresse.", "No site at this address.").into(),
        COREWEBVIEW2_WEB_ERROR_STATUS_CANNOT_CONNECT | COREWEBVIEW2_WEB_ERROR_STATUS_SERVER_UNREACHABLE => {
            t("Aucun serveur ne répond à cette adresse.", "No server responds at this address.").into()
        }
        COREWEBVIEW2_WEB_ERROR_STATUS_DISCONNECTED => t("Pas de connexion internet.", "No internet connection.").into(),
        _ => tr!("La page n'a pas pu être chargée (erreur {}).", "The page could not be loaded (error {}).", status.0),
    }
}

/// The shortcut of the app this key makes, if any.
fn app_keystroke(key: u32, page: bool) -> Option<Keystroke> {
    // SAFETY: reads the state of the keyboard of this thread.
    let down = |k: u16| unsafe { GetKeyState(i32::from(k)) } < 0;
    if key == u32::from(VK_ESCAPE.0) {
        // Escape is the page's; it closes the viewer.
        return (!page).then(|| Keystroke::parse("escape").ok()).flatten();
    }
    // AltGr counts as Control and Alt: it types characters.
    if !down(VK_CONTROL.0) || down(VK_MENU.0) {
        return None;
    }
    let name = match key {
        0x30..=0x39 | 0x41..=0x5A => char::from(key as u8).to_ascii_lowercase(),
        // SAFETY: a plain lookup.
        _ => char::from_u32(unsafe { MapVirtualKeyW(key, MAPVK_VK_TO_CHAR) } & 0xFFFF)?,
    };
    let shift = down(VK_SHIFT.0);
    let keys = if shift { format!("shift-{name}") } else { name.to_string() };
    let modifiers = Modifiers { control: true, shift, ..Modifiers::default() };
    crate::PAGE_KEYS.contains(&keys.as_str()).then(|| Keystroke { modifiers, key: name.to_string(), key_char: None })
}

/// One method of the DevTools protocol.
async fn protocol(view: &ICoreWebView2, method: &str, params: Value) -> Result<Value, String> {
    let (send, answer) = oneshot::channel();
    let done = CallDevToolsProtocolMethodCompletedHandler::create(Box::new(move |result, value| {
        send.send(result.map(|()| value).map_err(|e| e.message())).ok();
        Ok(())
    }));
    // SAFETY: the strings outlive the call, and the handler is kept by WebView2.
    unsafe { view.CallDevToolsProtocolMethod(&HSTRING::from(method), &HSTRING::from(params.to_string()), &done) }.map_err(error)?;
    // No limit: a script waits as long as a dialog of the page is open.
    let value = match answer.await {
        Ok(value) => value?,
        Err(_) => return Err("The page went away.".into()),
    };
    serde_json::from_str(&value).map_err(|e| e.to_string())
}

/// Run `body`, a JavaScript function body, in the page or out of its sight.
async fn evaluate(host: &Host, shared: &Shared, body: &str, world: World) -> Result<String, String> {
    let mut params = json!({
        "expression": format!("(async () => {{\n{body}\n}})()"),
        "awaitPromise": true,
        "returnByValue": true,
        "userGesture": true,
    });
    if world == World::Own {
        let context = match shared.own.get() {
            Some(context) => context,
            None => {
                let tree = protocol(&host.view, "Page.getFrameTree", json!({})).await?;
                let frame = tree["frameTree"]["frame"]["id"].clone();
                let made = protocol(&host.view, "Page.createIsolatedWorld", json!({"frameId": frame, "worldName": WORLD})).await?;
                let context = made["executionContextId"].as_i64().ok_or("no isolated world")?;
                protocol(&host.view, "Runtime.evaluate", json!({"expression": format!("{PICK_SHIM}{HELPERS}"), "contextId": context})).await?;
                shared.own.set(Some(context));
                context
            }
        };
        params["contextId"] = context.into();
    }
    let answer = protocol(&host.view, "Runtime.evaluate", params).await?;
    let thrown = &answer["exceptionDetails"];
    if !thrown.is_null() {
        let exception = &thrown["exception"];
        let why = exception["description"].as_str().map(|d| d.split("\n    at ").next().unwrap_or(d).to_string());
        let why = why.or_else(|| exception["value"].as_str().map(str::to_string));
        return Err(why.unwrap_or_else(|| thrown["text"].as_str().unwrap_or("the script failed").to_string()));
    }
    Ok(answer["result"]["value"].as_str().unwrap_or_default().to_string())
}

/// What the view shows, as PNG.
async fn capture(view: &ICoreWebView2, cx: &AsyncApp) -> Result<Vec<u8>, String> {
    // SAFETY: a stream in memory of our own.
    let stream = unsafe { SHCreateMemStream(None) }.ok_or("no memory for the picture")?;
    let (send, answer) = oneshot::channel();
    let done = CapturePreviewCompletedHandler::create(Box::new(move |result| {
        send.send(result).ok();
        Ok(())
    }));
    // SAFETY: WebView2 keeps the stream and the handler for as long as it needs them.
    unsafe { view.CapturePreview(COREWEBVIEW2_CAPTURE_PREVIEW_IMAGE_FORMAT_PNG, &stream, &done) }.map_err(error)?;
    answered(answer, cx).await?.map_err(error)?;
    // SAFETY: the buffer is ours, of the size the stream gives.
    unsafe {
        let mut stat = STATSTG::default();
        stream.Stat(&mut stat, STATFLAG_NONAME).map_err(error)?;
        stream.Seek(0, STREAM_SEEK_SET, None).map_err(error)?;
        let mut png = vec![0u8; stat.cbSize as usize];
        let mut read = 0;
        stream.Read(png.as_mut_ptr().cast(), png.len() as u32, Some(&mut read)).ok().map_err(error)?;
        png.truncate(read as usize);
        Ok(png)
    }
}

fn intercept_files(host: &Host, on: bool) {
    let params = HSTRING::from(json!({"enabled": on}).to_string());
    let done = CallDevToolsProtocolMethodCompletedHandler::create(Box::new(|_, _| Ok(())));
    // SAFETY: as in `protocol`.
    let _ = unsafe { host.view.CallDevToolsProtocolMethod(&HSTRING::from("Page.setInterceptFileChooserDialog"), &params, &done) };
}

// ---- alert, confirm, prompt -----------------------------------------------------------------

/// Answer a dialog of the page: dismissed for the agent, shown to the user otherwise.
fn dialog(parent: HWND, shared: &Shared, args: ICoreWebView2ScriptDialogOpeningEventArgs, deferral: ICoreWebView2Deferral) {
    // SAFETY: the arguments live until the deferral is completed.
    unsafe {
        let mut kind = COREWEBVIEW2_SCRIPT_DIALOG_KIND_ALERT;
        let _ = args.Kind(&mut kind);
        let message = text(|out| args.Message(out));
        // macOS shows nothing before leaving a page.
        if kind == COREWEBVIEW2_SCRIPT_DIALOG_KIND_BEFOREUNLOAD {
            let _ = args.Accept();
        } else if shared.agent() {
            let name = match kind {
                COREWEBVIEW2_SCRIPT_DIALOG_KIND_CONFIRM => "confirm",
                COREWEBVIEW2_SCRIPT_DIALOG_KIND_PROMPT => "prompt",
                _ => "alert",
            };
            shared.warn(format!("The page opened a {name} \"{message}\": it was dismissed."));
        } else {
            let field = (kind == COREWEBVIEW2_SCRIPT_DIALOG_KIND_PROMPT).then(|| text(|out| args.DefaultText(out)));
            if let Some(typed) = ask(parent, &message, kind != COREWEBVIEW2_SCRIPT_DIALOG_KIND_ALERT, field.as_deref()) {
                if field.is_some() {
                    let _ = args.SetResultText(&HSTRING::from(typed));
                }
                let _ = args.Accept();
            }
        }
        let _ = deferral.Complete();
    }
}

const FIELD: i32 = 100;

struct Asked {
    start: Vec<u16>,
    typed: String,
}

/// A modal dialog: the message, a field for `prompt`, OK and perhaps Cancel. `None` when refused.
fn ask(parent: HWND, message: &str, choice: bool, field: Option<&str>) -> Option<String> {
    let wide = |s: &str| s.encode_utf16().chain([0]).collect::<Vec<u16>>();
    let mut words: Vec<u16> = Vec::new();
    let long = |words: &mut Vec<u16>, v: u32| words.extend([v as u16, (v >> 16) as u16]);
    // Message and OK, then what is asked for.
    let count = 2 + u16::from(choice) + u16::from(field.is_some());
    let (width, height) = (260, 130);
    // DLGTEMPLATE: style, extended style, count, place, no menu, standard class, title, font.
    long(&mut words, (DS_MODALFRAME | DS_SETFONT | DS_CENTER) as u32 | (WS_POPUP | WS_CAPTION | WS_SYSMENU).0);
    long(&mut words, 0);
    words.extend([count, 0, 0, width, height, 0, 0]);
    words.extend(wide("AgentDeck"));
    words.push(9);
    words.extend(wide("Segoe UI"));
    let mut item = |style: u32, [x, y, w, h]: [u16; 4], id: i32, class: u16, title: &str| {
        // Each item starts on a multiple of four bytes.
        if words.len() % 2 == 1 {
            words.push(0);
        }
        long(&mut words, style | (WS_CHILD | WS_VISIBLE).0);
        long(&mut words, 0);
        words.extend([x, y, w, h, id as u16, 0xFFFF, class]);
        words.extend(wide(title));
        words.push(0);
    };
    let shown: String = message.chars().take(1000).collect();
    // 0x80 is SS_NOPREFIX: `&` in a message is a character.
    item(0x80, [8, 8, 244, 80], -1, 0x82, &shown);
    if field.is_some() {
        item((WS_BORDER | WS_TABSTOP).0 | ES_AUTOHSCROLL as u32, [8, 92, 244, 13], FIELD, 0x81, "");
    }
    item(WS_TABSTOP.0 | BS_DEFPUSHBUTTON as u32, [if choice { 146 } else { 202 }, 112, 50, 14], IDOK.0, 0x80, "OK");
    if choice {
        item(WS_TABSTOP.0, [202, 112, 50, 14], IDCANCEL.0, 0x80, t("Annuler", "Cancel"));
    }
    // The template must start on a multiple of four bytes too.
    words.push(0);
    let template: Vec<u32> = words.chunks(2).map(|c| u32::from(c[0]) | u32::from(*c.get(1).unwrap_or(&0)) << 16).collect();
    let mut asked = Asked { start: wide(field.unwrap_or_default()), typed: String::new() };
    // SAFETY: the template and `asked` outlive the call, which returns once the dialog is closed.
    let answer = unsafe {
        DialogBoxIndirectParamW(None, template.as_ptr().cast(), Some(parent), Some(dialog_proc), LPARAM(&raw mut asked as isize))
    };
    (answer == 1).then_some(asked.typed)
}

unsafe extern "system" fn dialog_proc(window: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> isize {
    // SAFETY: the user data is the `Asked` of `ask`, which waits for the dialog to close.
    unsafe {
        match message {
            WM_INITDIALOG => {
                SetWindowLongPtrW(window, GWLP_USERDATA, lparam.0);
                let asked = &*(lparam.0 as *const Asked);
                let _ = SetDlgItemTextW(window, FIELD, PCWSTR(asked.start.as_ptr()));
                1
            }
            WM_COMMAND => {
                let id = (wparam.0 & 0xFFFF) as i32;
                if id != IDOK.0 && id != IDCANCEL.0 {
                    return 0;
                }
                let asked = &mut *(GetWindowLongPtrW(window, GWLP_USERDATA) as *mut Asked);
                let mut typed = [0u16; 4096];
                let length = GetDlgItemTextW(window, FIELD, &mut typed) as usize;
                asked.typed = String::from_utf16_lossy(&typed[..length]);
                let _ = EndDialog(window, isize::from(id == IDOK.0));
                1
            }
            _ => 0,
        }
    }
}
