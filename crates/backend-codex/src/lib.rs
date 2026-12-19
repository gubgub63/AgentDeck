//! Codex backend: drives `codex app-server` (JSON-RPC over stdio) with the user's
//! ChatGPT subscription. We only spawn the official binary; auth is never touched.

mod driver;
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
}
