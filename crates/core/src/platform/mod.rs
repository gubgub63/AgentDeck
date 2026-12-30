//! What differs between macOS and Windows: folders, child processes and their trees, shells,
//! opening things.

use std::ffi::OsStr;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;

#[cfg(any(windows, test))]
mod shim;
#[cfg(windows)]
pub mod windows;

#[cfg(windows)]
pub use windows::Tree;

/// The user's home folder. The CLIs keep `.claude` and `.codex` there on every system.
pub fn home_dir() -> Option<PathBuf> {
    std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).map(PathBuf::from)
}

/// AgentDeck's own folder: conversations, settings, worktrees.
pub fn data_dir() -> Option<PathBuf> {
    #[cfg(windows)]
    {
        // Local, not roaming: worktrees are big.
        std::env::var_os("LOCALAPPDATA").map(|p| PathBuf::from(p).join("AgentDeck"))
    }
    #[cfg(not(windows))]
    {
        Some(home_dir()?.join("Library/Application Support/AgentDeck"))
    }
}

/// `std::fs::canonicalize`, without the `\\?\` form that git and the CLIs do not take.
pub fn canonicalize(path: impl AsRef<Path>) -> io::Result<PathBuf> {
    let real = std::fs::canonicalize(&path)?;
    #[cfg(windows)]
    let real = keep_drive(std::path::absolute(&path)?, plain(real));
    Ok(real)
}

/// A mapped drive resolves to its share, where `cmd` cannot work: keep the letter that was given.
#[cfg(any(windows, test))]
fn keep_drive(given: PathBuf, real: PathBuf) -> PathBuf {
    let letter = given.to_str().is_some_and(|g| g.as_bytes().get(1) == Some(&b':'));
    if letter && real.to_str().is_some_and(is_share) { given } else { real }
}

/// `\\server\share\…`, with no drive letter.
#[cfg(any(windows, test))]
fn is_share(path: &str) -> bool {
    let path = path.replace('/', "\\");
    path.starts_with(r"\\") && !path.starts_with(r"\\?\") && !path.starts_with(r"\\.\")
}

/// `path` is `folder` or below, name by name, whatever the case.
#[cfg(any(windows, test))]
fn within(path: &Path, folder: &Path) -> bool {
    let names = |p: &Path| p.to_string_lossy().split(['/', '\\']).filter(|n| !n.is_empty()).map(str::to_lowercase).collect::<Vec<_>>();
    names(path).starts_with(&names(folder))
}

/// What PowerShell runs for `line`: UTF-8 out, no progress bar, and the exit code of the last native
/// command, or 1 when PowerShell itself failed.
#[cfg(any(windows, test))]
fn power_script(line: &str) -> String {
    format!(
        "$ProgressPreference = 'SilentlyContinue'\n\
         try {{ [Console]::OutputEncoding = New-Object System.Text.UTF8Encoding $false }} catch {{}}\n\
         $OutputEncoding = [Console]::OutputEncoding\n\
         {line}\n\
         $agentdeckOk = $?\n\
         if ($agentdeckOk) {{ exit 0 }}\n\
         if ($LASTEXITCODE) {{ exit $LASTEXITCODE }}\n\
         exit 1\n"
    )
}

/// `line` has `&&` or `||` outside quotes: Windows PowerShell 5.1 refuses it.
#[cfg(any(windows, test))]
fn chains(line: &str) -> bool {
    let (mut quote, mut last) = (None, ' ');
    let mut chars = line.chars();
    while let Some(c) = chars.next() {
        match quote {
            // A doubled quote closes and opens again, which comes to the same.
            Some(q) if c == q => quote = None,
            Some('"') if c == '`' => {
                chars.next();
            }
            Some(_) => {}
            None if c == '`' => {
                chars.next();
                last = ' ';
                continue;
            }
            None if c == '\'' || c == '"' => quote = Some(c),
            None if (c == '&' || c == '|') && last == c => return true,
            None => {}
        }
        last = c;
    }
    false
}

/// What `cmd` runs on a network folder: `pushd` gives it a drive letter, `popd` gives it back and
/// the exit code is kept. `call` reads `%errorlevel%` when it runs, without delayed expansion, which
/// would eat the `!` of `line`.
#[cfg(any(windows, test))]
fn share_script(folder: &str, line: &str) -> String {
    format!("pushd \"{folder}\" || exit 1 & {line} & call set AGENTDECK_EXIT=%^errorlevel%& popd & call exit %^AGENTDECK_EXIT%")
}

/// What `-EncodedCommand` takes: UTF-16, little end first, in base64.
#[cfg(any(windows, test))]
fn encoded(script: &str) -> String {
    const DIGITS: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let bytes: Vec<u8> = script.encode_utf16().flat_map(u16::to_le_bytes).collect();
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let n = chunk.iter().enumerate().fold(0u32, |n, (i, b)| n | u32::from(*b) << (16 - 8 * i));
        for i in 0..4 {
            out.push(if i <= chunk.len() { DIGITS[(n >> (18 - 6 * i) & 63) as usize] as char } else { '=' });
        }
    }
    out
}

#[cfg(any(windows, test))]
fn plain(path: PathBuf) -> PathBuf {
    let Some(text) = path.to_str() else { return path };
    if let Some(share) = text.strip_prefix(r"\\?\UNC\") {
        return PathBuf::from(format!(r"\\{share}"));
    }
    match text.strip_prefix(r"\\?\") {
        Some(rest) if rest.as_bytes().get(1) == Some(&b':') => PathBuf::from(rest),
        _ => path,
    }
}

/// `path` with the separators of the system, for the programs that insist.
pub fn native_path(path: &Path) -> PathBuf {
    if cfg!(windows) { PathBuf::from(path.to_string_lossy().replace('/', "\\")) } else { path.to_path_buf() }
}

/// `rename` over a file. Windows refuses while a scanner or a reader holds it: try again.
pub fn replace_file(from: impl AsRef<Path>, to: impl AsRef<Path>) -> io::Result<()> {
    let mut tries = 0;
    loop {
        match std::fs::rename(&from, &to) {
            Err(e) if cfg!(windows) && (e.kind() == io::ErrorKind::PermissionDenied || matches!(e.raw_os_error(), Some(5 | 32 | 33))) && tries < 20 => {
                tries += 1;
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            done => return done,
        }
    }
}

/// A child of the app. On Windows it opens no console window, and an npm `.cmd` shim is replaced by
/// what it runs: a batch file cannot take an argument with a new line.
pub fn command(program: impl AsRef<OsStr>) -> Command {
    #[cfg(windows)]
    {
        windows::command(program.as_ref())
    }
    #[cfg(not(windows))]
    {
        Command::new(program)
    }
}

/// [`command`] for the async runtime.
pub fn tokio_command(program: impl AsRef<OsStr>) -> tokio::process::Command {
    #[cfg(windows)]
    {
        windows::tokio_command(program.as_ref())
    }
    #[cfg(not(windows))]
    {
        tokio::process::Command::new(program)
    }
}

/// Run what the user typed in a shell, in `folder`: `shell -c` on Unix, PowerShell on Windows, where
/// `shell` is not used.
pub fn shell_command(shell: &str, line: &str, folder: &Path) -> tokio::process::Command {
    #[cfg(windows)]
    {
        let _ = shell;
        windows::shell_command(line, folder)
    }
    #[cfg(not(windows))]
    {
        let mut command = tokio::process::Command::new(shell);
        command.arg("-c").arg(line).current_dir(folder);
        command
    }
}

/// [`shell_command`] for the verification of a project: on Windows, `cmd` when it is one line.
pub fn check_command(shell: &str, line: &str, folder: &Path) -> tokio::process::Command {
    #[cfg(windows)]
    {
        let _ = shell;
        windows::check_command(line, folder)
    }
    #[cfg(not(windows))]
    {
        shell_command(shell, line, folder)
    }
}

/// Refuse to start `program` where it would end up working in another folder.
pub fn check_folder(program: &Path, folder: &Path) -> io::Result<()> {
    #[cfg(windows)]
    {
        windows::check_folder(program, folder)
    }
    #[cfg(not(windows))]
    {
        let _ = (program, folder);
        Ok(())
    }
}

/// A child and all it starts, to stop them together. On Windows they are in a job; dropping the
/// `Tree` ends nothing. On Unix process groups do that where needed.
#[cfg(not(windows))]
pub struct Tree;

#[cfg(not(windows))]
impl Tree {
    pub fn of(_pid: Option<u32>, _folder: &Path) -> Self {
        Self
    }

    pub fn kill(&self) {}
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_verbatim_prefix_is_removed() {
        for (from, to) in [(r"\\?\C:\work\site", r"C:\work\site"), (r"\\?\UNC\server\share", r"\\server\share"), (r"\\?\Volume{1}\x", r"\\?\Volume{1}\x"), ("/work/site", "/work/site")] {
            assert_eq!(plain(PathBuf::from(from)), PathBuf::from(to));
        }
    }

    #[test]
    fn a_mapped_drive_keeps_its_letter() {
        let kept = |given: &str, real: &str| keep_drive(given.into(), real.into());
        assert_eq!(kept(r"Z:\site", r"\\server\share\site"), PathBuf::from(r"Z:\site"));
        assert_eq!(kept(r"C:\link", r"D:\site"), PathBuf::from(r"D:\site"));
        assert_eq!(kept(r"\\server\share", r"\\server\share"), PathBuf::from(r"\\server\share"));
        assert!(is_share("//server/share") && !is_share(r"\\?\Volume{1}\x") && !is_share(r"C:\x"));
    }

    #[test]
    fn folders_are_compared_name_by_name() {
        assert!(within(Path::new(r"C:\Store\WT\src"), Path::new(r"c:\store\wt")));
        assert!(within(Path::new(r"C:\store\wt"), Path::new("C:/store/wt/")));
        assert!(!within(Path::new(r"C:\store\wt-2"), Path::new(r"C:\store\wt")));
    }

    #[test]
    fn a_script_exits_as_its_last_command_did() {
        let script = power_script("git diff --quiet; echo ok");
        assert!(script.ends_with("$agentdeckOk = $?\nif ($agentdeckOk) { exit 0 }\nif ($LASTEXITCODE) { exit $LASTEXITCODE }\nexit 1\n"), "{script}");
    }

    #[test]
    fn chains_are_found_outside_quotes() {
        for line in ["a && b", "a||b", "echo 'x' && b", "echo \"a`\"\" || b", "echo 'it''s' && b"] {
            assert!(chains(line), "{line}");
        }
        for line in ["a & b", "a | b", "echo '&&'", "echo \"a || b\"", "echo \"`\" && x\"", "echo 'it''s && b'", "a `&& b", "a &`& b"] {
            assert!(!chains(line), "{line}");
        }
    }

    #[test]
    fn a_network_folder_keeps_the_exclamation_marks() {
        let script = share_script(r"\\server\share", "echo hi!");
        assert!(script.contains(" & echo hi! & ") && !script.contains("!ERRORLEVEL!"), "{script}");
    }

    #[test]
    fn a_script_is_encoded_for_powershell() {
        assert_eq!(encoded("dir"), "ZABpAHIA");
        assert_eq!(encoded("a"), "YQA=");
        assert_eq!(encoded("é!"), "6QAhAA==");
        assert!(power_script("echo 'é'\necho 2").contains("\necho 'é'\necho 2\n$agentdeckOk"));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn the_mac_data_folder_does_not_move() {
        assert_eq!(data_dir(), home_dir().map(|h| h.join("Library/Application Support/AgentDeck")));
    }
}
