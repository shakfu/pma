//! What a ready run's recorded gates amount to. The reasons a run needs a
//! human are computed from the run, never stored, so changing a rule re-reads
//! the evidence rather than trusting a verdict recorded under rules nobody
//! can name any more.
//!
//! Nothing here approves or publishes. `pma review` shows the reasons; the
//! approval modes of phase 4 are what consume an empty list.

use crate::class::Class;
use crate::store::{Run, RunState};

/// Files that implement a verify command, by the command that runs them. A
/// worker that edits its own check can turn any tree green, so a change to
/// one of these is read by a human whatever else passed. Test files are not
/// listed: adding a test is the point of a class B task.
fn drivers(command: &str) -> &'static [&'static str] {
    let word = command.split_whitespace().next().unwrap_or_default();
    let word = word.rsplit('/').next().unwrap_or(word);
    match word {
        "make" | "gmake" => &["Makefile", "GNUmakefile", "*.mk"],
        "just" => &["justfile", "Justfile", ".justfile"],
        "npm" | "yarn" | "pnpm" => &["package.json"],
        "nox" => &["noxfile.py"],
        "tox" => &["tox.ini"],
        // `uv run pytest`, `python -m pytest`, `pytest -q`.
        _ if command.contains("pytest") => &["conftest.py", "pytest.ini", "tox.ini", "setup.cfg"],
        _ => &[],
    }
}

/// Why this run needs a human. Empty means every recorded gate is clean; it
/// does not mean the change is correct, only that nothing the tool checks
/// objects to it.
pub fn review_reasons(run: &Run) -> Vec<String> {
    reasons(run, false)
}

/// `review_reasons` for a fix-CI loop round, whose pull request's checks
/// judge the change: verify must pass at the head, and the base result is not
/// needed. docs/dev/ci-loop.md.
pub fn loop_reasons(run: &Run) -> Vec<String> {
    reasons(run, true)
}

fn reasons(run: &Run, ci_judges: bool) -> Vec<String> {
    if run.state != RunState::Ready {
        return vec![format!("run is {}", run.state.name())];
    }
    let mut reasons = Vec::new();
    let Some(class) = run.class else {
        return vec!["dispatched before classes existed".into()];
    };
    // A- is an ordinary run to read; what it may never be is unattended, and
    // a policy document cannot even name that. C and D need a judgment no
    // check supplies.
    if matches!(class, Class::Judgment | Class::Never) {
        reasons.push(format!(
            "class {} needs a judgment no check makes",
            class.name()
        ));
    }
    // Passing gates say the change is sound, not which items it finished.
    if !run.items.is_empty() {
        reasons.push(format!(
            "a bundle of {} items: its approver says which are done",
            run.items.len()
        ));
    }
    if run.commits.unwrap_or(0) > 0 {
        reasons.push("the agent committed; it was told not to".into());
    }

    match &run.changed_paths {
        None => reasons.push(format!(
            "changed paths unknown: {}",
            run.scope_error.as_deref().unwrap_or("not enumerated")
        )),
        Some(paths) if paths.is_empty() => reasons.push("the run changed nothing".into()),
        Some(paths) => {
            let outside = class.violations_for(&run.task_key, &run.scope, paths);
            if !outside.is_empty() {
                reasons.push(format!(
                    "outside class {}: {}",
                    class.name(),
                    outside.join(" ")
                ));
            }
            if let Some(command) = &run.verify {
                let edited: Vec<&str> = paths
                    .iter()
                    .filter(|p| {
                        drivers(command)
                            .iter()
                            .any(|g| crate::scan::glob_match(g, p.as_str()))
                    })
                    .map(String::as_str)
                    .collect();
                if !edited.is_empty() {
                    reasons.push(format!(
                        "`{command}` is implemented by {}",
                        edited.join(" ")
                    ));
                }
            }
        }
    }
    // `agent_budget` admits runs; it does not cap spend. A worker that
    // overshoots is worth reading, not silently accepted.
    if let (Some(cost), Some(budget)) = (run.cost_usd, run.agent_budget)
        && cost > budget + 1e-9
    {
        reasons.push(format!("cost ${cost:.2} over the ${budget:.2} run budget"));
    }
    if !run.denied.is_empty() {
        reasons.push(format!(
            "the agent was denied {} action(s), and may have left work undone: {}",
            run.denied.len(),
            run.denied.join("; ")
        ));
    }
    reasons.extend(report_reasons(run));
    reasons.extend(verify_reason(run, class, ci_judges));
    reasons
}

/// What the agent's own report holds a run for. A report can only add
/// reasons: one that says `done` proves nothing, and none at all is today's
/// run.
fn report_reasons(run: &Run) -> Vec<String> {
    use crate::agent_report::{AgentReport, Status};
    match &run.agent_report {
        None => Vec::new(),
        Some(AgentReport::Unreadable(why)) => {
            vec![format!("the agent's report is unreadable: {why}")]
        }
        Some(AgentReport::Given {
            status,
            remaining,
            questions,
        }) => {
            let left = remaining.join("; ");
            let mut out = Vec::new();
            match (status, remaining.is_empty()) {
                (Status::Done, true) => {}
                (Status::Done, false) => out.push(format!("the agent reports work left: {left}")),
                (s, true) => out.push(format!("the agent reports the task {}", s.name())),
                (s, false) => out.push(format!("the agent reports the task {}: {left}", s.name())),
            }
            if !questions.is_empty() {
                out.push(format!("the agent asks: {}", questions.join("; ")));
            }
            out
        }
    }
}

/// The base and head results read together. Base alone says whether the
/// repository was already broken; head alone says whether it is green now.
/// What each class needs of the pair differs.
fn verify_reason(run: &Run, class: Class, ci_judges: bool) -> Option<String> {
    if run.verify.is_none() {
        return Some("no verify command; set projects.<name>.verify".into());
    }
    let (base, head) = (run.verify_base_ok, run.verify_ok);
    if ci_judges {
        return match head {
            None => Some("verify did not run at the head".into()),
            Some(false) => Some("verify failed at the head".into()),
            Some(true) => None,
        };
    }
    match (base, head) {
        // A base that could not be measured is unknown, not passing.
        (None, _) => Some("the base was not verified".into()),
        (_, None) => Some("verify did not run at the head".into()),
        (_, Some(false)) => Some("verify failed at the head".into()),
        // Mechanical work must leave a green tree green. A base that was
        // failing means the run changed more than its manifests were worth.
        (Some(false), Some(true)) if class == Class::Mechanical => {
            Some("the base was already failing, so a green head proves nothing here".into())
        }
        // Specified work is accepted by a check that fails at the base and
        // passes at the head. Green to green demonstrates nothing.
        (Some(true), Some(true)) if class == Class::Specified => {
            Some("the base already passed, so no check discriminates this change".into())
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A refusal leaves work undone without failing anything, so a person reads
    /// the run.
    #[test]
    fn a_denied_action_is_worth_reading() {
        let mut run = ready(Class::Mechanical, Some(true), Some(true));
        run.denied = vec!["git status".into()];
        let r = review_reasons(&run);
        assert!(
            r[0].contains("denied 1 action") && r[0].contains("git status"),
            "{r:?}"
        );
    }

    /// The agent's own report holds a run that every check passed; a report
    /// of `done` with nothing left adds nothing.
    #[test]
    fn an_agent_report_of_unfinished_work_is_worth_reading() {
        use crate::agent_report::{AgentReport, Status};
        let given = |status, remaining: &[&str], questions: &[&str]| AgentReport::Given {
            status,
            remaining: remaining.iter().map(|s| s.to_string()).collect(),
            questions: questions.iter().map(|s| s.to_string()).collect(),
        };
        let mut run = ready(Class::Mechanical, Some(true), Some(true));
        assert!(review_reasons(&run).is_empty(), "the control is clean");
        for (report, want) in [
            (given(Status::Done, &[], &[]), vec![]),
            (
                given(Status::Done, &["Max templates"], &[]),
                vec!["the agent reports work left: Max templates"],
            ),
            (
                given(Status::Partial, &[], &[]),
                vec!["the agent reports the task partial"],
            ),
            (
                given(Status::Blocked, &["a", "b"], &["Which API?"]),
                vec![
                    "the agent reports the task blocked: a; b",
                    "the agent asks: Which API?",
                ],
            ),
            (
                AgentReport::Unreadable("not JSON".into()),
                vec!["the agent's report is unreadable: not JSON"],
            ),
        ] {
            run.agent_report = Some(report);
            assert_eq!(review_reasons(&run), want);
        }
    }

    fn ready(class: Class, base: Option<bool>, head: Option<bool>) -> Run {
        Run {
            state: RunState::Ready,
            class: Some(class),
            scope: class.scope(),
            verify: Some("make test".into()),
            verify_base_ok: base,
            verify_ok: head,
            commits: Some(0),
            changed_paths: Some(vec!["Cargo.lock".into()]),
            ..Run::blank()
        }
    }

    /// In a CI loop the pull request's checks judge the change, so a green
    /// base or an unmeasured one is no reason to stop; a red or unrun head is.
    #[test]
    fn a_loop_round_needs_only_a_green_head() {
        let green = ready(Class::Specified, Some(true), Some(true));
        assert!(
            !review_reasons(&green).is_empty(),
            "green to green proves nothing"
        );
        assert!(
            loop_reasons(&green).is_empty(),
            "{:?}",
            loop_reasons(&green)
        );
        assert!(loop_reasons(&ready(Class::Specified, None, Some(true))).is_empty());
        for (head, why) in [(Some(false), "failed at the head"), (None, "did not run")] {
            let r = loop_reasons(&ready(Class::Specified, Some(true), head));
            assert!(r.len() == 1 && r[0].contains(why), "{r:?}");
        }
        let mut committed = green.clone();
        committed.commits = Some(1);
        assert!(loop_reasons(&committed)[0].contains("committed"));
    }

    #[test]
    fn mechanical_work_must_leave_a_green_tree_green() {
        assert!(review_reasons(&ready(Class::Mechanical, Some(true), Some(true))).is_empty());
        for (base, head, why) in [
            (Some(false), Some(true), "already failing"),
            (Some(true), Some(false), "failed at the head"),
            (None, Some(true), "not verified"),
            (Some(true), None, "did not run"),
        ] {
            let r = review_reasons(&ready(Class::Mechanical, base, head));
            assert!(
                r.iter().any(|s| s.contains(why)),
                "{base:?} {head:?}: {r:?}"
            );
        }
    }

    /// Passing the suite at both ends shows no regression. It does not show
    /// that a bug was fixed.
    #[test]
    fn specified_work_needs_a_check_that_discriminates() {
        let mut run = ready(Class::Specified, Some(false), Some(true));
        run.changed_paths = Some(vec!["src/parser.rs".into()]);
        assert!(review_reasons(&run).is_empty());

        run.verify_base_ok = Some(true);
        let r = review_reasons(&run);
        assert_eq!(r.len(), 1, "{r:?}");
        assert!(r[0].contains("no check discriminates"), "{r:?}");
    }

    #[test]
    fn a_run_that_edits_its_own_check_is_read_by_a_human() {
        let mut run = ready(Class::Specified, Some(false), Some(true));
        run.changed_paths = Some(vec!["src/parser.rs".into(), "Makefile".into()]);
        let r = review_reasons(&run);
        assert!(
            r.iter()
                .any(|s| s.contains("`make test` is implemented by Makefile")),
            "{r:?}"
        );

        // A test added under the suite is the point of the task, not a flag.
        run.changed_paths = Some(vec!["tests/parser.rs".into()]);
        assert!(review_reasons(&run).is_empty());
    }

    #[test]
    fn drivers_follow_the_command() {
        assert_eq!(drivers("make test"), ["Makefile", "GNUmakefile", "*.mk"]);
        assert_eq!(
            drivers("/usr/bin/make -C sub test"),
            ["Makefile", "GNUmakefile", "*.mk"]
        );
        assert_eq!(drivers("uv run pytest -q")[0], "conftest.py");
        assert!(drivers("cargo test").is_empty(), "no file implements it");
    }

    #[test]
    fn scope_commits_and_missing_evidence_each_block() {
        let mut run = ready(Class::Mechanical, Some(true), Some(true));
        run.changed_paths = Some(vec!["Cargo.lock".into(), ".github/workflows/ci.yml".into()]);
        assert!(review_reasons(&run)[0].contains("outside class A"));

        let mut run = ready(Class::Mechanical, Some(true), Some(true));
        run.commits = Some(1);
        assert!(review_reasons(&run)[0].contains("agent committed"));

        let mut run = ready(Class::Mechanical, Some(true), Some(true));
        run.changed_paths = None;
        run.scope_error = Some("git diff failed".into());
        assert!(review_reasons(&run)[0].contains("git diff failed"));

        let mut run = ready(Class::Mechanical, Some(true), Some(true));
        run.changed_paths = Some(Vec::new());
        assert!(review_reasons(&run)[0].contains("changed nothing"));
    }

    /// The budget admits runs; it is not a spend cap, and a worker that
    /// exceeded it says so rather than passing quietly.
    #[test]
    fn a_run_over_its_budget_is_read() {
        let mut run = ready(Class::Mechanical, Some(true), Some(true));
        run.agent_budget = Some(0.05);
        run.cost_usd = Some(0.09);
        let r = review_reasons(&run);
        assert_eq!(r, ["cost $0.09 over the $0.05 run budget"], "{r:?}");

        run.cost_usd = Some(0.05);
        assert!(review_reasons(&run).is_empty(), "at the budget, not over");
        // A worker that reports no cost cannot be over it.
        run.cost_usd = None;
        assert!(review_reasons(&run).is_empty());
    }

    #[test]
    fn a_run_that_is_not_ready_says_so() {
        let mut run = ready(Class::Mechanical, Some(true), Some(true));
        run.state = RunState::Failed;
        assert_eq!(review_reasons(&run), ["run is failed"]);
    }

    #[test]
    fn judgment_classes_are_never_clean() {
        for class in [Class::Judgment, Class::Never] {
            let run = ready(class, Some(true), Some(true));
            let r = review_reasons(&run);
            assert!(r[0].contains("needs a judgment"), "{class:?}: {r:?}");
        }
    }

    /// A workflow edit is read like any other run. It is refused only for
    /// unattended publication, which `route::Policy` will not parse.
    #[test]
    fn a_privileged_run_can_still_be_clean_to_read() {
        let mut run = ready(Class::Privileged, Some(true), Some(true));
        run.changed_paths = Some(vec![".github/workflows/ci.yml".into()]);
        let r = review_reasons(&run);
        assert!(r.is_empty(), "{r:?}");
    }
}
