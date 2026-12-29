//! The user's shell in the side panel. It starts in the folder of the conversation on screen and
//! keeps running while other tabs or conversations are shown.

mod keys;
mod screen;

use std::ops::Range;
#[cfg(unix)]
use std::os::fd::AsRawFd as _;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use alacritty_terminal::event::{Event, EventListener, WindowSize};
use alacritty_terminal::event_loop::{EventLoop, EventLoopSender, Msg};
use alacritty_terminal::grid::{Dimensions as _, Scroll};
use alacritty_terminal::index::{Column, Line, Point as Cell, Side};
use alacritty_terminal::selection::{Selection, SelectionType};
use alacritty_terminal::sync::FairMutex;
use alacritty_terminal::term::cell::Flags;
use alacritty_terminal::term::test::TermSize;
use alacritty_terminal::term::{Config, Term, TermMode};
use alacritty_terminal::tty;
use gpui_kit::component::StyledExt as _;
use gpui_kit::component::input::{Copy, Escape, Paste, SelectAll};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};

use crate::i18n::t;
use crate::theme;
use crate::ui::{self, icon};
use crate::workspace::Workspace;
use screen::{Metrics, Screen};

actions!(terminal, [SendTab, SendBackTab, SendInterrupt]);

pub const CONTEXT: &str = "Terminal";
const PAD: f32 = 10.;
/// A program can print faster than the screen shows.
const FRAME: Duration = Duration::from_millis(8);
const MIN: (usize, usize) = (10, 3);

pub fn bind_keys(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("tab", SendTab, Some(CONTEXT)),
        KeyBinding::new("shift-tab", SendBackTab, Some(CONTEXT)),
        // Without Shift, these letters are the shell's.
        KeyBinding::new(if cfg!(windows) { "ctrl-shift-c" } else { "cmd-c" }, Copy, Some(CONTEXT)),
        KeyBinding::new(if cfg!(windows) { "ctrl-shift-v" } else { "cmd-v" }, Paste, Some(CONTEXT)),
        KeyBinding::new(if cfg!(windows) { "ctrl-shift-a" } else { "cmd-a" }, SelectAll, Some(CONTEXT)),
    ]);
    // The window copies the selected text of the chat with it: here it interrupts.
    #[cfg(windows)]
    cx.bind_keys([KeyBinding::new("ctrl-c", SendInterrupt, Some(CONTEXT))]);
}

#[derive(Clone)]
struct Listener(UnboundedSender<Event>);

impl EventListener for Listener {
    fn send_event(&self, event: Event) {
        self.0.send(event).ok();
    }
}

pub struct Terminal {
    pub folder: PathBuf,
    /// The program that has the keyboard.
    pub program: String,
    term: Arc<FairMutex<Term<Listener>>>,
    io: EventLoopSender,
    /// Second handle on the pseudo-terminal, to ask which program is in front.
    #[cfg(unix)]
    master: std::fs::File,
    /// Looks again for the program in front, a moment after output.
    #[cfg(windows)]
    naming: Option<Task<()>>,
    /// The shell and what it runs. Closing the pseudo console ends its console programs.
    _tree: agentdeck_core::platform::Tree,
    shell: u32,
    workspace: WeakEntity<Workspace>,
    focus: FocusHandle,
    /// What the input method is still composing.
    marked: String,
    bounds: Bounds<Pixels>,
    cell: Metrics,
    size: (usize, usize),
    /// Part of a line left over by a slow scroll.
    scrolled: f32,
    selecting: bool,
    /// Button of the click a program is following.
    pressed: Option<u8>,
    _events: Task<()>,
}

fn window_size((columns, lines): (usize, usize), cell: Metrics) -> WindowSize {
    WindowSize { num_lines: lines as u16, num_cols: columns as u16, cell_width: f32::from(cell.width) as u16, cell_height: f32::from(cell.height) as u16 }
}

/// Environment of the shell, on top of the app's own.
fn environment() -> std::collections::HashMap<String, String> {
    let mut env: std::collections::HashMap<String, String> = [("TERM", "xterm-256color"), ("COLORTERM", "truecolor"), ("TERM_PROGRAM", "AgentDeck")]
        .into_iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
    // An app opened from the Finder has no language: accents would come out as garbage.
    if cfg!(unix) && ["LC_ALL", "LC_CTYPE", "LANG"].iter().all(|k| std::env::var_os(k).is_none_or(|v| v.is_empty())) {
        env.insert("LC_CTYPE".into(), "UTF-8".into());
    }
    env
}

#[cfg(unix)]
fn name_of(pid: i32) -> Option<String> {
    let mut buf = [0u8; 256];
    // SAFETY: the buffer is ours and its size is given.
    let len = unsafe { libc::proc_name(pid, buf.as_mut_ptr().cast(), buf.len() as u32) };
    (len > 0).then(|| String::from_utf8_lossy(&buf[..len as usize]).into_owned())
}

/// The program the shell runs, or runs through another: the last one started. Windows has no
/// foreground group to ask.
#[cfg(windows)]
fn front_of(shell: u32, ours: &[u32]) -> Option<(u32, String)> {
    let all = agentdeck_core::platform::windows::processes();
    let mut front = None;
    let mut at = shell;
    for _ in 0..32 {
        let child = all.iter().rev().find(|p| p.parent == at && p.pid != at && ours.contains(&p.pid) && !p.name.eq_ignore_ascii_case("conhost.exe"));
        let Some(child) = child else { break };
        at = child.pid;
        front = Some((child.pid, program_name(&child.name)));
    }
    front
}

/// `C:\…\pwsh.exe` or `/bin/zsh`, as the tab shows it.
fn program_name(path: &str) -> String {
    let name = path.rsplit(std::path::is_separator).next().unwrap_or("shell");
    if cfg!(windows) { name.strip_suffix(".exe").unwrap_or(name).to_string() } else { name.to_string() }
}

/// A shell that runs, before it has a place in the window.
struct Shell {
    folder: PathBuf,
    program: String,
    term: Arc<FairMutex<Term<Listener>>>,
    io: EventLoopSender,
    #[cfg(unix)]
    master: std::fs::File,
    pid: u32,
    events: UnboundedReceiver<Event>,
}

const START: (usize, usize) = (80, 24);

impl Shell {
    fn start(folder: PathBuf, cell: Metrics) -> std::io::Result<Self> {
        let shell = crate::bash::user_shell();
        #[cfg(unix)]
        let program_and_args = tty::Shell::new(shell.clone(), vec!["-l".into()]);
        // The command line is written as it is: a path with spaces needs its quotes.
        #[cfg(windows)]
        let program_and_args = tty::Shell::new(format!("\"{shell}\""), vec!["-NoLogo".into()]);
        let options = tty::Options {
            shell: Some(program_and_args),
            working_directory: Some(folder.clone()),
            drain_on_exit: true,
            env: environment(),
            #[cfg(windows)]
            escape_args: true,
        };
        let pty = tty::new(&options, window_size(START, cell), 0)?;
        // SAFETY: the descriptor is open. The agents started later must not inherit it.
        #[cfg(unix)]
        unsafe {
            libc::fcntl(pty.file().as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC)
        };
        #[cfg(unix)]
        let master = pty.file().try_clone()?;
        #[cfg(unix)]
        let pid = pty.child().id();
        #[cfg(windows)]
        let pid = pty.child_watcher().pid().map_or(0, |p| p.get());
        let (tx, events) = unbounded_channel();
        let config = Config { scrolling_history: 5000, ..Default::default() };
        let term = Arc::new(FairMutex::new(Term::new(config, &TermSize::new(START.0, START.1), Listener(tx.clone()))));
        let reader = EventLoop::new(term.clone(), Listener(tx), pty, true, false)?;
        let io = reader.channel();
        reader.spawn();
        let program = program_name(&shell);
        Ok(Self {
            folder,
            program,
            term,
            io,
            #[cfg(unix)]
            master,
            pid,
            events,
        })
    }
}

impl Terminal {
    fn new(shell: Shell, cell: Metrics, workspace: WeakEntity<Workspace>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        #[cfg(unix)]
        let Shell { folder, program, term, io, master, pid, mut events } = shell;
        #[cfg(windows)]
        let Shell { folder, program, term, io, pid, mut events } = shell;
        let tree = agentdeck_core::platform::Tree::of((pid != 0).then_some(pid), &folder);
        let task = cx.spawn_in(window, async move |this, cx| {
            while let Some(first) = events.recv().await {
                let mut batch = vec![first];
                while let Ok(next) = events.try_recv() {
                    batch.push(next);
                }
                let over = batch.iter().any(|e| matches!(e, Event::Exit | Event::ChildExit(_)));
                if this.update(cx, |t, cx| t.react(batch, cx)).is_err() {
                    return;
                }
                if over {
                    let Ok(workspace) = this.read_with(cx, |t, _| t.workspace.clone()) else { return };
                    workspace.update_in(cx, |ws, window, cx| ws.drop_terminal(this.entity_id(), window, cx)).ok();
                    return;
                }
                cx.background_executor().timer(FRAME).await;
            }
        });
        Self {
            folder,
            program,
            term,
            io,
            #[cfg(unix)]
            master,
            #[cfg(windows)]
            naming: None,
            _tree: tree,
            shell: pid,
            workspace,
            focus: cx.focus_handle(),
            marked: String::new(),
            bounds: Bounds::default(),
            cell,
            size: START,
            scrolled: 0.,
            selecting: false,
            pressed: None,
            _events: task,
        }
    }

    fn react(&mut self, events: Vec<Event>, cx: &mut Context<Self>) {
        for event in events {
            match event {
                Event::PtyWrite(text) => self.send(text.into_bytes()),
                Event::ColorRequest(ix, format) => self.send(format(screen::answer(ix)).into_bytes()),
                Event::TextAreaSizeRequest(format) => self.send(format(window_size(self.size, self.cell)).into_bytes()),
                Event::ClipboardStore(_, text) => cx.write_to_clipboard(ClipboardItem::new_string(text)),
                _ => {}
            }
        }
        #[cfg(unix)]
        if let Some(name) = self.front().and_then(name_of) {
            self.name(name, cx);
        }
        // Listing the processes costs more than asking for a group: not at every frame.
        #[cfg(windows)]
        if self.naming.is_none() {
            self.naming = Some(cx.spawn(async move |this, cx| {
                cx.background_executor().timer(Duration::from_millis(300)).await;
                this.update(cx, |t, cx| {
                    t.naming = None;
                    let name = front_of(t.shell, &t._tree.pids()).map_or_else(|| program_name(&crate::bash::user_shell()), |(_, name)| name);
                    t.name(name, cx);
                })
                .ok();
            }));
        }
        cx.notify();
    }

    fn name(&mut self, name: String, cx: &mut Context<Self>) {
        if name != self.program {
            self.program = name;
            // The tabs above show it.
            self.workspace.update(cx, |_, cx| cx.notify()).ok();
            cx.notify();
        }
    }

    /// Process group that has the keyboard.
    #[cfg(unix)]
    fn front(&self) -> Option<i32> {
        // SAFETY: the descriptor stays open as long as `self`.
        let group = unsafe { libc::tcgetpgrp(self.master.as_raw_fd()) };
        (group > 0).then_some(group)
    }

    /// Something other than the shell is running: closing would stop it.
    pub fn busy(&self) -> bool {
        #[cfg(unix)]
        return self.front().is_some_and(|group| group != self.shell as i32);
        #[cfg(windows)]
        return front_of(self.shell, &self._tree.pids()).is_some();
    }

    pub fn selected_text(&self) -> Option<String> {
        self.term.lock().selection_to_string().filter(|t| !t.trim().is_empty())
    }

    fn mode(&self) -> TermMode {
        *self.term.lock().mode()
    }

    fn send(&self, bytes: Vec<u8>) {
        self.io.send(Msg::Input(bytes.into())).ok();
    }

    /// Send what the user typed: the view comes back to the last line.
    fn typed(&mut self, bytes: Vec<u8>, cx: &mut Context<Self>) {
        {
            let mut term = self.term.lock();
            term.selection = None;
            term.scroll_display(Scroll::Bottom);
        }
        self.send(bytes);
        self.selection_changed(cx);
    }

    /// The button above the grid depends on the selection.
    fn selection_changed(&self, cx: &mut Context<Self>) {
        cx.notify();
        self.workspace.update(cx, |_, cx| cx.notify()).ok();
    }

    fn fit(&mut self, bounds: Bounds<Pixels>, cell: Metrics) {
        self.bounds = bounds;
        let count = |room: Pixels, one: Pixels| (f32::from(room) / f32::from(one)).floor().max(0.) as usize;
        let size = (count(bounds.size.width, cell.width).max(MIN.0), count(bounds.size.height, cell.height).max(MIN.1));
        if size != self.size || cell != self.cell {
            self.size = size;
            self.cell = cell;
            self.term.lock().resize(TermSize::new(size.0, size.1));
            self.io.send(Msg::Resize(window_size(size, cell))).ok();
        }
    }

    /// Column, row on screen, and half of the cell under `at`.
    fn cell_at(&self, at: Point<Pixels>) -> (usize, usize, Side) {
        let x = (f32::from(at.x - self.bounds.origin.x) / f32::from(self.cell.width)).max(0.);
        let y = (f32::from(at.y - self.bounds.origin.y) / f32::from(self.cell.height)).max(0.);
        let side = if x.fract() < 0.5 && x < self.size.0 as f32 { Side::Left } else { Side::Right };
        ((x as usize).min(self.size.0 - 1), (y as usize).min(self.size.1 - 1), side)
    }

    fn point_at(&self, at: Point<Pixels>) -> (Cell, Side) {
        let (column, row, side) = self.cell_at(at);
        let offset = self.term.lock().grid().display_offset() as i32;
        (Cell::new(Line(row as i32 - offset), Column(column)), side)
    }

    /// Address under `at`, even when it runs over several rows.
    fn link(&self, at: Point<Pixels>) -> Option<String> {
        let (cell, _) = self.point_at(at);
        let term = self.term.lock();
        let grid = term.grid();
        if let Some(link) = grid[cell].hyperlink() {
            return Some(link.uri().to_string()).filter(|u| u.starts_with("http://") || u.starts_with("https://"));
        }
        let wraps = |line: Line| grid[line][grid.last_column()].flags.contains(Flags::WRAPLINE);
        let (mut first, mut last) = (cell.line, cell.line);
        while first > grid.topmost_line() && wraps(first - 1) {
            first -= 1;
        }
        while last < grid.bottommost_line() && wraps(last) {
            last += 1;
        }
        let columns = grid.columns();
        let text: String = (first.0..=last.0).flat_map(|l| (0..columns).map(move |c| (l, c))).map(|(l, c)| grid[Line(l)][Column(c)].c).collect();
        keys::link_at(&text, (cell.line - first).0 as usize * columns + cell.column.0)
    }

    fn mouse_down(&mut self, ev: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.focus, cx);
        cx.stop_propagation();
        if (ev.modifiers.platform || (cfg!(windows) && ev.modifiers.control)) && ev.button == MouseButton::Left {
            if let Some(url) = self.link(ev.position) {
                self.follow(url, window, cx);
            }
            return;
        }
        if self.follows_mouse(ev.modifiers) {
            let button = match ev.button {
                MouseButton::Left => 0,
                MouseButton::Middle => 1,
                MouseButton::Right => 2,
                _ => return,
            };
            let (column, row, _) = self.cell_at(ev.position);
            self.pressed = Some(button);
            self.send(keys::mouse(button, column, row, true));
            return;
        }
        if ev.button != MouseButton::Left {
            return;
        }
        let (at, side) = self.point_at(ev.position);
        let kind = match ev.click_count {
            1 => SelectionType::Simple,
            2 => SelectionType::Semantic,
            _ => SelectionType::Lines,
        };
        let mut term = self.term.lock();
        match term.selection.as_mut() {
            Some(selection) if ev.modifiers.shift => selection.update(at, side),
            _ => term.selection = Some(Selection::new(kind, at, side)),
        }
        drop(term);
        self.selecting = true;
        self.selection_changed(cx);
    }

    /// The site you are building opens beside the chat, the rest in the user's browser.
    fn follow(&self, url: String, window: &mut Window, cx: &mut Context<Self>) {
        if !agentdeck_core::is_local_url(&url) {
            cx.open_url(&url);
            return;
        }
        let workspace = self.workspace.clone();
        window.defer(cx, move |window, cx| {
            workspace.update(cx, |ws, cx| ws.browse(url, window, cx)).ok();
        });
    }

    fn follows_mouse(&self, held: Modifiers) -> bool {
        // Shift keeps the mouse for selecting, as everywhere.
        let mode = self.mode();
        !held.shift && mode.contains(TermMode::SGR_MOUSE) && mode.intersects(TermMode::MOUSE_MODE)
    }

    fn mouse_move(&mut self, ev: &MouseMoveEvent, _: &mut Window, cx: &mut Context<Self>) {
        if self.selecting && ev.pressed_button == Some(MouseButton::Left) {
            // Past an edge, the text follows.
            let over = if ev.position.y < self.bounds.top() {
                1
            } else if ev.position.y > self.bounds.bottom() {
                -1
            } else {
                0
            };
            if over != 0 {
                self.term.lock().scroll_display(Scroll::Delta(over));
            }
            let (at, side) = self.point_at(ev.position);
            if let Some(selection) = self.term.lock().selection.as_mut() {
                selection.update(at, side);
            }
            self.selection_changed(cx);
        } else if let Some(button) = self.pressed
            && self.mode().intersects(TermMode::MOUSE_DRAG | TermMode::MOUSE_MOTION)
        {
            let (column, row, _) = self.cell_at(ev.position);
            self.send(keys::mouse(button + 32, column, row, true));
        }
    }

    fn mouse_up(&mut self, ev: &MouseUpEvent, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(button) = self.pressed.take() {
            let (column, row, _) = self.cell_at(ev.position);
            self.send(keys::mouse(button, column, row, false));
        }
        if std::mem::take(&mut self.selecting) {
            self.selection_changed(cx);
        }
    }

    fn scroll(&mut self, ev: &ScrollEvent, _: &mut Window, cx: &mut Context<Self>) {
        cx.stop_propagation();
        self.scrolled += f32::from(ev.delta.pixel_delta(self.cell.height).y) / f32::from(self.cell.height);
        let lines = self.scrolled.trunc();
        self.scrolled -= lines;
        let (lines, mode) = (lines as i32, self.mode());
        if lines == 0 {
            return;
        }
        let times = lines.unsigned_abs() as usize;
        if self.follows_mouse(ev.modifiers) {
            let (column, row, _) = self.cell_at(ev.position);
            self.send(keys::mouse(if lines > 0 { 64 } else { 65 }, column, row, true).repeat(times));
        } else if mode.contains(TermMode::ALT_SCREEN) {
            // `less` and the like have no history here: the wheel is their arrows.
            let arrow = Keystroke::parse(if lines > 0 { "up" } else { "down" }).ok().and_then(|k| keys::bytes(&k, mode));
            if mode.contains(TermMode::ALTERNATE_SCROLL) {
                self.send(arrow.unwrap_or_default().repeat(times));
            }
        } else {
            self.term.lock().scroll_display(Scroll::Delta(lines));
            cx.notify();
        }
    }

    fn key_down(&mut self, ev: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        let key = &ev.keystroke;
        let mode = self.mode();
        let held = &key.modifiers;
        let page = match key.key.as_str() {
            "pageup" => Some(Scroll::PageUp),
            "pagedown" => Some(Scroll::PageDown),
            _ => None,
        };
        if held.shift
            && !mode.contains(TermMode::ALT_SCREEN)
            && let Some(page) = page
        {
            self.term.lock().scroll_display(page);
            cx.notify();
            cx.stop_propagation();
            return;
        }
        let mut bytes = keys::bytes(key, mode);
        // A key held down repeats, instead of offering accents.
        if bytes.is_none() && ev.is_held && !held.platform && !held.control {
            bytes = key.key_char.clone().map(String::into_bytes);
        }
        if let Some(bytes) = bytes {
            self.typed(bytes, cx);
            cx.stop_propagation();
        }
    }

    fn press(&mut self, key: &'static str, cx: &mut Context<Self>) {
        if let Some(bytes) = Keystroke::parse(key).ok().and_then(|k| keys::bytes(&k, self.mode())) {
            self.typed(bytes, cx);
        }
    }

    fn copy(&mut self, _: &Copy, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(text) = self.selected_text() {
            cx.write_to_clipboard(ClipboardItem::new_string(text));
        }
    }

    fn paste(&mut self, _: &Paste, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
            self.typed(keys::paste(&text, self.mode()), cx);
        }
    }

    fn select_all(&mut self, _: &SelectAll, _: &mut Window, cx: &mut Context<Self>) {
        {
            let mut term = self.term.lock();
            let (top, bottom, last) = (term.grid().topmost_line(), term.grid().bottommost_line(), term.grid().last_column());
            let mut all = Selection::new(SelectionType::Simple, Cell::new(top, Column(0)), Side::Left);
            all.update(Cell::new(bottom, last), Side::Right);
            term.selection = Some(all);
        }
        self.selection_changed(cx);
    }

    /// Text on screen and above, for the tests.
    #[cfg(test)]
    pub fn text(&self) -> String {
        let term = self.term.lock();
        term.bounds_to_string(Cell::new(term.grid().topmost_line(), Column(0)), Cell::new(term.grid().bottommost_line(), term.grid().last_column()))
    }

    #[cfg(test)]
    pub fn size(&self) -> (usize, usize) {
        self.size
    }
}

impl Drop for Terminal {
    fn drop(&mut self) {
        // The shell gets a hang-up, and passes it on to what it runs.
        self.io.send(Msg::Shutdown).ok();
    }
}

impl Focusable for Terminal {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

/// Accents, dead keys and input methods come through here.
impl EntityInputHandler for Terminal {
    fn text_for_range(&mut self, _: Range<usize>, _: &mut Option<Range<usize>>, _: &mut Window, _: &mut Context<Self>) -> Option<String> {
        None
    }

    fn selected_text_range(&mut self, _: bool, _: &mut Window, _: &mut Context<Self>) -> Option<UTF16Selection> {
        Some(UTF16Selection { range: 0..0, reversed: false })
    }

    fn marked_text_range(&self, _: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
        (!self.marked.is_empty()).then(|| 0..self.marked.encode_utf16().count())
    }

    fn unmark_text(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.marked.clear();
        cx.notify();
    }

    fn replace_text_in_range(&mut self, _: Option<Range<usize>>, text: &str, _: &mut Window, cx: &mut Context<Self>) {
        self.marked.clear();
        if !text.is_empty() {
            self.typed(text.as_bytes().to_vec(), cx);
        }
        cx.notify();
    }

    fn replace_and_mark_text_in_range(&mut self, _: Option<Range<usize>>, text: &str, _: Option<Range<usize>>, _: &mut Window, cx: &mut Context<Self>) {
        self.marked = text.to_string();
        cx.notify();
    }

    fn bounds_for_range(&mut self, _: Range<usize>, element: Bounds<Pixels>, _: &mut Window, _: &mut Context<Self>) -> Option<Bounds<Pixels>> {
        let term = self.term.lock();
        let at = term.grid().cursor.point;
        let row = at.line.0 + term.grid().display_offset() as i32;
        let origin = element.origin + point(self.cell.width * at.column.0 as f32, self.cell.height * row as f32);
        Some(Bounds::new(origin, size(self.cell.width, self.cell.height)))
    }

    fn character_index_for_point(&mut self, _: Point<Pixels>, _: &mut Window, _: &mut Context<Self>) -> Option<usize> {
        None
    }
}

impl Render for Terminal {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (this, view) = (cx.entity(), cx.entity());
        let grid = canvas(
            move |bounds, window, cx| {
                let cell = Metrics::read(window);
                this.update(cx, |t, _| t.fit(bounds, cell));
                let t = this.read(cx);
                let screen = Screen::read(&*t.term.lock());
                (screen, cell, t.marked.clone())
            },
            move |bounds, (screen, cell, marked), window, cx| {
                let focus = view.read(cx).focus.clone();
                window.handle_input(&focus, ElementInputHandler::new(bounds, view.clone()), cx);
                let focused = focus.is_focused(window) && window.is_window_active();
                screen.paint(bounds.origin, cell, focused, &marked, window, cx);
            },
        );
        div()
            .id("terminal")
            .debug_selector(|| "terminal".into())
            .key_context(CONTEXT)
            .track_focus(&self.focus)
            .size_full()
            .p(px(PAD))
            .cursor_text()
            .overflow_hidden()
            .on_action(cx.listener(|this, _: &SendTab, _, cx| this.press("tab", cx)))
            .on_action(cx.listener(|this, _: &SendBackTab, _, cx| this.press("shift-tab", cx)))
            .on_action(cx.listener(|this, _: &Escape, _, cx| this.press("escape", cx)))
            .on_action(cx.listener(|this, _: &SendInterrupt, _, cx| this.press("ctrl-c", cx)))
            .on_action(cx.listener(Self::copy))
            .on_action(cx.listener(Self::paste))
            .on_action(cx.listener(Self::select_all))
            .on_key_down(cx.listener(Self::key_down))
            .on_any_mouse_down(cx.listener(Self::mouse_down))
            .on_mouse_move(cx.listener(Self::mouse_move))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::mouse_up))
            .on_mouse_up(MouseButton::Middle, cx.listener(Self::mouse_up))
            .on_mouse_up(MouseButton::Right, cx.listener(Self::mouse_up))
            .on_mouse_up_out(MouseButton::Left, cx.listener(Self::mouse_up))
            .on_scroll(cx.listener(Self::scroll))
            .child(grid.size_full())
    }
}

/// The terminals of the window, over every folder.
#[derive(Default)]
pub struct Terminals {
    all: Vec<Entity<Terminal>>,
    /// The one shown in each folder.
    shown: std::collections::HashMap<PathBuf, EntityId>,
    /// Asked once to close while a program runs in it.
    closing: Option<EntityId>,
    error: Option<String>,
}

impl Terminals {
    fn of(&self, folder: &std::path::Path, cx: &App) -> Vec<Entity<Terminal>> {
        self.all.iter().filter(|t| t.read(cx).folder == folder).cloned().collect()
    }

    pub fn current(&self, folder: &std::path::Path, cx: &App) -> Option<Entity<Terminal>> {
        let here = self.of(folder, cx);
        let id = self.shown.get(folder);
        here.iter().find(|t| Some(&t.entity_id()) == id).or(here.last()).cloned()
    }
}

impl Workspace {
    /// Put the keyboard in the terminal of the folder on screen, starting one if there is none.
    pub fn enter_terminal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(folder) = self.focused_session_cwd(cx) else { return };
        // An isolated copy may be gone, with nobody left to see its terminals.
        self.terminals.all.retain(|t| t.read(cx).folder.exists());
        match self.terminals.current(&folder, cx) {
            Some(terminal) => window.focus(&terminal.focus_handle(cx), cx),
            None => self.new_terminal(window, cx),
        }
    }

    pub fn new_terminal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(folder) = self.focused_session_cwd(cx) else { return };
        let cell = Metrics::read(window);
        self.terminals.closing = None;
        self.terminals.error = None;
        match Shell::start(folder.clone(), cell) {
            Ok(shell) => {
                let workspace = cx.weak_entity();
                let terminal = cx.new(|cx| Terminal::new(shell, cell, workspace, window, cx));
                window.focus(&terminal.focus_handle(cx), cx);
                self.terminals.shown.insert(folder, terminal.entity_id());
                self.terminals.all.push(terminal);
            }
            Err(e) => self.terminals.error = Some(tr!("Le terminal n'a pas pu s'ouvrir : {e}", "The terminal could not open: {e}")),
        }
        cx.notify();
    }

    fn show_terminal(&mut self, terminal: &Entity<Terminal>, window: &mut Window, cx: &mut Context<Self>) {
        self.terminals.closing = None;
        self.terminals.shown.insert(terminal.read(cx).folder.clone(), terminal.entity_id());
        window.focus(&terminal.focus_handle(cx), cx);
        cx.notify();
    }

    /// Close a terminal. One with a program running asks for a second click.
    fn close_terminal(&mut self, terminal: &Entity<Terminal>, window: &mut Window, cx: &mut Context<Self>) {
        let id = terminal.entity_id();
        if terminal.read(cx).busy() && self.terminals.closing != Some(id) {
            self.terminals.closing = Some(id);
            cx.notify();
        } else {
            self.drop_terminal(id, window, cx);
        }
    }

    /// Forget a terminal whose shell is over, or stop it. The keyboard goes to the next one.
    pub fn drop_terminal(&mut self, id: EntityId, window: &mut Window, cx: &mut Context<Self>) {
        let Some(ix) = self.terminals.all.iter().position(|t| t.entity_id() == id) else { return };
        let gone = self.terminals.all.remove(ix);
        self.terminals.closing = self.terminals.closing.filter(|c| *c != id);
        if gone.focus_handle(cx).is_focused(window) {
            match self.terminals.current(&gone.read(cx).folder, cx) {
                Some(next) => window.focus(&next.focus_handle(cx), cx),
                None => self.panes[self.focused].clone().update(cx, |p, cx| p.focus_input(window, cx)),
            }
        }
        cx.notify();
    }

    /// Put what is selected in the terminal in the message being written.
    fn quote_terminal(&mut self, text: String, window: &mut Window, cx: &mut Context<Self>) {
        let fence = if text.contains("```") { "````" } else { "```" };
        let quote = tr!("Dans mon terminal :\n{fence}\n{}\n{fence}\n", "In my terminal:\n{fence}\n{}\n{fence}\n", text.trim_end());
        self.panes[self.focused].clone().update(cx, |p, cx| p.prefill_composer(quote, window, cx));
    }
}

pub fn render(ws: &Workspace, cx: &mut Context<Workspace>) -> AnyElement {
    let folder = ws.focused_session_cwd(cx);
    let here = folder.as_ref().map(|f| ws.terminals.of(f, cx)).unwrap_or_default();
    let Some(current) = folder.as_ref().and_then(|f| ws.terminals.current(f, cx)) else {
        let text = match (&ws.terminals.error, &folder) {
            (Some(error), _) => error.clone(),
            (None, Some(_)) => t("Aucun terminal ouvert dans ce dossier.", "No terminal open in this folder.").into(),
            (None, None) => t("Choisis un projet.", "Pick a project.").into(),
        };
        return div()
            .size_full()
            .v_flex()
            .items_center()
            .justify_center()
            .gap_3()
            .p_6()
            .text_center()
            .text_size(px(theme::TEXT_UI))
            .text_color(theme::text_muted())
            .child(icon("terminal").size_5().text_color(theme::text_faint()))
            .child(text)
            .when(folder.is_some(), |d| {
                d.child(
                    ui::outline_button("terminal-first", t("Ouvrir un terminal", "Open a terminal"))
                        .debug_selector(|| "terminal-first".into())
                        .on_click(cx.listener(|this, _, window, cx| this.new_terminal(window, cx))),
                )
            })
            .into_any_element();
    };
    let quoted = current.read(cx).selected_text();
    let tabs = here.iter().enumerate().map(|(ix, terminal)| tab(ws, ix, terminal, *terminal == current, cx)).collect::<Vec<_>>();
    div()
        .size_full()
        .v_flex()
        .child(
            div()
                .h_flex()
                .flex_none()
                .items_center()
                .gap_1()
                .h(px(38.))
                .px_2()
                .border_b_1()
                .border_color(theme::border_faint())
                .child(div().h_flex().min_w_0().gap_1().overflow_hidden().children(tabs))
                .child(
                    ui::icon_button("terminal-new", "plus", t("Nouveau terminal", "New terminal"))
                        .debug_selector(|| "terminal-new".into())
                        .on_click(cx.listener(|this, _, window, cx| this.new_terminal(window, cx))),
                )
                .child(div().flex_1())
                .children(quoted.map(|text| {
                    ui::outline_button("terminal-quote", t("Joindre au message", "Attach to the message"))
                        .debug_selector(|| "terminal-quote".into())
                        .flex_none()
                        .on_click(cx.listener(move |this, _, window, cx| this.quote_terminal(text.clone(), window, cx)))
                })),
        )
        .children(ws.terminals.error.clone().map(|e| div().px_3().py_2().text_size(px(theme::TEXT_SMALL)).text_color(theme::red()).child(e)))
        .child(div().flex_1().min_h_0().child(current))
        .into_any_element()
}

fn tab(ws: &Workspace, ix: usize, terminal: &Entity<Terminal>, on: bool, cx: &mut Context<Workspace>) -> AnyElement {
    let closing = ws.terminals.closing == Some(terminal.entity_id());
    let program = terminal.read(cx).program.clone();
    let (show, close) = (terminal.clone(), terminal.clone());
    div()
        .id(("terminal-tab", ix))
        .h(px(26.))
        .pl_2()
        .pr_1()
        .h_flex()
        .flex_none()
        .items_center()
        .gap_1()
        .rounded(px(theme::RADIUS_CONTROL))
        .cursor_pointer()
        .text_size(px(theme::TEXT_SMALL))
        .text_color(if closing { theme::red() } else if on { theme::text() } else { theme::text_muted() })
        .when(on, |d| d.bg(theme::bg_selected()))
        .when(!on, |d| d.hover(|d| d.bg(theme::bg_hover())))
        // « Arrêter ? » answers to a click anywhere on it.
        .on_click(cx.listener(move |this, _, window, cx| if closing { this.close_terminal(&show, window, cx) } else { this.show_terminal(&show, window, cx) }))
        .child(if closing { tr!("Arrêter {program} ?", "Stop {program}?") } else { program })
        .child(
            div()
                .id(("terminal-close", ix))
                .debug_selector(move || format!("terminal-close-{ix}"))
                .size(px(18.))
                .h_flex()
                .items_center()
                .justify_center()
                .rounded(px(5.))
                .hover(|d| d.bg(theme::bg_hover()))
                .tooltip(ui::tip(t("Fermer le terminal", "Close terminal")))
                .on_click(cx.listener(move |this, _, window, cx| {
                    cx.stop_propagation();
                    this.close_terminal(&close, window, cx);
                }))
                .child(icon("x").size_3()),
        )
        .into_any_element()
}
