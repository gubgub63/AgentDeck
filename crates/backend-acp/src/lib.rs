//! Backend for the agents that speak the Agent Client Protocol (<https://agentclientprotocol.com>):
//! Cursor and GitHub Copilot. We only spawn the official binary, already logged in to the user's
//! account.

mod driver;
pub mod mapping;

use agentdeck_core::{AgentBackend, AgentKind, BoxFuture, SessionConfig, SessionHandle, UsageSnapshot, cli};

#[derive(Debug, Clone, Copy)]
pub struct AcpBackend(pub AgentKind);

/// Arguments that start the protocol on stdio. `None`: `kind` does not speak it.
fn args(kind: AgentKind) -> Option<&'static [&'static str]> {
    match kind {
        AgentKind::Cursor => Some(&["acp"]),
        AgentKind::Copilot => Some(&["--acp", "--stdio"]),
        AgentKind::Claude | AgentKind::Codex => None,
    }
}

impl AgentBackend for AcpBackend {
    fn kind(&self) -> AgentKind {
        self.0
    }

    fn start(&self, config: SessionConfig) -> anyhow::Result<SessionHandle> {
        let args = args(self.0).ok_or_else(|| anyhow::anyhow!("{} does not speak ACP", self.0))?;
        let bin = cli::resolve_cli(self.0).unwrap_or_else(|| cli::binary_name(self.0).into());
        driver::start(self.0, bin, args, config)
    }

    /// The protocol says nothing of the subscription limits.
    fn fetch_usage(&self) -> BoxFuture<anyhow::Result<UsageSnapshot>> {
        let kind = self.0;
        Box::pin(async move { Err(anyhow::anyhow!("{kind} does not report its limits")) })
    }
}
