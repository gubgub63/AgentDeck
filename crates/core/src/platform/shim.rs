//! The `.cmd` files npm (and pnpm) write next to what they install. Reading one tells which program
//! and script it runs, so that they can be started without `cmd.exe`.

#[derive(Debug, PartialEq, Eq)]
pub(super) struct Shim {
    /// Options given to node before the script.
    pub options: Vec<String>,
    /// Script or `.exe`, relative to the folder of the shim.
    pub target: String,
}

/// What `text` runs, when it is a shim of a package in `node_modules`. Other batch files (those of
/// the editors set variables first) are left to `cmd.exe`.
pub(super) fn read(text: &str) -> Option<Shim> {
    let line = text.lines().rev().find(|l| l.contains("%*"))?;
    let line = line.rsplit_once("%*").map(|(before, _)| before)?;
    // Quoted pieces are the odd ones.
    let pieces: Vec<&str> = line.split('"').collect();
    let at = pieces.iter().enumerate().rev().find(|(i, p)| i % 2 == 1 && relative(p).is_some())?.0;
    let target = relative(pieces[at])?;
    if !target.replace('\\', "/").contains("node_modules/") {
        return None;
    }
    // Between the quoted program and the quoted script.
    let options = match at.checked_sub(1) {
        Some(i) if at >= 3 => pieces[i].split_whitespace().map(str::to_string).collect(),
        _ => Vec::new(),
    };
    Some(Shim { options, target })
}

fn relative(piece: &str) -> Option<String> {
    let rest = piece.strip_prefix("%dp0%").or_else(|| piece.strip_prefix("%~dp0"))?;
    Some(rest.trim_start_matches('\\').to_string()).filter(|r| !r.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_script_of_an_npm_shim() {
        let text = "@ECHO off\r\nGOTO start\r\n:find_dp0\r\nSET dp0=%~dp0\r\nEXIT /b\r\n:start\r\nSETLOCAL\r\nCALL :find_dp0\r\n\r\nIF EXIST \"%dp0%\\node.exe\" (\r\n  SET \"_prog=%dp0%\\node.exe\"\r\n) ELSE (\r\n  SET \"_prog=node\"\r\n  SET PATHEXT=%PATHEXT:;.JS;=;%\r\n)\r\n\r\nendLocal & goto #_undefined_# 2>NUL || title %COMSPEC% & \"%_prog%\"  \"%dp0%\\node_modules\\@openai\\codex\\bin\\codex.js\" %*\r\n";
        assert_eq!(read(text), Some(Shim { options: vec![], target: r"node_modules\@openai\codex\bin\codex.js".into() }));
        let options = "\"%_prog%\" --no-warnings  \"%dp0%\\node_modules\\x\\cli.mjs\" %*";
        assert_eq!(read(options), Some(Shim { options: vec!["--no-warnings".into()], target: r"node_modules\x\cli.mjs".into() }));
    }

    #[test]
    fn reads_the_exe_and_the_older_shims() {
        let exe = "@ECHO off\r\n\"%dp0%\\node_modules\\@anthropic-ai\\claude-code\\bin\\claude.exe\"   %*\r\n";
        assert_eq!(read(exe).unwrap().target, r"node_modules\@anthropic-ai\claude-code\bin\claude.exe");
        let old = "@IF EXIST \"%~dp0\\node.exe\" (\r\n  \"%~dp0\\node.exe\"  \"%~dp0\\node_modules\\a\\cli.js\" %*\r\n) ELSE (\r\n  node  \"%~dp0\\node_modules\\a\\cli.js\" %*\r\n)";
        assert_eq!(read(old), Some(Shim { options: vec![], target: r"node_modules\a\cli.js".into() }));
    }

    #[test]
    fn leaves_other_batch_files_alone() {
        assert_eq!(read("@echo off\r\nset ELECTRON_RUN_AS_NODE=1\r\n\"%~dp0..\\Code.exe\" \"%~dp0..\\resources\\app\\out\\cli.js\" %*"), None);
        assert_eq!(read("@echo off\r\npowershell -File \"%~dp0cursor-agent.ps1\" %*"), None);
        assert_eq!(read("echo nothing"), None);
    }
}
