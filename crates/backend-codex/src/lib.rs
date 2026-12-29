//! Codex backend: drives `codex app-server` (JSON-RPC over stdio) with the user's
//! ChatGPT subscription. We only spawn the official binary; auth is never touched.

mod driver;
pub mod extras;
pub mod mapping;
pub mod rpc;

use std::path::PathBuf;

use agentdeck_core::platform;
use agentdeck_core::{AgentBackend, AgentKind, SessionConfig, SessionHandle};

#[derive(Debug, Default)]
pub struct CodexBackend {
    /// Override the `codex` binary (else env `AGENTDECK_CODEX_BIN`, else `codex`).
    pub bin: Option<PathBuf>,
}

impl CodexBackend {
    pub fn resolve_bin(&self) -> PathBuf {
        self.bin
            .clone()
            .or_else(|| std::env::var_os("AGENTDECK_CODEX_BIN").map(PathBuf::from))
            .unwrap_or_else(|| PathBuf::from("codex"))
    }
}

impl AgentBackend for CodexBackend {
    fn kind(&self) -> AgentKind {
        AgentKind::Codex
    }

    fn start(&self, config: SessionConfig) -> anyhow::Result<SessionHandle> {
        driver::start(self.resolve_bin(), config)
    }

    fn fetch_usage(
        &self,
    ) -> agentdeck_core::BoxFuture<anyhow::Result<agentdeck_core::UsageSnapshot>> {
        let bin = self.resolve_bin();
        Box::pin(async move {
            tokio::time::timeout(std::time::Duration::from_secs(15), fetch_usage(bin))
                .await
                .map_err(|_| anyhow::anyhow!("codex rateLimits/read timed out"))?
        })
    }
}

/// Models the user's account can use. No quota spent.
pub async fn list_models() -> anyhow::Result<Vec<agentdeck_core::ModelInfo>> {
    let ask = with_app_server(CodexBackend::default().resolve_bin(), async |stdin, lines| {
        handshake(stdin, lines, "model/list", "model/list").await
    });
    let answer = tokio::time::timeout(std::time::Duration::from_secs(15), ask).await.map_err(|_| anyhow::anyhow!("codex model/list timed out"))??;
    Ok(extras::models_from_list(&answer))
}

/// Read `account/rateLimits/read`. No quota spent.
async fn fetch_usage(bin: PathBuf) -> anyhow::Result<agentdeck_core::UsageSnapshot> {
    // Stamp before spawn so a slow poll cannot overwrite a fresher push event.
    let fetched_at_ms = extras::now_ms();
    with_app_server(bin, async |stdin, lines| fetch_usage_handshake(stdin, lines, fetched_at_ms).await).await
}

/// Spawn `codex app-server` briefly: talk to it, then kill it.
async fn with_app_server<T>(
    bin: PathBuf,
    talk: impl AsyncFnOnce(tokio::process::ChildStdin, tokio::io::Lines<tokio::io::BufReader<tokio::process::ChildStdout>>) -> anyhow::Result<T>,
) -> anyhow::Result<T> {
    use std::process::Stdio;
    use tokio::io::{AsyncBufReadExt, BufReader};

    let cwd = platform::home_dir().unwrap_or_else(std::env::temp_dir);
    let mut child = platform::tokio_command(&bin)
        .arg("app-server")
        .current_dir(&cwd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| anyhow::anyhow!("cannot spawn {}: {e}", bin.display()))?;
    let tree = platform::Tree::of(child.id(), &cwd);
    let stdin = child.stdin.take().expect("piped stdin");
    let lines = BufReader::new(child.stdout.take().expect("piped stdout")).lines();
    let result = talk(stdin, lines).await;
    tree.kill();
    let _ = child.kill().await;
    result
}

/// ChatGPT browser login through the official `account/login/start` RPC (for CLIs whose
/// `codex login` needs a TTY). Opens `authUrl` with `open` and waits for
/// `account/login/completed`. Codex itself stores the credentials; AgentDeck never sees them.
pub async fn login_via_app_server(bin: PathBuf) -> anyhow::Result<()> {
    use std::process::Stdio;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

    let cwd = platform::home_dir().unwrap_or_else(std::env::temp_dir);
    let mut child = platform::tokio_command(&bin)
        .arg("app-server")
        .current_dir(&cwd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| anyhow::anyhow!("cannot spawn {}: {e}", bin.display()))?;
    let tree = platform::Tree::of(child.id(), &cwd);
    let mut stdin = child.stdin.take().expect("piped stdin");
    let mut lines = BufReader::new(child.stdout.take().expect("piped stdout")).lines();
    let mut reqs: rpc::Requests<()> = Default::default();
    let init = reqs.request(
        (),
        "initialize",
        serde_json::json!({"clientInfo": {"name": "agentdeck", "title": "AgentDeck", "version": env!("CARGO_PKG_VERSION")}}),
    );
    stdin.write_all(format!("{init}\n").as_bytes()).await?;
    stdin.flush().await?;
    let result = async {
        loop {
            let Some(l) = lines.next_line().await? else {
                anyhow::bail!("codex exited before answering initialize");
            };
            if let Some(rpc::Incoming::Response { id: 1, result }) = rpc::parse_line(&l) {
                result.map_err(|e| anyhow::anyhow!("initialize failed: {}", e.message))?;
                break;
            }
        }
        let mut out = format!("{}\n", rpc::notification("initialized", None));
        out.push_str(&reqs.request((), "account/login/start", serde_json::json!({"type": "chatgpt"})));
        out.push('\n');
        stdin.write_all(out.as_bytes()).await?;
        stdin.flush().await?;
        loop {
            let Some(l) = lines.next_line().await? else {
                anyhow::bail!("codex exited before the login completed");
            };
            match rpc::parse_line(&l) {
                Some(rpc::Incoming::Response { id: 2, result }) => {
                    let v = result.map_err(|e| anyhow::anyhow!("account/login/start failed: {}", e.message))?;
                    let url = v
                        .get("authUrl")
                        .and_then(serde_json::Value::as_str)
                        .ok_or_else(|| anyhow::anyhow!("account/login/start: no authUrl"))?;
                    #[cfg(windows)]
                    {
                        // Only the web: the address comes from another program.
                        anyhow::ensure!(url.starts_with("https://"), "unexpected login address");
                        platform::windows::open(url)?;
                    }
                    #[cfg(not(windows))]
                    tokio::process::Command::new("open").arg(url).status().await?;
                }
                Some(rpc::Incoming::Notification { method, params }) if method == "account/login/completed" => {
                    return if params.get("success").and_then(serde_json::Value::as_bool) == Some(true) {
                        Ok(())
                    } else {
                        let err = params.get("error").and_then(serde_json::Value::as_str).unwrap_or("login failed");
                        Err(anyhow::anyhow!("{err}"))
                    };
                }
                _ => {}
            }
        }
    }
    .await;
    tree.kill();
    let _ = child.kill().await;
    result
}

pub(crate) async fn fetch_usage_handshake<W, R>(
    stdin: W,
    lines: tokio::io::Lines<R>,
    fetched_at_ms: i64,
) -> anyhow::Result<agentdeck_core::UsageSnapshot>
where
    W: tokio::io::AsyncWrite + Unpin,
    R: tokio::io::AsyncBufRead + Unpin,
{
    let answer = handshake(stdin, lines, "account/rateLimits/read", "rateLimits/read").await?;
    answer
        .get("rateLimits")
        .and_then(|rl| extras::usage_from_rate_limits(rl, fetched_at_ms))
        .ok_or_else(|| anyhow::anyhow!("rateLimits/read: no usable limits"))
}

/// One question over JSON-RPC: wait for `initialize` before `initialized` + `method`. Errors call it `name`.
async fn handshake<W, R>(
    mut stdin: W,
    mut lines: tokio::io::Lines<R>,
    method: &str,
    name: &str,
) -> anyhow::Result<serde_json::Value>
where
    W: tokio::io::AsyncWrite + Unpin,
    R: tokio::io::AsyncBufRead + Unpin,
{
    use tokio::io::AsyncWriteExt;

    let mut reqs: rpc::Requests<()> = Default::default();
    let init = reqs.request(
        (),
        "initialize",
        serde_json::json!({"clientInfo": {"name": "agentdeck", "title": "AgentDeck", "version": env!("CARGO_PKG_VERSION")}}),
    );
    stdin.write_all(format!("{init}\n").as_bytes()).await?;
    stdin.flush().await?;

    loop {
        let Some(l) = lines.next_line().await? else {
            anyhow::bail!("codex exited before answering initialize");
        };
        if let Some(rpc::Incoming::Response { id: 1, result }) = rpc::parse_line(&l) {
            result.map_err(|e| anyhow::anyhow!("initialize failed: {}", e.message))?;
            break;
        }
    }

    let mut out = format!("{}\n", rpc::notification("initialized", None));
    out.push_str(&reqs.request((), method, serde_json::json!({})));
    out.push('\n');
    stdin.write_all(out.as_bytes()).await?;
    stdin.flush().await?;

    loop {
        let Some(l) = lines.next_line().await? else {
            anyhow::bail!("codex exited before answering {name}");
        };
        if let Some(rpc::Incoming::Response { id: 2, result }) = rpc::parse_line(&l) {
            return result.map_err(|e| anyhow::anyhow!("{name} failed: {}", e.message));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

    #[tokio::test]
    async fn fetch_usage_waits_for_initialize_before_followups() {
        let (client, server) = tokio::io::duplex(16 * 1024);
        let (client_r, mut client_w) = tokio::io::split(client);
        let (server_r, mut server_w) = tokio::io::split(server);

        let server_task = tokio::spawn(async move {
            let mut lines = BufReader::new(server_r).lines();
            let first = lines.next_line().await.unwrap().unwrap();
            assert!(first.contains("\"method\":\"initialize\""), "{first}");
            let pending =
                tokio::time::timeout(std::time::Duration::from_millis(40), lines.next_line()).await;
            assert!(
                pending.is_err(),
                "client wrote follow-up before initialize response: {pending:?}"
            );
            server_w
                .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{}}\n")
                .await
                .unwrap();
            let second = lines.next_line().await.unwrap().unwrap();
            assert!(second.contains("initialized"), "{second}");
            let third = lines.next_line().await.unwrap().unwrap();
            assert!(third.contains("account/rateLimits/read"), "{third}");
            server_w
                .write_all(br#"{"jsonrpc":"2.0","id":2,"result":{"rateLimits":{"primary":{"usedPercent":10,"windowDurationMins":300,"resetsAt":1800000000},"secondary":{"usedPercent":20,"windowDurationMins":10080,"resetsAt":1800500000},"planType":"plus"}}}"#)
                .await
                .unwrap();
            server_w.write_all(b"\n").await.unwrap();
        });

        let lines = BufReader::new(client_r).lines();
        let snap = fetch_usage_handshake(&mut client_w, lines, 42).await.unwrap();
        server_task.await.unwrap();
        assert_eq!(snap.fetched_at_ms, 42);
        assert_eq!(snap.windows[0].label, "5h");
        assert_eq!(snap.windows[1].label, "7d");
        let _ = client_w.shutdown().await;
    }

    #[test]
    fn pure_cli_wrapper_initialize_has_no_injected_prompt() {
        let mut req = rpc::Requests::<()>::default();
        let line = req.request(
            (),
            "initialize",
            serde_json::json!({"clientInfo": {"name": "agentdeck", "title": "AgentDeck", "version": "0"}}),
        );
        let v: serde_json::Value = serde_json::from_str(&line).unwrap();
        let params = v["params"].as_object().unwrap();
        assert_eq!(params.len(), 1);
        assert!(params.contains_key("clientInfo"));
        assert!(!line.contains("instructions"));
        assert!(!line.contains("systemPrompt"));
        assert!(!line.contains("developer"));
        let turn = extras::turn_input("hello", &[]);
        assert_eq!(turn.as_array().unwrap().len(), 1);
        assert_eq!(turn[0]["text"], "hello");
    }
}
