//! `pma next`: what should happen next, and who does it. One ordered list for
//! agents, in the order `pma dispatch --auto` takes it, and one for you: runs
//! waiting on a decision, then tasks no agent may take that are critical or
//! urgent.
//!
//! Nothing here ranks anew. The order is the matrix's, and what an agent may
//! take is what dispatch decides, so this view and `--auto` cannot disagree.

use crate::rank::Placed;
use crate::report;
use crate::store::{Run, RunState};
use crate::todo::Priority;

/// Where an eligible task stands with dispatch, as `--auto` sees it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Taken {
    /// Nothing holds it: `--auto` would take it.
    Free,
    /// A run that is not final holds it. It shows as that run.
    Held,
    /// Its attempts were used without an accepted result.
    Exhausted(i64),
    /// No scan finds its project, so nothing can be dispatched against it.
    Absent,
}

/// One row of either list: its cells, the command that acts on it, and what
/// it is about, for a front end that acts on it directly.
#[derive(Debug, Clone, PartialEq)]
pub struct Row {
    pub cells: Vec<String>,
    pub command: Option<String>,
    pub subject: Subject,
    /// The GitHub issue the task or run tracks, for a front end to link.
    pub issue: Option<i64>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Subject {
    /// A task, by its dispatch target; `retry` once its attempts are used.
    Task {
        project: String,
        target: String,
        retry: bool,
    },
    /// A task no agent may take.
    Manual { project: String },
    /// A run, with the state this row showed and its project.
    Run {
        id: i64,
        fixing: bool,
        /// It edited the project's clone: no pull request.
        clone: bool,
        /// The agent changed nothing.
        empty: bool,
        state: String,
        project: String,
    },
}

#[derive(Debug, Default)]
pub struct Next {
    /// Tasks an agent may take, in dispatch order.
    pub agents: Vec<Row>,
    /// Runs waiting on you: to review, to publish, or a pull request to merge.
    pub runs: Vec<Row>,
    /// Tasks no agent may take, or may take no more, that are critical or
    /// urgent.
    pub tasks: Vec<Row>,
}

/// The two lists. `placed` is in matrix order; `taken` says what dispatch
/// would do with an eligible task.
pub fn build(
    placed: &[Placed],
    runs: &[Run],
    today: i64,
    taken: impl Fn(&Placed) -> Taken,
) -> Next {
    let mut next = Next::default();
    for p in placed {
        let t = &p.task;
        let at = match t.line {
            Some(line) => format!("{}:{line}", t.project),
            None => format!("{}:{}", t.project, t.key.as_deref().unwrap_or("")),
        };
        let cells = |why: &str| {
            let mut cells = vec![
                at.clone(),
                format!("T{}", t.tier),
                t.priority.name().to_string(),
                report::when(p, today),
            ];
            if !why.is_empty() {
                cells.push(why.to_string());
            }
            cells.push(report::truncate(&t.text, 80));
            cells
        };
        let needs_you = t.priority == Priority::Critical || p.urgency.is_some();
        match (t.eligible && t.key.is_some(), taken(p)) {
            (_, Taken::Absent | Taken::Held) => {}
            (true, Taken::Free) => next.agents.push(Row {
                cells: cells(""),
                command: Some(format!("pma dispatch {at}")),
                subject: Subject::Task {
                    project: t.project.clone(),
                    target: at.clone(),
                    retry: false,
                },
                issue: t.gh,
            }),
            (true, Taken::Exhausted(n)) if needs_you => next.tasks.push(Row {
                cells: cells(&format!("{n} attempts used")),
                command: Some(format!("pma dispatch {at} --retry")),
                subject: Subject::Task {
                    project: t.project.clone(),
                    target: at.clone(),
                    retry: true,
                },
                issue: t.gh,
            }),
            (false, _) if needs_you && t.line.is_some() => next.tasks.push(Row {
                cells: cells("not for agents"),
                command: None,
                subject: Subject::Manual {
                    project: t.project.clone(),
                },
                issue: t.gh,
            }),
            _ => {}
        }
    }

    // A run you decide blocks its task, so the ones that cost least to settle
    // come first: read and decide, then publish, then merge.
    let mut waiting: Vec<&Run> = runs
        .iter()
        .filter(|r| {
            matches!(
                r.state,
                RunState::Ready
                    | RunState::Failed
                    | RunState::Approved
                    | RunState::Staged
                    | RunState::Committed
                    | RunState::PrOpen
            )
        })
        .collect();
    let order = |r: &Run| match r.state {
        RunState::Ready | RunState::Failed => 0,
        RunState::Approved | RunState::Staged | RunState::Committed => 1,
        _ => 2,
    };
    waiting.sort_by_key(|r| (order(r), r.id));
    for r in waiting {
        let (what, command) = match r.state {
            // Nothing to approve or publish; its summary says why.
            RunState::Ready | RunState::Approved if r.changed_nothing() => (
                "no changes: close".to_string(),
                format!("pma close {}", r.id),
            ),
            RunState::Approved if r.fixing_pr().is_some() => {
                ("to publish".to_string(), format!("pma pr {}", r.id))
            }
            // A publish that failed says so where the next one is offered.
            RunState::Approved => (
                match &r.error {
                    Some(e) => format!("publish failed: {}", report::truncate(e, 60)),
                    None => "to publish".to_string(),
                },
                format!("pma pr {} | pma push {}", r.id, r.id),
            ),
            RunState::Staged => ("to commit".to_string(), format!("pma commit {}", r.id)),
            RunState::Committed => (
                match &r.error {
                    Some(e) => format!("push failed: {}", report::truncate(e, 60)),
                    None => "to push".to_string(),
                },
                format!("pma push {}", r.id),
            ),
            RunState::PrOpen => (
                "to merge".to_string(),
                r.outcome
                    .clone()
                    .unwrap_or_else(|| "its pull request".into()),
            ),
            _ => ("to review".to_string(), format!("pma review {}", r.id)),
        };
        next.runs.push(Row {
            cells: vec![
                format!("#{}", r.id),
                r.state.name().to_string(),
                what,
                r.project.clone(),
                report::truncate(&r.text, 80),
            ],
            command: Some(command),
            issue: r.gh,
            subject: Subject::Run {
                id: r.id,
                fixing: r.fixing_pr().is_some(),
                clone: r.workspace == crate::config::Workspace::Clone,
                empty: r.changed_nothing(),
                state: r.state.name().into(),
                project: r.project.clone(),
            },
        });
    }
    next
}

/// Adds to `next.runs` each project's last landed run whose commit CI judged
/// worse than the run meant, while that project's CI is still failing. It
/// leaves the list once CI passes or another run lands there.
pub fn flag_landed(next: &mut Next, runs: &[Run], failing: &[String]) {
    for project in failing {
        let Some(r) = runs
            .iter()
            .filter(|r| &r.project == project && r.landed_at.is_some())
            .max_by_key(|r| (r.landed_at, r.id))
        else {
            continue;
        };
        let Some(v) = r.ci_verdict.filter(|v| v.bad()) else {
            continue;
        };
        next.runs.push(Row {
            cells: vec![
                format!("#{}", r.id),
                r.state.name().to_string(),
                match v {
                    crate::ci_verdict::Verdict::StillFailing => "CI still failing".into(),
                    _ => v.text().to_string(),
                },
                r.project.clone(),
                report::truncate(&r.text, 80),
            ],
            command: Some(format!("pma review {}", r.id)),
            issue: r.gh,
            subject: Subject::Run {
                id: r.id,
                fixing: false,
                clone: false,
                empty: false,
                state: r.state.name().into(),
                project: r.project.clone(),
            },
        });
    }
}

/// Marks each project's fix-CI task in `pending`: CI on a newer commit has not
/// finished, and may clear it. The task text stays as dispatch reads it.
pub fn flag_pending(next: &mut Next, pending: &[String]) {
    for row in next.agents.iter_mut().chain(next.tasks.iter_mut()) {
        let Subject::Task {
            project, target, ..
        } = &row.subject
        else {
            continue;
        };
        if pending.contains(project)
            && *target == format!("{project}:ci")
            && let Some(text) = row.cells.last_mut()
        {
            text.push_str(" (CI pending)");
        }
    }
}

/// The two lists as text. `limit` caps the rows of each, and the count says
/// what was left out.
pub fn render(next: &Next, limit: Option<usize>) -> String {
    let section = |rows: &[Row], indent: &str| -> String {
        let shown = limit.map_or(rows.len(), |l| l.min(rows.len()));
        let cells: Vec<Vec<String>> = rows[..shown].iter().map(|r| r.cells.clone()).collect();
        let mut out = report::table(&cells, indent);
        if shown < rows.len() {
            out.push_str(&format!("{indent}and {} more\n", rows.len() - shown));
        }
        out
    };
    let mut out = String::new();
    out.push_str(&format!("For agents: {}\n", next.agents.len()));
    match next.agents.is_empty() {
        true => out.push_str("  nothing an agent may take; tag an item #agent\n"),
        false => {
            out.push_str(&section(&next.agents, "  "));
            out.push_str("  `pma dispatch --auto` takes them in this order\n");
        }
    }
    out.push_str(&format!(
        "\nFor you: {}\n",
        next.runs.len() + next.tasks.len()
    ));
    if next.runs.is_empty() && next.tasks.is_empty() {
        out.push_str("  nothing waits on you\n");
    }
    if !next.runs.is_empty() {
        out.push_str(&format!("  runs: {}\n", next.runs.len()));
        let rows: Vec<Row> = next
            .runs
            .iter()
            .map(|r| Row {
                cells: r.cells.iter().cloned().chain(r.command.clone()).collect(),
                command: None,
                subject: r.subject.clone(),
                issue: r.issue,
            })
            .collect();
        out.push_str(&section(&rows, "    "));
    }
    if !next.tasks.is_empty() {
        out.push_str(&format!("  tasks: {}\n", next.tasks.len()));
        out.push_str(&section(&next.tasks, "    "));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rank::{Quadrant, Task, Urgency};

    fn placed(project: &str, line: Option<i64>, priority: Priority, eligible: bool) -> Placed {
        Placed {
            task: Task {
                project: project.into(),
                tier: 1,
                priority,
                text: format!("text of {project}"),
                line,
                key: Some(match line {
                    Some(_) => format!("text of {project}"),
                    None => "ci".into(),
                }),
                group: None,
                due: None,
                tagged_urgent: false,
                signal_urgent: line.is_none(),
                eligible,
                manual: false,
                gh: None,
                age_days: 3,
            },
            importance: 0.5,
            urgency: line.is_none().then_some(Urgency::Signal),
            quadrant: Quadrant::Q2,
        }
    }

    fn run(id: i64, state: RunState) -> Run {
        Run {
            id,
            state,
            project: "p".into(),
            text: format!("run {id}"),
            outcome: (state == RunState::PrOpen).then(|| "https://x/pull/1".into()),
            ..Run::default()
        }
    }

    #[test]
    fn agents_take_the_free_eligible_tasks_in_matrix_order() {
        let tasks = [
            placed("ci", None, Priority::High, true),
            placed("free", Some(5), Priority::Medium, true),
            placed("held", Some(6), Priority::Medium, true),
            placed("gone", Some(7), Priority::Critical, true),
            placed("spent", Some(8), Priority::Critical, true),
            placed("tired", Some(9), Priority::Low, true),
            placed("mine", Some(10), Priority::Critical, false),
            placed("later", Some(11), Priority::Low, false),
        ];
        let next = build(&tasks, &[], 100, |p| match p.task.project.as_str() {
            "held" => Taken::Held,
            "gone" => Taken::Absent,
            "spent" | "tired" => Taken::Exhausted(2),
            _ => Taken::Free,
        });
        let at: Vec<&str> = next.agents.iter().map(|r| r.cells[0].as_str()).collect();
        assert_eq!(at, ["ci:ci", "free:5"]);
        assert_eq!(
            next.agents[1].command.as_deref(),
            Some("pma dispatch free:5")
        );

        // A spent task needs you only when it is critical or urgent, as any
        // other does; one no agent may take says so.
        let yours: Vec<(&str, &str)> = next
            .tasks
            .iter()
            .map(|r| (r.cells[0].as_str(), r.cells[4].as_str()))
            .collect();
        assert_eq!(
            yours,
            [
                ("spent:8", "2 attempts used"),
                ("mine:10", "not for agents")
            ]
        );
        assert_eq!(
            next.tasks[0].command.as_deref(),
            Some("pma dispatch spent:8 --retry")
        );
    }

    /// Only the fix-CI task of a project in `pending` is marked, and only its
    /// shown text: dispatch keeps reading the task's own.
    #[test]
    fn a_fix_ci_task_with_ci_going_is_marked_pending() {
        let placed = [
            placed("a", None, Priority::High, true),
            placed("b", None, Priority::High, true),
            placed("a", Some(4), Priority::High, true),
        ];
        let mut next = build(&placed, &[], 0, |_| Taken::Free);
        flag_pending(&mut next, &["a".into()]);
        let texts: Vec<&str> = next
            .agents
            .iter()
            .map(|r| r.cells.last().unwrap().as_str())
            .collect();
        assert_eq!(texts, ["text of a (CI pending)", "text of b", "text of a"]);
        assert_eq!(placed[0].task.text, "text of a");
    }

    /// Only a project's last landed run, only with a bad verdict, and only
    /// while that project's CI fails.
    #[test]
    fn a_landed_run_ci_judged_badly_waits_while_ci_fails() {
        use crate::ci_verdict::Verdict;
        let landed = |id, project: &str, at, verdict| {
            let mut r = run(id, RunState::Pushed);
            r.project = project.into();
            r.landed_at = Some(at);
            r.ci_verdict = verdict;
            r
        };
        let runs = [
            landed(1, "a", 10, Some(Verdict::StillFailing)),
            landed(2, "b", 10, Some(Verdict::Regressed)),
            landed(3, "b", 20, Some(Verdict::Clean)),
            landed(4, "c", 10, Some(Verdict::StillFailing)),
            landed(5, "d", 10, None),
        ];
        let mut next = Next::default();
        flag_landed(&mut next, &runs, &["a".into(), "b".into(), "d".into()]);
        let rows: Vec<&[String]> = next.runs.iter().map(|r| &r.cells[..3]).collect();
        assert_eq!(rows, [["#1", "pushed", "CI still failing"]]);
    }

    #[test]
    fn runs_waiting_on_you_come_review_first() {
        let runs = [
            run(1, RunState::PrOpen),
            run(2, RunState::Approved),
            run(3, RunState::Ready),
            run(4, RunState::Running),
            run(5, RunState::Merged),
            run(6, RunState::Failed),
            run(7, RunState::Committed),
            run(8, RunState::Staged),
            run(9, RunState::Pushed),
        ];
        let next = build(&[], &runs, 100, |_| Taken::Free);
        let got: Vec<(&str, &str)> = next
            .runs
            .iter()
            .map(|r| (r.cells[0].as_str(), r.command.as_deref().unwrap_or("")))
            .collect();
        assert_eq!(
            got,
            [
                ("#3", "pma review 3"),
                ("#6", "pma review 6"),
                ("#2", "pma pr 2 | pma push 2"),
                ("#7", "pma push 7"),
                ("#8", "pma commit 8"),
                ("#1", "https://x/pull/1"),
            ]
        );
    }

    /// A run whose agent changed nothing has nothing to approve or publish, so
    /// its row says to close it; a run whose publish failed says so where the
    /// next one is offered.
    #[test]
    fn a_run_that_changed_nothing_is_closed_not_published() {
        let mut empty = run(1, RunState::Approved);
        empty.diffstat = Some("no changes".into());
        let mut failed = run(2, RunState::Approved);
        failed.error = Some("push: rejected".into());
        let next = build(&[], &[empty, failed], 100, |_| Taken::Free);
        let got: Vec<(&str, &str)> = next
            .runs
            .iter()
            .map(|r| (r.cells[2].as_str(), r.command.as_deref().unwrap_or("")))
            .collect();
        assert_eq!(
            got,
            [
                ("no changes: close", "pma close 1"),
                ("publish failed: push: rejected", "pma pr 2 | pma push 2"),
            ]
        );
        assert!(matches!(
            next.runs[0].subject,
            Subject::Run { empty: true, .. }
        ));
        assert!(matches!(
            next.runs[1].subject,
            Subject::Run { empty: false, .. }
        ));
    }

    #[test]
    fn a_limit_counts_what_it_leaves_out() {
        let tasks: Vec<Placed> = (1..=4)
            .map(|n| placed(&format!("p{n}"), Some(n), Priority::Low, true))
            .collect();
        let next = build(&tasks, &[run(3, RunState::Ready)], 100, |_| Taken::Free);
        let out = render(&next, Some(2));
        assert!(out.starts_with("For agents: 4\n  p1:1"), "{out}");
        assert!(out.contains("  and 2 more\n"), "{out}");
        assert!(
            out.contains(
                "For you: 1\n  runs: 1\n    #3  ready  to review  p  run 3  pma review 3\n"
            ),
            "{out}"
        );
        let empty = render(&Next::default(), None);
        assert!(
            empty.contains("nothing an agent may take") && empty.contains("nothing waits on you")
        );
    }
}
