//! Commit, push and pull request for the project on screen. Plain git and GitHub CLI calls:
//! never forced, never interactive, and only for the files the user kept ticked.

use crate::i18n::t;
use std::path::{Path, PathBuf};
use std::process::Stdio;

/// How far to go once the button is pressed. Each step includes the previous ones.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Goal {
    Commit,
    Push,
    PullRequest,
}

/// What the panel shows, and what decides which buttons work.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Repo {
    pub root: PathBuf,
    /// `None` when HEAD is detached.
    pub branch: Option<String>,
    /// Branch a pull request goes into.
    pub default_branch: Option<String>,
    pub remote: Option<String>,
    /// Paths from the root of the repository.
    pub files: Vec<String>,
    /// Commits the remote does not have.
    pub unpushed: usize,
    /// Commits a pull request would hold, without the ones to come.
    pub ahead_of_default: usize,
    pub gh: bool,
}

impl Repo {
    pub fn on_default(&self) -> bool {
        self.branch.is_some() && self.branch == self.default_branch
    }

    /// Why `goal` cannot run with `picked` files, or `None` when it can.
    pub fn blocked(&self, goal: Goal, picked: usize) -> Option<&'static str> {
        if goal == Goal::Commit {
            return (picked == 0).then_some(t("Aucun fichier à commiter.", "No file to commit."));
        }
        if self.remote.is_none() {
            return Some(t("Ce dépôt n'a pas de remote : ajoute-en un pour pousser.", "This repository has no remote: add one to push."));
        }
        if goal == Goal::Push {
            if self.branch.is_none() {
                return Some(t("Aucune branche active : ouvre une PR ou change de branche.", "No active branch: open a PR or switch branch."));
            }
            return (picked == 0 && self.unpushed == 0).then_some(t("Rien à pousser.", "Nothing to push."));
        }
        if !self.gh {
            return Some(t("Installe GitHub CLI (gh) pour ouvrir une PR.", "Install GitHub CLI (gh) to open a PR."));
        }
        (picked == 0 && self.ahead_of_default == 0).then_some(t("Rien à mettre dans une PR.", "Nothing to put in a PR."))
    }
}

/// What was done, for the message at the end.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Shipped {
    pub commit: Option<String>,
    pub pushed_to: Option<String>,
    pub pr_url: Option<String>,
}

impl Shipped {
    pub fn summary(&self) -> String {
        let mut done = Vec::new();
        if let Some(commit) = &self.commit {
            done.push(tr!("Commit {commit} créé", "Commit {commit} created"));
        }
        if let Some(branch) = &self.pushed_to {
            done.push(tr!("Branche {branch} poussée", "Branch {branch} pushed"));
        }
        if self.pr_url.is_some() {
            done.push(t("PR ouverte", "PR opened").into());
        }
        done.join(" · ")
    }
}

/// A step failed. What came before it stays done.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Failure {
    pub done: Shipped,
    pub message: String,
}

fn run(cwd: &Path, program: &str, args: &[&str]) -> Result<String, String> {
    let out = agentdeck_core::platform::command(program)
        .args(args)
        .current_dir(cwd)
        // Nobody can answer a prompt here: fail instead of waiting forever.
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GH_PROMPT_DISABLED", "1")
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("{program} : {e}"))?;
    let text = |b: &[u8]| String::from_utf8_lossy(b).trim_end().to_string();
    if out.status.success() {
        return Ok(text(&out.stdout));
    }
    let (err, said) = (text(&out.stderr), text(&out.stdout));
    Err(match (err.is_empty(), said.is_empty()) {
        (false, false) => format!("{said}\n{err}"),
        (false, true) => err,
        (true, false) => said,
        (true, true) => tr!("{program} {} a échoué", "{program} {} failed", args.first().unwrap_or(&"")),
    })
}

fn git(cwd: &Path, args: &[&str]) -> Result<String, String> {
    run(cwd, "git", args)
}

fn count(root: &Path, args: &[&str]) -> usize {
    git(root, args).ok().and_then(|n| n.parse().ok()).unwrap_or(0)
}

fn has_ref(root: &Path, name: &str) -> bool {
    git(root, &["show-ref", "--verify", "--quiet", name]).is_ok()
}

/// State of the repository around `cwd`. `None` outside of one.
pub fn inspect(cwd: &Path) -> Option<Repo> {
    let root = PathBuf::from(git(cwd, &["rev-parse", "--show-toplevel"]).ok()?);
    let branch = git(&root, &["symbolic-ref", "--quiet", "--short", "HEAD"]).ok();
    let remotes = git(&root, &["remote"]).unwrap_or_default();
    let tracked = branch.as_ref().and_then(|b| git(&root, &["config", &format!("branch.{b}.remote")]).ok());
    let remote = tracked
        .filter(|r| remotes.lines().any(|l| l == r))
        .or_else(|| remotes.lines().find(|r| *r == "origin").or_else(|| remotes.lines().next()).map(str::to_string));
    let default_branch = default_branch(&root, remote.as_deref());
    let has_head = git(&root, &["rev-parse", "--verify", "--quiet", "HEAD"]).is_ok();
    let (mut unpushed, mut ahead_of_default) = (0, 0);
    if let (Some(remote), true) = (&remote, has_head) {
        let known = branch.as_ref().map(|b| format!("refs/remotes/{remote}/{b}")).filter(|r| has_ref(&root, r));
        unpushed = match known {
            Some(known) => count(&root, &["rev-list", "--count", &format!("{known}..HEAD")]),
            None => count(&root, &["rev-list", "--count", "HEAD", "--not", &format!("--remotes={remote}")]),
        };
        let base = default_branch.as_ref().map(|d| format!("refs/remotes/{remote}/{d}")).filter(|r| has_ref(&root, r));
        ahead_of_default = base.map_or(0, |base| count(&root, &["rev-list", "--count", &format!("{base}..HEAD")]));
    }
    let gh = run(&root, "gh", &["--version"]).is_ok();
    Some(Repo { files: changed_files(&root), root, branch, default_branch, remote, unpushed, ahead_of_default, gh })
}

fn default_branch(root: &Path, remote: Option<&str>) -> Option<String> {
    if let Some(remote) = remote {
        let head = git(root, &["symbolic-ref", "--quiet", "--short", &format!("refs/remotes/{remote}/HEAD")]);
        if let Some(name) = head.ok().and_then(|h| h.strip_prefix(&format!("{remote}/")).map(str::to_string)) {
            return Some(name);
        }
        if let Some(name) = ["main", "master"].into_iter().find(|b| has_ref(root, &format!("refs/remotes/{remote}/{b}"))) {
            return Some(name.into());
        }
    }
    ["main", "master"].into_iter().find(|b| has_ref(root, &format!("refs/heads/{b}"))).map(Into::into)
}

/// Every path that differs from HEAD. A rename counts as a removal and an addition, so that
/// each can be committed by its path.
fn changed_files(root: &Path) -> Vec<String> {
    let text = git(root, &["status", "--porcelain=v1", "-z", "-uall", "--no-renames"]).unwrap_or_default();
    text.split('\0').filter_map(|entry| entry.get(3..)).filter(|p| !p.is_empty()).map(str::to_string).collect()
}

/// Files that often hold a password or a key: left out unless the user ticks them.
pub fn looks_secret(path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path).to_ascii_lowercase();
    let example = [".example", ".sample", ".template", ".dist"].iter().any(|e| name.ends_with(e));
    let env = name == ".env" || name.starts_with(".env.") || name.ends_with(".env");
    (env && !example)
        || [".pem", ".key", ".p12", ".pfx", ".p8"].iter().any(|e| name.ends_with(e))
        || ["id_rsa", "id_ed25519", "id_ecdsa", "credentials.json", ".netrc"].contains(&name.as_str())
}

/// Branch name made from the first line of the message.
pub fn branch_slug(message: &str) -> String {
    let mut slug = String::new();
    for c in message.lines().next().unwrap_or("").to_lowercase().chars() {
        let c = match c {
            'à' | 'â' | 'ä' => 'a',
            'é' | 'è' | 'ê' | 'ë' => 'e',
            'î' | 'ï' => 'i',
            'ô' | 'ö' => 'o',
            'ù' | 'û' | 'ü' => 'u',
            'ç' => 'c',
            c => c,
        };
        if c.is_ascii_alphanumeric() {
            slug.push(c);
        } else if !slug.is_empty() && !slug.ends_with('-') {
            slug.push('-');
        }
        if slug.len() >= 48 {
            break;
        }
    }
    let slug = slug.trim_end_matches('-');
    if slug.is_empty() { "changes".into() } else { slug.into() }
}

fn free_branch(root: &Path, remote: &str, message: &str) -> String {
    let slug = branch_slug(message);
    let taken = |b: &str| has_ref(root, &format!("refs/heads/{b}")) || has_ref(root, &format!("refs/remotes/{remote}/{b}"));
    (1..).map(|n| if n == 1 { slug.clone() } else { format!("{slug}-{n}") }).find(|b| !taken(b)).unwrap()
}

/// Commit `files` with `message`, then push and open a pull request as far as `goal` asks.
pub fn ship(cwd: &Path, goal: Goal, files: &[String], message: &str) -> Result<Shipped, Failure> {
    let mut done = Shipped::default();
    match steps(cwd, goal, files, message.trim(), &mut done) {
        Ok(()) => Ok(done),
        Err(message) => Err(Failure { done, message }),
    }
}

fn steps(cwd: &Path, goal: Goal, files: &[String], message: &str, done: &mut Shipped) -> Result<(), String> {
    // The project may have moved since the panel was drawn.
    let repo = inspect(cwd).ok_or(t("Ce projet n'est pas un dépôt git.", "This project is not a git repository."))?;
    let root = repo.root.as_path();
    if let Some(gone) = files.iter().find(|f| !repo.files.contains(f)) {
        return Err(tr!("{gone} n'a plus de modification. Vérifie la liste et recommence.", "{gone} no longer has changes. Check the list and try again."));
    }
    if let Some(reason) = repo.blocked(goal, files.len()) {
        return Err(reason.into());
    }
    if !files.is_empty() && message.is_empty() {
        return Err(t("Écris un message de commit.", "Write a commit message.").into());
    }

    // A pull request needs a branch of its own.
    let mut branch = repo.branch.clone();
    let mut created = None;
    if goal == Goal::PullRequest && (branch.is_none() || repo.on_default()) {
        let last = || git(root, &["log", "-1", "--format=%s"]).unwrap_or_default();
        let named = if message.is_empty() { last() } else { message.to_string() };
        let name = free_branch(root, repo.remote.as_deref().unwrap_or("origin"), &named);
        git(root, &["switch", "--quiet", "--no-track", "-c", &name])?;
        created = Some(name.clone());
        branch = Some(name);
    }

    if !files.is_empty() {
        if let Err(e) = commit(root, files, files.len() == repo.files.len(), message) {
            // Nothing was committed: go back to where the user was, changes included.
            if let Some(name) = created {
                let back = match &repo.branch {
                    Some(b) => git(root, &["switch", "--quiet", b]),
                    None => git(root, &["switch", "--quiet", "--detach"]),
                };
                if back.is_ok() {
                    let _ = git(root, &["branch", "--quiet", "-d", &name]);
                }
            }
            return Err(e);
        }
        done.commit = git(root, &["rev-parse", "--short", "HEAD"]).ok();
    }
    if goal == Goal::Commit {
        return Ok(());
    }

    let (Some(remote), Some(branch)) = (repo.remote, branch) else { return Err(t("Aucune branche à pousser.", "No branch to push.").into()) };
    git(root, &["push", "--set-upstream", &remote, &format!("refs/heads/{branch}:refs/heads/{branch}")])?;
    done.pushed_to = Some(branch.clone());
    if goal == Goal::PullRequest {
        done.pr_url = Some(pull_request(root, &branch, repo.default_branch.as_deref(), message)?);
    }
    Ok(())
}

fn commit(root: &Path, files: &[String], everything: bool, message: &str) -> Result<(), String> {
    if everything {
        git(root, &["add", "-A"])?;
        return git(root, &["commit", "--quiet", "-m", message]).map(drop);
    }
    let with = |head: &[&'static str]| -> Vec<String> {
        head.iter().map(|s| s.to_string()).chain(files.iter().cloned()).collect()
    };
    let call = |args: Vec<String>| git(root, &args.iter().map(String::as_str).collect::<Vec<_>>());
    call(with(&["--literal-pathspecs", "add", "-A", "--"]))?;
    let mut args = vec!["--literal-pathspecs".to_string(), "commit".into(), "--quiet".into(), "-m".into(), message.into()];
    // Only these paths, whatever else is staged.
    args.extend(with(&["--only", "--"]));
    call(args).map(drop)
}

/// Link of the open pull request of `branch`, created when there is none.
fn pull_request(root: &Path, branch: &str, base: Option<&str>, message: &str) -> Result<String, String> {
    let open = run(root, "gh", &["pr", "list", "--head", branch, "--state", "open", "--json", "url", "--jq", ".[0].url // \"\""])?;
    if let Some(url) = link(&open) {
        return Ok(url);
    }
    let log = git(root, &["log", "-1", "--format=%B"]).unwrap_or_default();
    let text = if message.is_empty() { log.trim() } else { message };
    let (title, body) = text.split_once('\n').unwrap_or((text, ""));
    let mut args = vec!["pr", "create", "--head", branch, "--title", title.trim(), "--body", body.trim()];
    if let Some(base) = base {
        args.extend(["--base", base]);
    }
    let said = run(root, "gh", &args)?;
    link(&said).ok_or_else(|| tr!("gh n'a pas donné le lien de la PR : {said}", "gh did not give the PR link: {said}"))
}

fn link(text: &str) -> Option<String> {
    text.lines().rev().map(str::trim).find(|l| l.starts_with("https://")).map(str::to_string)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::checkpoint::{init_temp_repo, run as sh, stdout};
    use std::fs;

    /// A repository on `main` with one commit, pushed to a bare remote next to it.
    fn repo() -> (PathBuf, PathBuf) {
        let dir = init_temp_repo();
        sh(&dir, &["checkout", "-q", "-B", "main"]);
        fs::write(dir.join("a.txt"), "one\n").unwrap();
        sh(&dir, &["add", "."]);
        sh(&dir, &["commit", "-qm", "init"]);
        let remote = dir.with_extension("git");
        let _ = fs::remove_dir_all(&remote);
        sh(&dir, &["init", "-q", "--bare", remote.to_str().unwrap()]);
        sh(&dir, &["remote", "add", "origin", remote.to_str().unwrap()]);
        sh(&dir, &["push", "-q", "-u", "origin", "main"]);
        (dir, remote)
    }

    fn clean(dirs: (PathBuf, PathBuf)) {
        let _ = fs::remove_dir_all(dirs.0);
        let _ = fs::remove_dir_all(dirs.1);
    }

    #[test]
    fn only_the_ticked_files_are_committed_and_pushed() {
        let (dir, remote) = repo();
        fs::write(dir.join("a.txt"), "two\n").unwrap();
        fs::write(dir.join("été [1].txt"), "new\n").unwrap();
        fs::write(dir.join("staged.txt"), "not now\n").unwrap();
        sh(&dir, &["add", "staged.txt"]);
        let before = inspect(&dir).unwrap();
        assert_eq!(before.files.len(), 3);
        assert_eq!((before.branch.as_deref(), before.on_default(), before.unpushed), (Some("main"), true, 0));

        let done = ship(&dir, Goal::Push, &["a.txt".into(), "été [1].txt".into()], "Deux fichiers\n").unwrap();
        assert_eq!(done.pushed_to.as_deref(), Some("main"));
        assert_eq!(stdout(&remote, &["log", "-1", "--format=%s", "main"]).trim(), "Deux fichiers");
        let after = inspect(&dir).unwrap();
        assert_eq!((after.files, after.unpushed), (vec!["staged.txt".to_string()], 0));
        clean((dir, remote));
    }

    #[test]
    fn a_rename_and_a_removal_go_through() {
        let (dir, remote) = repo();
        sh(&dir, &["mv", "a.txt", "b.txt"]);
        let files = inspect(&dir).unwrap().files;
        assert_eq!(files.len(), 2);
        ship(&dir, Goal::Commit, &files, "Renomme").unwrap();
        assert_eq!(stdout(&dir, &["ls-files"]).trim(), "b.txt");
        assert_eq!(inspect(&dir).unwrap().unpushed, 1);
        clean((dir, remote));
    }

    #[test]
    fn a_refused_push_keeps_the_commit_and_never_forces() {
        let (dir, remote) = repo();
        // Someone else pushed in between.
        let other = dir.with_extension("other");
        let _ = fs::remove_dir_all(&other);
        sh(&dir, &["clone", "-q", "-b", "main", remote.to_str().unwrap(), other.to_str().unwrap()]);
        sh(&other, &["-c", "user.name=o", "-c", "user.email=o@example.test", "commit", "-q", "--allow-empty", "-m", "theirs"]);
        sh(&other, &["push", "-q", "origin", "main"]);
        fs::write(dir.join("a.txt"), "two\n").unwrap();
        let failed = ship(&dir, Goal::Push, &["a.txt".into()], "Mine").unwrap_err();
        assert!(failed.done.commit.is_some() && failed.done.pushed_to.is_none());
        assert!(failed.message.contains("rejected"), "{}", failed.message);
        assert_eq!(stdout(&remote, &["log", "-1", "--format=%s", "main"]).trim(), "theirs");
        let _ = fs::remove_dir_all(other);
        clean((dir, remote));
    }

    #[cfg(unix)]
    #[test]
    fn a_commit_refused_by_a_hook_commits_nothing() {
        use std::os::unix::fs::PermissionsExt as _;
        let (dir, remote) = repo();
        let hook = dir.join(".git/hooks/pre-commit");
        fs::create_dir_all(hook.parent().unwrap()).unwrap();
        fs::write(&hook, "#!/bin/sh\necho 'lint: rouge' >&2\nexit 1\n").unwrap();
        fs::set_permissions(&hook, fs::Permissions::from_mode(0o755)).unwrap();
        fs::write(dir.join("a.txt"), "two\n").unwrap();
        let failed = ship(&dir, Goal::Push, &["a.txt".into()], "Non").unwrap_err();
        assert_eq!((failed.done, failed.message.as_str()), (Shipped::default(), "lint: rouge"));
        assert_eq!(stdout(&dir, &["log", "--format=%s"]).trim(), "init");
        clean((dir, remote));
    }

    #[test]
    fn each_goal_says_why_it_is_blocked() {
        let mut repo = Repo { branch: Some("main".into()), ..Repo::default() };
        assert!(repo.blocked(Goal::Commit, 1).is_none());
        assert!(repo.blocked(Goal::Commit, 0).is_some());
        assert!(repo.blocked(Goal::Push, 1).unwrap().contains("remote"));
        repo.remote = Some("origin".into());
        assert!(repo.blocked(Goal::Push, 1).is_none());
        assert!(repo.blocked(Goal::Push, 0).is_some());
        assert!(repo.blocked(Goal::PullRequest, 1).unwrap().contains("gh"));
        repo.gh = true;
        assert!(repo.blocked(Goal::PullRequest, 1).is_none());
        repo.branch = None;
        assert!(repo.blocked(Goal::Push, 1).is_some());
        assert!(repo.blocked(Goal::PullRequest, 1).is_none());
    }

    #[test]
    fn names_and_secrets() {
        assert_eq!(branch_slug("Corrige l'écran d'accueil !\n\ndétail"), "corrige-l-ecran-d-accueil");
        assert_eq!(branch_slug("…"), "changes");
        assert!(branch_slug(&"mot ".repeat(40)).len() <= 48);
        for secret in [".env", "api/.env.local", "certs/dev.pem", "id_rsa"] {
            assert!(looks_secret(secret), "{secret}");
        }
        for fine in [".env.example", "src/env.rs", "keys.md"] {
            assert!(!looks_secret(fine), "{fine}");
        }
    }
}
