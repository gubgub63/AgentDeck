//! Dev servers of a project: what an agent, or a terminal of the app, started inside its folder and
//! listens on this computer. Other programs of the user are none of our business.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;

use agentdeck_core::AgentKind;
use agentdeck_core::cli::binary_name;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Server {
    pub port: u16,
    /// Program that listens, like `node`.
    pub program: String,
}

impl Server {
    pub fn url(&self) -> String {
        format!("http://localhost:{}", self.port)
    }
}

/// Port of the Node debugger: nothing to look at there.
const NODE_DEBUGGER: u16 = 9229;

/// Set for everything the app starts: a server left in the background loses its parent, not this.
pub const MARK: &str = "AGENTDECK_CHILD";

struct Process {
    parent: u32,
    /// Command line, then the environment when the system lets us read it.
    line: String,
}

impl Process {
    /// Program and first arguments, without their folders.
    fn names(&self) -> impl Iterator<Item = &str> {
        self.line.split_whitespace().take(4).filter(|w| !w.starts_with('-')).map(|w| w.rsplit('/').next().unwrap_or(w))
    }

    fn is_agent(&self) -> bool {
        self.names().take(2).any(|n| AgentKind::ALL.iter().any(|k| binary_name(*k) == n)) || self.line.split_whitespace().take(3).any(|w| w.contains("/cursor-agent/"))
    }

    /// Tools of an agent listen too, and have no page to show.
    fn is_tool(&self) -> bool {
        self.names().any(|n| n.contains("mcp"))
    }
}

/// `pid` is a server that an agent or a terminal of `app` started.
fn started_by(app: u32, pid: u32, all: &HashMap<u32, Process>) -> bool {
    let Some(server) = all.get(&pid) else { return false };
    if server.is_agent() {
        return false;
    }
    let mark = format!(" {MARK}=");
    let (mut at, mut below_agent) = (pid, true);
    // A process table read while it changes could hold a loop.
    for _ in 0..64 {
        if at == app {
            return true;
        }
        let Some(process) = all.get(&at) else { break };
        below_agent &= !process.is_agent();
        if below_agent && process.is_tool() {
            return false;
        }
        at = process.parent;
    }
    server.line.contains(&mark)
}

/// `ps -o pid=,ppid=,command=`.
fn processes(text: &str) -> HashMap<u32, Process> {
    let read = |line: &str| {
        let (pid, rest) = line.trim_start().split_once(' ')?;
        let (parent, line) = rest.trim_start().split_once(' ')?;
        Some((pid.parse().ok()?, Process { parent: parent.parse().ok()?, line: line.to_string() }))
    };
    text.lines().filter_map(read).collect()
}

/// Servers started by the app from `folder` or below.
pub fn of(folder: &Path) -> Vec<Server> {
    of_each(&[folder.to_path_buf()]).into_iter().map(|(_, server)| server).collect()
}

/// The same for several folders, with the index of the deepest one that holds each server.
pub fn of_each(folders_asked: &[PathBuf]) -> Vec<(usize, Server)> {
    let asked: Vec<(usize, PathBuf)> = folders_asked.iter().enumerate().filter_map(|(i, f)| Some((i, f.canonicalize().ok()?))).collect();
    if asked.is_empty() {
        return Vec::new();
    }
    let found = listening(&run("/usr/sbin/lsof", &["-nP", "-iTCP", "-sTCP:LISTEN", "-Fpcn"]));
    if found.is_empty() {
        return Vec::new();
    }
    let mut pids: Vec<String> = found.iter().map(|(pid, _)| pid.to_string()).collect();
    pids.dedup();
    let folders = folders(&run("/usr/sbin/lsof", &["-a", "-d", "cwd", "-Fpn", "-p", &pids.join(",")]));
    let all = processes(&run("/bin/ps", &["-Eaxww", "-o", "pid=,ppid=,command="]));
    let app = std::process::id();
    let home = |pid: &u32| {
        let at = folders.get(pid)?;
        asked.iter().filter(|(_, f)| at.starts_with(f)).max_by_key(|(_, f)| f.components().count()).map(|(i, _)| *i)
    };
    let mut servers: Vec<(usize, Server)> = found
        .into_iter()
        .filter(|(pid, s)| *pid != app && s.port != NODE_DEBUGGER)
        .filter_map(|(pid, s)| Some((home(&pid)?, s)).filter(|_| started_by(app, pid, &all)))
        .collect();
    servers.sort_by_key(|(_, s)| s.port);
    servers.dedup_by_key(|(_, s)| s.port);
    servers
}

fn run(program: &str, args: &[&str]) -> String {
    let out = Command::new(program).args(args).output();
    out.map(|o| String::from_utf8_lossy(&o.stdout).into_owned()).unwrap_or_default()
}

/// `lsof -Fpcn`: a `p` line starts a process, then one letter per field.
fn listening(text: &str) -> Vec<(u32, Server)> {
    let (mut pid, mut program, mut out) = (0, String::new(), Vec::new());
    for line in text.lines().filter(|l| l.is_char_boundary(1)) {
        let (field, value) = line.split_at(1.min(line.len()));
        match field {
            "p" => pid = value.parse().unwrap_or(0),
            "c" => program = value.to_string(),
            "n" => {
                if let Some(port) = value.rsplit(':').next().and_then(|p| p.parse().ok()) {
                    out.push((pid, Server { port, program: program.clone() }));
                }
            }
            _ => {}
        }
    }
    out
}

fn folders(text: &str) -> HashMap<u32, PathBuf> {
    let (mut pid, mut out) = (0, HashMap::new());
    for line in text.lines() {
        if let Some(p) = line.strip_prefix('p') {
            pid = p.parse().unwrap_or(0);
        } else if let Some(folder) = line.strip_prefix('n') {
            out.insert(pid, PathBuf::from(folder));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_what_lsof_prints() {
        let text = "p41\ncnode\nf23\nn*:3000\nf24\nn[::1]:3001\np77\ncpostgres\nf5\nn127.0.0.1:5432\n";
        let ports: Vec<(u32, u16, String)> = listening(text).into_iter().map(|(p, s)| (p, s.port, s.program)).collect();
        assert_eq!(ports, [(41, 3000, "node".into()), (41, 3001, "node".into()), (77, 5432, "postgres".into())]);
        assert_eq!(folders("p41\nfcwd\nn/work/site\n")[&41], PathBuf::from("/work/site"));
    }

    #[test]
    fn only_what_the_app_started_is_a_server() {
        let all = processes(
            "  10     1 /Applications/AgentDeck.app/Contents/MacOS/agentdeck\n\
             20    10 claude -p --mcp-config {} AGENTDECK_CHILD=1\n\
             21    20 /bin/zsh -c npm run dev\n\
             22    21 node /site/node_modules/.bin/vite AGENTDECK_CHILD=1\n\
             30    20 npm exec @playwright/mcp@latest AGENTDECK_CHILD=1\n\
             31    30 node server.js AGENTDECK_CHILD=1\n\
             40     1 node /site/server.js PATH=/bin AGENTDECK_CHILD=1\n\
             50     1 claude --resume\n\
             51    50 node /site/server.js PATH=/bin\n",
        );
        let ours: Vec<u32> = [20, 22, 31, 40, 50, 51].into_iter().filter(|pid| started_by(10, *pid, &all)).collect();
        assert_eq!(ours, [22, 40]);
    }

    /// A child of the app is found, for real.
    #[test]
    fn a_server_started_here_is_found() {
        let dir = std::env::temp_dir().join(format!("agentdeck-server-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let script = "import socket,time;s=socket.socket();s.bind(('127.0.0.1',0));s.listen();time.sleep(30)";
        let mut child = Command::new("python3").args(["-c", script]).current_dir(&dir).spawn().unwrap();
        let found = (0..50).any(|_| {
            std::thread::sleep(std::time::Duration::from_millis(100));
            of(&dir).len() == 1
        });
        let _ = child.kill();
        let _ = child.wait();
        let _ = std::fs::remove_dir_all(&dir);
        assert!(found);
    }

    #[test]
    fn this_test_is_not_its_own_server() {
        let held = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = held.local_addr().unwrap().port();
        assert!(of(&std::env::current_dir().unwrap()).iter().all(|s| s.port != port));
    }
}
