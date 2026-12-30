//! The `!` composer line: a shell command run locally in the chat's folder, never sent to the model.
//! Output streams back as `BashEvent`s; dropping or stopping the `BashControl` kills the whole process group.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use agentdeck_core::platform;
use tokio::io::AsyncReadExt;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};

use crate::session::{self, BashRun, BashStatus};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ComposerLine {
    Empty,
    Bash { command: String },
    Agent(String),
}

/// Parse at the composer boundary. Trimmed input that starts with `!` is bash
/// and never goes to the model. An empty command after `!` is still bash.
pub fn parse_composer(input: &str) -> ComposerLine {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return ComposerLine::Empty;
    }
    if let Some(rest) = trimmed.strip_prefix('!') {
        return ComposerLine::Bash { command: rest.trim().to_string() };
    }
    ComposerLine::Agent(input.to_string())
}

/// The shell of the built-in terminal; on Unix, the one of `!` commands too.
pub fn user_shell() -> String {
    #[cfg(windows)]
    {
        platform::windows::power_shell().to_string_lossy().into_owned()
    }
    #[cfg(not(windows))]
    std::env::var("SHELL").ok().filter(|s| !s.is_empty()).unwrap_or_else(|| "/bin/zsh".into())
}

#[derive(Debug, Clone)]
pub enum BashEvent {
    Stdout { id: String, chunk: String },
    Stderr { id: String, chunk: String },
    Finished { id: String, status: BashStatus, duration_ms: u64 },
}

pub struct BashControl {
    pid: u32,
    stop: Arc<AtomicBool>,
    /// What the command started, on Windows.
    tree: Arc<platform::Tree>,
}

impl BashControl {
    pub fn stop(&self) {
        self.stop.store(true, Ordering::SeqCst);
        kill_group(self.pid);
        self.tree.kill();
    }
}

impl Drop for BashControl {
    fn drop(&mut self) {
        self.stop();
    }
}

pub fn spawn(id: String, cwd: PathBuf, command: String) -> (BashControl, UnboundedReceiver<BashEvent>) {
    let (tx, rx) = unbounded_channel();
    let stop = Arc::new(AtomicBool::new(false));
    let stop_flag = stop.clone();
    let started = Instant::now();

    let mut cmd = platform::shell_command(&user_shell(), &command, &cwd);
    cmd.stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    #[cfg(unix)]
    {
        cmd.process_group(0);
    }

    let spawned = {
        let _guard = session::runtime().enter();
        cmd.spawn()
    };
    let child = match spawned {
        Ok(child) => child,
        Err(e) => {
            let duration_ms = started.elapsed().as_millis() as u64;
            let _ = tx.send(BashEvent::Stderr { id: id.clone(), chunk: format!("{e}\n") });
            let _ = tx.send(BashEvent::Finished {
                id,
                status: BashStatus::Exited { code: 127 },
                duration_ms,
            });
            return (BashControl { pid: 0, stop, tree: Arc::new(platform::Tree::of(None, &cwd)) }, rx);
        }
    };
    let pid = child.id().unwrap_or(0);
    let tree = Arc::new(platform::Tree::of(child.id(), &cwd));
    let control = BashControl { pid, stop, tree: tree.clone() };

    session::runtime().spawn(run_child(id, child, tree, tx, stop_flag, started));
    (control, rx)
}

async fn run_child(
    id: String,
    mut child: tokio::process::Child,
    tree: Arc<platform::Tree>,
    tx: UnboundedSender<BashEvent>,
    stop: Arc<AtomicBool>,
    started: Instant,
) {
    let pid = child.id().unwrap_or(0);
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let tx_out = tx.clone();
    let tx_err = tx.clone();
    let id_out = id.clone();
    let id_err = id.clone();
    let out_task = tokio::spawn(async move {
        if let Some(stream) = stdout {
            pump_stream(stream, id_out, true, tx_out).await;
        }
    });
    let err_task = tokio::spawn(async move {
        if let Some(stream) = stderr {
            pump_stream(stream, id_err, false, tx_err).await;
        }
    });

    let status = loop {
        if stop.load(Ordering::SeqCst) {
            kill_group(pid);
            tree.kill();
            let _ = child.start_kill();
            break child.wait().await;
        }
        tokio::select! {
            waited = child.wait() => break waited,
            _ = tokio::time::sleep(std::time::Duration::from_millis(20)) => {}
        }
    };

    let _ = out_task.await;
    let _ = err_task.await;

    let duration_ms = started.elapsed().as_millis() as u64;
    let bash_status = if stop.load(Ordering::SeqCst) {
        BashStatus::Stopped
    } else {
        let code = status.ok().and_then(|s| s.code()).unwrap_or(-1);
        BashStatus::Exited { code }
    };
    let _ = tx.send(BashEvent::Finished { id, status: bash_status, duration_ms });
}

async fn pump_stream<R: tokio::io::AsyncRead + Unpin>(
    mut reader: R,
    id: String,
    stdout: bool,
    tx: UnboundedSender<BashEvent>,
) {
    let mut buf = vec![0u8; 4096];
    let mut pending = Vec::new();
    loop {
        let n = match reader.read(&mut buf).await {
            Ok(0) => break,
            Ok(n) => n,
            Err(_) => break,
        };
        pending.extend_from_slice(&buf[..n]);
        emit_utf8(&mut pending, &id, stdout, &tx, false);
    }
    emit_utf8(&mut pending, &id, stdout, &tx, true);
}

fn emit_utf8(pending: &mut Vec<u8>, id: &str, stdout: bool, tx: &UnboundedSender<BashEvent>, flush: bool) {
    loop {
        match std::str::from_utf8(pending) {
            Ok(s) => {
                if !s.is_empty() {
                    send_chunk(tx, id, stdout, s.to_string());
                }
                pending.clear();
                return;
            }
            Err(e) => {
                let valid = e.valid_up_to();
                if valid > 0 {
                    let chunk = String::from_utf8_lossy(&pending[..valid]).into_owned();
                    send_chunk(tx, id, stdout, chunk);
                    pending.drain(..valid);
                    continue;
                }
                if flush || pending.len() >= 4 {
                    let chunk = String::from_utf8_lossy(pending).into_owned();
                    if !chunk.is_empty() {
                        send_chunk(tx, id, stdout, chunk);
                    }
                    pending.clear();
                }
                return;
            }
        }
    }
}

fn send_chunk(tx: &UnboundedSender<BashEvent>, id: &str, stdout: bool, chunk: String) {
    let event = if stdout {
        BashEvent::Stdout { id: id.to_string(), chunk }
    } else {
        BashEvent::Stderr { id: id.to_string(), chunk }
    };
    let _ = tx.send(event);
}

fn kill_group(pid: u32) {
    if pid == 0 {
        return;
    }
    #[cfg(unix)]
    unsafe {
        libc::killpg(pid as i32, libc::SIGTERM);
        libc::killpg(pid as i32, libc::SIGKILL);
    }
    #[cfg(not(unix))]
    {
        let _ = pid;
    }
}

pub fn run_output(run: &BashRun) -> String {
    let mut out = run.stdout.clone();
    if !run.stderr.is_empty() {
        if !out.is_empty() && !out.ends_with('\n') {
            out.push('\n');
        }
        out.push_str(&run.stderr);
    }
    out
}

pub fn agent_draft(run: &BashRun) -> String {
    let output = run_output(run);
    if output.trim().is_empty() {
        format!("!{}", run.command)
    } else {
        format!("!{}\n{output}", run.command)
    }
}

pub fn format_duration(ms: u64) -> String {
    if ms < 1000 {
        format!("{ms}ms")
    } else {
        format!("{:.1}s", ms as f64 / 1000.0)
    }
}

pub fn status_label(run: &BashRun, now_ms: i64) -> String {
    match run.status {
        BashStatus::Running => {
            let elapsed = (now_ms - run.started_at_ms).max(0) as u64;
            format!("{} · running", format_duration(elapsed))
        }
        BashStatus::Exited { code } => format!("{} · code {code}", format_duration(run.duration_ms)),
        BashStatus::Stopped => format!("{} · stopped", format_duration(run.duration_ms)),
    }
}

#[cfg(test)]
pub async fn run_collect(cwd: &std::path::Path, command: &str) -> (BashStatus, String, String, u64, Vec<String>) {
    let id = "test".to_string();
    let (control, mut rx) = spawn(id, cwd.to_path_buf(), command.to_string());
    let mut stdout = String::new();
    let mut stderr = String::new();
    let mut stdout_chunks = Vec::new();
    let mut status = BashStatus::Exited { code: -1 };
    let mut duration_ms = 0;
    while let Some(event) = rx.recv().await {
        match event {
            BashEvent::Stdout { chunk, .. } => {
                stdout_chunks.push(chunk.clone());
                stdout.push_str(&chunk);
            }
            BashEvent::Stderr { chunk, .. } => stderr.push_str(&chunk),
            BashEvent::Finished { status: s, duration_ms: d, .. } => {
                status = s;
                duration_ms = d;
                break;
            }
        }
    }
    drop(control);
    (status, stdout, stderr, duration_ms, stdout_chunks)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::BashStatus;
    #[cfg(unix)]
    use std::time::{Duration, Instant};

    fn temp_project(tag: &str) -> PathBuf {
        let p = std::env::temp_dir().join(format!(
            "agentdeck-bash-{tag}-{}-{}",
            std::process::id(),
            crate::usage::now_ms()
        ));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        p
    }

    #[test]
    fn parse_bang_is_bash_and_empty_is_noop() {
        assert_eq!(parse_composer("hello"), ComposerLine::Agent("hello".into()));
        assert_eq!(parse_composer("  !pwd  "), ComposerLine::Bash { command: "pwd".into() });
        assert_eq!(parse_composer("!"), ComposerLine::Bash { command: String::new() });
        assert_eq!(parse_composer("!   "), ComposerLine::Bash { command: String::new() });
        assert_eq!(parse_composer("   "), ComposerLine::Empty);
        assert_eq!(
            parse_composer("!for i in 1 2 3; do echo $i; done"),
            ComposerLine::Bash { command: "for i in 1 2 3; do echo $i; done".into() }
        );
    }

    #[cfg(unix)]
    #[test]
    fn runner_pwd_uses_project_cwd() {
        let dir = temp_project("pwd");
        let canon = std::fs::canonicalize(&dir).unwrap();
        let (status, stdout, _, _, _) = session::runtime().block_on(run_collect(&dir, "pwd"));
        assert_eq!(status, BashStatus::Exited { code: 0 });
        assert_eq!(stdout.trim(), canon.to_string_lossy());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn runner_streams_lines_in_order_while_running() {
        let dir = temp_project("stream");
        let started = Instant::now();
        let (status, stdout, _, duration_ms, chunks) = session::runtime().block_on(async {
            let id = "stream".to_string();
            let (control, mut rx) = spawn(
                id,
                dir.clone(),
                "for i in 1 2 3; do echo $i; sleep 1; done".into(),
            );
            let mut stdout = String::new();
            let mut chunks = Vec::new();
            let mut saw_one_before_done = false;
            let mut status = BashStatus::Exited { code: -1 };
            let mut duration_ms = 0;
            while let Some(event) = rx.recv().await {
                match event {
                    BashEvent::Stdout { chunk, .. } => {
                        if stdout.is_empty() && chunk.contains('1') && !chunk.contains('3') {
                            saw_one_before_done = true;
                        }
                        chunks.push(chunk.clone());
                        stdout.push_str(&chunk);
                    }
                    BashEvent::Stderr { .. } => {}
                    BashEvent::Finished { status: s, duration_ms: d, .. } => {
                        status = s;
                        duration_ms = d;
                        break;
                    }
                }
            }
            drop(control);
            assert!(saw_one_before_done, "first line should arrive before the command finishes");
            (status, stdout, String::new(), duration_ms, chunks)
        });
        assert_eq!(status, BashStatus::Exited { code: 0 });
        let lines: Vec<&str> = stdout.lines().collect();
        assert_eq!(lines, vec!["1", "2", "3"]);
        assert!(duration_ms >= 2500, "duration {duration_ms} should cover the sleeps");
        assert!(started.elapsed() >= Duration::from_millis(2500));
        let joined = chunks.concat();
        let i1 = joined.find('1').unwrap();
        let i2 = joined.find('2').unwrap();
        let i3 = joined.find('3').unwrap();
        assert!(i1 < i2 && i2 < i3);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn runner_exit_3() {
        let dir = temp_project("exit3");
        let (status, _, _, _, _) = session::runtime().block_on(run_collect(&dir, "exit 3"));
        assert_eq!(status, BashStatus::Exited { code: 3 });
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn stop_kills_sleep_children() {
        let dir = temp_project("stop");
        let pid_file = dir.join("child.pid");
        let command = format!("sleep 60 & echo $! > '{}'; wait", pid_file.display());
        session::runtime().block_on(async {
            let (control, mut rx) = spawn("stop".into(), dir.clone(), command);
            let t0 = Instant::now();
            while !pid_file.exists() && t0.elapsed() < Duration::from_secs(3) {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            let child_pid: i32 = std::fs::read_to_string(&pid_file).unwrap().trim().parse().unwrap();
            control.stop();
            let mut status = None;
            while let Some(event) = rx.recv().await {
                if let BashEvent::Finished { status: s, .. } = event {
                    status = Some(s);
                    break;
                }
            }
            assert_eq!(status, Some(BashStatus::Stopped));
            assert!(t0.elapsed() < Duration::from_secs(5), "stop should interrupt sleep 60");
            tokio::time::sleep(Duration::from_millis(50)).await;
            let alive = unsafe { libc::kill(child_pid, 0) == 0 };
            assert!(!alive, "sleep child {child_pid} should be dead after Arrêter");
            drop(control);
        });
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn persist_roundtrip_and_merge_after_history() {
        let dir = temp_project("persist");
        let state = dir.join("AgentDeck/state.json");
        let run = BashRun {
            id: "b1".into(),
            command: "pwd".into(),
            stdout: "/tmp/proj\n".into(),
            stderr: String::new(),
            started_at_ms: 10,
            duration_ms: 4,
            status: BashStatus::Exited { code: 0 },
            after_cli_items: 2,
        };
        let json = serde_json::to_vec(&vec![run.clone()]).unwrap();
        agentdeck_store::save_bash_sidecar(&state, "conv-9", &json).unwrap();
        let loaded: Vec<BashRun> =
            serde_json::from_slice(&agentdeck_store::load_bash_sidecar(&state, "conv-9").unwrap()).unwrap();
        assert_eq!(loaded, vec![run.clone()]);

        let history = vec![
            crate::session::Item::User("hello".into()),
            crate::session::Item::Assistant("hi".into()),
            crate::session::Item::User("again".into()),
        ];
        let merged = crate::session::merge_bash_runs(history, loaded);
        assert_eq!(merged.len(), 4);
        assert!(matches!(&merged[0], crate::session::Item::User(s) if s == "hello"));
        assert!(matches!(&merged[1], crate::session::Item::Assistant(s) if s == "hi"));
        assert!(matches!(&merged[2], crate::session::Item::Bash(r) if r.command == "pwd"));
        assert!(matches!(&merged[3], crate::session::Item::User(s) if s == "again"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn copy_and_agent_draft_use_command_and_output() {
        let run = BashRun {
            id: "b1".into(),
            command: "pwd".into(),
            stdout: "/proj\n".into(),
            stderr: "warn\n".into(),
            started_at_ms: 1,
            duration_ms: 2,
            status: BashStatus::Exited { code: 0 },
            after_cli_items: 0,
        };
        assert_eq!(run_output(&run), "/proj\nwarn\n");
        assert_eq!(agent_draft(&run), "!pwd\n/proj\nwarn\n");
        assert_eq!(status_label(&run, 10), "2ms · code 0");
        let failed = BashRun { status: BashStatus::Exited { code: 3 }, duration_ms: 5, ..run };
        assert_eq!(status_label(&failed, 10), "5ms · code 3");
    }
}
