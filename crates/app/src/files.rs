//! The files of the project in the side panel: the tree, a search, and a file read in place.
//! Nothing is written from here.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
#[cfg(not(windows))]
use std::process::Command;
use std::time::{Duration, SystemTime};

use gpui_kit::component::{Sizable as _, StyledExt as _};
use gpui_kit::component::input::{Editor, EditorState, Input, InputEvent, InputState};
use gpui_kit::component::menu::{ContextMenuExt as _, PopupMenuItem};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::i18n::t;
use crate::git::FileStatus;
use crate::media_viewer::{self, MediaKind};
use crate::theme;
use crate::ui::{self, icon};
use crate::workspace::Workspace;

const ROW_H: f32 = 26.;
/// Agents write files at any time.
const LOOK_EVERY: Duration = Duration::from_secs(2);
const MAX_SIZE: u64 = 2 * 1024 * 1024;
const MAX_FOUND: usize = 200;
/// Never listed: they hold nothing to read.
const HIDDEN: [&str; 2] = [".git", ".DS_Store"];
const TREE_W: f32 = 220.;

#[derive(Debug, Clone, PartialEq, Eq)]
struct Entry {
    name: String,
    folder: bool,
}

/// One line of the tree, or of the search.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Row {
    /// `/`-separated, from the project folder.
    path: String,
    label: String,
    depth: usize,
    folder: bool,
    open: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Content {
    Text(String),
    Image,
    /// Why it is not shown.
    Not(&'static str),
}

struct Opened {
    path: String,
    changed: Option<SystemTime>,
    content: Content,
    editor: Option<Entity<EditorState>>,
}

pub struct Files {
    workspace: WeakEntity<Workspace>,
    root: Option<PathBuf>,
    /// What each open folder holds. The project folder is `""`.
    folders: BTreeMap<String, Vec<Entry>>,
    open: HashSet<String>,
    /// Files changed since the last commit.
    status: HashMap<String, FileStatus>,
    search: Entity<InputState>,
    /// Every file of the project, read when a search starts.
    all: Option<Vec<String>>,
    file: Option<Opened>,
    watch: Option<Task<()>>,
    _reading: Option<Task<()>>,
    _listing: Option<Task<()>>,
    _search_sub: Subscription,
}

fn join(folder: &str, name: &str) -> String {
    if folder.is_empty() { name.to_string() } else { format!("{folder}/{name}") }
}

/// Folders first, then files, both in the order a person expects.
fn list(root: &Path, folder: &str) -> Vec<Entry> {
    let Ok(read) = std::fs::read_dir(root.join(folder)) else { return Vec::new() };
    let mut out: Vec<Entry> = read
        .filter_map(Result::ok)
        .filter_map(|e| {
            let name = e.file_name().into_string().ok()?;
            // Follows links: one to a folder opens like a folder.
            let folder = std::fs::metadata(e.path()).is_ok_and(|m| m.is_dir());
            (!HIDDEN.contains(&name.as_str())).then_some(Entry { name, folder })
        })
        .collect();
    out.sort_by_key(|e| (!e.folder, e.name.to_lowercase(), e.name.clone()));
    out
}

/// Every file of the project, without what git ignores.
fn every_file(root: &Path) -> Vec<String> {
    let git = agentdeck_core::platform::command("git")
        .args(["ls-files", "-z", "--cached", "--others", "--exclude-standard"])
        .current_dir(root)
        .stdin(std::process::Stdio::null())
        .output()
        .ok()
        .filter(|out| out.status.success());
    match git {
        Some(out) => {
            let mut files: Vec<String> = String::from_utf8_lossy(&out.stdout).split('\0').filter(|p| !p.is_empty()).map(str::to_string).collect();
            files.sort();
            files.dedup();
            files
        }
        None => crate::completion::scan_project_files(root, crate::completion::MAX_PROJECT_FILES),
    }
}

/// Files holding every word of `query`, the ones that hold it in their name first.
fn find(all: &[String], query: &str) -> Vec<String> {
    let query = query.to_lowercase();
    let words: Vec<&str> = query.split_whitespace().collect();
    let mut found: Vec<(bool, usize, &String)> = all
        .iter()
        .filter_map(|path| {
            let lower = path.to_lowercase();
            let name = lower.rsplit('/').next().unwrap_or(&lower);
            words.iter().all(|w| lower.contains(w)).then(|| (!words.iter().all(|w| name.contains(w)), path.len(), path))
        })
        .collect();
    found.sort();
    found.into_iter().take(MAX_FOUND).map(|(.., path)| path.clone()).collect()
}

fn read(path: &Path) -> (Option<SystemTime>, Content) {
    let Ok(meta) = std::fs::metadata(path) else { return (None, Content::Not(t("Ce fichier n'existe plus.", "This file no longer exists."))) };
    let changed = meta.modified().ok();
    let content = match media_viewer::kind_of(path) {
        _ if !meta.is_file() => Content::Not(t("Ce n'est pas un fichier.", "This is not a file.")),
        // The source of a drawing is text, but the drawing says more.
        Some(MediaKind::Image) => Content::Image,
        Some(_) => Content::Not(t("Cet aperçu s'ouvre en grand.", "This preview opens full size.")),
        None if meta.len() > MAX_SIZE => Content::Not(t("Ce fichier est trop gros pour être affiché ici.", "This file is too big to show here.")),
        None => match std::fs::read(path) {
            Ok(bytes) if bytes.contains(&0) => Content::Not(t("Ce fichier n'est pas du texte.", "This file is not text.")),
            Ok(bytes) => String::from_utf8(bytes).map_or(Content::Not(t("Ce fichier n'est pas du texte.", "This file is not text.")), Content::Text),
            Err(_) => Content::Not(t("Ce fichier ne peut pas être lu.", "This file cannot be read.")),
        },
    };
    (changed, content)
}

/// Name of the language of `path`, for the colors.
fn language(path: &str) -> &str {
    let name = path.rsplit('/').next().unwrap_or(path);
    match name.rsplit_once('.').map(|(_, ext)| ext) {
        Some("jsx" | "mjs" | "cjs") => "javascript",
        Some("mts" | "cts") => "typescript",
        Some("zsh" | "bash") => "bash",
        Some("htm" | "vue" | "svelte") => "html",
        Some("patch") => "diff",
        Some("lock") if name == "Cargo.lock" => "toml",
        Some(ext) => ext,
        None => "text",
    }
}

impl Files {
    pub fn follow_language(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.search.update(cx, |s, cx| s.set_placeholder(t("Chercher un fichier", "Search files"), window, cx));
    }

    pub fn new(workspace: WeakEntity<Workspace>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let search = cx.new(|cx| InputState::new(window, cx).placeholder(t("Chercher un fichier", "Search files")));
        let sub = cx.subscribe_in(&search, window, |this, search, event, window, cx| match event {
            InputEvent::Change => {
                if this.all.is_none() && !search.read(cx).value().trim().is_empty() {
                    this.list_all(cx);
                }
                cx.notify();
            }
            InputEvent::PressEnter { .. } => {
                if let Some(first) = this.rows(cx).into_iter().find(|r| !r.folder)
                    && this.searching(cx)
                {
                    this.show(first.path, window, cx);
                }
            }
            _ => {}
        });
        Self {
            workspace,
            root: None,
            folders: BTreeMap::new(),
            open: HashSet::new(),
            status: HashMap::new(),
            search,
            all: None,
            file: None,
            watch: None,
            _reading: None,
            _listing: None,
            _search_sub: sub,
        }
    }

    /// Follow `root` while the tab is on screen. `None`: it is not.
    pub fn place(&mut self, root: Option<PathBuf>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(root) = root else {
            self.watch = None;
            return;
        };
        if self.root.as_ref() != Some(&root) {
            self.root = Some(root);
            self.folders.clear();
            self.open.clear();
            self.all = None;
            self.file = None;
            self._reading = None;
            self._listing = None;
            self.watch = None;
            self.search.update(cx, |s, cx| s.set_value("", window, cx));
        }
        if self.watch.is_none() {
            self.watch = Some(cx.spawn_in(window, async move |this, cx| {
                loop {
                    let Ok(look) = this.update_in(cx, |f, window, cx| f.look(window, cx)) else { return };
                    look.await;
                    cx.background_executor().timer(LOOK_EVERY).await;
                }
            }));
        }
    }

    pub fn set_status(&mut self, status: HashMap<String, FileStatus>, cx: &mut Context<Self>) {
        if self.status != status {
            self.status = status;
            cx.notify();
        }
    }

    /// Read again the open folders and the open file.
    fn look(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Task<()> {
        let Some(root) = self.root.clone() else { return Task::ready(()) };
        let wanted: Vec<String> = std::iter::once(String::new()).chain(self.open.iter().cloned()).collect();
        let file = self.file.as_ref().map(|f| (f.path.clone(), f.changed));
        let place = root.clone();
        let read = cx.background_spawn(async move {
            let folders: BTreeMap<_, _> = wanted.into_iter().map(|f| (f.clone(), list(&place, &f))).collect();
            let file = file.and_then(|(path, seen)| {
                let now = std::fs::metadata(place.join(&path)).ok().and_then(|m| m.modified().ok());
                (now != seen).then(|| (path.clone(), read(&place.join(&path))))
            });
            (folders, file)
        });
        cx.spawn_in(window, async move |this, cx| {
            let (folders, file) = read.await;
            this.update_in(cx, |f, window, cx| {
                if f.root.as_ref() != Some(&root) {
                    return;
                }
                let mut changed = false;
                for (path, entries) in folders {
                    // A folder closed in the meantime stays closed.
                    if (path.is_empty() || f.open.contains(&path)) && f.folders.get(&path) != Some(&entries) {
                        f.folders.insert(path, entries);
                        changed = true;
                    }
                }
                if let Some((path, (at, content))) = file
                    && f.file.as_ref().is_some_and(|o| o.path == path)
                {
                    f.fill(path, at, content, window, cx);
                    changed = true;
                }
                if changed {
                    cx.notify();
                }
            })
            .ok();
        })
    }

    fn list_all(&mut self, cx: &mut Context<Self>) {
        let Some(root) = self.root.clone() else { return };
        self.all = Some(Vec::new());
        let read = cx.background_spawn(async move { every_file(&root) });
        self._listing = Some(cx.spawn(async move |this, cx| {
            let all = read.await;
            this.update(cx, |f, cx| {
                f.all = Some(all);
                cx.notify();
            })
            .ok();
        }));
    }

    fn searching(&self, cx: &App) -> bool {
        !self.search.read(cx).value().trim().is_empty()
    }

    fn rows(&self, cx: &App) -> Vec<Row> {
        if self.searching(cx) {
            let query = self.search.read(cx).value();
            return find(self.all.as_deref().unwrap_or_default(), &query)
                .into_iter()
                .map(|path| Row { label: path.clone(), path, depth: 0, folder: false, open: false })
                .collect();
        }
        let mut out = Vec::new();
        self.unfold("", 0, &mut out);
        out
    }

    fn unfold(&self, folder: &str, depth: usize, out: &mut Vec<Row>) {
        for entry in self.folders.get(folder).into_iter().flatten() {
            let path = join(folder, &entry.name);
            let open = entry.folder && self.open.contains(&path);
            out.push(Row { path: path.clone(), label: entry.name.clone(), depth, folder: entry.folder, open });
            if open {
                self.unfold(&path, depth + 1, out);
            }
        }
    }

    fn press(&mut self, row: &Row, window: &mut Window, cx: &mut Context<Self>) {
        if !row.folder {
            self.show(row.path.clone(), window, cx);
        } else if !self.open.remove(&row.path) {
            self.open.insert(row.path.clone());
            self.look(window, cx).detach();
        }
        cx.notify();
    }

    pub fn show(&mut self, path: String, window: &mut Window, cx: &mut Context<Self>) {
        let Some(root) = self.root.clone() else { return };
        let full = root.join(&path);
        // The player needs the whole window.
        if matches!(media_viewer::kind_of(&full), Some(MediaKind::Video | MediaKind::SystemImage)) {
            media_viewer::open(&full, window, cx);
            return;
        }
        let load = cx.background_spawn(async move { read(&full) });
        self._reading = Some(cx.spawn_in(window, async move |this, cx| {
            let (changed, content) = load.await;
            this.update_in(cx, |f, window, cx| {
                f.fill(path, changed, content, window, cx);
                cx.notify();
            })
            .ok();
        }));
    }

    fn fill(&mut self, path: String, changed: Option<SystemTime>, content: Content, window: &mut Window, cx: &mut Context<Self>) {
        let before = self.file.take().filter(|f| f.path == path).and_then(|f| f.editor);
        let editor = match &content {
            Content::Text(text) => Some(match before {
                // The same file, written again: stay at the same place.
                Some(editor) => {
                    editor.update(cx, |e, cx| {
                        let at = e.scroll_offset();
                        e.set_value(text.clone(), window, cx);
                        e.set_scroll_offset(at, cx);
                    });
                    editor
                }
                None => cx.new(|cx| {
                    let mut editor = EditorState::new(window, cx).language(language(&path).to_string()).line_number(true).soft_wrap(true);
                    editor.set_value(text.clone(), window, cx);
                    editor
                }),
            }),
            _ => None,
        };
        self.file = Some(Opened { path, changed, content, editor });
    }

    fn mention(&self, path: &str, window: &mut Window, cx: &mut Context<Self>) {
        // A path with a space would end at the space.
        let text = if path.contains(char::is_whitespace) { format!("`{path}` ") } else { format!("@{path} ") };
        let workspace = self.workspace.clone();
        window.defer(cx, move |window, cx| {
            workspace.update(cx, |ws, cx| ws.panes[ws.focused].clone().update(cx, |p, cx| p.prefill_composer(text, window, cx))).ok();
        });
    }

    #[cfg(test)]
    pub fn shown_text(&self, cx: &App) -> Option<(String, String)> {
        let file = self.file.as_ref()?;
        Some((file.path.clone(), file.editor.as_ref()?.read(cx).value().to_string()))
    }

    fn row(&self, ix: usize, row: &Row, cx: &mut Context<Self>) -> AnyElement {
        let status = self.status.get(&row.path).copied();
        let color = match status {
            Some(FileStatus::Added | FileStatus::Untracked) => theme::green(),
            Some(FileStatus::Deleted) => theme::red(),
            Some(_) => theme::amber(),
            // A closed folder tells that something changed inside.
            None if row.folder && !row.open && self.status.keys().any(|p| p.strip_prefix(&row.path).is_some_and(|r| r.starts_with('/'))) => theme::amber(),
            None => theme::text(),
        };
        let on = self.file.as_ref().is_some_and(|f| f.path == row.path);
        let glyph = if row.folder { "folder" } else { "file" };
        let selector = format!("file-{}", row.path);
        let (pressed, menu_row) = (row.clone(), row.clone());
        let (view, root) = (cx.weak_entity(), self.root.clone().unwrap_or_default());
        div()
            .id(("file-row", ix))
            .debug_selector(move || selector.clone())
            .h(px(ROW_H))
            .w_full()
            .pl(px(8. + 14. * row.depth as f32))
            .pr_2()
            .h_flex()
            .items_center()
            .gap_1p5()
            .rounded(px(theme::RADIUS_CONTROL))
            .cursor_pointer()
            .text_size(px(theme::TEXT_UI))
            .text_color(color)
            .when(on, |d| d.bg(theme::bg_selected()))
            .when(!on, |d| d.hover(|d| d.bg(theme::bg_hover())))
            .on_click(cx.listener(move |this, _, window, cx| this.press(&pressed, window, cx)))
            .child(if row.folder {
                icon(if row.open { "chevron-down" } else { "chevron-right" }).size_3().flex_none().text_color(theme::text_faint()).into_any_element()
            } else {
                div().w(px(12.)).flex_none().into_any_element()
            })
            .child(icon(glyph).size_3p5().flex_none().text_color(theme::text_faint()))
            .child(div().flex_1().min_w_0().truncate().child(row.label.clone()))
            .children(status.map(|s| div().flex_none().text_size(px(theme::TEXT_TINY)).child(s.badge())))
            .context_menu(move |menu, _, _| {
                let (path, full) = (menu_row.path.clone(), root.join(&menu_row.path));
                let (copied, view) = (path.clone(), view.clone());
                menu.item(PopupMenuItem::new(t("Mentionner dans le message", "Mention in the message")).on_click(move |_, window, cx| {
                    view.update(cx, |f, cx| f.mention(&path, window, cx)).ok();
                }))
                .item(PopupMenuItem::new(t("Copier le chemin", "Copy path")).on_click(move |_, _, cx| cx.write_to_clipboard(ClipboardItem::new_string(copied.clone()))))
                .item(PopupMenuItem::new(if cfg!(windows) { t("Montrer dans l'Explorateur", "Show in Explorer") } else { t("Montrer dans le Finder", "Show in Finder") }).on_click(move |_, _, cx| cx.reveal_path(&agentdeck_core::platform::native_path(&full))))
            })
            .into_any_element()
    }

    fn tree(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let rows = self.rows(cx);
        let empty = rows.is_empty().then(|| {
            let text = if self.root.is_none() {
                t("Choisis un projet.", "Pick a project.")
            } else if self.searching(cx) {
                t("Aucun fichier trouvé.", "No file found.")
            } else {
                t("Ce dossier est vide.", "This folder is empty.")
            };
            div().px_3().py_2().text_size(px(theme::TEXT_SMALL)).text_color(theme::text_faint()).child(text)
        });
        let list = uniform_list(
            "files-list",
            rows.len(),
            cx.processor(move |this, range: std::ops::Range<usize>, _, cx| range.map(|ix| this.row(ix, &rows[ix], cx)).collect::<Vec<_>>()),
        );
        div()
            .size_full()
            .v_flex()
            .child(div().flex_none().p_2().child(Input::new(&self.search).small().prefix(icon("search").size_3p5().text_color(theme::text_faint())).cleanable(true)))
            .children(empty)
            .child(div().flex_1().min_h_0().px_1().pb_2().child(list.size_full()))
    }

    fn reader(&self, file: &Opened, cx: &mut Context<Self>) -> impl IntoElement {
        let full = self.root.clone().unwrap_or_default().join(&file.path);
        let (folder, name) = file.path.rsplit_once('/').map_or(("", file.path.as_str()), |(f, n)| (f, n));
        let mentioned = file.path.clone();
        let (outside, picture) = (full.clone(), full.clone());
        let body = match (&file.content, &file.editor) {
            (_, Some(editor)) => Editor::new(editor)
                .readonly(true)
                .appearance(false)
                .bordered(false)
                .h(relative(1.))
                .font_family(theme::MONO)
                .text_size(px(12.))
                .into_any_element(),
            (Content::Image, _) => div()
                .id("file-picture")
                .size_full()
                .p_4()
                .h_flex()
                .items_center()
                .justify_center()
                .cursor_pointer()
                .on_click(move |_, window, cx| media_viewer::open(&picture, window, cx))
                .child(img(full).max_w_full().max_h_full().object_fit(ObjectFit::ScaleDown))
                .into_any_element(),
            (Content::Not(why), _) => div()
                .size_full()
                .p_6()
                .h_flex()
                .items_center()
                .justify_center()
                .text_center()
                .text_size(px(theme::TEXT_UI))
                .text_color(theme::text_muted())
                .child(*why)
                .into_any_element(),
            _ => div().into_any_element(),
        };
        div()
            .debug_selector(|| "file-reader".into())
            .size_full()
            .v_flex()
            .child(
                div()
                    .h_flex()
                    .flex_none()
                    .items_center()
                    .gap_1()
                    .h(px(38.))
                    .pl_3()
                    .pr_1p5()
                    .border_b_1()
                    .border_color(theme::border_faint())
                    .text_size(px(theme::TEXT_SMALL))
                    .child(div().flex_none().max_w(relative(0.6)).truncate().font_weight(FontWeight::MEDIUM).child(name.to_string()))
                    .child(div().flex_1().min_w_0().truncate().text_color(theme::text_faint()).child(folder.to_string()))
                    .child(
                        ui::icon_button("file-mention", "message-square", t("Mentionner dans le message", "Mention in the message"))
                            .debug_selector(|| "file-mention".into())
                            .on_click(cx.listener(move |this, _, window, cx| this.mention(&mentioned, window, cx))),
                    )
                    .child(ui::icon_button("file-outside", "arrow-up-right", t("Ouvrir dans l'éditeur de texte", "Open in the text editor")).on_click(move |_, _, cx| {
                        let path = outside.clone();
                        // As text: opening a script must not run it.
                        cx.background_spawn(async move {
                            #[cfg(windows)]
                            let _ = agentdeck_core::platform::command("notepad.exe").arg(agentdeck_core::platform::native_path(&path)).spawn();
                            #[cfg(not(windows))]
                            let _ = Command::new("open").arg("-t").arg(path).status();
                        })
                        .detach();
                    }))
                    .child(ui::icon_button("file-close", "x", t("Fermer le fichier", "Close file")).debug_selector(|| "file-close".into()).on_click(cx.listener(|this, _, _, cx| {
                        this.file = None;
                        cx.notify();
                    }))),
            )
            .child(div().flex_1().min_h_0().child(body))
    }
}

impl Render for Files {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let reader = self.file.as_ref().map(|file| self.reader(file, cx).into_any_element());
        let beside = reader.is_some();
        div()
            .debug_selector(|| "files".into())
            .size_full()
            .flex()
            .child(
                div()
                    .h_full()
                    .when(beside, |d| d.w(px(TREE_W)).flex_none().border_r_1().border_color(theme::border()))
                    .when(!beside, |d| d.flex_1().min_w_0())
                    .child(self.tree(cx)),
            )
            .children(reader.map(|r| div().flex_1().min_w_0().h_full().child(r)))
    }
}

#[cfg(test)]
mod tests {
    use super::{Content, Entry, find, language, list, read};

    #[test]
    fn folders_come_first_and_git_stays_out() {
        let dir = std::env::temp_dir().join(format!("agentdeck-files-{}", std::process::id()));
        for sub in [".git", "src", "Assets"] {
            std::fs::create_dir_all(dir.join(sub)).unwrap();
        }
        std::fs::write(dir.join("b.txt"), "b").unwrap();
        std::fs::write(dir.join("A.bin"), [0u8, 1]).unwrap();
        let entry = |name: &str, folder| Entry { name: name.into(), folder };
        assert_eq!(list(&dir, ""), [entry("Assets", true), entry("src", true), entry("A.bin", false), entry("b.txt", false)]);
        assert_eq!(read(&dir.join("b.txt")).1, Content::Text("b".into()));
        assert!(matches!(read(&dir.join("A.bin")).1, Content::Not(_)));
        assert!(matches!(read(&dir.join("gone")).1, Content::Not(_)));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_name_wins_over_a_folder() {
        let all: Vec<String> = ["notes/a.rs", "src/notes.rs", "src/api/notes_test.rs", "README.md"].map(String::from).to_vec();
        assert_eq!(find(&all, "Notes"), ["src/notes.rs", "src/api/notes_test.rs", "notes/a.rs"]);
        assert_eq!(find(&all, "notes test"), ["src/api/notes_test.rs"]);
        assert!(find(&all, "zzz").is_empty());
    }

    #[test]
    fn knows_the_language_from_the_name() {
        assert_eq!((language("a/b.rs"), language("x.mjs"), language("Makefile")), ("rs", "javascript", "text"));
    }
}
