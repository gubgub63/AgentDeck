//! End-to-end trials of the Master: the real workspace in a headless window, real git
//! repositories, and fakes for everything that costs tokens or makes noise.
//!
//! Run them with `cargo test -p agentdeck-app master_trial`. No token, no sound, no microphone,
//! and nothing of the user's is read or written: each trial runs in its own process, with its
//! own HOME, projects and worktrees. The folder of a failed trial is kept and printed.
//!
//! - The Master's replies are given in advance, in order (`Bench::replies`).
//! - The prompt of an agent names what the fake agent does: `do:NAME` runs the shell script given
//!   to `Bench::agent` in the agent's folder; `do:wait` works until it is interrupted.
//! - The judge of an Arena answers with the file `verdict`; what it was asked is in `judge.log`.
//! - A project's check is `sh check.sh` when that file exists.

use std::cell::Cell;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Condvar, Mutex};
use std::time::{Duration, Instant};

use agentdeck_core::arena::Winner;
use agentdeck_core::AgentKind;
use gpui_kit::{point, px, size, Entity, Modifiers, ScrollDelta, ScrollEvent, TestAppContext, VisualTestContext};
use serde_json::json;

use crate::attention::AttentionState;
use crate::call::{CallPhase, Speaker};
use crate::i18n::Language;
use crate::listen::Ear;
use crate::master_jobs::JobState;
use crate::master_panel::FeedItem;
use crate::pstack::arena_rounds::Round;
use crate::settings::{self, Settings};
use crate::workspace::Workspace;

const DIR: &str = "AGENTDECK_TRIAL_DIR";
const PATIENCE: Duration = Duration::from_secs(15);

const FAKE_CLAUDE: &str = r#"#!/bin/sh
T="$AGENTDECK_TRIAL_DIR"
case "$*" in *--system-prompt*)
  printf '%s\n=====\n' "$2" >> "$T/master.log"
  n=$(grep -c '^=====$' "$T/master.log")
  cat "$T/replies/$n"
  exit;;
esac
case "$*" in *--permission-prompt-tool*) ;; *) exit;; esac
printf '%s|%s\n' "$PWD" "$*" >> "$T/agents.log"
finish() {
  action=$(cat "$T/actions/$step" 2>/dev/null)
  printf '%s\n' '{"type":"assistant","message":{"content":[{"type":"text","text":"Fini.\n'"$action"'RESULT: Travail de '"$name"' livré."}]}}'
  echo '{"type":"result","subtype":"success","is_error":false}'
}
# With a `sessions` file, chats have an id like in real life, and nothing is ever saved: Claude
# only writes a conversation once it gets a message.
if [ -f "$T/sessions" ]; then
  case "$*" in *--resume*) echo "No conversation found with session ID: x" >&2; exit 1;; esac
  echo '{"type":"system","subtype":"hook_started","session_id":"chat-'$$'"}'
fi
name=
while IFS= read -r line; do
  case "$line" in
    *'"type":"user"'*'You are the judge of an arena'*)
      printf '%s\n' "$line" >> "$T/judge.log"
      if [ -f "$T/verdict" ]; then cat "$T/verdict"; echo '{"type":"result","subtype":"success","is_error":false}'; else exit 1; fi;;
    *'"type":"user"'*)
      new=$(printf '%s' "$line" | sed -n 's/.*do:\([a-z]*\).*/\1/p')
      if [ -n "$new" ]; then name=$new; step=$name; else step=$name.again; fi
      echo "$step" >> "$T/turns.log"
      [ "$step" = wait ] && continue
      [ -f "$T/scripts/$step" ] && sh "$T/scripts/$step" >&2
      finish;;
    *'"interrupt"'*) echo '{"type":"result","subtype":"error_during_execution","is_error":true}';;
  esac
done
"#;

const FAKE_SAY: &str = "#!/bin/sh\n{ cat; echo; } >> \"$AGENTDECK_TRIAL_DIR/say.log\"\n";

/// Run `body` in a process of its own: the environment and settings are global to one.
fn trial(name: &str, body: fn(&mut Bench)) {
    if let Some(dir) = std::env::var_os(DIR) {
        // A trial that hangs (say, a window that redraws forever) must not burn the processor.
        std::thread::spawn(|| {
            std::thread::sleep(PATIENCE * 2);
            eprintln!("trial stopped: it was still running after {:?}", PATIENCE * 2);
            std::process::exit(101);
        });
        return body(&mut Bench::open(PathBuf::from(dir)));
    }
    // Three at a time: these run a whole app each.
    static SLOTS: (Mutex<usize>, Condvar) = (Mutex::new(3), Condvar::new());
    let mut free = SLOTS.1.wait_while(SLOTS.0.lock().unwrap(), |free| *free == 0).unwrap();
    *free -= 1;
    drop(free);
    let result = std::panic::catch_unwind(|| run_apart(name));
    *SLOTS.0.lock().unwrap() += 1;
    SLOTS.1.notify_one();
    if let Err(panic) = result {
        std::panic::resume_unwind(panic);
    }
}

fn run_apart(name: &str) {
    let dir = std::env::temp_dir().join(format!("agentdeck-trial-{}-{name}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let dir = dir.canonicalize().unwrap();
    for sub in ["bin", "home", "replies", "scripts", "actions", "repos"] {
        std::fs::create_dir_all(dir.join(sub)).unwrap();
    }
    script(&dir.join("bin/claude"), FAKE_CLAUDE);
    script(&dir.join("bin/say"), FAKE_SAY);
    // Links go nowhere.
    script(&dir.join("bin/open"), "#!/bin/sh\n");
    for repo in ["alpha", "beta", "gamma"] {
        new_repo(&dir.join("repos").join(repo), repo != "gamma");
    }
    let path = format!("{}:{}", dir.join("bin").display(), std::env::var("PATH").unwrap_or_default());
    let out = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", &format!("master_trial::{name}"), "--nocapture", "--test-threads=1"])
        .env(DIR, &dir)
        .env("HOME", dir.join("home"))
        .env("PATH", path)
        .env("SHELL", "/bin/sh")
        .env("AGENTDECK_CLAUDE_BIN", dir.join("bin/claude"))
        .env("AGENTDECK_CODEX_BIN", "/usr/bin/false")
        .env("AGENTDECK_SAY_BIN", dir.join("bin/say"))
        .env("AGENTDECK_STATE", dir.join("state.json"))
        .env("AGENTDECK_WORKTREES", dir.join("worktrees"))
        .env("AGENTDECK_EXTRA_PROJECT", dir.join("repos/alpha"))
        .env("AGENTDECK_FAKE_USAGE", "1")
        .env_remove("AGENTDECK_AUTOSEND")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "trial kept in {}\n{}{}",
        dir.display(),
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let _ = std::fs::remove_dir_all(&dir);
}

fn script(path: &Path, text: &str) {
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::write(path, text).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git").arg("-C").arg(dir).args(args).output().unwrap();
    assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn new_repo(dir: &Path, checked: bool) {
    std::fs::create_dir_all(dir).unwrap();
    git(dir, &["init", "-q", "-b", "main"]);
    git(dir, &["config", "user.email", "trial@example.com"]);
    git(dir, &["config", "user.name", "Trial"]);
    std::fs::write(dir.join("README.md"), "trial\n").unwrap();
    if checked {
        // Red as long as a file named "red" exists.
        std::fs::write(dir.join("check.sh"), "test ! -f red\n").unwrap();
    }
    git(dir, &["add", "."]);
    git(dir, &["commit", "-q", "-m", "init"]);
}

fn launch(id: &str, project: &str, title: &str, task: &str) -> serde_json::Value {
    json!({"op": "launch", "id": id, "project": project, "title": title, "size": "s", "prompt": format!("do:{task}")})
}

/// The user asked for a copy: checked, then merged.
fn isolated(id: &str, project: &str, title: &str, task: &str) -> serde_json::Value {
    let mut action = launch(id, project, title, task);
    action["isolated"] = json!(true);
    action
}

struct Bench {
    dir: PathBuf,
    ws: Entity<Workspace>,
    cx: &'static mut VisualTestContext,
    replies: Cell<usize>,
}

impl Bench {
    fn open(dir: PathBuf) -> Self {
        let home = settings::default_path().unwrap();
        assert!(home.starts_with(&dir), "a trial must not touch the user's settings");
        let mut verify_commands = std::collections::HashMap::new();
        for repo in ["alpha", "beta"] {
            verify_commands.insert(dir.join("repos").join(repo).to_string_lossy().into_owned(), "sh check.sh".to_string());
        }
        settings::persist(Settings { verify_commands: verify_commands.into_iter().collect(), ..Settings::default() });
        let cx: &'static mut TestAppContext = Box::leak(Box::new(TestAppContext::single()));
        cx.executor().allow_parking();
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::theme::apply(cx);
            crate::notify::listen(cx);
            cx.set_app_identity("dev.agentdeck.app", "AgentDeck");
        });
        let (ws, cx) = cx.add_window_view(Workspace::new);
        let mut bench = Self { dir, ws, cx, replies: Cell::new(0) };
        bench.open_master();
        bench
    }

    fn open_master(&mut self) {
        self.ws.update_in(self.cx, |ws, window, cx| ws.toggle_master(window, cx));
        self.until("the neighbour projects", |b| b.read(|ws| ws.master.neighbours.len() >= 2));
    }

    /// The app starts again: a new workspace, that only knows what is on disk.
    fn restart(&mut self) {
        let cx: &'static mut TestAppContext = Box::leak(Box::new((**self.cx).clone()));
        (self.ws, self.cx) = cx.add_window_view(Workspace::new);
        self.open_master();
    }

    /// What the Master will answer to its next model request.
    fn reply(&self, say: &str, actions: serde_json::Value) {
        let text = json!({"say": say, "do": actions}).to_string();
        let delta = json!({"type": "stream_event", "event": {"delta": {"type": "text_delta", "text": text}}});
        let result = json!({"type": "result", "subtype": "success", "is_error": false, "result": text,
            "usage": {"input_tokens": 100, "output_tokens": 10}});
        self.replies.set(self.replies.get() + 1);
        std::fs::write(self.dir.join("replies").join(self.replies.get().to_string()), format!("{delta}\n{result}\n")).unwrap();
    }

    /// What the fake agent does for `do:NAME`; `NAME.again` when it is sent back to work.
    fn agent(&self, name: &str, shell: &str) {
        std::fs::write(self.dir.join("scripts").join(name), shell).unwrap();
    }

    /// What the fake agent tells the user to do at the end of `do:NAME`.
    fn asks(&self, name: &str, action: &str) {
        std::fs::write(self.dir.join("actions").join(name), format!("ACTION: {action}\\n")).unwrap();
    }

    /// Type in the Master's field and send.
    fn say(&mut self, text: &str) {
        self.ws.update_in(self.cx, |ws, window, cx| {
            ws.master_input.update(cx, |s, cx| s.set_value(text.to_string(), window, cx));
            ws.master_send_input(window, cx);
        });
    }

    fn read<R>(&self, f: impl FnOnce(&Workspace) -> R) -> R {
        self.ws.read_with(&*self.cx, |ws, _| f(ws))
    }

    /// Let the app live: its clock is simulated, processes and files are real.
    fn step(&mut self) {
        self.cx.run_until_parked();
        self.cx.executor().advance_clock(Duration::from_millis(50));
        self.cx.run_until_parked();
        std::thread::sleep(Duration::from_millis(5));
    }

    fn until(&mut self, what: &str, done: impl Fn(&Self) -> bool) {
        let start = Instant::now();
        while !done(self) {
            assert!(start.elapsed() < PATIENCE, "still waiting for {what}\njobs: {:#?}\nfeed: {:#?}", self.states(), self.read(|ws| format!("{:#?}", ws.master.feed)));
            self.step();
        }
    }

    fn states(&self) -> Vec<JobState> {
        self.read(|ws| ws.master.board.jobs().iter().map(|j| j.state.clone()).collect())
    }

    fn settle(&mut self, jobs: usize) -> Vec<JobState> {
        self.until("the jobs to end", |b| {
            b.read(|ws| ws.master.board.jobs().len() == jobs && ws.master.board.jobs().iter().all(|j| j.state.settled()))
        });
        self.step();
        self.states()
    }

    fn log(&self, name: &str) -> Vec<String> {
        std::fs::read_to_string(self.dir.join(name)).unwrap_or_default().lines().map(str::to_string).collect()
    }

    /// Requests that cost tokens in real life.
    fn model_calls(&self) -> usize {
        self.log("master.log").iter().filter(|l| *l == "=====").count()
    }

    fn spoken(&self) -> String {
        self.log("say.log").join("\n")
    }

    fn repo(&self, name: &str) -> PathBuf {
        self.dir.join("repos").join(name)
    }

    fn commits(&self, repo: &str) -> usize {
        git(&self.repo(repo), &["rev-list", "--count", "main"]).parse().unwrap()
    }

    fn feed_has(&self, text: &str) -> bool {
        self.read(|ws| format!("{:?}", ws.master.feed)).contains(text)
    }
}

fn merged() -> JobState {
    JobState::Merged { branch: "main".into() }
}

/// The window used to redraw forever: applying the theme on each render asked for another one.
#[test]
fn an_idle_window_stops_drawing() {
    trial("an_idle_window_stops_drawing", |b| {
        b.step();
        let ws = b.ws.clone();
        let redraws = std::rc::Rc::new(Cell::new(0));
        let count = redraws.clone();
        b.cx.update(|_, cx| cx.observe(&ws, move |_, _| count.set(count.get() + 1)).detach());
        for _ in 0..20 {
            b.step();
        }
        assert!(redraws.get() <= 2, "{} redraws while idle", redraws.get());
    });
}

/// A chat that never got a message has nothing to resume: opening it again used to fail with
/// "No conversation found".
#[test]
fn an_empty_chat_opens_again() {
    trial("an_empty_chat_opens_again", |b| {
        std::fs::write(b.dir.join("sessions"), "").unwrap();
        let project = b.read(|ws| ws.projects.iter().position(|e| e.project.path.ends_with("alpha"))).unwrap();
        let ids = |b: &Bench| b.read(|ws| ws.projects[project].conversations.iter().map(|c| c.id.clone()).collect::<Vec<_>>());
        let shown = |b: &Bench| b.ws.read_with(&*b.cx, |ws, cx| ws.panes[ws.focused].read(cx).session_id());
        let open = |b: &mut Bench, id: &str| {
            let conv = b.read(|ws| ws.projects[project].conversations.iter().find(|c| c.id == id).cloned()).unwrap();
            b.ws.update_in(b.cx, |ws, window, cx| ws.open_conversation(project, conv, window, cx));
        };
        let new_chat = |b: &mut Bench| {
            let before = shown(b);
            b.ws.update_in(b.cx, |ws, window, cx| ws.new_session(project, AgentKind::Claude, window, cx));
            b.until("the new chat", |b| shown(b).is_some_and(|id| Some(&id) != before.as_ref() && ids(b).contains(&id)));
            shown(b).unwrap()
        };
        let first = new_chat(b);
        // The chat on screen: a click on its row changes nothing.
        open(b, &first);
        for _ in 0..20 {
            b.step();
        }
        assert_eq!(shown(b).as_ref(), Some(&first));
        assert_eq!(b.log("agents.log").len(), 1);

        let second = new_chat(b);
        open(b, &first);
        b.until("the first chat again", |b| shown(b).is_some_and(|id| id != second && ids(b).contains(&id)));
        for _ in 0..20 {
            b.step();
        }
        let items = b.ws.read_with(&*b.cx, |ws, cx| format!("{:?}", ws.panes[ws.focused].read(cx).transcript.items));
        assert_eq!(items, "[]");
        // It replaced the old row instead of adding one.
        assert_eq!(ids(b).len(), 2, "{:?}", ids(b));
        assert!(b.log("agents.log").iter().all(|l| !l.contains("--resume")));
    });
}

/// Clicked for real in Settings: applied at once, saved, kept by the other settings and by a
/// restart, and back again.
#[test]
fn the_language_is_chosen_in_settings() {
    trial("the_language_is_chosen_in_settings", |b| {
        let file = settings::default_path().unwrap();
        let project = b.read(|ws| ws.projects.iter().position(|e| e.project.path.ends_with("alpha"))).unwrap();
        b.ws.update_in(b.cx, |ws, window, cx| {
            ws.toggle_master(window, cx);
            ws.new_session(project, AgentKind::Claude, window, cx);
        });
        b.step();
        // The chat is fresh, the palette and Settings hold their own texts.
        let texts = |b: &Bench| {
            b.ws.read_with(&*b.cx, |ws, cx| {
                let chat = ws.panes[ws.focused].read(cx).input_placeholder(cx);
                [ws.search.read(cx).presentation().placeholder().to_string(), ws.master_input.read(cx).presentation().placeholder().to_string(), chat]
            })
        };
        let french = texts(b);
        assert_eq!(french[..2], ["Rechercher", "Écris au Master"]);
        assert!(french[2].starts_with("Demander à "), "{french:?}");
        b.ws.update_in(b.cx, |ws, window, cx| ws.open_settings(window, cx));
        for (segment, language) in [("segment-en", Language::En), ("segment-fr", Language::Fr), ("segment-en", Language::En)] {
            b.step();
            let at = b.cx.debug_bounds(segment).expect("the language row").center();
            b.cx.simulate_click(at, Modifiers::default());
            b.step();
            assert_eq!((crate::i18n::language(), settings::load_from(&file).language), (language, language));
            let shown = texts(b);
            match language {
                Language::Fr => assert_eq!(shown, french),
                Language::En => {
                    assert_eq!(shown[..2], ["Search", "Write to Master"]);
                    assert!(shown[2].starts_with("Ask "), "{shown:?}");
                }
            }
        }
        // Another setting does not bring French back.
        b.ws.update_in(b.cx, |ws, _, cx| {
            ws.set_notifications(false, cx);
            ws.set_color_theme(settings::ColorTheme::Grok, cx);
        });
        settings::add_master_tokens("2026-12-28", 5);
        assert_eq!(settings::load_from(&file).language, Language::En);
        // The app starts again and only knows the file.
        crate::i18n::set_language(Language::Fr);
        settings::load_startup();
        assert_eq!(crate::i18n::language(), Language::En);
        b.restart();
        assert_eq!(b.ws.read_with(&*b.cx, |ws, cx| ws.search.read(cx).presentation().placeholder().to_string()), "Search");
    });
}

#[test]
fn in_english_the_work_is_told_in_english() {
    trial("in_english_the_work_is_told_in_english", |b| {
        b.ws.update_in(b.cx, |ws, window, cx| ws.set_language(Language::En, window, cx));
        b.agent("add", "echo a > a.txt");
        b.reply("Launching it.", json!([isolated("a", "alpha", "Fix add", "add")]));
        b.say("In alpha, fix add");
        assert_eq!(b.settle(1), [merged()]);
        assert!(b.feed_has("Fix add, on alpha, is verified and merged into main"), "{}", b.read(|ws| format!("{:?}", ws.master.feed)));
        assert_eq!(b.model_calls(), 1);
    });
}

#[test]
fn in_english_only_a_plain_order_stops_an_agent() {
    trial("in_english_only_a_plain_order_stops_an_agent", |b| {
        b.ws.update_in(b.cx, |ws, window, cx| ws.set_language(Language::En, window, cx));
        b.reply("Launching it.", json!([launch("a", "alpha", "Long job", "wait")]));
        b.say("In alpha, start the long job");
        b.until("the agent at work", |b| b.log("turns.log") == ["wait"]);
        b.reply("Okay, it goes on.", json!([]));
        b.say("Don't stop agent 1");
        b.until("the answer", |b| b.feed_has("Okay, it goes on."));
        assert_eq!((b.states(), b.model_calls()), (vec![JobState::Running], 2));
        b.say("Stop agent 1");
        assert_eq!(b.settle(1), [JobState::Stopped]);
        assert!(b.feed_has("I stopped agent 1."));
        assert_eq!(b.model_calls(), 2);
    });
}

#[test]
fn one_sentence_runs_two_agents_without_a_question() {
    trial("one_sentence_runs_two_agents_without_a_question", |b| {
        b.agent("add", "echo a > a.txt");
        b.agent("bye", "echo b > b.txt");
        b.reply("Je lance deux agents.", json!([isolated("a", "alpha", "Corrige add", "add"), isolated("b", "beta", "Ajoute bye", "bye")]));
        b.say("Dans alpha corrige add, et dans beta ajoute bye");
        assert_eq!(b.settle(2), [merged(), merged()]);
        assert!(b.repo("alpha").join("a.txt").is_file() && b.repo("beta").join("b.txt").is_file());
        // Nothing to approve, everything allowed, each in its own copy as asked.
        assert!(b.read(|ws| !ws.master.feed.iter().any(|i| matches!(i, FeedItem::Proposal { .. } | FeedItem::Approval { .. }))));
        let agents = b.log("agents.log");
        assert_eq!(agents.len(), 2);
        assert!(agents.iter().all(|l| l.contains("--permission-mode bypassPermissions")), "{agents:?}");
        assert!(agents.iter().all(|l| Path::new(l).starts_with(b.dir.join("worktrees"))), "{agents:?}");
        // The end is announced from the agent's own words, in writing, for one model request.
        assert!(b.feed_has("Travail de add livré."));
        assert_eq!((b.model_calls(), b.spoken().as_str()), (1, ""));
    });
}

#[test]
fn a_follow_up_waits_for_the_other_project() {
    trial("a_follow_up_waits_for_the_other_project", |b| {
        b.agent("shout", "echo s > shout.txt");
        b.agent("doc", "echo d > doc.txt");
        let mut doc = isolated("b", "gamma", "Documente shout", "doc");
        doc["after"] = json!("a");
        b.reply("Je lance shout, puis la documentation.", json!([isolated("a", "beta", "Fonction shout", "shout"), doc]));
        b.say("Dans beta ajoute shout, puis documente-la dans gamma");
        let states = b.settle(2);
        assert_eq!(states[0], merged());
        assert!(matches!(states[1], JobState::ToMerge { .. }));
        assert_eq!(b.log("turns.log"), ["shout", "doc"]);
        let (first_end, second_start) = b.read(|ws| (ws.master.board.jobs()[0].ended, ws.master.board.jobs()[1].started));
        assert!(second_start.unwrap() >= first_end.unwrap(), "the second agent did not wait");
    });
}

#[test]
fn red_work_goes_back_once_and_is_never_merged() {
    trial("red_work_goes_back_once_and_is_never_merged", |b| {
        b.agent("broken", "touch red");
        b.agent("fixable", "touch red");
        b.agent("fixable.again", "rm red; echo ok > ok.txt");
        b.reply("Je lance.", json!([isolated("a", "alpha", "Reste rouge", "broken"), isolated("b", "beta", "Se corrige", "fixable")]));
        b.say("Fais les deux dans alpha et beta");
        let states = b.settle(2);
        assert!(matches!(&states[0], JobState::Failed { .. }), "{states:?}");
        assert_eq!(states[1], merged());
        assert_eq!((b.commits("alpha"), b.commits("beta") > 1), (1, true));
        let turns = b.log("turns.log");
        assert_eq!(turns.iter().filter(|t| *t == "broken.again").count(), 1, "{turns:?}");
    });
}

#[test]
fn without_checks_the_merge_waits_for_the_user() {
    trial("without_checks_the_merge_waits_for_the_user", |b| {
        b.agent("doc", "echo d > doc.txt");
        b.reply("Je documente.", json!([isolated("a", "gamma", "Documente", "doc")]));
        b.say("Documente gamma");
        assert!(matches!(&b.settle(1)[0], JobState::ToMerge { .. }));
        assert_eq!(b.commits("gamma"), 1);
        b.say("fusionne");
        b.until("the merge", |b| b.states()[0] == merged());
        assert!(b.repo("gamma").join("doc.txt").is_file());
        assert_eq!(b.model_calls(), 1, "merging costs no token");
    });
}

#[test]
fn an_agent_is_redirected_mid_work() {
    trial("an_agent_is_redirected_mid_work", |b| {
        b.agent("whisper", "echo w > whisper.txt");
        b.reply("Je lance reverse.", json!([isolated("a", "beta", "Fonction reverse", "wait")]));
        b.say("Dans beta ajoute reverse");
        b.until("reverse at work", |b| b.log("turns.log") == ["wait"]);
        b.reply("J'arrête reverse et je lance whisper.", json!([{"op": "stop", "agent": 1}, isolated("b", "beta", "Fonction whisper", "whisper")]));
        b.say("Stop pour reverse, fais plutôt une fonction whisper");
        assert_eq!(b.settle(2), [JobState::Stopped, merged()]);
        assert!(b.repo("beta").join("whisper.txt").is_file());
    });
}

/// The crew beside the chat: a click on a planet shows the progress of its agent, which can be
/// stopped from there.
#[test]
fn the_crew_shows_each_agent_and_can_stop_it() {
    trial("the_crew_shows_each_agent_and_can_stop_it", |b| {
        b.cx.simulate_resize(size(px(1440.), px(900.)));
        b.reply("Je lance.", json!([launch("a", "alpha", "Longue tâche", "wait"), launch("b", "beta", "Autre tâche", "wait")]));
        b.say("Lance les deux dans alpha et beta");
        b.until("both at work", |b| b.log("turns.log").len() == 2);
        // Time for both to walk to their seat.
        for _ in 0..80 {
            b.step();
        }
        assert!(b.cx.debug_bounds("crew-panel").is_some());
        assert!(b.cx.debug_bounds("crew-node-1").is_some());
        let click = |b: &mut Bench, name: &'static str| {
            let at = b.cx.debug_bounds(name).unwrap_or_else(|| panic!("{name} is not on screen"));
            b.cx.simulate_click(at.center(), Modifiers::default());
            b.step();
        };
        let shown = |b: &Bench| b.read(|ws| ws.master.crew_open.clone());
        assert!(b.cx.debug_bounds("crew-list").is_some() && b.cx.debug_bounds("crew-progress").is_none());
        click(b, "crew-node-1");
        assert!(b.cx.debug_bounds("crew-progress").is_some() && b.cx.debug_bounds("crew-list").is_none());
        let first = shown(b);
        // Another planet takes its place; the same one, or the button, goes back to the list.
        click(b, "crew-node-2");
        assert!(b.cx.debug_bounds("crew-progress").is_some());
        assert_ne!(shown(b), first);
        click(b, "crew-node-2");
        assert!(b.cx.debug_bounds("crew-list").is_some());
        click(b, "crew-row-1");
        assert_eq!(shown(b), first);
        click(b, "crew-back");
        assert!(b.cx.debug_bounds("crew-list").is_some());
        assert!(b.read(|ws| ws.master_open), "the Master stays on screen");
        click(b, "crew-node-2");
        let stop = b.cx.debug_bounds("crew-stop").expect("a way to stop it");
        b.cx.simulate_click(stop.center(), Modifiers::default());
        b.step();
        let states = b.states();
        assert_eq!(states[1], JobState::Stopped);
        assert_ne!(states[0], JobState::Stopped);

        // Hidden on demand, or when there is no room: everyone stays in the band above the thread.
        let toggle = b.cx.debug_bounds("master-crew").expect("a way to hide the crew");
        b.cx.simulate_click(toggle.center(), Modifiers::default());
        b.step();
        assert!(b.cx.debug_bounds("crew-panel").is_none());
        assert!(b.cx.debug_bounds("crew-band").is_some());
        b.cx.simulate_resize(size(px(1000.), px(700.)));
        b.step();
        assert!(b.cx.debug_bounds("crew-panel").is_none());
        assert!(b.cx.debug_bounds("crew-band").is_some());
    });
}

#[test]
fn status_and_stop_are_free_and_the_card_can_stop_too() {
    trial("status_and_stop_are_free_and_the_card_can_stop_too", |b| {
        b.reply("Je lance.", json!([launch("a", "alpha", "Longue tâche", "wait"), launch("b", "beta", "Autre tâche", "wait")]));
        b.say("Lance les deux dans alpha et beta");
        b.until("both at work", |b| b.log("turns.log").len() == 2);
        b.say("fais le point");
        assert!(b.feed_has("L'agent 1 (Longue tâche) : en cours."));
        b.say("arrête l'agent 1");
        b.step();
        assert_eq!(b.states()[0], JobState::Stopped);
        // Card: room between the state and the number, and a square that stops the agent.
        let sign = b.cx.debug_bounds("job-sign-2").expect("state sign");
        let number = b.cx.debug_bounds("job-number-2").expect("number badge");
        assert!(f32::from(number.left() - sign.right()) >= 8.);
        assert!(b.cx.debug_bounds("job-stop-1").is_none(), "a stopped agent has no stop button");
        let stop = b.cx.debug_bounds("job-stop-2").expect("stop square");
        b.cx.simulate_click(stop.center(), Modifiers::default());
        b.step();
        assert_eq!(b.states(), [JobState::Stopped, JobState::Stopped]);
        b.until("the interruptions", |b| {
            b.ws.read_with(&*b.cx, |ws, cx| ws.session_snapshots(cx).iter().all(|s| s.state != AttentionState::Working))
        });
        // Stopped on purpose is not shown as an error.
        assert!(b.ws.read_with(&*b.cx, |ws, cx| ws.session_snapshots(cx).iter().all(|s| s.state != AttentionState::Error)));
        assert_eq!((b.model_calls(), b.spoken().as_str()), (1, ""));
    });
}

#[test]
fn two_quick_messages_are_both_answered() {
    trial("two_quick_messages_are_both_answered", |b| {
        b.reply("Première réponse.", json!([]));
        b.reply("Seconde réponse.", json!([]));
        b.say("Explique alpha en deux mots");
        b.say("Explique beta en deux mots");
        b.until("the second reply", |b| b.feed_has("Seconde réponse."));
        assert!(b.feed_has("Première réponse."));
        let requests = b.log("master.log").join("\n");
        assert!(requests.find("REQUEST: Explique alpha") < requests.find("REQUEST: Explique beta"), "{requests}");
    });
}

#[test]
fn the_master_talks_in_a_call_only_and_agents_outlive_it() {
    trial("the_master_talks_in_a_call_only_and_agents_outlive_it", |b| {
        b.say("fais le point");
        b.step();
        assert_eq!(b.spoken(), "", "outside a call the Master writes");

        b.ws.update_in(b.cx, |ws, window, cx| ws.start_master_call(window, cx));
        b.until("the call to listen", |b| b.read(|ws| ws.master.call_phase()) == Some(CallPhase::Listening));
        b.agent("repeat", "echo r > repeat.txt");
        b.reply("Je lance repeat.", json!([isolated("a", "beta", "Fonction repeat", "repeat"), isolated("b", "alpha", "Longue tâche", "wait")]));
        b.say("Dans beta ajoute repeat, et lance la longue tâche dans alpha");
        b.until("the announcement", |b| b.spoken().contains("Travail de repeat livré."));
        assert!(b.spoken().starts_with("Je lance repeat."), "{}", b.spoken());

        b.ws.update_in(b.cx, |ws, window, cx| ws.hangup_master_call(window, cx));
        b.until("the call to end", |b| b.read(|ws| ws.master.call.is_none()));
        assert_eq!(b.states(), [merged(), JobState::Running], "hanging up stops no agent");
        assert!(b.read(|ws| ws.master.feed.iter().any(|i| matches!(i, FeedItem::Call { transcript, .. } if transcript.len() >= 3))));
        let said = b.spoken();
        b.say("fais le point");
        b.step();
        assert_eq!(b.spoken(), said, "silent again after the call");
    });
}

/// A cough while the Master thinks takes the request back; with no word after it, it is asked again.
#[test]
fn a_cough_does_not_lose_the_request() {
    trial("a_cough_does_not_lose_the_request", |b| {
        b.ws.update_in(b.cx, |ws, window, cx| ws.start_master_call(window, cx));
        b.until("the call to listen", |b| b.read(|ws| ws.master.call_phase()) == Some(CallPhase::Listening));
        // Whether or not the first request reached the model before the cough.
        b.reply("Voici alpha.", json!([]));
        b.reply("Voici alpha.", json!([]));
        b.say("Explique alpha");
        let ear = |b: &mut Bench, ear: Ear| b.ws.update_in(b.cx, |ws, window, cx| ws.master_on_ear(ear, window, cx));
        ear(b, Ear::SpeechStarted);
        assert_eq!(b.read(|ws| ws.master.call_phase()), Some(CallPhase::Listening));
        ear(b, Ear::FalseStart);
        b.until("the answer", |b| b.spoken().contains("Voici alpha."));
        let asked = b.read(|ws| ws.master.call.as_ref().unwrap().transcript.iter().filter(|t| t.who == Speaker::User).count());
        assert_eq!(asked, 1, "one line for one request");

        // Recognition dies: the call ends, the transcript stays, the reason is shown.
        b.until("the call to listen", |b| b.read(|ws| ws.master.call_phase()) == Some(CallPhase::Listening));
        ear(b, Ear::Failed("panne".into()));
        b.until("the call to end", |b| b.read(|ws| ws.master.call.is_none()));
        assert_eq!(b.read(|ws| ws.master.blocked.clone()).as_deref(), Some("panne"));
        assert!(b.read(|ws| ws.master.feed.iter().any(|i| matches!(i, FeedItem::Call { transcript, .. } if transcript.len() == 2))));
    });
}

/// During a call: the agents sit beside the voice, a click opens a card that acts on them, and
/// writing to one brings up the message field.
#[test]
fn the_call_shows_the_agents_beside_the_voice() {
    trial("the_call_shows_the_agents_beside_the_voice", |b| {
        b.cx.simulate_resize(size(px(1440.), px(900.)));
        b.ws.update_in(b.cx, |ws, window, cx| ws.start_master_call(window, cx));
        b.until("the call to listen", |b| b.read(|ws| ws.master.call_phase()) == Some(CallPhase::Listening));
        b.step();
        assert!(b.cx.debug_bounds("crew-guest-alpha").is_some(), "the projects keep company to an empty call");
        b.reply("Je lance.", json!([launch("a", "alpha", "Longue tâche", "wait"), launch("b", "beta", "Autre tâche", "wait")]));
        b.say("Lance les deux dans alpha et beta");
        b.until("both at work", |b| b.log("turns.log").len() == 2);
        for _ in 0..80 {
            b.step();
        }
        let stage = b.cx.debug_bounds("master-call-stage").expect("the call page");
        let (one, two) = (b.cx.debug_bounds("crew-node-1").expect("agent 1"), b.cx.debug_bounds("crew-node-2").expect("agent 2"));
        assert!(one.left() > stage.center().x && two.right() < stage.center().x, "one on each side of the orb");
        assert!(b.cx.debug_bounds("master-call-focus").is_none());
        b.cx.simulate_click(two.center(), Modifiers::default());
        // The page makes room for the card.
        for _ in 0..20 {
            b.step();
        }
        let card = b.cx.debug_bounds("master-call-focus").expect("the card of agent 2");
        assert!(card.bottom() <= b.cx.debug_bounds("master-call-mute").expect("the dock").top());
        let stop = b.cx.debug_bounds("crew-stop").expect("a way to stop it");
        b.cx.simulate_click(stop.center(), Modifiers::default());
        b.step();
        assert_eq!(b.states()[1], JobState::Stopped);

        b.ws.update_in(b.cx, |ws, window, cx| ws.master_answer(0, window, cx));
        assert!(b.read(|ws| ws.master.transcript_open));
        b.step();
        let mute = b.cx.debug_bounds("master-call-mute").unwrap();
        b.cx.simulate_click(mute.center(), Modifiers::default());
        b.step();
        assert!(b.read(|ws| ws.master.call.as_ref().unwrap().muted));
        let hang_up = b.cx.debug_bounds("master-call-hangup").unwrap();
        b.cx.simulate_click(hang_up.center(), Modifiers::default());
        b.until("the end of the call", |b| b.read(|ws| !ws.master.in_call()));
    });
}

/// "Interrompre" stops the voice at once and keeps the request answered.
#[test]
fn the_voice_can_be_cut_with_a_click() {
    trial("the_voice_can_be_cut_with_a_click", |b| {
        // A voice that takes its time.
        script(&b.dir.join("bin/say"), "#!/bin/sh\ncat > /dev/null\nexec sleep 10\n");
        b.ws.update_in(b.cx, |ws, window, cx| ws.start_master_call(window, cx));
        b.until("the call to listen", |b| b.read(|ws| ws.master.call_phase()) == Some(CallPhase::Listening));
        b.say("fais le point");
        b.until("the voice", |b| b.read(|ws| ws.master.call_phase()) == Some(CallPhase::Speaking));
        b.step();
        let cut = b.cx.debug_bounds("master-call-cut").expect("a way to cut the voice");
        b.cx.simulate_click(cut.center(), Modifiers::default());
        b.step();
        assert_eq!(b.read(|ws| ws.master.call_phase()), Some(CallPhase::Listening));
        assert!(!b.read(|ws| ws.master_is_speaking()));
        assert!(b.read(|ws| ws.master.call.as_ref().unwrap().pending_merge.is_none()));
        assert!(b.read(|ws| ws.master.call.as_ref().unwrap().transcript.last().unwrap().interrupted));
    });
}

/// The Master and its cats stay on the page once there are messages: the projects at first, then
/// the agents, whose chat opens with a click.
#[test]
fn the_crew_stays_above_the_conversation() {
    trial("the_crew_stays_above_the_conversation", |b| {
        b.cx.simulate_resize(size(px(1000.), px(800.)));
        b.step();
        assert!(b.cx.debug_bounds("crew-band").is_none(), "the full stage fills an empty page");
        assert!(b.cx.debug_bounds("crew-guest-alpha").is_some());
        b.say("fais le point");
        for _ in 0..80 {
            b.step();
        }
        let band = b.cx.debug_bounds("crew-band").expect("the band");
        let inside = |b: &mut Bench, name: &'static str| {
            let cat = b.cx.debug_bounds(name).unwrap_or_else(|| panic!("{name} is not on screen"));
            assert!(cat.top() >= band.top() && cat.bottom() <= band.bottom(), "{name}: {cat:?} in {band:?}");
            cat
        };
        inside(b, "crew-guest-alpha");
        assert!(b.cx.debug_bounds("master-feed").unwrap().top() >= band.bottom());

        b.reply("Je lance.", json!([launch("a", "alpha", "Longue tâche", "wait"), launch("b", "beta", "Autre tâche", "wait")]));
        b.say("Lance les deux dans alpha et beta");
        b.until("both at work", |b| b.log("turns.log").len() == 2);
        for _ in 0..80 {
            b.step();
        }
        assert!(b.cx.debug_bounds("crew-panel").is_none(), "no room for the panel");
        inside(b, "crew-node-1");
        let two = inside(b, "crew-node-2");
        b.cx.simulate_click(two.center(), Modifiers::default());
        b.step();
        assert!(b.read(|ws| !ws.master_open && ws.focused == 1));
    });
}

/// Someone who scrolled up to read is not pulled down by what arrives, only by what they write.
#[test]
fn reading_further_up_is_not_interrupted() {
    trial("reading_further_up_is_not_interrupted", |b| {
        let report = |b: &mut Bench, text: &str| {
            let item = FeedItem::From { pane: None, title: "Agent".into(), text: text.into() };
            b.ws.update_in(b.cx, |ws, _, cx| ws.master_push(item, cx));
            b.step();
            b.step();
        };
        let below = |b: &Bench| b.read(|ws| f32::from(ws.master.scroll.max_offset().y + ws.master.scroll.offset().y));
        for i in 0..40 {
            report(b, &format!("Travail {i} livré."));
        }
        assert!(b.read(|ws| f32::from(ws.master.scroll.max_offset().y)) > 500., "the feed does not overflow");
        assert!(below(b) <= 1., "new items are followed");
        assert!(b.cx.debug_bounds("master-latest").is_none());

        let position = b.cx.debug_bounds("master-feed").unwrap().center();
        b.cx.simulate_event(ScrollEvent { position, delta: ScrollDelta::Pixels(point(px(0.), px(400.))), ..Default::default() });
        b.step();
        let offset = |b: &Bench| b.read(|ws| ws.master.scroll.offset().y);
        let reading = offset(b);
        assert!(below(b) > 300.);
        report(b, "Encore un.");
        assert_eq!(offset(b), reading, "the feed moved under the reader");
        assert!(b.read(|ws| ws.master.unseen));

        let latest = b.cx.debug_bounds("master-latest").expect("the way back");
        b.cx.simulate_click(latest.center(), Modifiers::default());
        b.step();
        assert!(below(b) <= 1.);
        assert!(b.cx.debug_bounds("master-latest").is_none());

        b.cx.simulate_event(ScrollEvent { position, delta: ScrollDelta::Pixels(point(px(0.), px(400.))), ..Default::default() });
        b.step();
        b.say("fais le point");
        b.step();
        b.step();
        assert!(below(b) <= 1., "writing goes back to the end");
    });
}

/// Random walk: whatever the order of the orders, these rules hold.
#[test]
fn any_sequence_of_orders_keeps_the_rules() {
    trial("any_sequence_of_orders_keeps_the_rules", |b| {
        // Orders are what is tried here: a small window draws faster in a debug build.
        b.cx.simulate_resize(size(px(1000.), px(700.)));
        b.agent("good", "echo x >> \"$(basename \"$PWD\").txt\"");
        b.agent("bad", "touch red");
        // Fixed seed (xorshift): a failure can be replayed.
        let mut seed: u64 = 0x5EED_CAFE;
        let mut pick = |n: u64| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed % n
        };
        for turn in 0..30 {
            // Orders about an agent that does not exist are for the model: not what is tried here.
            let agents = b.ws.read_with(&*b.cx, |ws, cx| ws.agent_lines(cx).len()) as u64;
            match pick(6) {
                0..=2 => {
                    let project = ["alpha", "beta", "gamma"][pick(3) as usize];
                    let task = ["good", "bad", "wait"][pick(3) as usize];
                    b.reply("Je lance.", json!([isolated("a", project, &format!("Tâche {turn}"), task)]));
                    b.say(&format!("Dans {project} fais la tâche numéro {turn}"));
                }
                3 if agents > 0 => b.say(&format!("arrête l'agent {}", pick(agents) + 1)),
                4 if agents > 0 => b.say(&format!("fusionne l'agent {}", pick(agents) + 1)),
                _ => b.say("fais le point"),
            }
            for _ in 0..pick(20) {
                b.step();
            }
            assert!(b.read(|ws| ws.master.board.active()) <= crate::master_jobs::MAX_ACTIVE);
        }
        b.say("arrête tout");
        b.until("everything to settle", |b| b.read(|ws| ws.master.board.jobs().iter().all(|j| j.state.settled())));
        assert!(b.states().contains(&merged()), "the walk merged nothing, it proves nothing: {:#?}", b.states());
        for repo in ["alpha", "beta"] {
            assert!(!b.repo(repo).join("red").exists(), "red work reached {repo}");
        }
        for repo in ["alpha", "beta", "gamma"] {
            assert_eq!(git(&b.repo(repo), &["status", "--porcelain"]), "", "{repo} left dirty");
        }
        assert_eq!(b.spoken(), "");
        assert_eq!(b.model_calls(), b.replies.get(), "only launches cost a model request");
    });
}

/// By default agents work where the user is: same folder, same branch, side by side.
#[test]
fn agents_work_in_the_folder_on_its_branch() {
    trial("agents_work_in_the_folder_on_its_branch", |b| {
        git(&b.repo("alpha"), &["switch", "-q", "-c", "dev"]);
        b.agent("one", "echo 1 > one.txt");
        b.reply("Je lance deux agents.", json!([launch("a", "alpha", "Un", "one"), launch("b", "alpha", "Attente", "wait")]));
        b.say("Dans alpha fais un, et lance la longue tâche");
        b.until("the first one to end", |b| b.states().first() == Some(&JobState::Done));
        assert_eq!(b.states()[1], JobState::Running, "both ran at once");
        let agents = b.log("agents.log");
        assert!(agents.iter().all(|l| l.starts_with(&format!("{}|", b.repo("alpha").display()))), "{agents:?}");
        assert!(b.repo("alpha").join("one.txt").is_file());
        assert_eq!(git(&b.repo("alpha"), &["branch", "--show-current"]), "dev");
        assert!(!b.dir.join("worktrees").exists(), "no worktree was asked for");
        assert_eq!(b.read(|ws| ws.master.board.jobs()[0].on.clone()).as_deref(), Some("dev"));
    });
}

#[test]
fn the_named_branch_model_and_effort_are_used() {
    trial("the_named_branch_model_and_effort_are_used", |b| {
        git(&b.repo("alpha"), &["branch", "feature/login"]);
        let mut action = launch("a", "alpha", "Login", "login");
        action["branch"] = json!("feature login");
        action["model"] = json!("Opus 5.6");
        action["effort"] = json!("très élevé");
        let mut lost = launch("b", "beta", "Perdu", "login");
        lost["branch"] = json!("nulle part");
        let mut unknown = launch("c", "beta", "Inconnu", "login");
        unknown["model"] = json!("mistral");
        b.agent("login", "git branch --show-current > where.txt");
        b.reply("Je lance.", json!([action, lost, unknown]));
        b.say("Lance Opus 5.6 en très élevé sur la branche feature login de alpha, et le reste");
        let states = b.settle(2);
        assert_eq!(states[0], JobState::Done);
        assert!(matches!(&states[1], JobState::Failed { reason, .. } if reason.contains("n'existe pas")), "{states:?}");
        assert_eq!(std::fs::read_to_string(b.repo("alpha").join("where.txt")).unwrap().trim(), "feature/login");
        let agents = b.log("agents.log");
        assert_eq!(agents.len(), 1, "{agents:?}");
        assert!(agents[0].contains("--model claude-opus-5-6") && agents[0].contains("--effort xhigh"), "{agents:?}");
        assert!(b.feed_has("Je ne connais pas le modèle « mistral »"));
    });
}

/// "Raccroche" ends the call by itself. What the agents do next is written, never said, and can
/// be answered with "dis-lui".
#[test]
fn hanging_up_by_voice_leaves_the_news_in_the_chat() {
    trial("hanging_up_by_voice_leaves_the_news_in_the_chat", |b| {
        let call = |b: &mut Bench| {
            b.ws.update_in(b.cx, |ws, window, cx| ws.start_master_call(window, cx));
            b.until("the call to listen", |b| b.read(|ws| ws.master.call_phase()) == Some(CallPhase::Listening));
        };
        call(b);
        b.agent("slow", "while [ ! -f \"$AGENTDECK_TRIAL_DIR/go\" ]; do sleep 0.05; done; echo s > slow.txt");
        b.agent("slow.again", "echo again > again.txt");
        b.reply("Je lance.", json!([launch("a", "alpha", "Longue tâche", "slow")]));
        b.say("Lance la longue tâche dans alpha");
        b.until("the agent at work", |b| b.log("turns.log") == ["slow"]);
        b.until("the Master to be quiet", |b| b.read(|ws| ws.master.call_phase()) == Some(CallPhase::Listening));
        b.say("Merci, tu peux raccrocher.");
        b.until("the call to end", |b| b.read(|ws| ws.master.call.is_none()));
        let said = b.spoken();
        // The user is elsewhere when it ends.
        b.ws.update_in(b.cx, |ws, window, cx| ws.toggle_master(window, cx));
        std::fs::write(b.dir.join("go"), "").unwrap();
        b.settle(1);
        assert!(b.read(|ws| ws.master.news && matches!(ws.master.feed.last(), Some(FeedItem::From { pane: Some(0), .. }))));
        assert!(b.feed_has("Travail de slow livré."));
        assert_eq!(b.spoken(), said, "no voice after the call");
        b.ws.update_in(b.cx, |ws, window, cx| ws.toggle_master(window, cx));
        assert!(!b.read(|ws| ws.master.news));
        b.step();
        let answer = b.cx.debug_bounds("master-answer-1").expect("a way to answer");
        b.cx.simulate_click(answer.center(), Modifiers::default());
        assert_eq!(b.ws.read_with(&*b.cx, |ws, cx| ws.master_input.read(cx).value().to_string()), "@1 ");
        b.say("Dis-lui de recommencer");
        b.until("the second round", |b| b.repo("alpha").join("again.txt").is_file());
        assert_eq!(b.model_calls(), 1, "hanging up and answering are free");

        // Asked in one breath, or while the Master still thinks: the work is launched all the same.
        b.settle(1);
        call(b);
        b.agent("last", "echo l > last.txt");
        b.reply("Je lance et je raccroche.", json!([launch("b", "beta", "Dernière", "last"), {"op": "hangup"}]));
        b.say("Lance la dernière tâche dans beta puis raccroche");
        b.until("the call to end", |b| b.read(|ws| ws.master.call.is_none()));
        assert!(b.spoken().contains("Je lance et je raccroche."));
        b.settle(2);
        call(b);
        b.reply("Je lance.", json!([launch("c", "gamma", "Oubliée", "last")]));
        b.reply("Je lance.", json!([launch("c", "gamma", "Pas oubliée", "last")]));
        b.say("Lance une tâche dans gamma");
        b.say("raccroche");
        b.until("the call to end", |b| b.read(|ws| ws.master.call.is_none()));
        b.until("the work in gamma", |b| b.repo("gamma").join("last.txt").is_file());
        assert_eq!(b.read(|ws| ws.master.board.jobs().iter().filter(|j| j.state != JobState::Stopped).count()), 3);
    });
}

/// One notification when all the work is over, none for each agent; a click opens the Master on
/// the summary, even in an app started again since.
#[test]
fn the_end_is_notified_and_a_click_opens_the_summary() {
    trial("the_end_is_notified_and_a_click_opens_the_summary", |b| {
        let click = |b: &mut Bench| {
            let tag = b.cx.delivered_system_notifications().last().expect("a notification").tag.clone();
            b.cx.simulate_system_notification_response(gpui_kit::SystemNotificationResponse { tag, action_id: None });
            b.step();
        };
        let wait = "while [ ! -f \"$AGENTDECK_TRIAL_DIR/go\" ]; do sleep 0.05; done";
        b.agent("one", wait);
        b.agent("two", "true");
        b.reply("Je lance.", json!([launch("a", "alpha", "Première", "one"), launch("b", "beta", "Seconde", "two")]));
        b.say("Lance les deux dans alpha et beta");
        b.until("the second to end", |b| b.states().get(1) == Some(&JobState::Done));
        // The user is elsewhere in the app when the first one ends too.
        b.ws.update_in(b.cx, |ws, window, cx| ws.toggle_master(window, cx));
        assert!(b.cx.shown_system_notifications().is_empty(), "the first one is still at work");
        std::fs::write(b.dir.join("go"), "").unwrap();
        b.settle(2);
        let shown = b.cx.shown_system_notifications();
        assert_eq!(shown.len(), 1, "{shown:?}");
        assert_eq!(shown[0].title, "Le Master a terminé");
        assert!(shown[0].body.contains("Travail de one livré.") && shown[0].body.contains("Travail de two livré."), "{shown:?}");
        b.ws.update_in(b.cx, |ws, window, cx| ws.open_settings(window, cx));
        click(b);
        assert!(b.read(|ws| ws.master_on_screen()));
        let summary = b.read(|ws| match ws.master.feed.last() {
            Some(FeedItem::Master { text, .. }) => text.clone(),
            other => panic!("no summary: {other:?}"),
        });
        assert!(summary.contains("Travail de one livré.") && summary.contains("Travail de two livré."), "{summary}");

        // In front of the Master, there is nothing to notify.
        b.agent("three", "true");
        b.reply("Je lance.", json!([launch("c", "alpha", "Troisième", "three")]));
        b.say("Encore une dans alpha");
        b.settle(3);
        assert_eq!(b.cx.shown_system_notifications().len(), 1);

        // With another app in front, there is.
        b.cx.deactivate_window();
        b.agent("four", "true");
        b.reply("Je lance.", json!([launch("d", "alpha", "Quatrième", "four")]));
        b.say("Et une dernière dans alpha");
        b.settle(4);
        let shown = b.cx.shown_system_notifications();
        assert_eq!(shown.len(), 2, "{shown:?}");
        assert!(shown[1].body.contains("Travail de four livré."));

        // The app was closed since: the click starts it with an empty chat.
        b.ws.update_in(b.cx, |ws, window, cx| {
            ws.toggle_master(window, cx);
            ws.master.feed.clear();
        });
        click(b);
        assert!(b.read(|ws| ws.master_on_screen()));
        assert!(b.feed_has("Travail de four livré."));
    });
}

/// An agent said the user had to allow notifications, and they only learned it by asking.
#[test]
fn what_the_user_must_do_is_told_unasked() {
    trial("what_the_user_must_do_is_told_unasked", |b| {
        let told = |b: &Bench, action: &str| {
            b.read(|ws| {
                let of = |i: &&FeedItem| matches!(i, FeedItem::From { text, .. } if text.starts_with("À faire de ton côté") && text.contains(action));
                ws.master.feed.iter().filter(of).count()
            })
        };
        let wait = |file: &str| format!("while [ ! -f \"$AGENTDECK_TRIAL_DIR/{file}\" ]; do sleep 0.05; done");

        // In front of the Master: written in the chat, with no question and no model call.
        b.asks("one", "Autorise les notifications dans Réglages.");
        b.reply("Je lance.", json!([launch("a", "alpha", "Notifications", "one")]));
        b.say("Vérifie les notifications dans alpha");
        b.settle(1);
        assert_eq!(told(b, "Autorise les notifications dans Réglages."), 1);
        assert_eq!(b.model_calls(), 1);

        // The user wrote to the agent meanwhile: its report is not lost with the turn it ended.
        b.agent("two", &wait("two"));
        b.asks("two", "Connecte-toi à npm.");
        b.reply("Je lance.", json!([launch("b", "alpha", "Publication", "two")]));
        b.say("Prépare la publication dans alpha");
        b.until("the second at work", |b| b.log("turns.log").contains(&"two".to_string()));
        let pane = b.read(|ws| ws.master.board.jobs()[1].pane.unwrap());
        b.say(&format!("@{} ajoute aussi la doc", pane + 1));
        b.step();
        std::fs::write(b.dir.join("two"), "").unwrap();
        b.until("the follow-up", |b| b.log("turns.log").contains(&"two.again".to_string()));
        b.settle(2);
        assert_eq!(told(b, "Connecte-toi à npm."), 1);

        // Sent back by a red check: the first report still counts.
        b.agent("three", "touch red");
        b.agent("three.again", "rm red; echo ok > ok.txt");
        b.asks("three", "Redémarre l'app.");
        b.reply("Je lance.", json!([isolated("c", "alpha", "Correctif", "three")]));
        b.say("Corrige alpha dans une copie");
        assert_eq!(b.settle(3)[2], merged());
        assert_eq!(told(b, "Redémarre l'app."), 1);

        // Elsewhere, several ends: it opens the notification, before the work that needs nothing.
        b.ws.update_in(b.cx, |ws, window, cx| ws.toggle_master(window, cx));
        b.agent("five", &wait("five"));
        b.asks("five", "Choisis le logo.");
        b.reply("Je lance.", json!([launch("d", "alpha", "Simple", "four"), launch("e", "alpha", "Logo", "five")]));
        b.say("Lance les deux");
        b.until("the simple one to end", |b| b.states().get(3) == Some(&JobState::Done));
        std::fs::write(b.dir.join("five"), "").unwrap();
        b.settle(5);
        let note = b.cx.shown_system_notifications().last().expect("a notification").clone();
        assert_eq!(note.title, "Le Master a besoin de toi");
        assert!(note.body.starts_with("À faire de ton côté : Choisis le logo."), "{note:?}");
        assert!(b.read(|ws| ws.master.news));

        // It outlives the app: the Master knows it when asked later.
        b.restart();
        b.reply("Choisis le logo.", json!([]));
        b.say("Il me reste quoi à faire ?");
        b.until("the reply", |b| b.feed_has("Choisis le logo."));
        let asked = b.log("master.log").join("\n");
        assert!(asked.rsplit("PROJECTS:").next().unwrap().contains("À faire de ton côté : Choisis le logo."));
    });
}

/// In a call it is said, even by the first part of a chain, whose end is otherwise kept quiet.
#[test]
fn what_the_user_must_do_is_said_in_a_call() {
    trial("what_the_user_must_do_is_said_in_a_call", |b| {
        b.ws.update_in(b.cx, |ws, window, cx| ws.start_master_call(window, cx));
        b.until("the call to listen", |b| b.read(|ws| ws.master.call_phase()) == Some(CallPhase::Listening));
        b.asks("one", "Autorise le micro.");
        let mut next = launch("b", "beta", "Suite", "two");
        next["after"] = json!("a");
        b.reply("Je lance.", json!([launch("a", "alpha", "Micro", "one"), next]));
        b.say("Vérifie le micro dans alpha, puis la suite dans beta");
        b.until("the action to be said", |b| b.spoken().contains("À faire de ton côté : Autorise le micro."));
        b.settle(2);
        b.until("the end to be said", |b| b.spoken().contains("Travail de two livré."));
        assert_eq!(b.spoken().matches("Autorise le micro").count(), 1, "{}", b.spoken());
    });
}

/// Closing the app used to wipe all the Master knew of its own work.
#[test]
fn the_master_remembers_its_work_after_a_restart() {
    trial("the_master_remembers_its_work_after_a_restart", |b| {
        b.agent("one", "true");
        b.reply("Je corrige le login.", json!([launch("a", "alpha", "Corrige login", "one")]));
        b.say("Corrige le login dans alpha");
        assert_eq!(b.settle(1), [JobState::Done]);

        b.restart();
        assert!(b.states().is_empty());
        b.say("fais le point");
        assert!(b.feed_has("Travail de one livré."));
        assert_eq!(b.model_calls(), 1, "the state of things costs no token");

        b.reply("J'ai corrigé le login.", json!([]));
        b.say("Qu'est-ce que tu as fait sur alpha ?");
        b.until("the reply", |b| b.feed_has("J'ai corrigé le login."));
        let asked = b.log("master.log").join("\n");
        let last = asked.rsplit("PROJECTS:").next().unwrap();
        assert!(last.contains("BEFORE: user: Corrige le login dans alpha / you: Je corrige le login."), "{last}");
        assert!(last.contains("Corrige login, sur alpha, est terminé : Travail de one livré."), "{last}");
    });
}

/// Details stay closed until they are asked for, close again, and never move the reader. The blue
/// dot is for what finished out of sight.
#[test]
fn tool_details_open_and_close() {
    use agentdeck_core::AgentEvent as E;
    trial("tool_details_open_and_close", |b| {
        let project = b.read(|ws| ws.projects.iter().position(|e| e.project.path.ends_with("alpha"))).unwrap();
        b.ws.update_in(b.cx, |ws, window, cx| {
            ws.toggle_master(window, cx);
            ws.new_session(project, AgentKind::Claude, window, cx);
        });
        b.step();
        let pane = b.read(|ws| ws.panes[ws.focused].clone());
        let feed = |b: &mut Bench, events: Vec<E>| {
            pane.update(b.cx, |p, cx| events.into_iter().for_each(|e| p.feed_event(e, cx)));
            b.step();
        };
        let tool = |id: &str| {
            [
                E::ToolCall { id: id.into(), name: "Bash".into(), input: json!({"command": format!("echo {id}")}) },
                E::ToolResult { id: id.into(), output: "sortie\n".repeat(30), is_error: false },
            ]
        };
        let say = |text: String| E::AssistantMessage { text };
        feed(b, (0..30).map(|i| say(format!("Message {i}"))).chain(tool("a")).collect());
        assert!(b.cx.debug_bounds("tool-30").is_some());
        assert!(b.cx.debug_bounds("tool-close-30").is_none(), "nothing opens by itself");
        let click = |b: &mut Bench, name: &'static str| {
            let at = b.cx.debug_bounds(name).unwrap_or_else(|| panic!("{name} is not on screen"));
            b.cx.simulate_click(at.center(), Modifiers::default());
            b.step();
        };
        click(b, "tool-30");
        assert!(b.cx.debug_bounds("tool-close-30").is_some());
        click(b, "tool-close-30");
        assert!(b.cx.debug_bounds("tool-close-30").is_none());
        click(b, "tool-30");
        click(b, "tool-30");
        assert!(b.cx.debug_bounds("tool-close-30").is_none(), "the row closes what it opened");

        // Three steps fold under one heading, which opens and closes them.
        feed(b, tool("b").into_iter().chain(tool("c")).collect());
        assert!(b.cx.debug_bounds("tool-31").is_none());
        click(b, "tool-group-30");
        assert!(b.cx.debug_bounds("tool-31").is_some());
        click(b, "tool-group-30");
        assert!(b.cx.debug_bounds("tool-31").is_none());

        // Someone reading further up is left where they are when something arrives.
        let scroll = |b: &Bench| pane.read_with(&*b.cx, |p, cx| p.transcript_view.read(cx).scroll_top());
        let position = b.cx.debug_bounds("tool-group-30").unwrap().center();
        b.cx.simulate_event(ScrollEvent { position, delta: ScrollDelta::Pixels(point(px(0.), px(300.))), ..Default::default() });
        b.step();
        let reading = scroll(b);
        feed(b, vec![say("Encore un".into())]);
        assert_eq!(scroll(b), reading, "the chat moved under the reader");

        // An edited message starts its turn again at the same place: the old reply is not shown.
        pane.update(b.cx, |p, cx| {
            p.transcript.truncate_from(1);
            p.feed_event(say("Nouvelle réponse".into()), cx);
        });
        b.step();
        let shown = pane.read_with(&*b.cx, |p, cx| p.transcript_view.read(cx).shown_reply(1).map(str::to_string));
        assert_eq!(shown.as_deref(), Some("Nouvelle réponse"));

        // The blue dot: only for a turn that ended out of sight, and gone once it is looked at.
        let done = || vec![E::TurnStarted, E::TurnCompleted { is_error: false, error: None }];
        let unread = |b: &Bench| b.read(|ws| ws.is_unread(ws.focused));
        b.cx.update(|window, _| window.activate_window());
        b.step();
        feed(b, done());
        assert!(!unread(b), "the chat was on screen");
        b.cx.deactivate_window();
        feed(b, done());
        assert!(unread(b));
        b.cx.update(|window, _| window.activate_window());
        b.step();
        assert!(!unread(b), "coming back to the window reads the chat");
        b.ws.update_in(b.cx, |ws, window, cx| ws.toggle_master(window, cx));
        feed(b, done());
        assert!(unread(b), "the Master covers the chat");
        b.ws.update_in(b.cx, |ws, window, cx| ws.toggle_master(window, cx));
        b.step();
        assert!(!unread(b), "closing the Master shows the chat again");
    });
}

impl Bench {
    /// Launch an Arena in alpha the way the sheet does.
    fn arena(&mut self, task: &str, count: usize) {
        let project = self.read(|ws| ws.projects.iter().position(|e| e.project.path.ends_with("alpha"))).unwrap();
        self.ws.update_in(self.cx, |ws, window, cx| {
            ws.select(project, cx);
            ws.open_arena_setup(window, cx);
            ws.set_arena_candidate_count(count, cx);
            ws.arena_prompt.update(cx, |s, cx| s.set_value(task.to_string(), window, cx));
            ws.start_arena(window, cx);
        });
        assert_eq!(self.read(|ws| ws.arena_setup_error.clone()), None);
    }

    fn verdict(&self, text: &str) {
        let line = json!({"type": "assistant", "message": {"content": [{"type": "text", "text": text}]}});
        std::fs::write(self.dir.join("verdict"), format!("{line}\n")).unwrap();
    }

    fn arena_done(&mut self) {
        self.until("the arena to end", |b| b.read(|ws| ws.arena_live.as_ref().is_some_and(|l| l.round == Round::Done)));
    }

    fn arena_says(&self) -> (Option<String>, Option<String>) {
        self.read(|ws| ws.arena_live.as_ref().map(|l| (l.progress(), l.notice.clone())).unwrap())
    }
}

/// Same task for all, a judge out of sight, the ideas of the loser ported into the base, and the
/// result on the branch after one click.
#[test]
fn an_arena_keeps_the_best_result_improved_by_the_others() {
    trial("an_arena_keeps_the_best_result_improved_by_the_others", |b| {
        b.agent("race", "case \"$(git branch --show-current)\" in *arena-a*) echo a > a.txt;; *) echo b > b.txt;; esac");
        b.agent("race.again", "echo 'idea of a' >> b.txt");
        b.verdict("Critères...\n\nBASE: B\nWHY: Plus simple.\nGRAFT A: the idea in a.txt");
        b.arena("do:race", 2);
        b.arena_done();
        // Codex is there but does not answer: the agent of the candidates judges instead.
        let judged = b.log("judge.log").join("\n");
        assert_eq!(b.log("judge.log").len(), 1);
        for part in ["# Candidate A", "+a", "# Candidate B", "+b", "Fini."] {
            assert!(judged.contains(part), "{part}: {judged}");
        }
        assert_eq!(b.log("turns.log"), ["race", "race", "race.again"]);
        assert_eq!(b.arena_says(), (Some("B l'emporte. Plus simple.".into()), None));
        assert_eq!(b.read(|ws| ws.arena_live.as_ref().unwrap().best()), Some(Winner::B));
        assert!(b.read(|ws| ws.arena_live.as_ref().unwrap().judge.is_none()), "the judge is gone");
        assert_eq!(b.commits("alpha"), 1, "nothing lands without a click");

        // What was sent is in the chats, the task first.
        let said = b.ws.read_with(&*b.cx, |ws, cx| format!("{:?}", ws.panes[1].read(cx).transcript.items));
        assert!(said.contains("do:race\\n\\n---\\nArena: 2 agents") && said.contains("From A: the idea in a.txt"), "{said}");

        b.ws.update_in(b.cx, |ws, window, cx| ws.keep_arena_winner(Winner::B, window, cx));
        b.step();
        assert_eq!(std::fs::read_to_string(b.repo("alpha").join("b.txt")).unwrap(), "b\nidea of a\n");
        assert!(!b.repo("alpha").join("a.txt").exists());
        assert!(b.read(|ws| ws.arena_run.is_none() && ws.arena_live.is_none()));
    });
}

/// A candidate that dies is left out, and a judge that does not answer leaves the choice open.
#[test]
fn an_arena_survives_a_lost_candidate_and_a_silent_judge() {
    trial("an_arena_survives_a_lost_candidate_and_a_silent_judge", |b| {
        b.agent("race", "case \"$(git branch --show-current)\" in *arena-c*) kill $PPID;; *) echo done > done.txt;; esac");
        b.arena("do:race", 3);
        b.arena_done();
        assert!(!b.log("judge.log").join("\n").contains("# Candidate C"));
        assert_eq!(b.arena_says(), (None, Some("Le juge n'a pas tranché : compare les diffs et choisis.".into())));
        assert_eq!(b.read(|ws| ws.arena_live.as_ref().unwrap().best()), None);
        b.ws.update_in(b.cx, |ws, window, cx| ws.close_arena(window, cx));

        // Alone at the finish: no judge to pay for.
        let asked = b.log("judge.log").len();
        b.agent("race", "case \"$(git branch --show-current)\" in *arena-a*) echo a > a.txt;; *) kill $PPID;; esac");
        b.arena("do:race", 2);
        b.arena_done();
        assert_eq!(b.log("judge.log").len(), asked);
        assert_eq!(b.arena_says(), (Some("A l'emporte. Seul candidat arrivé au bout.".into()), Some("Sans résultat : B".into())));
    });
}

/// Closing the Arena while the judge works stops everything.
#[test]
fn closing_an_arena_stops_its_judge() {
    trial("closing_an_arena_stops_its_judge", |b| {
        b.agent("race", "echo x > x.txt");
        // The judge never ends its turn.
        script(&b.dir.join("bin/cat"), "#!/bin/sh\ncase \"$1\" in */verdict) sleep 5;; *) exec /bin/cat \"$@\";; esac\n");
        b.verdict("BASE: A");
        b.arena("do:race", 2);
        b.until("the judge", |b| !b.log("judge.log").is_empty());
        b.ws.update_in(b.cx, |ws, window, cx| ws.close_arena(window, cx));
        for _ in 0..120 {
            b.step();
        }
        let open = b.ws.read_with(&*b.cx, |ws, cx| ws.panes.iter().filter(|p| p.read(cx).kind.is_some()).count());
        assert_eq!(open, 0);
        assert!(b.read(|ws| ws.arena_live.is_none() && ws.master.lent.is_empty()));
        assert_eq!(git(&b.repo("alpha"), &["worktree", "list"]).lines().count(), 1);
    });
}

/// Images and videos open over the window, never in another app.
#[test]
fn images_and_videos_open_in_the_app() {
    trial("images_and_videos_open_in_the_app", |b| {
        script(&b.dir.join("bin/open"), "#!/bin/sh\necho \"$*\" >> \"$AGENTDECK_TRIAL_DIR/open.log\"\n");
        let repo = b.repo("alpha");
        std::fs::copy(concat!(env!("CARGO_MANIFEST_DIR"), "/../../assets/AgentDeck-1024.png"), repo.join("shot.png")).unwrap();
        std::fs::write(repo.join("clip.mp4"), "not a real video").unwrap();
        let project = b.read(|ws| ws.projects.iter().position(|e| e.project.path.ends_with("alpha"))).unwrap();
        b.ws.update_in(b.cx, |ws, window, cx| {
            ws.toggle_master(window, cx);
            ws.new_session(project, AgentKind::Claude, window, cx);
        });
        b.until("the chat", |b| b.ws.read_with(&*b.cx, |ws, cx| ws.panes[ws.focused].read(cx).session_cwd().is_some()));
        b.ws.update_in(b.cx, |ws, _, cx| {
            let pane = ws.panes[ws.focused].clone();
            pane.update(cx, |p, cx| p.autosend("Regarde shot.png et clip.mp4".into(), cx));
        });
        for media in ["chat-media-0", "chat-media-1"] {
            let start = Instant::now();
            while b.cx.debug_bounds(media).is_none() {
                assert!(start.elapsed() < PATIENCE, "{media} is not in the chat");
                b.step();
            }
            assert!(b.cx.debug_bounds("media-viewer").is_none());
            // The image takes its size once it is loaded.
            for _ in 0..20 {
                b.step();
            }
            let thumb = b.cx.debug_bounds(media).unwrap();
            b.cx.simulate_click(thumb.center(), Modifiers::default());
            b.step();
            assert!(b.cx.debug_bounds("media-viewer").is_some(), "{media} did not open");
            // One closed by the button, the other by the keyboard.
            if media == "chat-media-0" {
                let close = b.cx.debug_bounds("media-close").unwrap();
                b.cx.simulate_click(close.center(), Modifiers::default());
            } else {
                b.cx.simulate_keystrokes("escape");
            }
            b.step();
            assert!(b.cx.debug_bounds("media-viewer").is_none(), "{media} did not close");
        }
        assert!(b.log("open.log").is_empty());
    });
}
