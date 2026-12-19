//! Codex backend: drives `codex app-server` (JSON-RPC over stdio) with the user's
//! ChatGPT subscription. We only spawn the official binary; auth is never touched.

mod driver;
pub mod extras;
pub mod mapping;
pub mod rpc;

use std::path::PathBuf;

use agentdeck_core::{AgentBackend, AgentKind, SessionConfig, SessionHandle};

#[derive(Debug, Default)]
pub struct CodexBackend {
    /// Override the `codex` binary (else env `AGENTDECK_CODEX_BIN`, else `codex`).
    pub bin: Option<PathBuf>,
}

impl CodexBackend {
    fn resolve_bin(&self) -> PathBuf {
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

/// Spawn `codex app-server` briefly: initialize, read `account/rateLimits/read`, kill. No quota spent.
async fn fetch_usage(bin: PathBuf) -> anyhow::Result<agentdeck_core::UsageSnapshot> {
    use std::process::Stdio;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

    let cwd = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    let mut child = tokio::process::Command::new(&bin)
        .arg("app-server")
        .current_dir(cwd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| anyhow::anyhow!("cannot spawn {}: {e}", bin.display()))?;
    let mut stdin = child.stdin.take().expect("piped stdin");
    let mut lines = BufReader::new(child.stdout.take().expect("piped stdout")).lines();
    let mut reqs: rpc::Requests<()> = Default::default();

    let init = reqs.request(
        (),
        "initialize",
        serde_json::json!({"clientInfo": {"name": "agentdeck", "title": "AgentDeck", "version": env!("CARGO_PKG_VERSION")}}),
    );
    let mut out = format!("{init}\n{}\n", rpc::notification("initialized", None));
    out.push_str(&reqs.request((), "account/rateLimits/read", serde_json::json!({})));
    out.push('\n');
    stdin.write_all(out.as_bytes()).await?;
    stdin.flush().await?;

    let result = loop {
        let Some(l) = lines.next_line().await? else {
            break Err(anyhow::anyhow!(
                "codex exited before answering rateLimits/read"
            ));
        };
        // The rateLimits request is the second one we registered: id 2.
        if let Some(rpc::Incoming::Response { id: 2, result }) = rpc::parse_line(&l) {
            break match result {
                Err(e) => Err(anyhow::anyhow!("rateLimits/read failed: {}", e.message)),
                Ok(v) => v
                    .get("rateLimits")
                    .and_then(|rl| extras::usage_from_rate_limits(rl, extras::now_ms()))
                    .ok_or_else(|| anyhow::anyhow!("rateLimits/read: no usable limits")),
            };
        }
    };
    drop(stdin);
    let _ = child.kill().await;
    result
}
