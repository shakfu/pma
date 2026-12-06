//! The fix-CI loop. pma pushes a headless fix-CI run to a pull request, waits
//! for its checks, and sends the run back to its agent while they fail, up to
//! `ci_loop.max` rounds. The agent never pushes, and pma never merges.
//! Design: docs/dev/ci-loop.md.

use std::path::Path;
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::config::Config;
use crate::dispatch;
use crate::publish;
use crate::store::{self, Result, Run, RunState, Session, Store};

/// Who approves a round's change.
pub const BY: &str = "ci-loop";

/// How often a round reads its pull request.
const POLL: Duration = Duration::from_secs(60);

/// A pull request with no check by then gets none: CI does not run on it.
const NO_CHECKS: Duration = Duration::from_secs(600);

/// Failed reads in a row a wait tolerates, as a network blip.
const TRIES: u32 = 3;

/// How long a round waits for the project's lock, held by a scan or a job.
const LOCK_WAIT: Duration = Duration::from_secs(600);

/// Why the clone at `repo` cannot loop; `None` when it can.
pub fn refused(repo: &Path) -> Option<String> {
    let mut on_pr = false;
    let files = std::fs::read_dir(repo.join(".github").join("workflows"))
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "yml" || x == "yaml"));
    for path in files {
        let Ok(text) = std::fs::read_to_string(&path) else {
            continue;
        };
        let events = events(&text);
        on_pr |= events.iter().any(|(e, _)| e == "pull_request");
        // A round's branch push, and its pull request, start these.
        let reached: Vec<&str> = events
            .iter()
            .filter(|(e, body)| reaches(e, body))
            .map(|(e, _)| e.as_str())
            .collect();
        if reached.is_empty() {
            continue;
        }
        if let Some(line) = exposure(&text) {
            let name = path.file_name().unwrap_or_default().to_string_lossy();
            return Some(format!(
                "{name} runs on {} with `{line}`, which a round's code could use",
                reached.join(", ")
            ));
        }
    }
    if !on_pr {
        return Some("no workflow runs on pull_request".into());
    }
    let slug = match slug_of(repo) {
        Ok(slug) => slug,
        Err(e) => return Some(e.to_string()),
    };
    let api = format!("repos/{slug}/actions/permissions/workflow");
    match crate::sync::gh(&["api", &api, "--jq", ".default_workflow_permissions"]) {
        Ok(p) if p.trim() == "read" => None,
        Ok(p) => Some(format!(
            "its workflows get a `{}` GITHUB_TOKEN, which a round's code could push with; \
             set Settings > Actions > General > Workflow permissions to read",
            p.trim()
        )),
        Err(e) => Some(format!("its GITHUB_TOKEN permission is unknown: {e}")),
    }
}

/// The events a round can start a workflow by: its branch push, the branch's
/// creation, its pull request, and a workflow run after any of them.
/// `pull_request_target` runs the base's workflow with its secrets, and may
/// check out the round's code.
const REACHED: [&str; 5] = [
    "push",
    "create",
    "pull_request",
    "pull_request_target",
    "workflow_run",
];

/// A workflow's text with comments and trailing blanks cut, line by line.
fn bare(text: &str) -> Vec<&str> {
    text.lines()
        .map(|l| l.split('#').next().unwrap_or_default().trim_end())
        .collect()
}

fn indent(l: &str) -> usize {
    l.len() - l.trim_start().len()
}

/// The lines after `lines[at]` indented deeper than it, blank lines skipped.
fn body<'a>(lines: &[&'a str], at: usize) -> Vec<&'a str> {
    let depth = indent(lines[at]);
    lines[at + 1..]
        .iter()
        .copied()
        .filter(|l| !l.trim().is_empty())
        .take_while(|l| indent(l) > depth)
        .collect()
}

/// The events a workflow file's top-level `on:` names, by its text.
#[cfg(test)]
fn triggers(text: &str) -> Vec<String> {
    events(text).into_iter().map(|(e, _)| e).collect()
}

/// The events a workflow file's top-level `on:` names, each with the lines
/// that configure it: its filters, as `branches:` under `push:`.
fn events(text: &str) -> Vec<(String, Vec<&str>)> {
    let lines = bare(text);
    fn key(l: &str) -> Option<&str> {
        ["on:", "\"on\":", "'on':", "true:"]
            .iter()
            .find_map(|k| l.strip_prefix(k))
            .map(str::trim)
    }
    let Some(at) = lines.iter().position(|l| key(l).is_some()) else {
        return Vec::new();
    };
    let inline = key(lines[at]).unwrap_or_default();
    if !inline.is_empty() {
        // `on: push`, `on: [push, pull_request]`, or a flow map; only its
        // keys name events, but every word is kept, which over-counts. A
        // flow map's filters are not read, so its `push` reaches a round.
        return inline
            .split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
            .filter(|w| !w.is_empty())
            .map(|w| (w.to_string(), Vec::new()))
            .collect();
    }
    let block = body(&lines, at);
    let Some(first) = block.first().map(|l| indent(l)) else {
        return Vec::new();
    };
    (0..block.len())
        .filter(|&i| indent(block[i]) == first)
        .filter_map(|i| {
            let l = block[i].trim().trim_start_matches("- ");
            let (name, rest) = l.split_once(':').unwrap_or((l, ""));
            let name = name.trim().trim_matches(['"', '\'']);
            let mut lines = body(&block, i);
            // `push: {tags: [v*]}` is not read: its push counts.
            if !matches!(rest.trim(), "" | "{}" | "null" | "~") {
                lines.clear();
            }
            Some((name.to_string(), lines)).filter(|(n, _)| !n.is_empty())
        })
        .collect()
}

/// Whether event `name`, configured by `body`, starts a workflow for a round:
/// a push of a `pma/<slug>` branch, its creation, or its pull request. Only a
/// push's branch and tag filters are read; a filter a round may pass counts.
fn reaches(name: &str, body: &[&str]) -> bool {
    if !REACHED.contains(&name) {
        return false;
    }
    if name != "push" {
        return true;
    }
    let listed = |key: &str| filter(body, key);
    let (branches, ignored) = (listed("branches"), listed("branches-ignore"));
    match (branches, ignored) {
        // Tag filters alone exclude every branch push.
        (None, None) => listed("tags").is_none() && listed("tags-ignore").is_none(),
        (Some(b), _) => b.iter().any(|p| p.starts_with('!') || may_match(p)),
        (None, Some(i)) => !i.iter().any(|p| matches_every(p)),
    }
}

/// The patterns `key:` lists in `lines`, inline (`[a, b]`, `a`) or as items.
fn filter(lines: &[&str], key: &str) -> Option<Vec<String>> {
    let first = indent(lines.first()?);
    let at = lines.iter().position(|l| {
        indent(l) == first
            && l.trim()
                .strip_prefix(key)
                .is_some_and(|r| r.starts_with(':'))
    })?;
    let unquote = |s: &str| s.trim().trim_matches(['"', '\'']).to_string();
    let inline = lines[at].trim()[key.len() + 1..].trim();
    if !inline.is_empty() {
        let inline = inline.trim_start_matches('[').trim_end_matches(']');
        return Some(
            inline
                .split(',')
                .map(unquote)
                .filter(|p| !p.is_empty())
                .collect(),
        );
    }
    Some(
        body(lines, at)
            .iter()
            .filter_map(|l| l.trim().strip_prefix('-'))
            .map(unquote)
            .collect(),
    )
}

/// Whether a branch filter pattern may match some `pma/<slug>`. A slug has no
/// `/`. GitHub's `*` stops at `/`; `**` does not. Over-counts where unsure.
fn may_match(pattern: &str) -> bool {
    const BRANCH: &str = "pma/";
    let literal = pattern
        .split(['*', '?', '[', '+'])
        .next()
        .unwrap_or_default();
    if literal.len() == pattern.len() {
        return pattern.starts_with(BRANCH);
    }
    if literal.len() >= BRANCH.len() {
        return literal.starts_with(BRANCH);
    }
    BRANCH.starts_with(literal) && pattern != "*"
}

/// Whether a `branches-ignore` pattern matches every `pma/<slug>`.
fn matches_every(pattern: &str) -> bool {
    matches!(pattern, "**" | "pma/*" | "pma/**" | "pma/**/*")
}

/// Line ranges of the jobs whose `if:` is false for every round, so their
/// permissions and secrets are out of a round's reach. An `if:` with `||`
/// counts as reachable; a conjunct is false only by the forms `false_for_round`
/// knows.
fn gated(lines: &[&str]) -> Vec<std::ops::Range<usize>> {
    let Some(jobs) = lines.iter().position(|l| *l == "jobs:") else {
        return Vec::new();
    };
    let ids: Vec<usize> = {
        let all = body(lines, jobs);
        let Some(depth) = all.first().map(|l| indent(l)) else {
            return Vec::new();
        };
        (jobs + 1..lines.len())
            .take_while(|&i| lines[i].trim().is_empty() || indent(lines[i]) > 0)
            .filter(|&i| !lines[i].trim().is_empty() && indent(lines[i]) == depth)
            .collect()
    };
    let end = (jobs + 1..lines.len())
        .find(|&i| !lines[i].trim().is_empty() && indent(lines[i]) == 0)
        .unwrap_or(lines.len());
    let mut out = Vec::new();
    for (n, &start) in ids.iter().enumerate() {
        let stop = ids.get(n + 1).copied().unwrap_or(end);
        let job: Vec<&str> = lines[start..stop].to_vec();
        let Some(depth) = body(&job, 0).first().map(|l| indent(l)) else {
            continue;
        };
        let Some(at) = (1..job.len())
            .find(|&i| indent(job[i]) == depth && job[i].trim_start().starts_with("if:"))
        else {
            continue;
        };
        let mut cond = job[at].trim_start()[3..].to_string();
        for l in body(&job, at) {
            cond.push(' ');
            cond.push_str(l.trim());
        }
        if false_for_round(&cond) {
            out.push(start..stop);
        }
    }
    out
}

/// Whether a job's `if:` is false for every event a round starts: a push of a
/// `pma/` branch, its creation, its pull request, or a run after one.
fn false_for_round(cond: &str) -> bool {
    let cond: String = cond
        .trim()
        .trim_start_matches(['>', '|', '-', '+'])
        .replace("${{", "")
        .replace("}}", "")
        .replace('"', "'")
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect::<String>()
        .to_ascii_lowercase();
    // The top-level `&&` terms; a `||` outside parentheses may be true.
    let mut terms = vec![String::new()];
    let (mut depth, mut chars) = (0i32, cond.chars().peekable());
    while let Some(ch) = chars.next() {
        match ch {
            '(' => depth += 1,
            ')' => depth -= 1,
            '&' | '|' if depth == 0 && chars.peek() == Some(&ch) => {
                chars.next();
                if ch == '|' {
                    return false;
                }
                terms.push(String::new());
                continue;
            }
            _ => {}
        }
        if let Some(term) = terms.last_mut() {
            term.push(ch);
        }
    }
    terms.iter().any(|c| {
        // A term in parentheses holds a `||` or another `&&`; not read.
        if c.starts_with('(') {
            return false;
        }
        let name = |s: &str| {
            !s.is_empty()
                && s.chars()
                    .all(|ch| ch.is_ascii_alphanumeric() || ch == '_' || ch == '-')
        };
        let event = c
            .strip_prefix("github.event_name==")
            .or_else(|| c.strip_suffix("==github.event_name"))
            .map(|e| e.trim_matches('\''));
        let input = c
            .strip_prefix("github.event.inputs.")
            .or_else(|| c.strip_prefix("inputs."))
            .map(|i| {
                i.strip_suffix("==true")
                    .or(i.strip_suffix("=='true'"))
                    .unwrap_or(i)
            });
        c.starts_with("startswith(github.ref,'refs/tags")
            || c == "github.ref_type=='tag'"
            || event.is_some_and(|e| name(e) && !REACHED.contains(&e))
            || input.is_some_and(name)
    })
}

/// The first line of a workflow that gives a job a round can run a secret or
/// a token that can write, by its text with quotes dropped. The repository
/// default does not cap a workflow's own `permissions:`.
fn exposure(text: &str) -> Option<&str> {
    let skipped = gated(&bare(text));
    text.lines()
        .enumerate()
        .filter(|(i, _)| !skipped.iter().any(|r| r.contains(i)))
        .map(|(_, l)| l)
        .find(|raw| {
            let l: String = raw
                .split('#')
                .next()
                .unwrap_or_default()
                .chars()
                .filter(|c| !matches!(c, '"' | '\''))
                .collect();
            let l = l.trim();
            // Inside an expression, `secrets` names a secret unless it is
            // `secrets.GITHUB_TOKEN`: `secrets.X`, `secrets[X]`, `toJSON(secrets)`.
            let secret = l.contains("${{")
                && l.match_indices("secrets").any(|(i, m)| {
                    let rest = &l[i + m.len()..];
                    !rest.starts_with(|c: char| c.is_ascii_alphanumeric() || c == '_')
                        && !rest.starts_with(".GITHUB_TOKEN")
                });
            let write = l.contains("write-all")
                || l.match_indices(": write").any(|(i, m)| {
                    l[i + m.len()..]
                        .chars()
                        .next()
                        .is_none_or(|c| matches!(c, ' ' | ',' | '}'))
                });
            let inherit = l.starts_with("secrets:") && l.ends_with("inherit");
            secret || write || inherit
        })
        .map(str::trim)
}

fn slug_of(repo: &Path) -> Result<String> {
    let url = dispatch::git(repo, &["remote", "get-url", "origin"])?;
    Ok(crate::scan::github_slug(url.trim()).ok_or("origin is not on GitHub")?)
}

/// What a round's change does that the loop leaves to a person, and the
/// workflows it edits. It stops on a workflow that gives a round's code a
/// secret or a write token, a `.github/` edit outside `CI_PATHS`, a deleted
/// test, or a skip. An edited workflow does not stop it: checks that pass may
/// then be checks the round changed, so the note goes on the pull request.
/// It reads the tree that would be published, new files included, with a
/// rename read as a deletion.
fn guards(run: &Run) -> (Vec<String>, Vec<String>) {
    let tree = match dispatch::tree(run) {
        Ok(t) => t,
        Err(e) => return (vec![format!("its tree is unreadable: {e}")], Vec::new()),
    };
    // Unquoted paths and plain text: git quotes a non-ASCII path, a colour
    // setting prefixes each `+`, and a diff driver can replace the text.
    let read = |args: &[&str]| {
        let mut all = vec![
            "-c",
            "core.quotePath=false",
            "diff",
            "--no-renames",
            "--no-color",
            "--no-ext-diff",
            "--no-textconv",
        ];
        all.extend(args);
        all.extend([run.base.as_str(), tree.as_str()]);
        dispatch::wt_git(run, &all).map_err(|e| e.to_string())
    };
    let (mut out, mut workflows) = (Vec::new(), Vec::new());
    match read(&["--name-status", "-z"]) {
        Ok(names) => {
            let fields: Vec<&str> = names.split('\0').filter(|f| !f.is_empty()).collect();
            let entries: Vec<(&str, &str)> = fields
                .as_chunks::<2>()
                .0
                .iter()
                .map(|[s, p]| (*s, *p))
                .collect();
            let workflow = |p: &str| {
                crate::class::CI_PATHS
                    .iter()
                    .any(|g| crate::scan::glob_match(g, p))
            };
            let ci: Vec<&str> = entries
                .iter()
                .map(|(_, p)| *p)
                .filter(|p| p.starts_with(".github/") && !workflow(p))
                .collect();
            if !ci.is_empty() {
                out.push(format!("it edits CI: {}", ci.join(" ")));
            }
            for (status, path) in entries.iter().filter(|(_, p)| workflow(p)) {
                workflows.push(path.to_string());
                if *status == "D" {
                    continue;
                }
                let shown = dispatch::wt_git(run, &["show", &format!("{tree}:{path}")]);
                match shown {
                    Ok(text) => {
                        let reached = events(&text).iter().any(|(e, b)| reaches(e, b));
                        if let Some(line) = exposure(&text).filter(|_| reached) {
                            out.push(format!("its {path} gives a round's code `{line}`"));
                        }
                    }
                    Err(e) => out.push(format!("its {path} is unreadable: {e}")),
                }
            }
            let tests: Vec<&str> = entries
                .iter()
                .filter(|(s, p)| *s == "D" && is_test(p))
                .map(|(_, p)| *p)
                .collect();
            if !tests.is_empty() {
                out.push(format!("it deletes tests: {}", tests.join(" ")));
            }
        }
        Err(e) => out.push(format!("its changed files are unknown: {e}")),
    }
    match read(&["-U0"]) {
        Ok(diff) => out.extend(skip(&diff).map(|l| format!("it skips a test: {}", l.trim()))),
        Err(e) => out.push(format!("its diff is unreadable: {e}")),
    }
    (out, workflows)
}

/// Whether `path` names a test file, by the usual conventions.
fn is_test(path: &str) -> bool {
    let path = path.to_ascii_lowercase();
    let mut parts: Vec<&str> = path.split('/').collect();
    let file = parts.pop().unwrap_or_default();
    let stem = file.split('.').next().unwrap_or_default();
    parts
        .iter()
        .any(|d| matches!(*d, "test" | "tests" | "spec" | "__tests__"))
        || stem.starts_with("test_")
        || stem.ends_with("_test")
        || file.contains(".test.")
        || file.contains(".spec.")
}

/// The first added line that skips a test or lets a step fail.
fn skip(diff: &str) -> Option<&str> {
    const MARKS: [&str; 11] = [
        "#[ignore",
        "@pytest.mark.skip",
        "@pytest.mark.xfail",
        "pytest.skip(",
        "unittest.skip",
        "it.skip(",
        "test.skip(",
        "describe.skip(",
        "t.Skip(",
        "@Disabled",
        "continue-on-error",
    ];
    let mut file = "";
    for l in diff.lines() {
        if let Some(p) = l.strip_prefix("+++ ") {
            file = p.strip_prefix("b/").unwrap_or(p);
            continue;
        }
        let Some(added) = l.strip_prefix('+') else {
            continue;
        };
        // `xit(` only as a word: `exit(` is not a skipped test.
        let xit = added.match_indices("xit(").any(|(i, _)| {
            !added[..i]
                .chars()
                .next_back()
                .is_some_and(|c| c.is_alphanumeric() || c == '_')
        });
        let masked = added.contains("|| true") && runs_tests(file);
        if xit || masked || MARKS.iter().any(|m| added.contains(m)) {
            return Some(l);
        }
    }
    None
}

/// Whether `path` names a file that runs the tests, where `|| true` hides a
/// failure. Elsewhere it is an ordinary shell idiom.
fn runs_tests(path: &str) -> bool {
    let file = path.rsplit('/').next().unwrap_or_default();
    matches!(
        file,
        "Makefile"
            | "makefile"
            | "GNUmakefile"
            | "justfile"
            | "Justfile"
            | "package.json"
            | "tox.ini"
            | "noxfile.py"
    ) || file.ends_with(".mk")
        || file.to_ascii_lowercase().contains("test")
}

/// What a round's wait ended on.
#[derive(Debug, PartialEq)]
enum Checked {
    Passed,
    /// Each failed check's workflow and link.
    Failed(Vec<(String, String)>),
    NoChecks,
    TimedOut,
    /// Someone else pushed to the branch: the head named.
    Moved(String),
    /// The run left `pr-open`: a person merged, closed or reviewed it.
    Ended(RunState),
}

enum Poll {
    /// Not decided; whether any check has reported.
    Waiting {
        any: bool,
    },
    Done(Checked),
}

/// Polls until `poll` decides, `limit` passes, or no check reports within
/// `NO_CHECKS`. The first poll is at once; `TRIES` failed polls in a row end
/// it. `elapsed` and `sleep` are the clock, apart so tests need not wait.
fn wait(
    limit: Duration,
    mut poll: impl FnMut() -> Result<Poll>,
    elapsed: impl Fn() -> Duration,
    mut sleep: impl FnMut(),
) -> Result<Checked> {
    let mut failed = 0;
    loop {
        let polled = match poll() {
            Ok(p) => {
                failed = 0;
                p
            }
            Err(e) => {
                failed += 1;
                if failed >= TRIES {
                    return Err(e);
                }
                Poll::Waiting { any: true }
            }
        };
        match polled {
            Poll::Done(c) => return Ok(c),
            Poll::Waiting { any: false } if elapsed() >= NO_CHECKS.min(limit) => {
                return Ok(Checked::NoChecks);
            }
            _ if elapsed() >= limit => return Ok(Checked::TimedOut),
            _ => sleep(),
        }
    }
}

/// What a pull request's head and checks say about the commit pma pushed.
/// A head still at `previous`, the round before's, is GitHub not yet updated.
fn judge(head: &str, pushed: &str, previous: Option<&str>, rollup: &[Value]) -> Poll {
    if previous == Some(head) {
        return Poll::Waiting { any: true };
    }
    if head != pushed {
        return Poll::Done(Checked::Moved(head.into()));
    }
    let c = publish::checks(rollup);
    match (c.total, c.pending.is_empty(), c.failed.is_empty()) {
        (0, ..) => Poll::Waiting { any: false },
        (_, false, _) => Poll::Waiting { any: true },
        (_, true, true) => Poll::Done(Checked::Passed),
        (_, true, false) => Poll::Done(Checked::Failed(publish::failed_checks(rollup))),
    }
}

/// Waits on `run`'s pull request until `deadline`, re-reading the run each time.
fn watch(
    store: &Store,
    run: &Run,
    url: &str,
    (pushed, previous): (&str, Option<&str>),
    deadline: Instant,
) -> Result<Checked> {
    let started = Instant::now();
    wait(
        deadline.saturating_duration_since(started),
        || {
            let now = store.run(run.id)?;
            if now.state != RunState::PrOpen {
                return Ok(Poll::Done(Checked::Ended(now.state)));
            }
            let read =
                crate::sync::gh(&["pr", "view", url, "--json", "headRefOid,statusCheckRollup"])?;
            let pr: Value = serde_json::from_str(&read).map_err(|e| format!("gh pr view: {e}"))?;
            let head = pr["headRefOid"].as_str().unwrap_or_default();
            let rollup = pr["statusCheckRollup"]
                .as_array()
                .cloned()
                .unwrap_or_default();
            Ok(judge(head, pushed, previous, &rollup))
        },
        || started.elapsed(),
        || std::thread::sleep(POLL),
    )
}

/// The Actions run a check links to: `.../actions/runs/<id>/job/<job>`.
fn run_of(url: &str) -> Option<u64> {
    let (_, rest) = url.split_once("/actions/runs/")?;
    rest.split('/').next()?.parse().ok()
}

/// A run's attempt number and whether that attempt has finished.
fn run_attempt(slug: &str, id: u64) -> Result<(u64, bool)> {
    let read = crate::sync::gh(&[
        "run",
        "view",
        &id.to_string(),
        "-R",
        slug,
        "--json",
        "attempt,status",
    ])?;
    let v: Value = serde_json::from_str(&read).map_err(|e| format!("gh run view: {e}"))?;
    Ok((
        v["attempt"].as_u64().unwrap_or_default(),
        v["status"].as_str() == Some("completed"),
    ))
}

/// Re-runs each run's failed jobs once and waits until every new attempt has
/// finished. A new attempt number, not the status, says the re-run started,
/// so an old failure is never read as the new result.
fn rerun(slug: &str, ids: &[u64], deadline: Instant) -> Result<bool> {
    let mut before = Vec::new();
    for id in ids {
        before.push((*id, run_attempt(slug, *id)?.0));
        crate::sync::gh(&["run", "rerun", &id.to_string(), "--failed", "-R", slug])?;
    }
    let started = Instant::now();
    let finished = wait(
        deadline.saturating_duration_since(started),
        || {
            for (id, attempt) in &before {
                let (now, done) = run_attempt(slug, *id)?;
                if now <= *attempt || !done {
                    return Ok(Poll::Waiting { any: true });
                }
            }
            Ok(Poll::Done(Checked::Passed))
        },
        || started.elapsed(),
        || std::thread::sleep(POLL),
    )?;
    Ok(finished == Checked::Passed)
}

/// Takes back the loop's own approval, so a change no person reviewed is not
/// left approved when its publish fails.
fn unapprove(store: &Store, run: &mut Run) -> Result<()> {
    *run = store.run(run.id)?;
    if run.state == RunState::Approved && run.approved_by.as_deref() == Some(BY) {
        run.state = RunState::Ready;
        run.approved_tree = None;
        run.approved_head = None;
        run.approved_by = None;
        store.update_run(run)?;
    }
    Ok(())
}

/// Ends the loop with `why` on the run. `charge` consumes one attempt: the
/// loop ran out of rounds with CI still failing.
fn stop(store: &Store, run: &mut Run, why: String, charge: bool) -> Result<String> {
    *run = store.run(run.id)?;
    run.error = Some(why.clone());
    store.update_run(run)?;
    if charge {
        store.consume_attempt(&run.project, &dispatch::attempt_key(run))?;
    }
    Ok(why)
}

/// Takes a finished fix-CI run round by round until its pull request's checks
/// pass, a gate stops it, or `ci_loop.max` rounds are spent. Each step is
/// reported to `say`. An error is also recorded on the run.
pub fn drive(
    store: &Store,
    home: &Path,
    cfg: &Config,
    run: Run,
    say: &mut dyn FnMut(String),
) -> Result<()> {
    let id = run.id;
    let Err(e) = rounds(store, home, cfg, run, say) else {
        return Ok(());
    };
    let why = format!("CI loop stopped: {e}");
    if let Ok(mut run) = store.run(id) {
        let _ = unapprove(store, &mut run);
        let _ = stop(store, &mut run, why.clone(), false);
    }
    Err(why.into())
}

/// The project's lock is held while a round publishes or works, and released
/// while it waits on CI.
fn rounds(
    store: &Store,
    home: &Path,
    cfg: &Config,
    mut run: Run,
    say: &mut dyn FnMut(String),
) -> Result<()> {
    let max = cfg.ci_loop_max.max(1);
    let limit = Duration::from_secs(cfg.ci_loop_wait.max(1) as u64 * 60);
    let locks = store::home()?;
    let slug = slug_of(&run.repo)?;
    let project = [run.project.clone()];
    let lock = || {
        let started = Instant::now();
        loop {
            match Session::acquire_projects(&locks, &project) {
                Ok(held) => return Ok(held),
                Err(e) if started.elapsed() >= LOCK_WAIT => return Err(e),
                Err(_) => std::thread::sleep(Duration::from_secs(5)),
            }
        }
    };
    for round in 1..=max {
        if run.state != RunState::Ready {
            say(format!(
                "round {round}: run #{} is {}; the loop stopped",
                run.id,
                run.state.name()
            ));
            return Ok(());
        }
        let mut reasons = crate::accept::loop_reasons(&run);
        if run.approval == Some(crate::route::Approval::Propose) {
            reasons.push(format!(
                "its route `{}` is `propose`",
                run.route.as_deref().unwrap_or("-")
            ));
        }
        let (stops, workflows) = guards(&run);
        reasons.extend(stops);
        let tip = format!("{}^{{tree}}", dispatch::pr_tip_ref(&run));
        if round > 1 && dispatch::tree(&run)? == dispatch::wt_git(&run, &["rev-parse", &tip])? {
            reasons.push("the round changed nothing".into());
        }
        if !reasons.is_empty() {
            say(format!(
                "round {round}: waits in `pma review`: {}",
                reasons.join("; ")
            ));
            return Ok(());
        }
        let previous = run.pr_head.clone();
        {
            let _held = lock()?;
            dispatch::approve(store, &mut run, BY)?;
            let mut said = Err(String::new());
            let target = publish::Target::Pr;
            publish::publish(store, home, cfg, vec![run.clone()], target, None, |_, o| {
                said = o.clone();
            })?;
            match said {
                Ok(s) => say(format!("round {round}: {s}")),
                Err(e) => {
                    unapprove(store, &mut run)?;
                    say(stop(
                        store,
                        &mut run,
                        format!("round {round}: not published: {e}"),
                        false,
                    )?);
                    return Ok(());
                }
            }
        }
        run = store.run(run.id)?;
        let (Some(url), Some(pushed)) = (run.outcome.clone(), run.pr_head.clone()) else {
            return Err(format!("run #{} published with no pull request recorded", run.id).into());
        };
        // One deadline for the round: the watch, the re-run and its watch.
        let deadline = Instant::now() + limit;
        let heads = (pushed.as_str(), previous.as_deref());
        let mut checked = watch(store, &run, &url, heads, deadline)?;
        if let Checked::Failed(failed) = &checked {
            let mut ids: Vec<u64> = failed.iter().filter_map(|(_, u)| run_of(u)).collect();
            ids.sort_unstable();
            ids.dedup();
            if !ids.is_empty() {
                say(format!(
                    "round {round}: checks failed; re-running the failed jobs once"
                ));
                checked = match rerun(&slug, &ids, deadline)? {
                    true => watch(store, &run, &url, heads, deadline)?,
                    false => Checked::TimedOut,
                };
            }
        }
        let short = |s: &str| s[..s.len().min(7)].to_string();
        let why = match checked {
            Checked::Passed if !workflows.is_empty() => format!(
                "CI passed on {url} after {round} round(s), with workflows it edited: {}; \
                 read them before `pma merge {}`",
                workflows.join(" "),
                run.id
            ),
            Checked::Passed => {
                say(format!(
                    "CI passed on {url} after {round} round(s); review it, then `pma merge {}`",
                    run.id
                ));
                return Ok(());
            }
            Checked::Ended(state) => {
                say(format!(
                    "run #{} is {}; the loop stopped",
                    run.id,
                    state.name()
                ));
                return Ok(());
            }
            Checked::Failed(failed) => {
                let mut workflows: Vec<String> = failed.iter().map(|(w, _)| w.clone()).collect();
                workflows.sort();
                workflows.dedup();
                if round == max {
                    let why = format!(
                        "CI still failing after {max} round(s): {}: {url}",
                        workflows.join(", ")
                    );
                    say(stop(store, &mut run, why, true)?);
                    return Ok(());
                }
                let runs: Vec<(String, String)> = failed
                    .iter()
                    .filter_map(|(w, u)| {
                        let id = run_of(u)?;
                        Some((
                            w.clone(),
                            format!("https://github.com/{slug}/actions/runs/{id}"),
                        ))
                    })
                    .collect();
                let logs = dispatch::failed_ci_logs(&run.repo, &workflows, &runs)?;
                say(format!(
                    "round {round}: CI still fails: {}; round {} starts",
                    workflows.join(", "),
                    round + 1
                ));
                let _held = lock()?;
                let (outcome, head) = (run.outcome.clone(), run.pr_head.clone());
                dispatch::fix_checks(store, home, cfg, &mut run, &logs)?;
                if run.state != RunState::Ready {
                    // The pull request still holds this round's change; the
                    // run goes back to it, so `pma merge` and settling see it.
                    let why = format!(
                        "round {} ended {}: {}; the pull request keeps round {round}'s change",
                        round + 1,
                        run.state.name(),
                        run.error.clone().unwrap_or_default()
                    );
                    run.state = RunState::PrOpen;
                    (run.outcome, run.pr_head) = (outcome, head);
                    store.update_run(&run)?;
                    say(stop(store, &mut run, why, false)?);
                    return Ok(());
                }
                continue;
            }
            Checked::NoChecks => format!(
                "no check reported on {url} within {} minutes; CI may not run on pull requests",
                NO_CHECKS.min(limit).as_secs() / 60
            ),
            Checked::TimedOut => format!(
                "checks unfinished after {} minutes: {url}",
                cfg.ci_loop_wait
            ),
            Checked::Moved(head) => format!(
                "the pull request's head moved to {}, not pma's {}; the loop stopped",
                short(&head),
                short(&pushed)
            ),
        };
        say(stop(store, &mut run, why, false)?);
        return Ok(());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_workflow_s_events_are_read_from_its_on_key() {
        let events = |t: &str| triggers(t);
        assert_eq!(
            events("name: ci\non:\n  push:\n    branches: [main]\n  pull_request:\njobs:\n  t:\n"),
            ["push", "pull_request"]
        );
        assert_eq!(
            events("on: [push, pull_request]\n"),
            ["push", "pull_request"]
        );
        assert_eq!(events("on: push\n"), ["push"]);
        assert_eq!(
            events("on:\n  - push\n  - workflow_dispatch\n"),
            ["push", "workflow_dispatch"]
        );
        assert_eq!(
            events("on:\n  pull_request_target:\n"),
            ["pull_request_target"]
        );
        assert_eq!(events("on:\n  push:\n  # pull_request:\n"), ["push"]);
        // An `if:` names an event without triggering on it.
        let only_push = "on: push\njobs:\n  t:\n    if: github.event_name == 'pull_request'\n";
        assert_eq!(events(only_push), ["push"]);
        assert!(events("jobs:\n  t:\n").is_empty());
    }

    #[test]
    fn a_workflow_that_exposes_a_secret_or_a_write_token_is_found() {
        let ci = "on: pull_request\njobs:\n  t:\n    steps:\n      - run: make test\n";
        assert_eq!(exposure(ci), None);
        let token = "        env:\n          GH_TOKEN: ${{ secrets.GITHUB_TOKEN }}\n";
        assert_eq!(exposure(&format!("{ci}{token}")), None);
        for (line, found) in [
            ("permissions:\n  contents: write\n", "contents: write"),
            (
                "permissions:\n  contents: \"write\"\n",
                "contents: \"write\"",
            ),
            (
                "permissions: {contents: write}\n",
                "permissions: {contents: write}",
            ),
            ("permissions: write-all\n", "permissions: write-all"),
            (
                "    env:\n      KEY: ${{ secrets.PYPI }}\n",
                "KEY: ${{ secrets.PYPI }}",
            ),
            (
                "    env:\n      KEY: ${{ secrets['PYPI'] }}\n",
                "KEY: ${{ secrets['PYPI'] }}",
            ),
            (
                "    env:\n      ALL: ${{ toJSON(secrets) }}\n",
                "ALL: ${{ toJSON(secrets) }}",
            ),
            ("    secrets: inherit\n", "secrets: inherit"),
        ] {
            assert_eq!(exposure(&format!("{ci}{line}")), Some(found), "{line}");
        }
        assert_eq!(
            exposure("permissions:\n  contents: read # not write\n"),
            None
        );
        assert_eq!(exposure("      - name: check no secrets leak\n"), None);
    }

    /// A round pushes a `pma/<slug>` branch and opens a pull request; a push
    /// filtered to tags or to other branches never starts for it.
    #[test]
    fn a_push_filter_says_whether_a_round_starts_the_workflow() {
        let reached = |t: &str| -> Vec<String> {
            events(t)
                .into_iter()
                .filter(|(e, b)| reaches(e, b))
                .map(|(e, _)| e)
                .collect()
        };
        for (on, starts) in [
            ("on:\n  push:\n    tags: ['v*']\n", false),
            ("on:\n  push:\n    tags:\n      - '[0-9]+.*'\n", false),
            ("on:\n  push:\n    branches: [main, dev]\n", false),
            ("on:\n  push:\n    branches:\n      - main\n", false),
            ("on:\n  push:\n    branches: ['*']\n", false),
            ("on:\n  push:\n    branches: [\"**\"]\n", true),
            ("on:\n  push:\n    branches: [pma/*]\n", true),
            (
                "on:\n  push:\n    branches: [main]\n    tags: [v*]\n",
                false,
            ),
            ("on:\n  push:\n    branches-ignore: [pma/**]\n", false),
            ("on:\n  push:\n    branches-ignore: [gh-pages]\n", true),
            ("on:\n  push:\n    paths: [Cargo.lock]\n", true),
            ("on:\n  push:\n", true),
            ("on: push\n", true),
            ("on:\n  push: {tags: [v*]}\n", true),
            ("on:\n  workflow_dispatch:\n  schedule:\n", false),
        ] {
            assert_eq!(!reached(on).is_empty(), starts, "{on}");
        }
        assert_eq!(
            reached("on:\n  push:\n    tags: [v*]\n  pull_request:\n    branches: [main]\n"),
            ["pull_request"]
        );
        assert_eq!(
            reached("on:\n  pull_request_target:\n"),
            ["pull_request_target"]
        );
    }

    /// A job whose `if:` no round satisfies holds permissions and secrets
    /// out of a round's reach.
    #[test]
    fn a_job_no_round_runs_exposes_nothing() {
        let job = |cond: &str| {
            format!(
                "on: [push, pull_request]\njobs:\n  test:\n    runs-on: x\n  release:\n    \
                 needs: test\n{cond}    permissions:\n      contents: write\n    steps:\n      \
                 - run: x\n"
            )
        };
        for cond in [
            "    if: startsWith(github.ref, 'refs/tags/')\n",
            "    if: github.event_name == 'push' && startsWith(github.ref, 'refs/tags/v')\n",
            "    if: ${{ github.event_name == 'workflow_dispatch' && inputs.publish }}\n",
            "    if: inputs.publish\n",
            "    if: github.event.inputs.release == 'true'\n",
            "    if: >-\n      github.ref_type == 'tag' &&\n      (github.event_name == 'push' || inputs.upload)\n",
        ] {
            assert_eq!(exposure(&job(cond)), None, "{cond}");
        }
        for cond in [
            "",
            "    if: github.event_name == 'push'\n",
            "    if: startsWith(github.ref, 'refs/tags/') || github.event_name == 'pull_request'\n",
            "    if: \"!startsWith(github.ref, 'refs/tags/')\"\n",
            "    if: inputs.tag != ''\n",
            "    if: (startsWith(github.ref, 'refs/tags/') || inputs.x)\n",
        ] {
            assert_eq!(exposure(&job(cond)), Some("contents: write"), "{cond}");
        }
        // The workflow's own permissions reach every job.
        let top = "on: push\npermissions:\n  contents: write\njobs:\n  a:\n    if: inputs.x\n";
        assert_eq!(exposure(top), Some("contents: write"));
    }

    /// pma's own release workflow, which runs on a version tag or by hand.
    #[test]
    fn a_release_workflow_does_not_stop_the_loop() {
        let text = include_str!("../../../.github/workflows/release.yml");
        assert!(events(text).iter().all(|(e, b)| !reaches(e, b)));
    }

    #[test]
    fn tests_and_skips_are_recognised() {
        for p in [
            "tests/test_a.py",
            "src/a_test.go",
            "web/a.test.ts",
            "test/x.c",
            "pkg/__tests__/b.js",
        ] {
            assert!(is_test(p), "{p}");
        }
        for p in ["src/lib.rs", "contest.py", "latest/notes.md"] {
            assert!(!is_test(p), "{p}");
        }
        let diff = "+++ b/t.py\n+x = 1\n+@pytest.mark.skip(reason='flaky')\n-#[ignore]\n";
        assert_eq!(skip(diff), Some("+@pytest.mark.skip(reason='flaky')"));
        assert_eq!(skip("+let n = v.iter().skip(1);\n-#[ignore]\n"), None);
        assert_eq!(skip("+    sys.exit(main())\n+  process.exit(1);\n"), None);
        assert_eq!(
            skip("+  xit('parses', () => {});\n"),
            Some("+  xit('parses', () => {});")
        );
        assert_eq!(skip("+++ b/run.sh\n+rm -f out || true\n"), None);
        assert_eq!(
            skip("+++ b/Makefile\n+\tcargo test || true\n"),
            Some("+\tcargo test || true")
        );
    }

    #[test]
    fn a_check_link_names_its_run() {
        assert_eq!(
            run_of("https://github.com/o/r/actions/runs/42/job/99"),
            Some(42)
        );
        assert_eq!(run_of("https://github.com/o/r/actions/runs/42"), Some(42));
        assert_eq!(run_of("https://ci.example.com/build/7"), None);
    }

    #[test]
    fn checks_on_the_pushed_head_decide_a_round() {
        let check = |c: &str| {
            json!({"name":"test","workflowName":"ci","conclusion":c,
                   "detailsUrl":"https://github.com/o/r/actions/runs/5/job/6"})
        };
        let pending = json!({"name":"lint","status":"IN_PROGRESS","conclusion":""});
        let decided = |p: Poll| match p {
            Poll::Done(c) => Some(c),
            Poll::Waiting { .. } => None,
        };
        assert_eq!(
            decided(judge("a", "a", None, &[check("SUCCESS")])),
            Some(Checked::Passed)
        );
        assert_eq!(
            decided(judge("a", "a", None, &[check("FAILURE")])),
            Some(Checked::Failed(vec![(
                "ci".into(),
                "https://github.com/o/r/actions/runs/5/job/6".into()
            )]))
        );
        assert_eq!(
            decided(judge("a", "a", None, &[check("FAILURE"), pending])),
            None
        );
        assert!(matches!(
            judge("a", "a", None, &[]),
            Poll::Waiting { any: false }
        ));
        assert_eq!(
            decided(judge("b", "a", None, &[check("SUCCESS")])),
            Some(Checked::Moved("b".into()))
        );
        // Just after a force-push GitHub may still name the old head.
        assert_eq!(
            decided(judge("b", "a", Some("b"), &[check("FAILURE")])),
            None
        );
    }

    /// The first poll is at once; with no check by `NO_CHECKS` the wait ends,
    /// and with checks still going it ends at `limit`.
    #[test]
    fn a_wait_ends_on_a_verdict_silence_or_its_limit() {
        use std::cell::Cell;
        let run = |polls: Vec<Poll>, limit: u64| {
            let clock = Cell::new(Duration::ZERO);
            let mut polls = polls.into_iter();
            let mut sleeps = 0;
            let got = wait(
                Duration::from_secs(limit),
                || Ok(polls.next().unwrap_or(Poll::Waiting { any: true })),
                || clock.get(),
                || {
                    sleeps += 1;
                    clock.set(clock.get() + POLL);
                },
            )
            .unwrap();
            (got, sleeps)
        };
        assert_eq!(
            run(vec![Poll::Done(Checked::Passed)], 1800),
            (Checked::Passed, 0)
        );
        let silent = (0..20).map(|_| Poll::Waiting { any: false }).collect();
        assert_eq!(run(silent, 1800), (Checked::NoChecks, 10));
        assert_eq!(run(vec![], 300), (Checked::TimedOut, 5));
    }

    /// A failed poll is retried; `TRIES` in a row end the wait.
    #[test]
    fn a_failed_read_is_retried() {
        let polls = std::cell::Cell::new(0);
        let flaky = |fail: u32| {
            polls.set(0);
            wait(
                Duration::from_secs(1800),
                || {
                    polls.set(polls.get() + 1);
                    match polls.get() <= fail {
                        true => Err("gh: network".into()),
                        false => Ok(Poll::Done(Checked::Passed)),
                    }
                },
                || Duration::ZERO,
                || {},
            )
        };
        assert_eq!(flaky(TRIES - 1).unwrap(), Checked::Passed);
        assert!(flaky(TRIES).is_err());
    }
}
