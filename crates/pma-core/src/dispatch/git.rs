use super::*;

/// Runs `git -C dir args`, returning trimmed stdout or an error naming the
/// command and its stderr. With no filesystem monitor: one names a program,
/// and these calls carry the user's credentials. Bounded by `GIT_TIMEOUT`, so
/// a stalled fetch or push cannot hold the session lock.
pub fn git(dir: &Path, args: &[&str]) -> Result<String> {
    let mut cmd = Command::new("git");
    cmd.arg("-C")
        .arg(dir)
        .args(["-c", "core.fsmonitor=false"])
        // A submodule's config and hooks are in no snapshot, and `ext::`
        // runs a command as a transport.
        .args(["-c", "fetch.recurseSubmodules=false"])
        .args(["-c", "push.recurseSubmodules=no"])
        .args(["-c", "protocol.ext.allow=never"])
        .args(args);
    let what = args.join(" ");
    let out = crate::scan::bounded(cmd, GIT_TIMEOUT).map_err(|e| format!("git {what}: {e}"))?;
    if !out.success {
        return Err(format!("git {what}: {}", out.stderr.trim()).into());
    }
    Ok(out.stdout.trim().to_string())
}

/// How a clone stands against origin's copy of its branch, fetched now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Upstream {
    /// Nothing to pull: even or ahead, detached, or no copy of the branch
    /// on origin.
    Even,
    /// Behind and clean: fast-forwarded by `n` commits.
    Pulled { n: usize, branch: String },
    /// Behind, and local edits or commits keep it there: why, and the fix.
    Held(String),
    /// The fetch failed, so nothing is known: why.
    Unread(String),
}

/// Fetches the branch `repo` has checked out and fast-forwards a clean
/// working tree that is behind it. A run started behind would be pushed
/// over commits it never saw, and the push is refused (gh:10).
pub fn catch_up(repo: &Path) -> Upstream {
    let Ok(branch) = git(repo, &["rev-parse", "--abbrev-ref", "HEAD"]) else {
        return Upstream::Even;
    };
    // Detached, or no origin to be behind.
    if branch == "HEAD" || git(repo, &["remote", "get-url", "origin"]).is_err() {
        return Upstream::Even;
    }
    let remote = format!("refs/remotes/origin/{branch}");
    let refspec = format!("+refs/heads/{branch}:{remote}");
    if let Err(e) = git(repo, &["fetch", "--quiet", "origin", &refspec]) {
        // No branch of that name on origin: nothing to be behind.
        let e = e.to_string();
        return match e.contains("couldn't find remote ref") {
            true => Upstream::Even,
            false => Upstream::Unread(e),
        };
    }
    let count = |range: &str| {
        git(repo, &["rev-list", "--count", range])
            .ok()
            .and_then(|n| n.parse::<usize>().ok())
            .unwrap_or(0)
    };
    let behind = count(&format!("HEAD..{remote}"));
    if behind == 0 {
        return Upstream::Even;
    }
    let ahead = count(&format!("{remote}..HEAD"));
    let commits = |n: usize| format!("{n} commit{}", if n == 1 { "" } else { "s" });
    if ahead > 0 {
        return Upstream::Held(format!(
            "{} has {} origin/{branch} lacks and is {} behind it; rebase or merge, then try again",
            repo.display(),
            commits(ahead),
            commits(behind)
        ));
    }
    let dirty = git(repo, &["status", "--porcelain", "--untracked-files=no"])
        .map(|s| !s.is_empty())
        .unwrap_or(true);
    if dirty {
        return Upstream::Held(format!(
            "{} is {} behind origin/{branch} and has uncommitted edits; commit or stash them \
             and `git pull --ff-only`",
            repo.display(),
            commits(behind)
        ));
    }
    match git(repo, &unhooked(&["merge", "--ff-only", "--quiet", &remote])) {
        Ok(_) => Upstream::Pulled { n: behind, branch },
        Err(e) => Upstream::Held(format!(
            "{} is {} behind origin/{branch} and could not fast-forward: {e}",
            repo.display(),
            commits(behind)
        )),
    }
}

/// `args` with every hook off, for git over a change no person has read: a
/// hook may run tracked files, as husky's and pre-commit's do.
pub fn unhooked<'a>(args: &[&'a str]) -> Vec<&'a str> {
    let mut all = vec!["-c", "core.hooksPath=/dev/null"];
    all.extend_from_slice(args);
    all
}

/// How long one `git` call outside a scan may take. Longer than a scan's
/// bound: a push, a fetch or a worktree checkout of a large repository is slow.
pub const GIT_TIMEOUT: Duration = Duration::from_secs(600);

/// `git` in the run's worktree, once its `.git` is still the one `git
/// worktree add` wrote and its hooks and settings are the ones taken at
/// dispatch. An agent that replaced either would hand these calls, which
/// carry the user's credentials, a program of its own to run.
pub fn wt_git(run: &Run, args: &[&str]) -> Result<String> {
    unchanged_git(run)?;
    git(&run.worktree, args)
}

/// How a snapshot change reads in an error, which is also how a run that
/// found one is recognised afterwards.
pub(super) const GIT_CHANGED: &str = "the repository's hooks or git settings changed since run #";

/// Refuses a run whose repository gained or changed a hook, or a setting
/// that runs a program or redirects a push, since dispatch. pma's git calls
/// carry the user's credentials and environment, and none of that is in the
/// diff the reviewer read. Also refuses a replaced `.git`, which is all a run
/// from before the snapshot existed can be checked for. A run whose
/// worktree is gone, once staged, is checked in its clone.
pub fn unchanged_git(run: &Run) -> Result<()> {
    let gone = !run.worktree.exists();
    let Some(then) = &run.git_snapshot else {
        return match gone || run.workspace == Workspace::Clone {
            true => Ok(()),
            false => own_gitdir(run),
        };
    };
    let now = match gone {
        true => snapshot_in(&run.repo, &run.repo)?,
        false => git_snapshot(run)?,
    };
    match changes(then, &now) {
        None => Ok(()),
        Some(changes) => Err(format!(
            "{GIT_CHANGED}{} was dispatched:\n{changes}\n\
             pma runs no git in {} until they are restored, since its calls carry your \
             credentials. If you made these changes, `pma review {} --reject \
             --keep-git-changes`.",
            run.id,
            run.repo.display(),
            run.id,
        )
        .into()),
    }
}

/// The lines each snapshot has and the other lacks, or `None` when equal.
pub(super) fn changes(then: &str, now: &str) -> Option<String> {
    if then == now {
        return None;
    }
    let now = comparable(then, now);
    let then: Vec<&str> = then.lines().collect();
    if then == now {
        return None;
    }
    let lines: Vec<String> = then
        .iter()
        .filter(|l| !now.contains(l))
        .map(|l| format!("  - {l}"))
        .chain(
            now.iter()
                .filter(|l| !then.contains(l))
                .map(|l| format!("  + {l}")),
        )
        .collect();
    Some(lines.join("\n"))
}

/// Refuses to run git in `repo` while a run there that is not settled found
/// its snapshot changed, until the clone matches that snapshot again. A
/// setting an agent added stays in the clone after its run fails; the next
/// fetch or `worktree add` would run it, and the next snapshot would take it
/// as its baseline.
pub fn clone_unchanged(store: &Store, repo: &Path) -> Result<()> {
    clone_held(&store.runs()?, repo)
}

/// `clone_unchanged` over runs already read, for a caller checking many
/// repositories.
/// A changed global setting holds every repository, since each reads it.
pub fn clone_held(runs: &[Run], repo: &Path) -> Result<()> {
    let found: Vec<&Run> = runs
        .iter()
        .filter(|r| {
            !r.state.is_final()
                && r.git_snapshot.is_some()
                && r.error.as_deref().is_some_and(|e| e.contains(GIT_CHANGED))
        })
        .collect();
    if found.is_empty() {
        return Ok(());
    }
    let now = snapshot_in(repo, repo)?;
    let global = |snapshot: &str| -> String {
        let lines: Vec<&str> = std::iter::once(SNAPSHOT)
            .chain(snapshot.lines().filter(|l| l.starts_with("global ")))
            .collect();
        lines.join("\n")
    };
    for run in found {
        let then = run.git_snapshot.as_deref().unwrap_or_default();
        let changed = match run.repo == repo {
            true => changes(then, &now),
            // A snapshot from before `snapshot 2` read no global settings.
            false if then.starts_with(SNAPSHOT) => changes(&global(then), &global(&now)),
            false => None,
        };
        if let Some(changes) = changed {
            return Err(format!(
                "{GIT_CHANGED}{} was dispatched, and they are still in {}:\n{changes}\n\
                 pma runs no git there until they are restored. If you made these changes, \
                 `pma review {} --reject --keep-git-changes`.",
                run.id,
                repo.display(),
                run.id,
            )
            .into());
        }
    }
    Ok(())
}

/// Refuses a worktree whose `.git` is not a file naming this worktree's
/// entry under the clone's `worktrees/`.
pub fn own_gitdir(run: &Run) -> Result<()> {
    own_gitdir_in(&run.repo, &run.worktree)
}

/// `own_gitdir` for `worktree`, a worktree of the clone `repo`.
pub(super) fn own_gitdir_in(repo: &Path, worktree: &Path) -> Result<()> {
    let dot_git = worktree.join(".git");
    let replaced = || -> Box<dyn std::error::Error> {
        format!(
            "{} is not the file `git worktree add` wrote; the run's worktree was \
             tampered with, so pma runs no git in it. Reject the run.",
            dot_git.display()
        )
        .into()
    };
    let is_file = std::fs::symlink_metadata(&dot_git).is_ok_and(|m| m.is_file());
    let named = is_file
        .then(|| std::fs::read_to_string(&dot_git).ok())
        .flatten()
        .and_then(|t| Some(PathBuf::from(t.strip_prefix("gitdir: ")?.trim_end())))
        .and_then(|p| p.canonicalize().ok())
        .ok_or_else(replaced)?;
    let common = git(
        repo,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    )?;
    let expected = Path::new(&common)
        .canonicalize()
        .map_err(|e| format!("{common}: {e}"))?
        .join("worktrees");
    // The entry names its worktree back, so `.git` cannot borrow another's.
    let back = std::fs::read_to_string(named.join("gitdir"))
        .ok()
        .and_then(|t| Path::new(t.trim_end()).canonicalize().ok());
    if named.parent() != Some(expected.as_path()) || back != dot_git.canonicalize().ok() {
        return Err(replaced());
    }
    Ok(())
}

/// What makes git run a program in the worktree, or push somewhere else,
/// that the diff does not show: each hook by content and executable bit, and
/// each repository setting that names a command or rewrites a URL, by a hash
/// of its value, since a URL may carry a token. Publishing compares it with the one
/// taken at dispatch. Hooks that run tracked files, such as husky's scripts or
/// a `.pre-commit-config.yaml`, run what the reviewer approved in the diff;
/// a fix-CI round has no reviewer, so its git runs `unhooked`. Global
/// settings count as well: an agent runs as the user and can write
/// `~/.gitconfig`. System settings need root, so they are left out.
pub fn git_snapshot(run: &Run) -> Result<String> {
    if run.workspace == Workspace::Clone {
        return snapshot_in(&run.repo, &run.repo);
    }
    own_gitdir(run)?;
    snapshot_in(&run.repo, &run.worktree)
}

/// The snapshot as git reads it in `dir`, a worktree of `repo` or the clone
/// itself.
pub(super) fn snapshot_in(repo: &Path, dir: &Path) -> Result<String> {
    use std::os::unix::fs::PermissionsExt;

    let mut lines = vec![SNAPSHOT.to_string()];
    let hooks = git(
        dir,
        &["rev-parse", "--path-format=absolute", "--git-path", "hooks"],
    )?;
    let mut files: Vec<(String, PathBuf, bool)> = std::fs::read_dir(&hooks)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().into_string().ok()?;
            let meta = std::fs::metadata(e.path()).ok()?;
            (meta.is_file() && !name.ends_with(".sample"))
                .then(|| (name, e.path(), meta.permissions().mode() & 0o111 != 0))
        })
        .collect();
    files.sort();
    if !files.is_empty() {
        let mut args = vec!["hash-object", "--no-filters", "--"];
        args.extend(files.iter().filter_map(|(_, p, _)| p.to_str()));
        let hashes = git(repo, &args)?;
        for ((name, _, executable), hash) in files.iter().zip(hashes.lines()) {
            let x = if *executable {
                "executable"
            } else {
                "not executable"
            };
            lines.push(format!("hook {name} {hash} {x}"));
        }
    }
    // NUL-separated scope and entry, each entry `key\nvalue`.
    let listing = git(dir, &["config", "--list", "--show-scope", "-z"])?;
    let mut settings: Vec<(&str, String, String)> = Vec::new();
    let mut fields = listing.split('\0');
    while let (Some(scope), Some(entry)) = (fields.next(), fields.next()) {
        let (key, value) = entry.split_once('\n').unwrap_or((entry, ""));
        let kind = match scope {
            "local" | "worktree" => "config",
            "global" => "global",
            _ => continue,
        };
        if runs_or_redirects(key) {
            settings.push((kind, key.to_string(), value.to_string()));
        }
    }
    settings.sort();
    for (kind, key, value) in settings {
        lines.push(format!("{kind} {key} {}", hash_text(repo, &value)?));
    }
    Ok(lines.join("\n"))
}

/// The first line of a snapshot that reads global settings and the keys
/// `redirects` adds. One without it was taken by an older pma, and is
/// compared with what that pma read.
const SNAPSHOT: &str = "snapshot 2";

/// `now`, a current snapshot, cut to what a snapshot like `then` reads.
fn comparable<'a>(then: &str, now: &'a str) -> Vec<&'a str> {
    let old = !then.starts_with(SNAPSHOT);
    now.lines()
        .filter(|l| {
            !old || l.starts_with("hook ")
                || l.strip_prefix("config ")
                    .and_then(|r| r.split(' ').next())
                    .is_some_and(runs_a_program)
        })
        .collect()
}

/// A setting that names a program for git to run, or changes where a fetch
/// or push goes or how it is checked. Keys arrive with section and name
/// lowercased.
fn runs_or_redirects(key: &str) -> bool {
    runs_a_program(key) || redirects(key)
}

/// Settings a `snapshot 2` reads beyond `runs_a_program`: every remote's URL,
/// proxy and remote-side program, HTTP proxies and TLS checks, transports,
/// submodules, and where the work tree is.
fn redirects(key: &str) -> bool {
    let key = key.to_ascii_lowercase();
    ["remote.", "http.", "protocol.", "submodule.", "pager."]
        .iter()
        .any(|p| key.starts_with(p))
        || matches!(key.as_str(), "core.alternaterefscommand" | "core.worktree")
}

/// The settings a snapshot from before `snapshot 2` read.
fn runs_a_program(key: &str) -> bool {
    let key = key.to_ascii_lowercase();
    [
        "core.hookspath",
        "core.fsmonitor",
        "core.sshcommand",
        "core.editor",
        "core.pager",
        "core.askpass",
        "core.gitproxy",
        "diff.external",
        "sequence.editor",
        "remote.origin.url",
        "remote.origin.pushurl",
        "remote.pushdefault",
    ]
    .contains(&key.as_str())
        || [
            "filter.",
            "credential.",
            "url.",
            "include.",
            "includeif.",
            "gpg.",
        ]
        .iter()
        .any(|p| key.starts_with(p))
        || [".textconv", ".command", ".driver"]
            .iter()
            .any(|s| key.ends_with(s))
}

/// Git's object id for `text`, so a value is compared without being stored.
fn hash_text(dir: &Path, text: &str) -> Result<String> {
    use std::io::Write;

    let mut child = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["hash-object", "--no-filters", "--stdin"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .map_err(|e| format!("git: {e}"))?;
    child
        .stdin
        .take()
        .ok_or("git hash-object: no stdin")?
        .write_all(text.as_bytes())
        .map_err(|e| format!("git hash-object: {e}"))?;
    let out = child
        .wait_with_output()
        .map_err(|e| format!("git hash-object: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "git hash-object: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        )
        .into());
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// A commit of the clone's working tree, untracked files included and ignored
/// ones not, on top of `HEAD`. A local edit starts from it, so it sees the
/// developer's uncommitted work and the edits applied before it, and its patch
/// applies to the tree it was made from. Built in a temporary index, so the
/// clone's index, refs and files are untouched; `HEAD` when nothing differs.
pub fn working_tree_commit(repo: &Path) -> Result<String> {
    let head = git(repo, &["rev-parse", "HEAD"])?;
    let index = std::env::temp_dir().join(format!(
        "pma-index-{}-{}",
        std::process::id(),
        crate::dates::now()
    ));
    let run = |args: &[&str]| -> Result<String> {
        let out = Command::new("git")
            .arg("-C")
            .arg(repo)
            .args(["-c", "core.fsmonitor=false"])
            .args(args)
            .env("GIT_INDEX_FILE", &index)
            .env("GIT_AUTHOR_NAME", "pma")
            .env("GIT_AUTHOR_EMAIL", "pma@localhost")
            .env("GIT_COMMITTER_NAME", "pma")
            .env("GIT_COMMITTER_EMAIL", "pma@localhost")
            .output()
            .map_err(|e| format!("git: {e}"))?;
        if !out.status.success() {
            return Err(format!(
                "git {}: {}",
                args.join(" "),
                String::from_utf8_lossy(&out.stderr).trim()
            )
            .into());
        }
        Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
    };
    let built = (|| {
        run(&["read-tree", &head])?;
        run(&["add", "--all"])?;
        let tree = run(&["write-tree"])?;
        if tree == run(&["rev-parse", &format!("{head}^{{tree}}")])? {
            return Ok(head.clone());
        }
        run(&["commit-tree", &tree, "-p", &head, "-m", "pma: working tree"])
    })();
    let _ = std::fs::remove_file(&index);
    built
}

/// Lists `.pma/` in the repository's `info/exclude`, which the clone and
/// every worktree share. Not `.gitignore`: that is a tracked file, and an
/// edit to it would wait in `git status` for a commit.
pub fn exclude_pma(repo: &Path) -> Result<()> {
    let common = git(
        repo,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    )?;
    let file = Path::new(&common).join("info").join("exclude");
    let text = match std::fs::read_to_string(&file) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(format!("{}: {e}", file.display()).into()),
    };
    if text
        .lines()
        .any(|l| matches!(l.trim(), ".pma" | ".pma/" | "/.pma" | "/.pma/"))
    {
        return Ok(());
    }
    let sep = if text.is_empty() || text.ends_with('\n') {
        ""
    } else {
        "\n"
    };
    let dir = file.parent().expect("info/exclude has a parent");
    std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    std::fs::write(&file, format!("{text}{sep}.pma/\n"))
        .map_err(|e| format!("{}: {e}", file.display()))?;
    Ok(())
}

/// Removes the worktree and its branch. Either may already be gone.
pub fn remove_worktree(repo: &Path, worktree: &Path, branch: &str) -> Result<()> {
    // A clone run's `worktree` is the repository itself.
    let same = || match (worktree.canonicalize(), repo.canonicalize()) {
        (Ok(a), Ok(b)) => a == b,
        _ => worktree == repo,
    };
    if same() {
        return Err(format!("{} is the repository, not a worktree", worktree.display()).into());
    }
    let gitfile = std::fs::symlink_metadata(worktree.join(".git")).is_ok_and(|m| m.is_file());
    if worktree.exists() && gitfile {
        git(
            repo,
            &["worktree", "remove", "--force", path_arg(worktree)?],
        )?;
    } else if worktree.exists() {
        // Git refuses a worktree whose `.git` is not its file. The directory
        // is pma's, so it goes directly, and `prune` drops the entry.
        std::fs::remove_dir_all(worktree).map_err(|e| format!("{}: {e}", worktree.display()))?;
    }
    let _ = git(repo, &["worktree", "prune"]);
    if git(
        repo,
        &[
            "rev-parse",
            "--verify",
            "--quiet",
            &format!("refs/heads/{branch}"),
        ],
    )
    .is_ok()
    {
        git(repo, &["branch", "-D", branch])?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A clean clone behind origin is fast-forwarded; one with edits or with
    /// commits of its own is held, with the fix; an even one is left alone.
    #[test]
    fn a_clone_behind_origin_catches_up_when_clean() {
        let root = std::env::temp_dir().join(format!("pma-catch-up-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let sh = |dir: &Path, args: &[&str]| {
            let ok = Command::new("git")
                .arg("-C")
                .arg(dir)
                .args([
                    "-c",
                    "user.name=t",
                    "-c",
                    "user.email=t@t",
                    "-c",
                    "commit.gpgsign=false",
                ])
                .args(args)
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .env_remove("GIT_CONFIG_COUNT")
                .env_remove("GIT_CONFIG_PARAMETERS")
                .status()
                .unwrap()
                .success();
            assert!(ok, "git {args:?}");
        };
        let (mine, theirs) = (root.join("mine"), root.join("theirs"));
        sh(&root, &["init", "-q", "--bare", "-b", "main", "origin.git"]);
        std::fs::create_dir_all(&mine).unwrap();
        sh(&mine, &["init", "-q", "-b", "main"]);
        sh(
            &mine,
            &[
                "remote",
                "add",
                "origin",
                root.join("origin.git").to_str().unwrap(),
            ],
        );
        sh(&mine, &["commit", "-q", "--allow-empty", "-m", "first"]);
        std::fs::write(mine.join("f"), "1").unwrap();
        sh(&mine, &["add", "f"]);
        sh(&mine, &["commit", "-q", "-m", "f"]);
        sh(&mine, &["push", "-q", "-u", "origin", "main"]);
        sh(&root, &["clone", "-q", "origin.git", "theirs"]);
        assert_eq!(catch_up(&mine), Upstream::Even);

        // A merge on GitHub, as another clone pushing.
        let land = |msg: &str| {
            sh(&theirs, &["commit", "-q", "--allow-empty", "-m", msg]);
            sh(&theirs, &["push", "-q", "origin", "main"]);
        };
        land("merged");
        land("merged again");
        assert_eq!(
            catch_up(&mine),
            Upstream::Pulled {
                n: 2,
                branch: "main".into()
            }
        );
        assert_eq!(
            git(&mine, &["rev-parse", "HEAD"]).unwrap(),
            git(&theirs, &["rev-parse", "HEAD"]).unwrap()
        );

        land("third");
        std::fs::write(mine.join("f"), "edited").unwrap();
        let Upstream::Held(why) = catch_up(&mine) else {
            panic!("edits hold it");
        };
        assert!(
            why.contains("1 commit behind origin/main") && why.contains("uncommitted"),
            "{why}"
        );
        sh(&mine, &["commit", "-q", "-am", "mine"]);
        let Upstream::Held(why) = catch_up(&mine) else {
            panic!("a commit of its own holds it");
        };
        assert!(why.contains("1 commit origin/main lacks"), "{why}");

        sh(&mine, &["switch", "-q", "-c", "local-only"]);
        assert_eq!(catch_up(&mine), Upstream::Even, "no copy on origin");
        sh(&mine, &["remote", "remove", "origin"]);
        assert_eq!(catch_up(&mine), Upstream::Even, "no origin");
        std::fs::remove_dir_all(&root).unwrap();
    }

    /// `.pma/` is excluded once, in the file the clone and its worktrees
    /// share, after whatever the file already held.
    #[test]
    fn pma_is_excluded_once() {
        let dir = std::env::temp_dir().join(format!("pma-exclude-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        git(&dir, &["init", "-q"]).unwrap();
        let file = dir.join(".git/info/exclude");
        std::fs::write(&file, "*.swp").unwrap();
        exclude_pma(&dir).unwrap();
        exclude_pma(&dir).unwrap();
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "*.swp\n.pma/\n");
        std::fs::create_dir_all(dir.join(".pma")).unwrap();
        std::fs::write(dir.join(".pma/changelog.md"), "x").unwrap();
        let status = git(&dir, &["status", "--porcelain", "--untracked-files=all"]).unwrap();
        assert!(!status.contains(".pma"), "{status}");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A snapshot from an older pma read fewer settings and no global ones;
    /// what it did not read is not a change.
    #[test]
    fn a_snapshot_is_compared_with_what_it_read() {
        let old = "hook pre-commit a executable\nconfig core.hookspath h1";
        let now = format!(
            "{SNAPSHOT}\nhook pre-commit a executable\nconfig core.hookspath h1\n\
             config remote.origin.fetch h2\nglobal credential.helper h3"
        );
        assert_eq!(changes(old, &now), None);
        let moved = now.replace("hookspath h1", "hookspath h9");
        assert!(changes(old, &moved).is_some_and(|c| c.contains("+ config core.hookspath h9")));
        let proxied = format!("{now}\nconfig http.proxy h4");
        assert!(changes(&now, &proxied).is_some_and(|c| c.contains("+ config http.proxy h4")));
        let global = format!("{now}\nglobal core.sshcommand h5");
        assert!(changes(&now, &global).is_some());
        assert_eq!(changes(old, &global), None);
    }

    #[test]
    fn settings_that_redirect_a_fetch_or_push_are_read() {
        for key in [
            "remote.upstream.url",
            "remote.origin.proxy",
            "remote.origin.uploadpack",
            "http.proxy",
            "http.https://github.com.sslverify",
            "protocol.allow",
            "submodule.x.update",
            "core.worktree",
            "core.alternateRefsCommand",
            "credential.helper",
        ] {
            assert!(runs_or_redirects(key), "{key}");
        }
        for key in ["branch.main.remote", "user.email", "core.autocrlf"] {
            assert!(!runs_or_redirects(key), "{key}");
        }
    }
}
