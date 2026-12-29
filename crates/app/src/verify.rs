//! Local, non-LLM verification gate (`prove-it-works`).
//!
//! Detection, execution and composer prefill live here so the UI never talks to
//! a model to decide whether a turn actually works. Failures are copied into
//! the visible composer; nothing is sent until the user hits Send.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant};

use tokio::io::AsyncReadExt;
#[cfg(unix)]
use tokio::process::Command;
use tokio::time::timeout;

/// Cap stored / prefilled output so a noisy suite cannot flood the composer.
pub const OUTPUT_CHAR_CAP: usize = 6_000;
pub const OUTPUT_LINE_CAP: usize = 80;
const RUN_TIMEOUT: Duration = Duration::from_secs(15 * 60);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stack {
    Cargo,
    Pnpm,
    Npm,
    Pytest,
    Go,
}

impl Stack {
    pub fn command(self) -> &'static str {
        match self {
            Stack::Cargo => "cargo test",
            Stack::Pnpm => "pnpm test",
            Stack::Npm => "npm test",
            Stack::Pytest => "pytest",
            Stack::Go => "go test ./...",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Detected {
    pub stack: Stack,
    pub command: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifyOutcome {
    pub command: String,
    pub exit_code: Option<i32>,
    pub output: String,
    pub duration_ms: u64,
    pub timed_out: bool,
}

impl VerifyOutcome {
    pub fn success(&self) -> bool {
        !self.timed_out && self.exit_code == Some(0)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VerifyStatus {
    Idle,
    Running,
    Passed,
    Failed,
    Disabled,
    Unavailable,
}

/// First matching stack wins: Rust, then Node, then Python, then Go.
pub fn detect_stack(root: &Path) -> Option<Detected> {
    if root.join("Cargo.toml").is_file() {
        return Some(detected(Stack::Cargo));
    }
    if root.join("package.json").is_file() {
        let stack = if root.join("pnpm-lock.yaml").is_file() { Stack::Pnpm } else { Stack::Npm };
        return Some(detected(stack));
    }
    if root.join("pyproject.toml").is_file() || root.join("pytest.ini").is_file() {
        return Some(detected(Stack::Pytest));
    }
    if root.join("go.mod").is_file() {
        return Some(detected(Stack::Go));
    }
    None
}

fn detected(stack: Stack) -> Detected {
    Detected { stack, command: stack.command().to_string() }
}

/// User override wins when non-empty; otherwise the detected stack command.
pub fn resolve_command(root: &Path, override_cmd: Option<&str>) -> Option<String> {
    if let Some(cmd) = override_cmd.map(str::trim).filter(|s| !s.is_empty()) {
        return Some(cmd.to_string());
    }
    detect_stack(root).map(|d| d.command)
}

pub fn trim_output(raw: &str) -> String {
    let stripped = strip_ansi(raw);
    let mut lines: Vec<&str> = stripped.lines().collect();
    if lines.len() > OUTPUT_LINE_CAP {
        lines = lines.split_off(lines.len() - OUTPUT_LINE_CAP);
    }
    let mut text = lines.join("\n");
    if text.len() > OUTPUT_CHAR_CAP {
        let start = text.len() - OUTPUT_CHAR_CAP;
        let start = text.ceil_char_boundary(start);
        text = text[start..].to_string();
    }
    text
}

fn strip_ansi(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' {
            if chars.peek() == Some(&'[') {
                chars.next();
                for next in chars.by_ref() {
                    if next.is_ascii_alphabetic() {
                        break;
                    }
                }
            }
            continue;
        }
        out.push(c);
    }
    out
}

/// Visible composer text for a failed run. Never sent automatically.
pub fn failure_prefill(command: &str, output: &str) -> String {
    let trimmed = trim_output(output);
    if trimmed.is_empty() {
        format!("Verification failed.\n\nCommand: {command}\n\nPlease fix the failure.")
    } else {
        format!("Verification failed.\n\nCommand: {command}\n\n{trimmed}\n\nPlease fix the failure.")
    }
}

pub fn append_prefill(existing: &str, addition: &str) -> String {
    let existing = existing.trim_end();
    if existing.is_empty() {
        addition.to_string()
    } else {
        format!("{existing}\n\n{addition}")
    }
}

#[cfg(unix)]
/// The system blocks signals on its background threads, and a child inherits that: a suite that stops
/// a process would wait for it for ever, and fail here only.
fn unblock_signals(command: &mut Command) {
    // SAFETY: both calls are async-signal-safe, and the set lives on the stack.
    unsafe {
        command.pre_exec(|| {
            let mut none = std::mem::zeroed();
            libc::sigemptyset(&mut none);
            libc::sigprocmask(libc::SIG_SETMASK, &none, std::ptr::null_mut());
            Ok(())
        });
    }
}

/// Run `command` in `cwd` through the user's shell and capture the exit code.
pub async fn run(cwd: PathBuf, command: String) -> VerifyOutcome {
    let started = Instant::now();
    let mut shell = agentdeck_core::platform::check_command(&shell(), &command, &cwd);
    #[cfg(unix)]
    unblock_signals(&mut shell);
    let mut child = match shell
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
    {
        Ok(child) => child,
        Err(err) => {
            return VerifyOutcome {
                command,
                exit_code: None,
                output: format!("failed to start verification: {err}"),
                duration_ms: started.elapsed().as_millis() as u64,
                timed_out: false,
            };
        }
    };

    let tree = agentdeck_core::platform::Tree::of(child.id(), &cwd);
    let mut stdout = child.stdout.take();
    let mut stderr = child.stderr.take();
    let stdout_task = tokio::spawn(async move {
        let mut buf = Vec::new();
        if let Some(out) = stdout.as_mut() {
            let _ = out.read_to_end(&mut buf).await;
        }
        buf
    });
    let stderr_task = tokio::spawn(async move {
        let mut buf = Vec::new();
        if let Some(err) = stderr.as_mut() {
            let _ = err.read_to_end(&mut buf).await;
        }
        buf
    });

    let wait = timeout(RUN_TIMEOUT, child.wait()).await;
    let (exit_code, timed_out) = match wait {
        Ok(Ok(status)) => (status.code(), false),
        Ok(Err(_)) => (None, false),
        Err(_) => {
            // Its own children hold the output open.
            tree.kill();
            let _ = child.kill().await;
            (None, true)
        }
    };
    let mut combined = stdout_task.await.unwrap_or_default();
    combined.extend(stderr_task.await.unwrap_or_default());
    let mut output = String::from_utf8_lossy(&combined).into_owned();
    if timed_out {
        if !output.is_empty() {
            output.push('\n');
        }
        output.push_str("verification timed out");
    }
    VerifyOutcome {
        command,
        exit_code,
        output,
        duration_ms: started.elapsed().as_millis() as u64,
        timed_out,
    }
}

fn shell() -> String {
    std::env::var("SHELL").ok().filter(|s| !s.is_empty()).unwrap_or_else(|| "/bin/sh".into())
}

/// After a turn: run at most once, and only when the tree is dirty.
pub fn should_auto_run(disabled: bool, already_running: bool, dirty: bool, armed: bool) -> bool {
    !disabled && !already_running && dirty && armed
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::sync::atomic::{AtomicU64, Ordering};

    static SEQ: AtomicU64 = AtomicU64::new(0);

    fn temp_dir() -> PathBuf {
        let n = SEQ.fetch_add(1, Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!(
            "agentdeck-verify-{}-{}-{}",
            std::process::id(),
            n,
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn touch(dir: &Path, name: &str) {
        fs::write(dir.join(name), b"").unwrap();
    }

    #[test]
    fn detects_cargo() {
        let dir = temp_dir();
        touch(&dir, "Cargo.toml");
        let d = detect_stack(&dir).unwrap();
        assert_eq!(d.stack, Stack::Cargo);
        assert_eq!(d.command, "cargo test");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn detects_pnpm_when_lockfile_present() {
        let dir = temp_dir();
        touch(&dir, "package.json");
        touch(&dir, "pnpm-lock.yaml");
        let d = detect_stack(&dir).unwrap();
        assert_eq!(d.stack, Stack::Pnpm);
        assert_eq!(d.command, "pnpm test");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn detects_npm_without_pnpm_lock() {
        let dir = temp_dir();
        touch(&dir, "package.json");
        let d = detect_stack(&dir).unwrap();
        assert_eq!(d.stack, Stack::Npm);
        assert_eq!(d.command, "npm test");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn detects_pytest_from_pyproject_or_ini() {
        let a = temp_dir();
        touch(&a, "pyproject.toml");
        assert_eq!(detect_stack(&a).unwrap().command, "pytest");
        let b = temp_dir();
        touch(&b, "pytest.ini");
        assert_eq!(detect_stack(&b).unwrap().command, "pytest");
        let _ = fs::remove_dir_all(&a);
        let _ = fs::remove_dir_all(&b);
    }

    #[test]
    fn detects_go() {
        let dir = temp_dir();
        touch(&dir, "go.mod");
        assert_eq!(detect_stack(&dir).unwrap().command, "go test ./...");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn cargo_wins_over_package_json() {
        let dir = temp_dir();
        touch(&dir, "Cargo.toml");
        touch(&dir, "package.json");
        assert_eq!(detect_stack(&dir).unwrap().stack, Stack::Cargo);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn override_beats_detection_and_blank_falls_back() {
        let dir = temp_dir();
        touch(&dir, "Cargo.toml");
        assert_eq!(resolve_command(&dir, Some("cargo test --lib")).as_deref(), Some("cargo test --lib"));
        assert_eq!(resolve_command(&dir, Some("   ")).as_deref(), Some("cargo test"));
        assert_eq!(resolve_command(&dir, None).as_deref(), Some("cargo test"));
        let empty = temp_dir();
        assert_eq!(resolve_command(&empty, None), None);
        let _ = fs::remove_dir_all(&dir);
        let _ = fs::remove_dir_all(&empty);
    }

    #[test]
    fn failure_prefill_includes_command_and_trimmed_output() {
        let text = failure_prefill("cargo test", "error: boom\nFAILED");
        assert!(text.contains("Command: cargo test"));
        assert!(text.contains("error: boom"));
        assert!(text.contains("FAILED"));
        assert!(text.starts_with("Verification failed."));
    }

    #[test]
    fn trim_output_keeps_the_tail_and_strips_ansi() {
        let mut raw = String::new();
        for i in 0..120 {
            raw.push_str(&format!("line {i}\n"));
        }
        raw.push_str("\u{1b}[31mred\u{1b}[0m\n");
        let trimmed = trim_output(&raw);
        assert!(!trimmed.contains("line 0\n"));
        assert!(trimmed.contains("line 119"));
        assert!(trimmed.contains("red"));
        assert!(!trimmed.contains('\u{1b}'));
        assert!(trimmed.lines().count() <= OUTPUT_LINE_CAP);
    }

    #[test]
    fn auto_run_is_bounded_to_armed_dirty_idle_turns() {
        assert!(should_auto_run(false, false, true, true));
        assert!(!should_auto_run(true, false, true, true));
        assert!(!should_auto_run(false, true, true, true));
        assert!(!should_auto_run(false, false, false, true));
        assert!(!should_auto_run(false, false, true, false));
    }

    #[cfg(unix)]
    #[test]
    fn async_run_captures_exit_code_and_output() {
        let dir = temp_dir();
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let ok = rt.block_on(run(dir.clone(), "printf 'hello-verify\\n'".into()));
        assert_eq!(ok.exit_code, Some(0));
        assert!(ok.success());
        assert!(ok.output.contains("hello-verify"));

        let fail = rt.block_on(run(dir.clone(), "printf 'nope\\n' >&2; exit 7".into()));
        assert_eq!(fail.exit_code, Some(7));
        assert!(!fail.success());
        assert!(fail.output.contains("nope"));
        let prefill = failure_prefill(&fail.command, &fail.output);
        assert!(prefill.contains("exit") || prefill.contains("nope"));
        assert!(prefill.contains(&fail.command));
        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn a_command_can_be_stopped_from_a_background_thread() {
        let dir = temp_dir();
        let outcome = std::thread::spawn(move || {
            // What Grand Central Dispatch does to its own threads.
            unsafe {
                let mut all = std::mem::zeroed();
                libc::sigfillset(&mut all);
                libc::pthread_sigmask(libc::SIG_SETMASK, &all, std::ptr::null_mut());
            }
            let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
            rt.block_on(run(dir, "sh -c 'kill $$; echo alive'; echo end".into()))
        });
        let output = outcome.join().unwrap().output;
        assert!(output.contains("end") && !output.contains("alive"), "{output}");
    }
}
