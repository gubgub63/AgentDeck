//! Stands in for the WebKit page in tests, which have no main thread to run one on.

use std::cell::{Cell, RefCell};
use std::time::Duration;

use gpui_kit::{App, IntoElement, Window, div};
use tokio::sync::{mpsc::UnboundedSender, oneshot};

use super::{Event, PageState, World};

pub struct Page {
    events: UnboundedSender<Event>,
    url: RefCell<String>,
    /// Every script run, for the tests to look at.
    pub ran: RefCell<Vec<String>>,
    pub zoom: Cell<f32>,
}

impl Page {
    pub fn new(events: UnboundedSender<Event>, _: &mut Window, _: &mut App) -> Result<Self, String> {
        Ok(Self { events, url: RefCell::default(), ran: RefCell::default(), zoom: Cell::new(1.0) })
    }

    pub fn native(&self) -> impl IntoElement + use<> {
        div()
    }

    pub fn width(&self) -> f32 {
        1280.0
    }

    pub fn load(&self, url: &str) -> bool {
        let event = if url.contains(":9/") {
            Event::Failed("Connexion refusée".into())
        } else {
            *self.url.borrow_mut() = url.to_string();
            Event::Arrived
        };
        self.events.send(event).ok();
        true
    }

    pub fn back(&self) {}
    pub fn forward(&self) {}
    pub fn reload(&self) {}
    pub fn stop(&self) {}
    pub fn agent_acts(&self, _: Duration) {}

    pub fn zoom(&self, zoom: f32) {
        self.zoom.set(zoom);
    }

    pub fn state(&self) -> PageState {
        let url = self.url.borrow().clone();
        PageState { title: if url.is_empty() { String::new() } else { "Essai".into() }, url, ..PageState::default() }
    }

    pub fn run(&self, body: &str, _: World) -> oneshot::Receiver<Result<String, String>> {
        self.ran.borrow_mut().push(body.to_string());
        if body.contains("pick(true)") {
            let picked = r##"{"url":"http://localhost:3000/","selector":"#go","tag":"button","text":"Go"}"##;
            self.events.send(Event::Picked(picked.into())).ok();
        }
        if body.contains("click(") {
            self.events.send(Event::Console(r#"{"level":"error","text":"boom"}"#.into())).ok();
        }
        let (send, answer) = oneshot::channel();
        send.send(Ok(if body.contains("read()") { "[1] button \"Go\"".into() } else { "ok".into() })).ok();
        answer
    }

    pub fn picture(&self) -> oneshot::Receiver<Result<Vec<u8>, String>> {
        let (send, answer) = oneshot::channel();
        send.send(Ok(b"png".to_vec())).ok();
        answer
    }
}
