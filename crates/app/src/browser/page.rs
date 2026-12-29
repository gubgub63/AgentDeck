//! One web page in a WebKit view. GPUI places the view and draws the app over it.

use crate::i18n::t;
use std::cell::Cell;
use std::ptr::NonNull;
use std::rc::Rc;
use std::time::{Duration, Instant};

use block2::{DynBlock, RcBlock};
use gpui_kit::{App, NativeView, Window};
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, ProtocolObject};
use objc2::{DefinedClass as _, MainThreadMarker, MainThreadOnly, define_class, msg_send};
use objc2_app_kit::{NSAlert, NSAlertFirstButtonReturn, NSBitmapImageFileType, NSBitmapImageRep, NSImage, NSModalResponse, NSModalResponseOK, NSOpenPanel, NSTextField};
use objc2_foundation::{NSArray, NSDictionary, NSError, NSNumber, NSObject, NSObjectNSKeyValueCoding as _, NSObjectProtocol, NSPoint, NSRect, NSSize, NSString, NSURL, NSURLRequest, ns_string};
use objc2_web_kit::{
    WKContentWorld, WKFrameInfo, WKNavigation, WKNavigationAction, WKNavigationDelegate, WKOpenPanelParameters, WKScriptMessage,
    WKScriptMessageHandler, WKSnapshotConfiguration, WKUIDelegate, WKUserContentController, WKUserScript, WKUserScriptInjectionTime,
    WKWebView, WKWebViewConfiguration, WKWindowFeatures,
};
use tokio::sync::{mpsc::UnboundedSender, oneshot};

use super::{Event, PageState, World};

const HELPERS: &str = include_str!("helpers.js");
const CONSOLE: &str = include_str!("console.js");
/// `NSURLErrorCancelled`: another address was asked before this one came.
const CANCELLED: isize = -999;

struct Link {
    events: UnboundedSender<Event>,
    /// An agent acts on the page until then: its dialogs must not wait for a person.
    agent_until: Rc<Cell<Option<Instant>>>,
}

define_class!(
    // SAFETY: NSObject has no requirement on its subclasses, and `Delegate` has no `Drop`.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = Link]
    struct Delegate;

    unsafe impl NSObjectProtocol for Delegate {}

    unsafe impl WKScriptMessageHandler for Delegate {
        #[unsafe(method(userContentController:didReceiveScriptMessage:))]
        unsafe fn message(&self, _: &WKUserContentController, message: &WKScriptMessage) {
            let (name, body) = unsafe { (message.name().to_string(), message.body()) };
            let Ok(body) = body.downcast::<NSString>() else { return };
            let event = if name == "deckPick" { Event::Picked(body.to_string()) } else { Event::Console(body.to_string()) };
            self.ivars().events.send(event).ok();
        }
    }

    unsafe impl WKNavigationDelegate for Delegate {
        #[unsafe(method(webView:didCommitNavigation:))]
        unsafe fn committed(&self, _: &WKWebView, _: Option<&WKNavigation>) {
            self.ivars().events.send(Event::Arrived).ok();
        }

        #[unsafe(method(webView:didFailProvisionalNavigation:withError:))]
        unsafe fn failed_early(&self, _: &WKWebView, _: Option<&WKNavigation>, error: &NSError) {
            self.failed(error);
        }

        #[unsafe(method(webView:didFailNavigation:withError:))]
        unsafe fn failed_late(&self, _: &WKWebView, _: Option<&WKNavigation>, error: &NSError) {
            self.failed(error);
        }

        #[unsafe(method(webViewWebContentProcessDidTerminate:))]
        unsafe fn crashed(&self, _: &WKWebView) {
            self.ivars().events.send(Event::Failed(t("La page s'est arrêtée.", "The page stopped.").into())).ok();
        }
    }

    unsafe impl WKUIDelegate for Delegate {
        // A link to a new window opens in this one.
        #[unsafe(method_id(webView:createWebViewWithConfiguration:forNavigationAction:windowFeatures:))]
        unsafe fn new_window(
            &self,
            view: &WKWebView,
            _: &WKWebViewConfiguration,
            action: &WKNavigationAction,
            _: &WKWindowFeatures,
        ) -> Option<Retained<WKWebView>> {
            unsafe { view.loadRequest(&action.request()) };
            None
        }

        #[unsafe(method(webView:runJavaScriptAlertPanelWithMessage:initiatedByFrame:completionHandler:))]
        unsafe fn alert(&self, view: &WKWebView, message: &NSString, _: &WKFrameInfo, done: &DynBlock<dyn Fn()>) {
            if self.unattended("alert", message) {
                return done.call(());
            }
            let done = done.copy();
            self.ask(view, message, false, None, move |_| done.call(()));
        }

        #[unsafe(method(webView:runJavaScriptConfirmPanelWithMessage:initiatedByFrame:completionHandler:))]
        unsafe fn confirm(&self, view: &WKWebView, message: &NSString, _: &WKFrameInfo, done: &DynBlock<dyn Fn(objc2::runtime::Bool)>) {
            if self.unattended("confirm", message) {
                return done.call((false.into(),));
            }
            let done = done.copy();
            self.ask(view, message, true, None, move |yes| done.call((yes.into(),)));
        }

        #[unsafe(method(webView:runJavaScriptTextInputPanelWithPrompt:defaultText:initiatedByFrame:completionHandler:))]
        unsafe fn prompt(
            &self,
            view: &WKWebView,
            message: &NSString,
            text: Option<&NSString>,
            _: &WKFrameInfo,
            done: &DynBlock<dyn Fn(*mut NSString)>,
        ) {
            if self.unattended("prompt", message) {
                return done.call((std::ptr::null_mut(),));
            }
            let field = NSTextField::textFieldWithString(text.unwrap_or(ns_string!("")), self.mtm());
            field.setFrame(NSRect::new(NSPoint::ZERO, NSSize::new(260., 24.)));
            let (done, input) = (done.copy(), field.clone());
            self.ask(view, message, true, Some(&field), move |yes| {
                let typed = yes.then(|| input.stringValue());
                done.call((typed.as_ref().map_or(std::ptr::null_mut(), |t| Retained::as_ptr(t).cast_mut()),));
            });
        }

        #[unsafe(method(webView:runOpenPanelWithParameters:initiatedByFrame:completionHandler:))]
        unsafe fn files(
            &self,
            view: &WKWebView,
            parameters: &WKOpenPanelParameters,
            _: &WKFrameInfo,
            done: &DynBlock<dyn Fn(*mut NSArray<NSURL>)>,
        ) {
            let window = view.window().filter(|_| !self.unattended("file chooser", ns_string!("")));
            let Some(window) = window else { return done.call((std::ptr::null_mut(),)) };
            let panel = NSOpenPanel::openPanel(self.mtm());
            unsafe {
                panel.setAllowsMultipleSelection(parameters.allowsMultipleSelection());
                panel.setCanChooseDirectories(parameters.allowsDirectories());
            }
            let (done, chosen) = (done.copy(), panel.clone());
            panel.beginSheetModalForWindow_completionHandler(&window, &RcBlock::new(move |answer: NSModalResponse| {
                let urls = (answer == NSModalResponseOK).then(|| chosen.URLs());
                done.call((urls.as_ref().map_or(std::ptr::null_mut(), |u| Retained::as_ptr(u).cast_mut()),));
            }));
        }
    }
);

impl Delegate {
    fn new(link: Link, mtm: MainThreadMarker) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(link);
        // SAFETY: the plain initializer of NSObject.
        unsafe { msg_send![super(this), init] }
    }

    fn failed(&self, error: &NSError) {
        // The usual ones of `NSURLErrorDomain`; the system has words for the others.
        let why = match error.code() {
            CANCELLED => return,
            -1001 => t("Le site met trop de temps à répondre.", "The site takes too long to respond.").to_string(),
            -1003 => t("Aucun site à cette adresse.", "No site at this address.").into(),
            -1004 => t("Aucun serveur ne répond à cette adresse.", "No server responds at this address.").into(),
            -1009 => t("Pas de connexion internet.", "No internet connection.").into(),
            _ => error.localizedDescription().to_string(),
        };
        self.ivars().events.send(Event::Failed(why)).ok();
    }

    /// The page opened a dialog because of the agent: it is dismissed, and the log says so.
    fn unattended(&self, kind: &str, message: &NSString) -> bool {
        let agent = self.ivars().agent_until.get().is_some_and(|until| until > Instant::now());
        if agent {
            let text = format!("The page opened a {kind} \"{message}\": it was dismissed.");
            self.ivars().events.send(Event::Console(serde_json::json!({"level": "warn", "text": text}).to_string())).ok();
        }
        agent
    }

    fn ask(&self, view: &WKWebView, message: &NSString, choice: bool, field: Option<&NSTextField>, done: impl Fn(bool) + 'static) {
        let Some(window) = view.window() else { return done(false) };
        let alert = NSAlert::new(self.mtm());
        alert.setMessageText(message);
        alert.addButtonWithTitle(ns_string!("OK"));
        if choice {
            alert.addButtonWithTitle(&NSString::from_str(t("Annuler", "Cancel")));
        }
        if let Some(field) = field {
            alert.setAccessoryView(Some(field));
        }
        let answer = RcBlock::new(move |answer: NSModalResponse| done(answer == NSAlertFirstButtonReturn));
        alert.beginSheetModalForWindow_completionHandler(&window, Some(&answer));
    }
}

pub struct Page {
    view: Retained<WKWebView>,
    native: NativeView,
    agent_until: Rc<Cell<Option<Instant>>>,
    // WebKit only keeps a weak link to it.
    _delegate: Retained<Delegate>,
}

impl Page {
    pub fn new(events: UnboundedSender<Event>, window: &mut Window, cx: &mut App) -> Result<Self, String> {
        let mtm = MainThreadMarker::new().ok_or("not on the main thread")?;
        let agent_until: Rc<Cell<Option<Instant>>> = Rc::default();
        let delegate = Delegate::new(Link { events, agent_until: agent_until.clone() }, mtm);
        // SAFETY: called on the main thread, with objects of the kinds these methods declare.
        let view = unsafe {
            let config = WKWebViewConfiguration::new(mtm);
            // « Inspecter l'élément » in the menu of the right button.
            let on = NSNumber::new_bool(true);
            config.preferences().setValue_forKey(Some(&on), ns_string!("developerExtrasEnabled"));
            let controller = config.userContentController();
            let (page, own) = (WKContentWorld::pageWorld(mtm), WKContentWorld::defaultClientWorld(mtm));
            for (source, world, main_only) in [(CONSOLE, &page, false), (HELPERS, &own, true)] {
                controller.addUserScript(&WKUserScript::initWithSource_injectionTime_forMainFrameOnly_inContentWorld(
                    WKUserScript::alloc(mtm),
                    &NSString::from_str(source),
                    WKUserScriptInjectionTime::AtDocumentStart,
                    main_only,
                    world,
                ));
            }
            let handler = ProtocolObject::from_ref(&*delegate);
            controller.addScriptMessageHandler_contentWorld_name(handler, &page, ns_string!("deckConsole"));
            controller.addScriptMessageHandler_contentWorld_name(handler, &own, ns_string!("deckPick"));
            let frame = NSRect::new(NSPoint::ZERO, NSSize::new(1280., 800.));
            let view = WKWebView::initWithFrame_configuration(WKWebView::alloc(mtm), frame, &config);
            view.setAllowsBackForwardNavigationGestures(true);
            view.setNavigationDelegate(Some(ProtocolObject::from_ref(&*delegate)));
            view.setUIDelegate(Some(ProtocolObject::from_ref(&*delegate)));
            view
        };
        // SAFETY: a live `NSView` that is in no window yet, and that only GPUI moves from here on.
        let native = unsafe { NativeView::new(NonNull::from(&*view).cast(), window, cx) }.map_err(|e| format!("{e:#}"))?;
        native.set_background(gpui_kit::white(), cx);
        native.reserve_action::<crate::workspace::TogglePalette>();
        native.reserve_action::<crate::workspace::ToggleBrowser>();
        native.reserve_action::<crate::workspace::ToggleChanges>();
        native.reserve_action::<crate::workspace::ToggleSidebar>();
        Ok(Self { view, native, agent_until, _delegate: delegate })
    }

    pub fn native(&self) -> NativeView {
        self.native.clone()
    }

    /// Width of the view, in points.
    pub fn width(&self) -> f32 {
        self.view.frame().size.width as f32
    }

    pub fn load(&self, url: &str) -> bool {
        let Some(url) = NSURL::URLWithString(&NSString::from_str(url)) else { return false };
        unsafe { self.view.loadRequest(&NSURLRequest::requestWithURL(&url)) };
        true
    }

    pub fn back(&self) {
        unsafe { self.view.goBack() };
    }

    pub fn forward(&self) {
        unsafe { self.view.goForward() };
    }

    pub fn reload(&self) {
        unsafe { self.view.reload() };
    }

    pub fn stop(&self) {
        unsafe { self.view.stopLoading() };
    }

    pub fn zoom(&self, zoom: f32) {
        unsafe { self.view.setPageZoom(zoom as f64) };
    }

    pub fn state(&self) -> PageState {
        unsafe {
            PageState {
                url: self.view.URL().and_then(|u| u.absoluteString()).map(|u| u.to_string()).unwrap_or_default(),
                title: self.view.title().map(|t| t.to_string()).unwrap_or_default(),
                loading: self.view.isLoading(),
                can_back: self.view.canGoBack(),
                can_forward: self.view.canGoForward(),
            }
        }
    }

    /// Dialogs of the page are dismissed for that long.
    pub fn agent_acts(&self, time: Duration) {
        self.agent_until.set(Some(Instant::now() + time));
    }

    /// Run `body`, a JavaScript function body. The answer is the text it returns.
    pub fn run(&self, body: &str, world: World) -> oneshot::Receiver<Result<String, String>> {
        let (send, answer) = oneshot::channel();
        let send = Cell::new(Some(send));
        let done = RcBlock::new(move |value: *mut AnyObject, error: *mut NSError| {
            // SAFETY: WebKit passes null or an object that lives for the call.
            let result = match unsafe { (value.as_ref(), error.as_ref()) } {
                (_, Some(error)) => Err(script_error(error)),
                (Some(value), _) => Ok(value.downcast_ref::<NSString>().map(|s| s.to_string()).unwrap_or_default()),
                _ => Ok(String::new()),
            };
            if let Some(send) = send.take() {
                send.send(result).ok();
            }
        });
        // SAFETY: main thread, no arguments, and the block takes what this method gives.
        unsafe {
            let mtm = self.view.mtm();
            let world = if world == World::Page { WKContentWorld::pageWorld(mtm) } else { WKContentWorld::defaultClientWorld(mtm) };
            self.view.callAsyncJavaScript_arguments_inFrame_inContentWorld_completionHandler(
                &NSString::from_str(body),
                None,
                None,
                &world,
                Some(&done),
            );
        }
        answer
    }

    /// Picture of what the page shows, as PNG.
    pub fn picture(&self) -> oneshot::Receiver<Result<Vec<u8>, String>> {
        let (send, answer) = oneshot::channel();
        let send = Cell::new(Some(send));
        let done = RcBlock::new(move |image: *mut NSImage, error: *mut NSError| {
            // SAFETY: as in `run`.
            let result = match unsafe { (image.as_ref(), error.as_ref()) } {
                (Some(image), _) => png(image).ok_or_else(|| "the picture could not be written".to_string()),
                (_, Some(error)) => Err(error.localizedDescription().to_string()),
                _ => Err("no picture".into()),
            };
            if let Some(send) = send.take() {
                send.send(result).ok();
            }
        });
        // SAFETY: main thread, and the block takes what this method gives.
        unsafe {
            let config = WKSnapshotConfiguration::new(self.view.mtm());
            self.view.takeSnapshotWithConfiguration_completionHandler(Some(&config), &done);
        }
        answer
    }
}

fn png(image: &NSImage) -> Option<Vec<u8>> {
    let bitmap = NSBitmapImageRep::imageRepWithData(&*image.TIFFRepresentation()?)?;
    // SAFETY: an empty dictionary holds no value of a wrong kind.
    let data = unsafe { bitmap.representationUsingType_properties(NSBitmapImageFileType::PNG, &NSDictionary::new()) }?;
    Some(data.to_vec())
}

/// What the script threw, else what WebKit says.
fn script_error(error: &NSError) -> String {
    let thrown = error.userInfo().objectForKey(ns_string!("WKJavaScriptExceptionMessage"));
    let thrown = thrown.and_then(|t| t.downcast::<NSString>().ok());
    thrown.unwrap_or_else(|| error.localizedDescription()).to_string()
}
