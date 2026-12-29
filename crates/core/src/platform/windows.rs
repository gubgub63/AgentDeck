//! The Win32 side of [`super`].

use std::ffi::{OsStr, OsString, c_void};
use std::fs::File;
use std::io;
use std::os::windows::ffi::OsStrExt as _;
use std::os::windows::io::{FromRawHandle as _, RawHandle};
use std::os::windows::process::CommandExt as _;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::ptr::{null, null_mut};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use windows_sys::Wdk::System::Threading::NtQueryInformationProcess;
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::NetworkManagement::IpHelper::{GetExtendedTcpTable, TCP_TABLE_OWNER_PID_LISTENER};
use windows_sys::Win32::Security::Authorization::{ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1};
use windows_sys::Win32::Security::{GetTokenInformation, PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES, TOKEN_QUERY, TOKEN_USER, TokenUser};
use windows_sys::Win32::Storage::FileSystem::{FILE_FLAG_FIRST_PIPE_INSTANCE, FlushFileBuffers, PIPE_ACCESS_DUPLEX, SECURITY_IDENTIFICATION};
use windows_sys::Win32::System::Diagnostics::ToolHelp::*;
use windows_sys::Win32::System::JobObjects::*;
use windows_sys::Win32::System::Pipes::*;
use windows_sys::Win32::System::Threading::*;
use windows_sys::Win32::System::Time::{FileTimeToSystemTime, SystemTimeToTzSpecificLocalTime};
use windows_sys::Win32::UI::Shell::ShellExecuteW;
use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

use super::shim;

fn wide(text: impl AsRef<OsStr>) -> Vec<u16> {
    text.as_ref().encode_wide().chain([0]).collect()
}

/// The program to start for `program`, and the arguments that go before the caller's.
fn resolve(program: &OsStr) -> (PathBuf, Vec<OsString>) {
    let mut path = PathBuf::from(program);
    if path.components().count() == 1
        && let Some(found) = program.to_str().and_then(crate::cli::find_on_path)
    {
        path = found;
    }
    let batch = path.extension().is_some_and(|e| e.eq_ignore_ascii_case("cmd") || e.eq_ignore_ascii_case("bat"));
    let shim = batch.then(|| std::fs::read_to_string(&path).ok()).flatten().and_then(|t| shim::read(&t));
    let (Some(shim), Some(folder)) = (shim, path.parent()) else { return (path, Vec::new()) };
    let target = folder.join(&shim.target);
    if !target.is_file() {
        return (path, Vec::new());
    }
    if target.extension().is_some_and(|e| e.eq_ignore_ascii_case("exe")) {
        return (target, Vec::new());
    }
    let beside = folder.join("node.exe");
    let Some(node) = beside.is_file().then_some(beside).or_else(|| crate::cli::find_on_path("node.exe")) else { return (path, Vec::new()) };
    let mut before: Vec<OsString> = shim.options.into_iter().map(OsString::from).collect();
    before.push(target.into_os_string());
    (node, before)
}

pub(super) fn command(program: &OsStr) -> Command {
    let (program, before) = resolve(program);
    let mut command = Command::new(program);
    command.args(before).creation_flags(CREATE_NO_WINDOW);
    command
}

pub(super) fn tokio_command(program: &OsStr) -> tokio::process::Command {
    let (program, before) = resolve(program);
    let mut command = tokio::process::Command::new(program);
    command.args(before).creation_flags(CREATE_NO_WINDOW);
    command
}

/// Longest `-EncodedCommand` given on a command line: Windows takes 32767 characters, `cmd` 8191.
const MOST_ENCODED: usize = 30_000;
const MOST_ENCODED_THROUGH_CMD: usize = 7_500;
/// Where a script too long for the command line goes.
const SCRIPT: &str = "AGENTDECK_SCRIPT";

fn cmd_exe() -> OsString {
    std::env::var_os("ComSpec").unwrap_or_else(|| "cmd.exe".into())
}

/// `cmd` on a network folder. Left to itself it would work in `C:\Windows`.
fn cmd_in_share(folder: &str, line: &str) -> tokio::process::Command {
    let mut command = tokio::process::Command::new(cmd_exe());
    command
        .raw_arg(format!("/D /S /C \"{}\"", super::share_script(folder, line)))
        .current_dir(std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into()));
    command
}

fn for_a_child(mut command: tokio::process::Command) -> tokio::process::Command {
    command.creation_flags(CREATE_NO_WINDOW);
    if std::env::var_os("PYTHONUTF8").is_none() {
        command.env("PYTHONUTF8", "1");
    }
    command
}

/// `line` run by PowerShell in `folder`. Encoded, so that quotes, accents and lines arrive whole.
pub(super) fn shell_command(line: &str, folder: &Path) -> tokio::process::Command {
    const OPTIONS: [&str; 8] = ["-NoLogo", "-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-OutputFormat", "Text", "-EncodedCommand"];
    let share = folder.to_str().filter(|f| super::is_share(f));
    let shell = power_shell();
    // 5.1 refuses `&&` and `||`: one line with them goes to `cmd`, which takes them.
    let five = shell.file_name().is_some_and(|n| n.eq_ignore_ascii_case("powershell.exe"));
    if five && super::chains(line) && line.lines().filter(|l| !l.trim().is_empty()).count() == 1 {
        return check_command(line, folder);
    }
    let script = super::power_script(line);
    let mut encoded = super::encoded(&script);
    let long = encoded.len() > if share.is_some() { MOST_ENCODED_THROUGH_CMD } else { MOST_ENCODED };
    if long {
        encoded = super::encoded(&format!("$s = $env:{SCRIPT}; $env:{SCRIPT} = $null; Invoke-Expression $s; exit 1"));
    }
    let mut command = match share {
        Some(share) => cmd_in_share(share, &format!("\"{}\" {} {encoded}", shell.display(), OPTIONS.join(" "))),
        None => {
            let mut command = tokio::process::Command::new(shell);
            command.args(OPTIONS).arg(encoded).current_dir(folder);
            command
        }
    };
    if long {
        command.env(SCRIPT, script);
    }
    for_a_child(command)
}

/// A verification of one line goes to `cmd`, where `a && b` works whatever PowerShell is installed.
/// `/S` makes it drop the outer quotes and keep the rest as typed. UTF-8, so that accents come out.
pub(super) fn check_command(line: &str, folder: &Path) -> tokio::process::Command {
    let mut lines = line.lines().filter(|l| !l.trim().is_empty());
    let (Some(one), None) = (lines.next(), lines.next()) else { return shell_command(line, folder) };
    for_a_child(match folder.to_str().filter(|f| super::is_share(f)) {
        Some(share) => cmd_in_share(share, &format!("chcp 65001>nul & {one}")),
        None => {
            let mut command = tokio::process::Command::new(cmd_exe());
            command.raw_arg(format!("/D /S /C \"chcp 65001>nul & {one}\"")).current_dir(folder);
            command
        }
    })
}

/// A batch file left to `cmd` cannot work in a network folder: better not start it there.
pub(super) fn check_folder(program: &Path, folder: &Path) -> io::Result<()> {
    let program = resolve(program.as_os_str()).0;
    let batch = program.extension().is_some_and(|e| e.eq_ignore_ascii_case("cmd") || e.eq_ignore_ascii_case("bat"));
    if batch && folder.to_str().is_some_and(super::is_share) {
        return Err(io::Error::other(format!("{} cannot run in the network folder {}: map it to a drive letter", program.display(), folder.display())));
    }
    Ok(())
}

/// PowerShell, the newest installed.
pub fn power_shell() -> PathBuf {
    crate::cli::find_on_path("pwsh.exe").or_else(|| crate::cli::find_on_path("powershell.exe")).unwrap_or_else(|| "powershell.exe".into())
}

struct Job(HANDLE);

// SAFETY: a job handle may be used from any thread.
unsafe impl Send for Job {}
unsafe impl Sync for Job {}

impl Drop for Job {
    fn drop(&mut self) {
        // SAFETY: our own handle. Closing it leaves the processes of the job alive.
        unsafe { CloseHandle(self.0) };
    }
}

impl Job {
    fn kill(&self) {
        // SAFETY: the handle lives as long as `self`.
        unsafe { TerminateJobObject(self.0, 1) };
    }

    /// Some process of the job is still there. Yes when Windows does not say.
    fn running(&self) -> bool {
        // SAFETY: the structure is ours and its size is given.
        unsafe {
            let mut counts: JOBOBJECT_BASIC_ACCOUNTING_INFORMATION = std::mem::zeroed();
            let size = size_of_val(&counts) as u32;
            QueryInformationJobObject(self.0, JobObjectBasicAccountingInformation, (&raw mut counts).cast(), size, null_mut()) == 0 || counts.ActiveProcesses > 0
        }
    }

    fn pids(&self) -> Vec<u32> {
        const MOST: usize = 512;
        #[repr(C)]
        struct Ids {
            assigned: u32,
            listed: u32,
            ids: [usize; MOST],
        }
        let mut list = Ids { assigned: 0, listed: 0, ids: [0; MOST] };
        // SAFETY: the buffer is ours and its size is given.
        unsafe { QueryInformationJobObject(self.0, JobObjectBasicProcessIdList, (&raw mut list).cast(), size_of::<Ids>() as u32, null_mut()) };
        list.ids.iter().take(list.listed as usize).map(|pid| *pid as u32).collect()
    }
}

struct Entry {
    root: u32,
    folder: PathBuf,
    job: Arc<Job>,
}

/// Every tree that still has a process, whether its [`Tree`] is still held or not.
static JOBS: Mutex<Vec<Entry>> = Mutex::new(Vec::new());

fn jobs() -> std::sync::MutexGuard<'static, Vec<Entry>> {
    let mut jobs = JOBS.lock().unwrap();
    jobs.retain(|e| e.job.running());
    jobs
}

/// A child and all it starts, to stop them together with [`Tree::kill`]. Dropping it ends nothing.
pub struct Tree {
    job: Option<Arc<Job>>,
}

impl Tree {
    /// Take in the process `pid`, started in `folder`. What it started before this call stays out.
    pub fn of(pid: Option<u32>, folder: &Path) -> Self {
        let job = pid.and_then(|pid| job_of(pid).map(|job| (pid, Arc::new(job))));
        if let Some((root, job)) = &job {
            let folder = super::canonicalize(folder).unwrap_or_else(|_| folder.to_path_buf());
            jobs().push(Entry { root: *root, folder, job: job.clone() });
        }
        Self { job: job.map(|(_, job)| job) }
    }

    pub fn kill(&self) {
        if let Some(job) = &self.job {
            job.kill();
        }
    }

    /// The processes of the tree.
    pub fn pids(&self) -> Vec<u32> {
        self.job.as_ref().map_or_else(Vec::new, |job| job.pids())
    }
}

fn job_of(pid: u32) -> Option<Job> {
    // SAFETY: the structures are ours and their sizes are given; handles are closed once.
    unsafe {
        let handle = CreateJobObjectW(null(), null());
        if handle.is_null() {
            return None;
        }
        let job = Job(handle);
        let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_BREAKAWAY_OK;
        let size = size_of_val(&limits) as u32;
        if SetInformationJobObject(job.0, JobObjectExtendedLimitInformation, (&raw const limits).cast(), size) == 0 {
            return None;
        }
        let process = OpenProcess(PROCESS_SET_QUOTA | PROCESS_TERMINATE, 0, pid);
        if process.is_null() {
            return None;
        }
        let taken = AssignProcessToJobObject(job.0, process);
        CloseHandle(process);
        (taken != 0).then_some(job)
    }
}

/// End the tree whose first process is `pid`.
pub fn kill_tree(pid: u32) {
    let job = jobs().iter().rev().find(|e| e.root == pid).map(|e| e.job.clone());
    if let Some(job) = job {
        job.kill();
    }
}

/// End the trees of ours that were started in `folder` or below, and wait for their processes to be
/// gone, `patience` at most. Agents just asked to shut down get 2 s to leave on their own first. Other programs of the user are not touched.
pub fn end_trees_in(folder: &Path, patience: Duration) {
    let folder = super::canonicalize(folder).unwrap_or_else(|_| folder.to_path_buf());
    let ending: Vec<Arc<Job>> = jobs().iter().filter(|e| super::within(&e.folder, &folder)).map(|e| e.job.clone()).collect();
    let empty_within = |most: Duration| {
        let until = Instant::now() + most;
        while ending.iter().any(|job| job.running()) && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(20));
        }
    };
    empty_within(Duration::from_secs(2));
    ending.iter().for_each(|job| job.kill());
    empty_within(patience);
}

/// A process of one of the trees.
pub struct Member {
    pub pid: u32,
    /// First process of its tree.
    pub root: u32,
    /// Folder that one was started in.
    pub folder: PathBuf,
}

pub fn members() -> Vec<Member> {
    let trees: Vec<(u32, PathBuf, Arc<Job>)> = jobs().iter().map(|e| (e.root, e.folder.clone(), e.job.clone())).collect();
    let mut out = Vec::new();
    for (root, folder, job) in trees {
        out.extend(job.pids().into_iter().map(|pid| Member { pid, root, folder: folder.clone() }));
    }
    out
}

pub struct Process {
    pub pid: u32,
    pub parent: u32,
    /// Name of its file, like `node.exe`.
    pub name: String,
}

/// Every process of the computer.
pub fn processes() -> Vec<Process> {
    let mut out = Vec::new();
    // SAFETY: the entry is ours, with its size set as the API asks.
    unsafe {
        let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snapshot == INVALID_HANDLE_VALUE {
            return out;
        }
        let mut entry: PROCESSENTRY32W = std::mem::zeroed();
        entry.dwSize = size_of::<PROCESSENTRY32W>() as u32;
        let mut more = Process32FirstW(snapshot, &mut entry);
        while more != 0 {
            let len = entry.szExeFile.iter().position(|c| *c == 0).unwrap_or(entry.szExeFile.len());
            out.push(Process { pid: entry.th32ProcessID, parent: entry.th32ParentProcessID, name: String::from_utf16_lossy(&entry.szExeFile[..len]) });
            more = Process32NextW(snapshot, &mut entry);
        }
        CloseHandle(snapshot);
    }
    out
}

/// Command line of a process of this user.
pub fn command_line(pid: u32) -> Option<String> {
    const PROCESS_COMMAND_LINE_INFORMATION: i32 = 60;
    // SAFETY: the buffer is ours, aligned, and its size is given; the string points inside it.
    unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if process.is_null() {
            return None;
        }
        let mut buffer = vec![0u64; 8192];
        let mut used = 0;
        let status = NtQueryInformationProcess(process, PROCESS_COMMAND_LINE_INFORMATION, buffer.as_mut_ptr().cast(), (buffer.len() * 8) as u32, &mut used);
        CloseHandle(process);
        if status < 0 {
            return None;
        }
        let text = &*buffer.as_ptr().cast::<UNICODE_STRING>();
        if text.Buffer.is_null() {
            return None;
        }
        Some(String::from_utf16_lossy(std::slice::from_raw_parts(text.Buffer, usize::from(text.Length / 2))))
    }
}

/// `(pid, port)` of every TCP socket that listens.
pub fn listening() -> Vec<(u32, u16)> {
    let mut out = Vec::new();
    // Rows are made of `u32`: IPv4 has 6, the port third and the pid last; IPv6 has 14, with the
    // port sixth and the pid last.
    for (family, row, port_at) in [(2u32, 6, 2), (23, 14, 5)] {
        let mut size = 0u32;
        let mut table: Vec<u32> = Vec::new();
        for _ in 0..4 {
            let into = if table.is_empty() { null_mut() } else { table.as_mut_ptr().cast::<c_void>() };
            // SAFETY: `size` says how much room `into` has, and gets how much is needed.
            let status = unsafe { GetExtendedTcpTable(into, &mut size, 0, family, TCP_TABLE_OWNER_PID_LISTENER, 0) };
            if status == NO_ERROR && !table.is_empty() {
                let count = table[0] as usize;
                out.extend(table[1..].chunks_exact(row).take(count).map(|r| (r[row - 1], u16::from_be(r[port_at] as u16))));
            }
            if status != ERROR_INSUFFICIENT_BUFFER {
                break;
            }
            table = vec![0; size.div_ceil(4) as usize];
        }
    }
    out
}

/// Open an address, a file or a folder with what Windows uses for it. No shell reads `target`.
pub fn open(target: impl AsRef<OsStr>) -> io::Result<()> {
    let mut target = target.as_ref().to_os_string();
    // Without the separator, a folder `foo` beside `foo.exe` starts the program.
    if Path::new(&target).is_dir() && !target.to_string_lossy().ends_with(['\\', '/']) {
        target.push("\\");
    }
    let (verb, target) = (wide("open"), wide(target));
    // SAFETY: both strings end with a zero and outlive the call.
    let done = unsafe { ShellExecuteW(null_mut(), verb.as_ptr(), target.as_ptr(), null(), null(), SW_SHOWNORMAL) };
    if done as usize > 32 { Ok(()) } else { Err(io::Error::last_os_error()) }
}

/// A console program in a window the user sees, started in `folder`. Through the shell of Windows:
/// a child of `Command` would get the app's standard handles, which lead nowhere.
pub fn open_console(program: impl AsRef<OsStr>, arguments: &str, folder: Option<&Path>) -> io::Result<()> {
    let (verb, program, arguments) = (wide("open"), wide(program), wide(arguments));
    let folder = folder.map(wide);
    let folder = folder.as_ref().map_or(null(), |f| f.as_ptr());
    // SAFETY: every string ends with a zero and outlives the call.
    let done = unsafe { ShellExecuteW(null_mut(), verb.as_ptr(), program.as_ptr(), arguments.as_ptr(), folder, SW_SHOWNORMAL) };
    if done as usize > 32 { Ok(()) } else { Err(io::Error::last_os_error()) }
}

/// Local year, month, day, hour and minute of a Unix time.
pub fn local_time(secs: i64) -> Option<(u16, u16, u16, u16, u16)> {
    let ticks = u64::try_from(secs.checked_add(11_644_473_600)?).ok()?.checked_mul(10_000_000)?;
    let utc = FILETIME { dwLowDateTime: ticks as u32, dwHighDateTime: (ticks >> 32) as u32 };
    // SAFETY: every argument is a local of the right type.
    unsafe {
        let mut system: SYSTEMTIME = std::mem::zeroed();
        let mut local: SYSTEMTIME = std::mem::zeroed();
        if FileTimeToSystemTime(&utc, &mut system) == 0 || SystemTimeToTzSpecificLocalTime(null(), &system, &mut local) == 0 {
            return None;
        }
        Some((local.wYear, local.wMonth, local.wDay, local.wHour, local.wMinute))
    }
}

/// SID of the user running the app, as text.
fn user_sid() -> io::Result<String> {
    // SAFETY: buffers are ours and sized as asked; what the system allocates is freed once.
    unsafe {
        let mut token = null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
            return Err(io::Error::last_os_error());
        }
        let mut buffer = [0u64; 64];
        let mut used = 0;
        let read = GetTokenInformation(token, TokenUser, buffer.as_mut_ptr().cast(), size_of_val(&buffer) as u32, &mut used);
        CloseHandle(token);
        if read == 0 {
            return Err(io::Error::last_os_error());
        }
        let user = &*buffer.as_ptr().cast::<TOKEN_USER>();
        let mut text = null_mut();
        if ConvertSidToStringSidW(user.User.Sid, &mut text) == 0 {
            return Err(io::Error::last_os_error());
        }
        let mut len = 0;
        while *text.add(len) != 0 {
            len += 1;
        }
        let sid = String::from_utf16_lossy(std::slice::from_raw_parts(text, len));
        LocalFree(text.cast());
        Ok(sid)
    }
}

/// A named pipe that only this user of this computer can open.
pub struct PipeListener {
    name: Vec<u16>,
    security: PSECURITY_DESCRIPTOR,
    waiting: HANDLE,
}

// SAFETY: the listener owns its handle and its descriptor, and moves to one thread.
unsafe impl Send for PipeListener {}

impl PipeListener {
    pub fn bind(name: &OsStr) -> io::Result<Self> {
        let sddl = wide(format!("D:P(A;;GA;;;{})", user_sid()?));
        let mut security = null_mut();
        // SAFETY: the text ends with a zero; the descriptor is kept as long as the listener.
        if unsafe { ConvertStringSecurityDescriptorToSecurityDescriptorW(sddl.as_ptr(), SDDL_REVISION_1, &mut security, null_mut()) } == 0 {
            return Err(io::Error::last_os_error());
        }
        let mut listener = Self { name: wide(name), security, waiting: INVALID_HANDLE_VALUE };
        // Fails if someone else already made a pipe of this name.
        listener.waiting = listener.instance(FILE_FLAG_FIRST_PIPE_INSTANCE)?;
        Ok(listener)
    }

    fn instance(&self, first: u32) -> io::Result<HANDLE> {
        let attributes = SECURITY_ATTRIBUTES { nLength: size_of::<SECURITY_ATTRIBUTES>() as u32, lpSecurityDescriptor: self.security, bInheritHandle: 0 };
        let mode = PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS;
        // SAFETY: name and attributes are valid for the call.
        let handle = unsafe { CreateNamedPipeW(self.name.as_ptr(), PIPE_ACCESS_DUPLEX | first, mode, PIPE_UNLIMITED_INSTANCES, 1 << 16, 1 << 16, 0, &attributes) };
        if handle == INVALID_HANDLE_VALUE { Err(io::Error::last_os_error()) } else { Ok(handle) }
    }

    /// Wait for a client. The next instance is ready before this one is served.
    pub fn accept(&mut self) -> io::Result<File> {
        if self.waiting == INVALID_HANDLE_VALUE {
            self.waiting = self.instance(0)?;
        }
        // SAFETY: the handle is an instance of ours that nobody else holds.
        let connected = unsafe { ConnectNamedPipe(self.waiting, null_mut()) != 0 || GetLastError() == ERROR_PIPE_CONNECTED };
        let handle = std::mem::replace(&mut self.waiting, INVALID_HANDLE_VALUE);
        // SAFETY: ownership of the handle goes to the file.
        let stream = unsafe { File::from_raw_handle(handle as RawHandle) };
        self.waiting = self.instance(0).unwrap_or(INVALID_HANDLE_VALUE);
        if connected { Ok(stream) } else { Err(io::Error::other("the client left")) }
    }
}

impl Drop for PipeListener {
    fn drop(&mut self) {
        // SAFETY: each is released once.
        unsafe {
            if self.waiting != INVALID_HANDLE_VALUE {
                CloseHandle(self.waiting);
            }
            LocalFree(self.security.cast());
        }
    }
}

/// Wait until the client has read what was written.
pub fn flush_pipe(pipe: &File) {
    use std::os::windows::io::AsRawHandle as _;
    // SAFETY: the handle lives as long as the file.
    unsafe { FlushFileBuffers(pipe.as_raw_handle() as HANDLE) };
}

/// The client end. The server may learn who we are, not act in our name.
pub fn connect_pipe(name: &OsStr) -> io::Result<File> {
    use std::os::windows::fs::OpenOptionsExt as _;
    let mut tries = 0;
    loop {
        match std::fs::OpenOptions::new().read(true).write(true).security_qos_flags(SECURITY_IDENTIFICATION).open(name) {
            Err(e) if e.raw_os_error() == Some(ERROR_PIPE_BUSY as i32) && tries < 100 => {
                tries += 1;
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            done => return done,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    /// A test of processes that hangs fails instead.
    fn within_a_minute(test: impl FnOnce() + Send + 'static) {
        let (done, over) = mpsc::channel();
        let run = std::thread::spawn(move || {
            test();
            done.send(()).ok();
        });
        match over.recv_timeout(Duration::from_secs(60)) {
            Ok(()) => {}
            Err(mpsc::RecvTimeoutError::Timeout) => panic!("the test did not end"),
            Err(mpsc::RecvTimeoutError::Disconnected) => std::panic::resume_unwind(run.join().unwrap_err()),
        }
    }

    /// `cmd` starts its long `ping` after a short one, so once it is in its job.
    fn parent_and_child() -> (std::process::Child, Tree, u32) {
        let mut command = Command::new(cmd_exe());
        command.raw_arg("/D /C ping -n 3 127.0.0.1 >nul & ping -n 40 127.0.0.1 >nul").creation_flags(CREATE_NO_WINDOW);
        let child = command.spawn().unwrap();
        let tree = Tree::of(Some(child.id()), &std::env::temp_dir());
        std::thread::sleep(Duration::from_secs(4));
        let grandchild = processes().into_iter().find(|p| p.parent == child.id() && p.name.eq_ignore_ascii_case("ping.exe")).expect("ping runs").pid;
        assert!(tree.pids().contains(&grandchild));
        (child, tree, grandchild)
    }

    fn gone(pid: u32) -> bool {
        (0..100).any(|_| {
            std::thread::sleep(Duration::from_millis(50));
            !processes().iter().any(|p| p.pid == pid)
        })
    }

    #[test]
    fn killing_a_tree_ends_the_grandchild() {
        within_a_minute(|| {
            let (mut child, tree, grandchild) = parent_and_child();
            tree.kill();
            child.wait().unwrap();
            assert!(gone(grandchild));
        });
    }

    #[test]
    fn a_dropped_tree_lets_its_processes_live_and_lists_them() {
        within_a_minute(|| {
            let (mut child, tree, grandchild) = parent_and_child();
            let root = child.id();
            drop(tree);
            std::thread::sleep(Duration::from_millis(500));
            assert!(child.try_wait().unwrap().is_none());
            assert!(members().iter().any(|m| m.pid == grandchild && m.root == root));
            kill_tree(root);
            child.wait().unwrap();
            assert!(gone(grandchild));
        });
    }

    fn output(mut command: tokio::process::Command) -> (Option<i32>, String, String) {
        let out = command.as_std_mut().stdin(std::process::Stdio::null()).output().unwrap();
        (out.status.code(), String::from_utf8_lossy(&out.stdout).into_owned(), String::from_utf8_lossy(&out.stderr).into_owned())
    }

    #[test]
    fn a_shell_command_keeps_lines_accents_and_exit_codes() {
        within_a_minute(|| {
            let folder = std::env::temp_dir();
            let (code, out, _) = output(shell_command("Write-Output 'été \"cité\"'\nif ($true) { 'deux' }\ncmd /c exit 3", &folder));
            assert_eq!(code, Some(3));
            assert!(out.contains("été \"cité\"") && out.contains("deux"), "{out}");
            let (code, _, err) = output(shell_command(r"Get-Item C:\agentdeck-nothing-here", &folder));
            assert_eq!(code, Some(1));
            assert!(!err.contains("CLIXML"), "{err}");
            // Longer than a command line.
            let long = format!("$a = '{}'\n$a.Length", "x".repeat(20_000));
            let (code, out, _) = output(shell_command(&long, &folder));
            assert_eq!((code, out.trim()), (Some(0), "20000"));
        });
    }

    #[test]
    fn a_verification_of_one_line_goes_to_cmd() {
        within_a_minute(|| {
            let folder = std::env::temp_dir();
            let (code, out, _) = output(check_command("echo été && exit 4", &folder));
            assert_eq!(code, Some(4));
            assert!(out.contains("été"), "{out}");
            let (code, out, _) = output(check_command("'un'\n'deux'", &folder));
            assert_eq!(code, Some(0));
            assert!(out.contains("un") && out.contains("deux"), "{out}");
        });
    }
}
