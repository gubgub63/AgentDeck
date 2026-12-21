//! Headless test client: drives one agent session from the terminal.
//!
//! agentdeck-cli --agent claude|codex [--model M] [--cwd DIR] [--resume ID]
//!               [--permission ask|accept-edits|plan|allow-all] [--auto-approve]
//!               [--prompt TEXT ...] [--usage] [--list-completions]
//!
//! With one or more --prompt, sends them one turn after another and exits.
//! Without, reads one prompt per stdin line. Approvals are asked on stdin
//! (y = allow, a = allow for session, anything else = deny) unless --auto-approve.

use std::io::Write;

use agentdeck_core::{
    AgentBackend, AgentEvent, ApprovalDecision, Command, PermissionLevel, SessionConfig,
};
use anyhow::{Context, Result, bail};
use tokio::io::{AsyncBufReadExt, BufReader};

struct Args {
    agent: String,
    config: SessionConfig,
    auto_approve: bool,
    prompts: Vec<String>,
    usage: bool,
    list_completions: bool,
}

fn parse_args() -> Result<Args> {
    let mut agent = None;
    let mut config = SessionConfig::new(std::env::current_dir()?);
    let mut auto_approve = false;
    let mut prompts = Vec::new();
    let (mut usage, mut list_completions) = (false, false);
    let mut it = std::env::args().skip(1);
    while let Some(a) = it.next() {
        let mut val = || it.next().with_context(|| format!("missing value for {a}"));
        match a.as_str() {
            "--agent" => agent = Some(val()?),
            "--model" => config.model = Some(val()?),
            "--cwd" => config.cwd = val()?.into(),
            "--resume" => config.resume = Some(val()?),
            "--permission" => {
                config.permission = match val()?.as_str() {
                    "ask" => PermissionLevel::Ask,
                    "accept-edits" => PermissionLevel::AcceptEdits,
                    "plan" => PermissionLevel::Plan,
                    "allow-all" => PermissionLevel::AllowAll,
                    other => bail!("unknown permission level {other}"),
                }
            }
            "--auto-approve" => auto_approve = true,
            "--prompt" => prompts.push(val()?),
            "--usage" => usage = true,
            "--list-completions" => list_completions = true,
            other => bail!("unknown argument {other}"),
        }
    }
    Ok(Args {
        agent: agent.context("--agent claude|codex is required")?,
        config,
        auto_approve,
        prompts,
        usage,
        list_completions,
    })
}

#[tokio::main]
async fn main() -> Result<()> {
    let args = parse_args()?;
    let backend: Box<dyn AgentBackend> = match args.agent.as_str() {
        "claude" => Box::new(agentdeck_claude::ClaudeBackend::default()),
        "codex" => Box::new(agentdeck_codex::CodexBackend::default()),
        other => bail!("unknown agent {other}"),
    };
    if args.usage {
        let snap = backend.fetch_usage().await?;
        println!("{}", serde_json::to_string_pretty(&snap)?);
        return Ok(());
    }
    let mut session = backend.start(args.config)?;
    let mut stdin = BufReader::new(tokio::io::stdin()).lines();

    let scripted = !args.prompts.is_empty();
    let mut prompts = args.prompts.into_iter();
    if let Some(p) = prompts.next() {
        session.commands.send(Command::SendMessage(p))?;
    }

    let mut in_text = false;
    loop {
        tokio::select! {
            ev = session.events.recv() => {
                let Some(ev) = ev else { break };
                if !matches!(ev, AgentEvent::TextDelta { .. }) && in_text {
                    println!();
                    in_text = false;
                }
                match ev {
                    AgentEvent::TextDelta { text } => {
                        print!("{text}");
                        std::io::stdout().flush()?;
                        in_text = true;
                    }
                    AgentEvent::ApprovalRequested(req) => {
                        println!("[approval] {} — {}", req.tool, req.description);
                        let decision = if args.auto_approve {
                            println!("[approval] auto: allow");
                            ApprovalDecision::Allow
                        } else {
                            print!("allow? [y/a/N] ");
                            std::io::stdout().flush()?;
                            match stdin.next_line().await?.as_deref().map(str::trim) {
                                Some("y") => ApprovalDecision::Allow,
                                Some("a") => ApprovalDecision::AllowForSession,
                                _ => ApprovalDecision::Deny { message: Some("Denied by user".into()) },
                            }
                        };
                        session.commands.send(Command::Approve { request_id: req.request_id, decision })?;
                    }
                    AgentEvent::TurnCompleted { is_error, error } => {
                        println!("[turn completed] error={is_error} {}", error.unwrap_or_default());
                        if scripted {
                            match prompts.next() {
                                Some(p) => session.commands.send(Command::SendMessage(p))?,
                                None => session.commands.send(Command::Shutdown)?,
                            }
                        }
                    }
                    AgentEvent::Exited { code } => {
                        println!("[exited] {code:?}");
                        break;
                    }
                    AgentEvent::Completions { items } => {
                        println!("[completions] {} items", items.len());
                        if args.list_completions {
                            for i in items {
                                println!("  {:?} {} {:?} {}", i.kind, i.name, i.status, i.description);
                            }
                        }
                    }
                    other => println!("[{}]", serde_json::to_string(&other)?),
                }
            }
            line = stdin.next_line(), if !scripted => {
                match line? {
                    Some(l) if !l.trim().is_empty() => session.commands.send(Command::SendMessage(l))?,
                    Some(_) => {}
                    None => session.commands.send(Command::Shutdown)?,
                }
            }
        }
    }
    Ok(())
}
