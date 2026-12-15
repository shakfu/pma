//! What a front end may read and do: `Query` returns a `View` of plain data,
//! and `Action` returns an `Outcome`. The CLI, the TUI and the web each render
//! these, so a front end that matches every variant cannot fall behind
//! another. Design: `docs/dev/frontends.md`.
//!
//! An action that runs agents or waits on the network is queued as a job
//! running the same CLI command, so no front end blocks on it.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use crate::config::{Config, Integration, Workspace};
use crate::keys::Act;
use crate::store::{
    Attempt, Campaign, Job, Note, Preset, RouteRevision, Run, RunState, Session, Store,
    WorkflowInstance, WorkflowRevision,
};
use crate::{dates, dispatch, jobs, next, publish, rank, report_runs, screen, store, todo};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

/// Projects named outright and those carrying any of `tags`; empty is all.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Selection {
    pub projects: Vec<String>,
    pub tags: Vec<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Query {
    Next {
        of: Selection,
        all: bool,
    },
    Matrix {
        of: Selection,
        quadrant: Option<rank::Quadrant>,
        all: bool,
    },
    /// `all` ranks untiered projects as tier 5.
    Status {
        of: Selection,
        explain: bool,
        all: bool,
    },
    Stale {
        of: Selection,
        count: Option<usize>,
    },
    Report {
        by: report_runs::By,
    },
    /// The report, with the latest scans and what the last one changed in
    /// `of`'s projects: what happened, for the history tab.
    History {
        by: report_runs::By,
        of: Selection,
    },
    /// Runs that are not final: what waits on a reviewer.
    Runs,
    /// What waits on you, what is under way, and what agents can take.
    Inbox {
        of: Selection,
    },
    /// Jobs, running agents, workflow instances and finished runs, those
    /// in `finished` alone when it is set.
    Activity {
        finished: Option<RunState>,
    },
    /// Workflow revisions and campaigns.
    Library,
    /// One run, with its diff. Showing it records the tree shown, which an
    /// approval then requires.
    Run {
        id: i64,
    },
    /// Jobs and running agents, as `pma watch` reads them.
    Agents,
    Jobs,
    JobLog {
        id: i64,
    },
    /// One workflow instance: its steps, runs, cost and findings.
    Instance {
        id: i64,
    },
    /// `pma help <words>`: a command's own help, as the CLI prints it in
    /// `project`'s directory, under what `%` names.
    Help {
        words: Vec<String>,
        project: Option<String>,
        selected: Option<String>,
    },
    Notes,
    Workflows,
    Campaigns,
    Campaign {
        name: String,
    },
    /// One project: its state, its open tasks and its runs.
    Project {
        name: String,
    },
    /// One task in full: a TODO.md item by line, or a signal by key.
    Task {
        project: String,
        line: Option<i64>,
        key: Option<String>,
    },
    /// Settings, roots, agents, presets and route revisions, with workflow
    /// revisions and campaigns.
    Settings,
    /// One recorded scan and what it changed.
    Scan {
        id: i64,
    },
    /// One route revision's policy document.
    RouteDoc {
        revision: i64,
    },
}

impl Query {
    /// The task a dispatch target names: `name:12` is the item on line 12,
    /// `name:ci` the signal.
    pub fn task(project: &str, target: &str) -> Query {
        let rest = target
            .strip_prefix(project)
            .and_then(|r| r.strip_prefix(':'))
            .unwrap_or(target);
        match rest.parse::<i64>() {
            Ok(line) => Query::Task {
                project: project.to_string(),
                line: Some(line),
                key: None,
            },
            Err(_) => Query::Task {
                project: project.to_string(),
                line: None,
                key: Some(rest.to_string()),
            },
        }
    }
}

pub enum View {
    Next {
        header: String,
        lists: next::Next,
        limit: Option<usize>,
        /// Each project's GitHub page, for issue links.
        repos: BTreeMap<String, String>,
    },
    Matrix {
        header: String,
        placed: Vec<rank::Placed>,
        limit: Option<usize>,
        quadrant: Option<rank::Quadrant>,
        today: i64,
        repos: BTreeMap<String, String>,
        /// Whether any project ranks above tier 5. Tier 5 makes no task
        /// important, so without one every task lands in Q3 or Q4.
        tiered: bool,
    },
    Status {
        header: String,
        portfolio: Box<Portfolio>,
        explain: bool,
        /// Each project's tags, for a column a filter can match.
        tags: BTreeMap<String, Vec<String>>,
        /// The latest scans, newest first.
        scans: Vec<crate::history::Scan>,
        /// What the latest scan changed, in the selected projects.
        changes: Vec<crate::history::ProjectChange>,
        /// When each failing project's CI began failing.
        since: std::collections::HashMap<String, crate::history::Since>,
    },
    Stale {
        header: String,
        placed: Vec<rank::Placed>,
        limit: usize,
    },
    Report {
        runs: Vec<Run>,
        attempts: Vec<Attempt>,
        by: report_runs::By,
        /// `speed_line`.
        speed: Option<String>,
        /// The latest scans and the last one's changes; empty for
        /// `Query::Report`.
        scans: Vec<crate::history::Scan>,
        changes: Vec<crate::history::ProjectChange>,
        repos: BTreeMap<String, String>,
    },
    Runs(Vec<Run>),
    Inbox {
        header: String,
        lists: next::Next,
        state: PathBuf,
        jobs: Vec<Job>,
        runs: Vec<Run>,
        now: i64,
        repos: BTreeMap<String, String>,
        notes: Vec<Note>,
    },
    Activity {
        state: PathBuf,
        jobs: Vec<Job>,
        instances: Vec<WorkflowInstance>,
        runs: Vec<Run>,
        finished: Option<RunState>,
        now: i64,
    },
    Library {
        revisions: Vec<WorkflowRevision>,
        campaigns: Vec<Campaign>,
    },
    Run {
        run: Box<Run>,
        attempts: Vec<Attempt>,
        /// `None` when the project keeps no `CHANGELOG.md`; empty when the
        /// agent drafted no entry.
        changelog: Option<String>,
        diff: String,
        /// Set when the tree moved while it was read, so no approval may
        /// rest on what was shown.
        moved: bool,
        /// The project's GitHub page, for the issue link.
        repo: Option<String>,
    },
    Agents {
        state: PathBuf,
        jobs: Vec<Job>,
        runs: Vec<Run>,
        now: i64,
    },
    Jobs(Vec<Job>),
    /// `None` until the job writes output.
    JobLog {
        id: i64,
        text: Option<String>,
        /// Stopped at a plan, which an approval runs.
        awaiting: bool,
        /// Why it is still queued, as `Job::waits` says it.
        waits: Option<String>,
        /// What unblocks it: its plan's approval, or what it waits for.
        step: Option<screen::Step>,
    },
    Instance(Box<InstanceView>),
    Help {
        command: String,
        text: String,
    },
    Notes(Vec<Note>),
    Workflows {
        revisions: Vec<WorkflowRevision>,
        instances: Vec<WorkflowInstance>,
    },
    Campaigns(Vec<Campaign>),
    Campaign {
        campaign: Campaign,
        runs: Vec<Run>,
    },
    Project {
        name: String,
        path: PathBuf,
        /// When a scan last read it; what the view shows is that old.
        scanned_at: Option<i64>,
        tags: Vec<String>,
        /// The verify command set for it; `None` detects one at dispatch.
        verify: Option<String>,
        /// Its states and status cells, as `pma status` shows them; `None`
        /// for a project no scan has found lately.
        status: Option<crate::report::StatusLine>,
        /// Its open tasks, in matrix order.
        placed: Vec<rank::Placed>,
        today: i64,
        /// Every run it has had, newest first.
        runs: Vec<Run>,
        /// Its jobs, newest first, among the newest 50.
        jobs: Vec<Job>,
        /// The state directory, where agent logs are read from.
        state: PathBuf,
        /// What `pma lint` and `pma prune` would say of its TODO.md; `None`
        /// when it has none.
        todo: Option<Vec<TodoNote>>,
        /// Its GitHub page, for issue links.
        repo: Option<String>,
    },
    Settings {
        /// Each setting: key, value, and `set`, `default` or `unknown`.
        settings: Vec<(String, String, &'static str)>,
        roots: Vec<PathBuf>,
        agents: Vec<crate::worker::Worker>,
        default_agent: String,
        presets: Vec<Preset>,
        default_preset: Option<String>,
        routes: Vec<RouteRevision>,
        revisions: Vec<WorkflowRevision>,
        campaigns: Vec<Campaign>,
    },
    Scan {
        scan: crate::history::Scan,
        changes: Vec<crate::history::ProjectChange>,
    },
    RouteDoc {
        revision: RouteRevision,
    },
    Task {
        placed: rank::Placed,
        today: i64,
        /// The TODO.md item, with its indented description; `None` for a
        /// signal, or when the file no longer holds the line.
        item: Option<todo::Item>,
        /// What a signal says: the failing workflows, the outdated packages.
        signal: Vec<String>,
        /// The GitHub repository, for an issue link.
        repo: Option<String>,
        /// Runs on it that are not final.
        held_by: Vec<Run>,
    },
}

/// One line of a project's TODO.md that lint or prune would name.
#[derive(Debug, Clone, PartialEq)]
pub struct TodoNote {
    pub line: i64,
    /// `error`, `warning`, `done`, `done section` or `kept`.
    pub kind: &'static str,
    pub text: String,
}

/// What lint and prune say of a TODO.md: its diagnostics, then what prune
/// would remove or keep. A file with errors gets its diagnostics alone.
pub fn todo_notes(text: &str) -> Vec<TodoNote> {
    let mut parsed = todo::parse(text);
    parsed.diagnostics.sort_by_key(|d| d.line);
    let mut out: Vec<TodoNote> = parsed
        .diagnostics
        .iter()
        .map(|d| TodoNote {
            line: d.line as i64,
            kind: match d.severity {
                todo::Severity::Error => "error",
                todo::Severity::Warning => "warning",
            },
            text: d.message.clone(),
        })
        .collect();
    if parsed.has_errors() {
        return out;
    }
    let pruned = todo::prune(text);
    for done in &pruned.done_sections {
        out.push(TodoNote {
            line: done.first as i64,
            kind: "done section",
            text: format!("`## Done`, lines {}-{}", done.first, done.last),
        });
    }
    for item in &pruned.items {
        out.push(TodoNote {
            line: item.line as i64,
            kind: "done",
            text: item.text.clone(),
        });
    }
    for (item, open) in &pruned.held {
        out.push(TodoNote {
            line: item.line as i64,
            kind: "kept",
            text: format!("{}: line {open} under it is open", item.text),
        });
    }
    out
}

/// The worker a queued action names, as `-a`, `-m` and `-p` do.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct WorkerChoice {
    pub agent: Option<String>,
    pub model: Option<String>,
    pub preset: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Action {
    /// Approves one run, read or not; the reviewer has read it. `seen` is
    /// the state a front end showed it in: the run must still be in it.
    ApproveRun {
        id: i64,
        seen: Option<String>,
        /// A bundle's items, numbered from 1, to leave open.
        drop: Vec<usize>,
    },
    /// Approves several runs at once, each of which must be clean.
    /// `RejectRun` with `leave_files`, over several; one that cannot close
    /// does not stop the rest.
    CloseRuns {
        ids: Vec<i64>,
    },
    ApproveRuns {
        ids: Vec<i64>,
    },
    RejectRun {
        id: i64,
        keep_git_changes: bool,
        /// `pma close`: the clone's files stay as they are, and the run is left
        /// out of the accepted share.
        leave_files: bool,
        infra: bool,
        seen: Option<String>,
    },
    /// Brings the run's herdr pane to the front.
    FocusPane {
        id: i64,
    },
    /// Opens an interactive agent on the run's directory.
    TakeOver {
        id: i64,
    },
    AddReviewTime {
        id: i64,
        minutes: u32,
    },
    /// Reads each open pull request's state from GitHub.
    SettlePrs,
    /// Starts a job runner for jobs queued while none was alive.
    StartRunner,
    /// Merges a run's open pull request.
    MergePr {
        id: i64,
    },
    /// Has an agent resolve the conflicts of a run's open pull request.
    FixConflicts {
        id: i64,
    },
    StopJob {
        id: i64,
    },
    ApproveJob {
        id: i64,
    },
    StopWorkflow {
        instance: i64,
    },
    AddNote {
        text: String,
    },
    EditNote {
        id: i64,
        text: String,
    },
    RemoveNote {
        id: i64,
    },

    // Queued as jobs.
    Scan {
        of: Selection,
        offline: bool,
        deps: bool,
    },
    Dispatch {
        targets: Vec<String>,
        tags: Vec<String>,
        auto: bool,
        count: Option<usize>,
        retry: bool,
        worker: WorkerChoice,
        /// A prompt of the developer's own over the one project named, in
        /// place of a task.
        prompt: Option<String>,
        /// Approves and pushes each run whose gates are clean.
        push: bool,
        /// A person drives the agent in a herdr pane.
        interactive: bool,
    },
    /// Starts or resumes an instance; with `approve`, runs that plan.
    WorkflowRun {
        name: String,
        projects: Vec<String>,
        tag: Option<String>,
        instance: Option<i64>,
        set: Vec<String>,
        approve: Option<String>,
        unattended: bool,
        local: bool,
        cap: Vec<String>,
        worker: WorkerChoice,
    },
    ReworkRun {
        id: i64,
        feedback: String,
    },
    /// Rejects a failed run and dispatches its task again with the same
    /// agent and model.
    RetryRun {
        id: i64,
    },
    /// `pma run <name> <project>`: a named job over one project, or over
    /// every project carrying a tag.
    Run {
        name: String,
        projects: Vec<String>,
        tags: Vec<String>,
        review: bool,
        worktree: bool,
        push: bool,
        worker: WorkerChoice,
    },
    Publish {
        ids: Vec<i64>,
        all_approved: bool,
        /// A ready bundle's items to leave open, once its approver has said;
        /// `None` when no one was asked.
        drop: Option<Vec<usize>>,
        target: publish::Target,
        /// Replaces the task text as the commit's subject.
        subject: Option<String>,
    },
    RunCampaign {
        name: String,
        count: Option<usize>,
    },
    Sync {
        of: Selection,
        apply: bool,
    },
    Verify {
        of: Selection,
    },

    // Configuring, in place. Each is a `pma` command the CLI also has.
    /// `pma config <key> <value>`, including `projects.<name>.*` keys.
    SetConfig {
        key: String,
        value: String,
    },
    ResetConfig {
        key: String,
    },
    AddRoot {
        path: String,
    },
    RemoveRoot {
        path: String,
    },
    /// `pma agent set <name> <field> <value>`.
    SetAgentField {
        name: String,
        field: String,
        value: String,
    },
    RemoveAgent {
        name: String,
    },
    SetPreset {
        name: String,
        agent: String,
        model: Option<String>,
        args: Vec<String>,
    },
    RemovePreset {
        name: String,
    },
    ActivateRoute {
        revision: i64,
    },
    /// Stores the policy document at `path` as a draft revision.
    ProposeRoute {
        path: String,
    },
    AddCampaign {
        name: String,
        text: String,
        projects: Vec<String>,
        class: Option<String>,
    },
    RemoveCampaign {
        name: String,
    },
    /// Deletes the record of a project whose checkout is gone.
    ForgetProject {
        name: String,
    },
    /// One or several projects, as marks give them.
    SetTier {
        projects: Vec<String>,
        tier: Option<u8>,
    },
    Tag {
        projects: Vec<String>,
        tag: String,
        add: bool,
    },
    /// Removes finished items and `Done` sections from the project's
    /// TODO.md, as `pma prune -y` does.
    Prune {
        project: String,
    },
    /// Queued: `pma deps refresh <path>` over the project's clone.
    RefreshDeps {
        project: String,
    },
    /// Queued: `pma shell <project>`, a shell in a herdr pane. Without herdr
    /// a front end with a terminal runs [`shell`] itself.
    Shell {
        project: String,
    },
    /// Rewrites the mechanical errors in the project's TODO.md, as
    /// `pma lint --fix -y` does.
    FixTodo {
        project: String,
    },
    /// Queued: `pma <args>`, typed on a `:` line. With `project`, it runs in
    /// the project's directory, which is its context.
    Cli {
        args: Vec<String>,
        project: Option<String>,
    },
}

/// What an action did. `said` goes to standard output, `warnings` to
/// standard error.
#[derive(Debug, Default, PartialEq)]
pub struct Outcome {
    pub said: Vec<String>,
    pub warnings: Vec<String>,
}

impl Outcome {
    fn said(line: impl Into<String>) -> Outcome {
        Outcome {
            said: vec![line.into()],
            warnings: Vec::new(),
        }
    }
}

/// Scans the status view lists.
pub const SCANS_SHOWN: usize = 10;

/// What a workflow instance did (gh:12): read from its runs, units and
/// moves, in the order of its revision's graph.
#[derive(Debug, Clone, PartialEq)]
pub struct InstanceView {
    pub instance: crate::store::WorkflowInstance,
    /// The revision's worst case for this pass: per unit of input times the
    /// units it was given. `None` for a revision without one.
    pub worst: Option<(i64, f64)>,
    /// Node names in graph order; nodes the revision no longer parses for
    /// follow in the order their units or runs appear.
    pub steps: Vec<String>,
    /// Units each step wrote.
    pub written: Vec<(String, usize)>,
    pub runs: Vec<Run>,
    /// Units that left by the workflow's output.
    pub findings: Vec<crate::store::WorkflowUnit>,
    pub now: i64,
}

fn instance_view(store: &Store, id: i64) -> Result<InstanceView> {
    let instance = store
        .workflow_instance(id)?
        .ok_or_else(|| format!("no workflow instance {id}"))?;
    let units = store.workflow_units(id)?;
    let runs: Vec<Run> = store
        .runs()?
        .into_iter()
        .filter(|r| r.workflow_instance == Some(id))
        .collect();
    let revision = store
        .workflow_revisions()?
        .into_iter()
        .find(|r| r.revision == instance.revision);
    let inputs = units.iter().filter(|u| u.node == "@input").count() as i64;
    let worst = revision.as_ref().and_then(|r| {
        Some((
            r.worst_case_runs? * inputs.max(1),
            r.worst_case_cost? * inputs.max(1) as f64,
        ))
    });
    let flat = revision.as_ref().and_then(|r| {
        crate::workflow::Document::parse(&r.document)
            .ok()?
            .flatten(&instance.workflow)
            .ok()
    });
    let mut steps = flat
        .as_ref()
        .map(crate::workflow::topological)
        .unwrap_or_default();
    let seen = units
        .iter()
        .map(|u| u.node.clone())
        .chain(runs.iter().filter_map(|r| r.node.clone()));
    for node in seen {
        if node != "@input" && !steps.contains(&node) {
            steps.push(node);
        }
    }
    let written = steps
        .iter()
        .map(|n| (n.clone(), units.iter().filter(|u| &u.node == n).count()))
        .collect();
    let findings = match &flat {
        None => Vec::new(),
        Some(w) => {
            let out: Vec<usize> = w
                .edges
                .iter()
                .enumerate()
                .filter(|(_, e)| e.to == crate::workflow::To::Output)
                .map(|(i, _)| i)
                .collect();
            let left: std::collections::HashSet<String> = store
                .workflow_moves(id)?
                .into_iter()
                .filter(|(_, edge, taken)| *taken && out.contains(edge))
                .map(|(unit, _, _)| unit)
                .collect();
            units.into_iter().filter(|u| left.contains(&u.id)).collect()
        }
    };
    Ok(InstanceView {
        instance,
        worst,
        steps,
        written,
        runs,
        findings,
        now: crate::dates::now(),
    })
}

/// The states the activity tab filters finished runs to, in the order a
/// key cycles them; `None` is every one. A `done` run is a workflow step
/// that changed no files.
pub const FINISHED: [Option<RunState>; 7] = [
    None,
    Some(RunState::Rejected),
    Some(RunState::Pushed),
    Some(RunState::Merged),
    Some(RunState::Closed),
    Some(RunState::Applied),
    Some(RunState::Done),
];

/// Finished runs the activity tab lists, newest first.
pub const FINISHED_SHOWN: usize = 100;

/// What the last scan recorded, for tiered projects.
pub struct Portfolio {
    pub cfg: Config,
    pub today: i64,
    pub projects: Vec<(rank::Project, store::ProjectRow)>,
    pub tasks: Vec<rank::Task>,
    /// Projects with no tier of their own.
    pub untiered: usize,
    /// The tier the untiered projects are ranked at, from `default_tier` or
    /// `--all`; `None` leaves them out of `projects`.
    pub ranked_as: Option<u8>,
    pub scanned_ago: i64,
}

impl Portfolio {
    pub fn header(&self) -> String {
        let ago = crate::report::ago(self.scanned_ago);
        let n = self.projects.len();
        match (self.untiered, self.ranked_as) {
            (0, _) => format!("last scan {ago}; {n} projects"),
            (u, Some(t)) => {
                format!("last scan {ago}; {n} projects, {u} untiered ranked as tier {t}")
            }
            (u, None) => format!(
                "last scan {ago}; {n} tiered projects, {u} untiered \
                 (pma project tier <1-5> <project>..., or pma config default_tier <1-5>)"
            ),
        }
    }
}

pub fn config(store: &Store) -> Result<Config> {
    let rows = store.config_rows()?;
    Ok(Config::with_overrides(
        rows.iter().map(|(k, v)| (k.as_str(), v.as_str())),
    )?)
}

pub fn whoami() -> String {
    std::env::var("USER")
        .or_else(|_| std::env::var("LOGNAME"))
        .unwrap_or_else(|_| "unknown".into())
}

/// The projects named outright together with every project carrying one of
/// `tags`. Empty means all of them, so a `--tag` that matches nothing is an
/// error rather than a silent selection of the whole portfolio.
pub fn select(store: &Store, names: &[String], tags: &[String]) -> Result<Vec<String>> {
    if tags.is_empty() {
        return Ok(names.to_vec());
    }
    let mut out = names.to_vec();
    for project in store.projects_tagged(tags)? {
        if !out.contains(&project) {
            out.push(project);
        }
    }
    if out.is_empty() {
        return Err(format!("no project carries `{}`", tags.join("` or `")).into());
    }
    Ok(out)
}

pub fn portfolio(store: &Store, of: &Selection, all: bool) -> Result<Portfolio> {
    let cfg = config(store)?;
    let now = dates::now();
    let today = dates::day(now);
    let last = store
        .last_scan()?
        .ok_or("nothing scanned yet; run `pma scan`")?;

    let names = select(store, &of.projects, &of.tags)?;
    let rows = store.projects()?;
    for n in &names {
        if !rows.iter().any(|r| &r.name == n) {
            return Err(format!("unknown project `{n}`").into());
        }
    }
    // A project no scan can find has nothing to dispatch against, so it does
    // not compete for attention. `pma project` still lists it.
    let rows: Vec<_> = rows
        .into_iter()
        .filter(|r| names.is_empty() || names.contains(&r.name))
        .filter(|r| r.absent_since.is_none())
        .collect();
    let ranked_as = cfg.tier_or_default(None).or(all.then_some(5));
    let untiered = rows.iter().filter(|r| r.tier.is_none()).count();
    let task_rows = store.tasks()?;

    let mut projects = Vec::new();
    let mut tasks = Vec::new();
    for row in rows {
        let Some(tier) = row.tier.or(ranked_as) else {
            continue;
        };
        let own: Vec<&store::TaskRow> =
            task_rows.iter().filter(|t| t.project == row.name).collect();
        let project = rank::Project {
            name: row.name.clone(),
            tier,
            open: own.iter().map(|t| t.priority).collect(),
            idle_days: row.last_activity.map(|t| (today - dates::day(t)).max(0)),
            ci: row.ci.clone(),
            dirty: row.dirty,
            leftover: row.leftover,
            ahead: row.ahead,
            behind: row.behind,
            deps: row.deps.map(|moves| {
                let days = |t: i64| (today - dates::day(t)).max(0);
                rank::Deps {
                    moves,
                    measured: row.deps_at.map_or(0, days),
                    lock: row.lock_at.map(days),
                    held_back: row.held_back,
                }
            }),
        };
        tasks.extend(own.iter().map(|t| rank::Task {
            project: row.name.clone(),
            tier,
            priority: t.priority,
            text: t.text.clone(),
            line: Some(t.line),
            key: Some(t.key.clone()),
            group: t.group.clone(),
            due: t.due.as_deref().and_then(dates::parse),
            tagged_urgent: t.tags.iter().any(|g| g == "urgent"),
            signal_urgent: false,
            eligible: t.tags.iter().any(|g| g == "agent") && !t.tags.iter().any(|g| g == "manual"),
            manual: t.tags.iter().any(|g| g == "manual"),
            gh: t.gh,
            age_days:
                (today - dates::day(t.added_at.unwrap_or(t.first_seen).min(t.first_seen))).max(0),
        }));
        let mut signals = rank::signal_tasks(&cfg, &project);
        // Ranked at a default tier, a project's signals are shown, but an
        // agent takes them only when named: no one chose it for `--auto`.
        if row.tier.is_none() {
            signals.iter_mut().for_each(|s| s.eligible = false);
        }
        tasks.extend(signals);
        projects.push((project, row));
    }
    Ok(Portfolio {
        cfg,
        today,
        projects,
        tasks,
        untiered,
        ranked_as,
        // A changed file refreshes one project; this says how old the rest is.
        scanned_ago: now - store.last_full_scan()?.unwrap_or(last),
    })
}

/// Whether a run that is not final holds this task, by key or by its text.
pub fn has_run(runs: &[Run], project: &str, key: &str, text: &str) -> bool {
    runs.iter().any(|r| {
        !r.state.is_final()
            && r.project == project
            && (r.task_key == key
                || todo::normal_text(&r.text) == todo::normal_text(text)
                || r.items
                    .iter()
                    .any(|i| i.key == key || todo::normal_text(&i.text) == todo::normal_text(text)))
    })
}

pub fn next_lists(store: &Store, p: &Portfolio) -> Result<next::Next> {
    let active = store.runs()?;
    let projects = store.projects()?;
    let absent: Vec<String> = projects
        .iter()
        .filter(|r| r.absent_since.is_some())
        .map(|r| r.name.clone())
        .collect();
    let failing: Vec<String> = projects
        .iter()
        .filter(|r| matches!(r.ci, crate::scan::Ci::Failing(_)))
        .map(|r| r.name.clone())
        .collect();
    let pending: Vec<String> = projects
        .iter()
        .filter(|r| match &r.ci {
            crate::scan::Ci::Failing(w) => w.iter().any(|w| r.ci_pending.contains(w)),
            _ => false,
        })
        .map(|r| r.name.clone())
        .collect();
    let placed = rank::place(&p.cfg, p.tasks.clone(), p.today);
    let mut spent = std::collections::HashMap::new();
    for x in placed.iter().filter(|x| x.task.eligible) {
        let revision = dispatch::revision(&x.task.text);
        let n = store.consumed_attempts(&x.task.project, &revision)?;
        spent.insert((x.task.project.clone(), revision), n);
    }
    // What `--auto` checks before it takes a task, in the order it checks.
    let taken = |x: &rank::Placed| {
        let t = &x.task;
        if absent.contains(&t.project) {
            return next::Taken::Absent;
        }
        if let Some(key) = &t.key
            && has_run(&active, &t.project, key, &t.text)
        {
            return next::Taken::Held;
        }
        let used = spent
            .get(&(t.project.clone(), dispatch::revision(&t.text)))
            .copied()
            .unwrap_or(0);
        match used >= dispatch::ATTEMPT_LIMIT {
            true => next::Taken::Exhausted(used),
            false => next::Taken::Free,
        }
    };
    let mut lists = next::build(&placed, &active, p.today, taken);
    next::flag_landed(&mut lists, &active, &failing);
    next::flag_pending(&mut lists, &pending);
    Ok(lists)
}

/// A run's drafted changelog entries: `None` when its project keeps no
/// `CHANGELOG.md` and the agent drafted none, empty when it should have.
pub fn changelog(home: &Path, run: &Run) -> Option<String> {
    match std::fs::read_to_string(dispatch::changelog_draft(home, run.id)) {
        Ok(text) => Some(text),
        Err(_) => dispatch::wants_changelog(run).then(String::new),
    }
}

/// Whether a job or an agent run is under way, so a front end refreshes
/// often rather than now and then.
pub fn busy(store: &Store) -> Result<bool> {
    Ok(store
        .jobs(50)?
        .iter()
        .any(|j| matches!(j.state.as_str(), "queued" | "running"))
        || store.runs()?.iter().any(|r| r.state == RunState::Running))
}

/// A `Transition`'s state for a running agent waiting on a person. herdr's word,
/// and no `RunState`: the run is still running.
const BLOCKED: &str = "blocked";

/// A run or job that reached a state worth telling the user about.
#[derive(Debug, Clone, PartialEq)]
pub struct Transition {
    /// `run` or `job`.
    pub kind: &'static str,
    pub id: i64,
    /// Empty for a job.
    pub project: String,
    pub text: String,
    pub state: String,
}

impl Transition {
    /// One line to tell: `#4 spore: ready for review: fix CI`.
    pub fn line(&self) -> String {
        match self.kind {
            "run" => format!(
                "#{} {}: {}: {}",
                self.id,
                self.project,
                // A staged or committed run waits on one more step.
                match self.state.as_str() {
                    "ready" => "ready for review",
                    "staged" => "staged in its clone, commit next",
                    "committed" => "committed in its clone, push next",
                    BLOCKED => "needs you",
                    s => s,
                },
                self.text
            ),
            _ => format!("job {} {}: {}", self.id, self.state, self.text),
        }
    }

    /// The row it is about, for a front end to open.
    pub fn pick(&self) -> screen::Pick {
        match self.kind {
            "run" => screen::Pick::Run {
                id: self.id,
                clean: false,
                fixing: false,
                clone: false,
                empty: false,
                // A blocked run is still running, which is what its acts go by.
                state: match self.state.as_str() {
                    BLOCKED => "running".into(),
                    s => s.into(),
                },
                project: self.project.clone(),
            },
            _ => screen::Pick::Job {
                id: self.id,
                awaiting: self.state == "awaiting-approval",
            },
        }
    }
}

/// What a front end watches between loads: the store's data version, and
/// the state of every run and job, so a change can be named rather than
/// found by reloading everything on a timer.
#[derive(Debug)]
pub struct Watch {
    version: i64,
    runs: BTreeMap<i64, String>,
    jobs: BTreeMap<i64, String>,
    /// The runs herdr says are waiting on a person; `None` before the first look.
    blocked: Option<BTreeSet<i64>>,
    /// Whether a job or a run is under way, as `busy` says.
    pub busy: bool,
}

impl Watch {
    pub fn new(store: &Store) -> Result<Watch> {
        let mut w = Watch {
            version: store.data_version()?,
            runs: BTreeMap::new(),
            jobs: BTreeMap::new(),
            blocked: None,
            busy: false,
        };
        w.take(store)?;
        Ok(w)
    }

    /// `None` when nothing was committed since the last look; otherwise the
    /// transitions worth a notice, which may be none.
    pub fn poll(&mut self, store: &Store) -> Result<Option<Vec<Transition>>> {
        let version = store.data_version()?;
        if version == self.version {
            return Ok(None);
        }
        self.version = version;
        Ok(Some(self.take(store)?))
    }

    fn take(&mut self, store: &Store) -> Result<Vec<Transition>> {
        let mut out = Vec::new();
        let runs = store.runs()?;
        let jobs = store.jobs(50)?;
        self.busy = jobs
            .iter()
            .any(|j| matches!(j.state.as_str(), "queued" | "running"))
            || runs.iter().any(|r| r.state == RunState::Running);
        let mut seen = BTreeMap::new();
        for r in &runs {
            let state = r.state.name().to_string();
            let moved = self.runs.get(&r.id) != Some(&state);
            // Reaching review, or leaving it, is the news; starting is not.
            let told = matches!(
                r.state,
                RunState::Ready
                    | RunState::Failed
                    | RunState::Staged
                    | RunState::Committed
                    | RunState::Pushed
                    | RunState::Merged
                    | RunState::Applied
                    | RunState::PrOpen
            );
            if moved && told && !self.runs.is_empty() {
                out.push(Transition {
                    kind: "run",
                    id: r.id,
                    project: r.project.clone(),
                    text: r.text.clone(),
                    state: state.clone(),
                });
            }
            seen.insert(r.id, state);
        }
        self.runs = seen;
        let blocked: BTreeSet<i64> = runs
            .iter()
            .filter(|r| r.state == RunState::Running && r.agent_state.as_deref() == Some(BLOCKED))
            .map(|r| r.id)
            .collect();
        if let Some(before) = &self.blocked {
            for r in runs
                .iter()
                .filter(|r| blocked.contains(&r.id) && !before.contains(&r.id))
            {
                out.push(Transition {
                    kind: "run",
                    id: r.id,
                    project: r.project.clone(),
                    text: r.text.clone(),
                    state: BLOCKED.into(),
                });
            }
        }
        self.blocked = Some(blocked);
        let mut seen = BTreeMap::new();
        for j in &jobs {
            let moved = self.jobs.get(&j.id) != Some(&j.state);
            let told = matches!(
                j.state.as_str(),
                "done" | "failed" | "awaiting-approval" | "stopped"
            );
            if moved && told && !self.jobs.is_empty() {
                let mut text = format!("pma {}", j.args.join(" "));
                if j.state == "failed"
                    && let Some(why) = jobs::reason(j.id)
                {
                    text = format!("{text}: {why}");
                }
                out.push(Transition {
                    kind: "job",
                    id: j.id,
                    project: String::new(),
                    text,
                    state: j.state.clone(),
                });
            }
            seen.insert(j.id, j.state.clone());
        }
        self.jobs = seen;
        Ok(out)
    }
}

/// A list a front end offers before an act, and the flags it may add. The
/// choice and the flags on become the one input line `screen::action` reads,
/// so a typed line and a chosen one build the same action.
#[derive(Debug, Clone, PartialEq)]
pub struct Choices {
    pub options: Vec<crate::catalog::Choice>,
    pub flags: Vec<Flag>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Flag {
    /// The key that toggles it in a list.
    pub key: &'static str,
    /// What it adds to the input line.
    pub arg: &'static str,
    pub label: &'static str,
}

impl Choices {
    /// The input line for `name` with the flags whose `on` entry is set.
    pub fn line(&self, name: &str, on: &[bool]) -> String {
        let mut line = name.to_string();
        for (f, on) in self.flags.iter().zip(on) {
            if *on {
                line.push(' ');
                line.push_str(f.arg);
            }
        }
        line
    }
}

/// Whether a prompt for `act` starts from what the store holds, so a front
/// end asks `initial_input` rather than `screen::initial_input`.
pub fn drafts(act: Act) -> bool {
    act == Act::Commit
}

/// Text a prompt for `act` on `pick` starts with: a commit's subject starts
/// as its run's task text.
pub fn initial_input(store: &Store, act: Act, pick: &screen::Pick) -> Result<String> {
    Ok(match (act, pick) {
        (Act::Commit, screen::Pick::Run { id, .. }) => store.run(*id)?.text,
        _ => screen::initial_input(act, pick),
    })
}

/// What a front end lists for an act that asks `Ask::Check`: each row, and
/// whether it starts checked. A bundle's items, for its approval: the ones
/// an earlier approval dropped start unchecked.
pub fn checklist(store: &Store, act: Act, pick: &screen::Pick) -> Result<Vec<(String, bool)>> {
    match (act, pick) {
        (Act::Push, screen::Pick::Run { state, .. }) if state != "ready" => Ok(Vec::new()),
        (Act::ApproveRun | Act::Push, screen::Pick::Run { id, .. }) => Ok(store
            .run(*id)?
            .items
            .into_iter()
            .map(|i| (i.text, !i.dropped))
            .collect()),
        _ => Ok(Vec::new()),
    }
}

/// Each present project's tags, by name.
pub fn project_tags(store: &Store) -> Result<BTreeMap<String, Vec<String>>> {
    let mut tags: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for (project, tag) in store.project_tags()? {
        tags.entry(project).or_default().push(tag);
    }
    Ok(tags)
}

/// What forgetting `name` would delete. Refused while its checkout is on
/// disk under a root, or while a run of it is open and may own a worktree.
/// A checkout deleted since the last full scan counts as gone.
pub fn forgettable(store: &Store, name: &str) -> Result<store::Footprint> {
    let row = store
        .project(name)?
        .ok_or_else(|| format!("unknown project `{name}`"))?;
    if row.absent_since.is_none() && row.path.exists() {
        return Err(format!(
            "{name} is still under a root at {}; `pma root rm` its root or delete the \
             checkout, run `pma scan`, then forget it",
            row.path.display()
        )
        .into());
    }
    let f = store.project_footprint(name)?;
    if !f.open_runs.is_empty() {
        let ids: Vec<String> = f.open_runs.iter().map(|id| format!("#{id}")).collect();
        return Err(format!(
            "{name} has runs still open: {}. Each may own a worktree; \
             settle them with `pma review` first",
            ids.join(" ")
        )
        .into());
    }
    Ok(f)
}

/// Every present project, for a front end's `Jump`: its name, and its tags
/// and tier to match and to tell them apart.
pub fn project_choices(store: &Store) -> Result<Choices> {
    let tags = project_tags(store)?;
    let options = store
        .projects()?
        .into_iter()
        .filter(|r| r.absent_since.is_none())
        .map(|r| {
            let mut about: Vec<String> = tags.get(&r.name).cloned().unwrap_or_default();
            if let Some(t) = r.tier {
                about.push(format!("T{t}"));
            }
            crate::catalog::Choice {
                name: r.name,
                reads: "project".into(),
                about: about.join(" "),
            }
        })
        .collect();
    Ok(Choices {
        options,
        flags: Vec::new(),
    })
}

/// Every tag in use with how many projects carry it, for a front end's
/// scope. The front end adds the choice of no scope itself.
pub fn tag_choices(store: &Store) -> Result<Choices> {
    let mut counts: BTreeMap<String, usize> = BTreeMap::new();
    for (_, tag) in store.project_tags()? {
        *counts.entry(tag).or_default() += 1;
    }
    let options = counts
        .into_iter()
        .map(|(tag, n)| crate::catalog::Choice {
            name: tag,
            reads: "tag".into(),
            about: format!("{n} project{}", if n == 1 { "" } else { "s" }),
        })
        .collect();
    Ok(Choices {
        options,
        flags: Vec::new(),
    })
}

/// What a front end lists for an act that asks `Ask::Choose`.
pub fn choices(store: &Store, act: Act) -> Result<Choices> {
    match act {
        Act::Run => Ok(Choices {
            options: crate::catalog::choices(store)?.0,
            flags: vec![
                Flag {
                    key: "p",
                    arg: "--push",
                    label: "push when clean",
                },
                Flag {
                    key: "w",
                    arg: "--worktree",
                    label: "edit in a worktree",
                },
            ],
        }),
        Act::Prune => {
            let choice = |name: &str, about: &str| crate::catalog::Choice {
                name: name.into(),
                reads: "project".into(),
                about: about.into(),
            };
            Ok(Choices {
                options: vec![
                    choice("prune", "Remove finished items and `## Done` sections"),
                    choice(
                        "fix",
                        "Rewrite mechanical errors: the title, section headings, plain bullets, odd checkboxes",
                    ),
                ],
                flags: Vec::new(),
            })
        }
        Act::ScanProject => {
            let choice = |name: &str, about: &str| crate::catalog::Choice {
                name: name.into(),
                reads: "project".into(),
                about: about.into(),
            };
            Ok(Choices {
                options: vec![
                    choice("scan", "Read its TODO.md, git state and CI again"),
                    choice("deps", "Scan, and measure its dependency locks too"),
                    choice("offline", "Scan without GitHub: TODO.md and git only"),
                    choice(
                        "refresh-deps",
                        "Move each lock within its constraints, in the clone (`pma deps refresh`)",
                    ),
                ],
                flags: Vec::new(),
            })
        }
        other => Err(format!("{other:?} offers no list").into()),
    }
}

/// Marks runs whose session died `failed`, when no session holds the lock.
pub fn settle_interrupted(store: &Store) -> Result<()> {
    let home = store::home()?;
    let mut live: Vec<String> = store
        .runs()?
        .into_iter()
        .filter(|r| matches!(r.state, RunState::Queued | RunState::Running))
        .map(|r| r.project)
        .collect();
    live.sort();
    live.dedup();
    for project in live {
        if let Some(s) = Session::try_projects(&home, std::slice::from_ref(&project))? {
            store.fail_interrupted_runs(&s)?;
        }
    }
    Ok(())
}

/// Each project's GitHub page, by name, for issue links.
/// The latest scans, newest first, and what the latest changed in `of`'s
/// projects.
fn scans_and_changes(
    store: &Store,
    of: &Selection,
) -> Result<(
    Vec<crate::history::Scan>,
    Vec<crate::history::ProjectChange>,
)> {
    let scans = store.scans(SCANS_SHOWN)?;
    let names = select(store, &of.projects, &of.tags)?;
    let changes = match scans.first() {
        Some(latest) => store
            .scan_changes(latest.id)?
            .into_iter()
            .filter(|c| names.is_empty() || names.contains(&c.project))
            .collect(),
        None => Vec::new(),
    };
    Ok((scans, changes))
}

fn repos(store: &Store) -> Result<BTreeMap<String, String>> {
    Ok(store
        .projects()?
        .into_iter()
        .filter_map(|r| {
            r.slug
                .as_deref()
                .and_then(crate::scan::github_url)
                .map(|url| (r.name, url))
        })
        .collect())
}

pub fn query(store: &Store, q: Query) -> Result<View> {
    Ok(match q {
        Query::Next { of, all } => {
            let p = portfolio(store, &of, false)?;
            View::Next {
                header: p.header(),
                lists: next_lists(store, &p)?,
                limit: (!all).then_some(p.cfg.quadrant_limit as usize),
                repos: repos(store)?,
            }
        }
        Query::Matrix { of, quadrant, all } => {
            let p = portfolio(store, &of, false)?;
            View::Matrix {
                header: p.header(),
                limit: (!all).then_some(p.cfg.quadrant_limit as usize),
                today: p.today,
                placed: rank::place(&p.cfg, p.tasks, p.today),
                quadrant,
                repos: repos(store)?,
                tiered: p.projects.iter().any(|(r, _)| r.tier < 5),
            }
        }
        Query::Status { of, explain, all } => {
            let p = portfolio(store, &of, all)?;
            let (scans, changes) = scans_and_changes(store, &of)?;
            View::Status {
                header: p.header(),
                portfolio: Box::new(p),
                explain,
                tags: project_tags(store)?,
                scans,
                changes,
                since: store.failing_since()?,
            }
        }
        Query::Stale { of, count } => {
            let p = portfolio(store, &of, false)?;
            View::Stale {
                header: p.header(),
                limit: count.unwrap_or(p.cfg.quadrant_limit as usize),
                placed: rank::place(&p.cfg, p.tasks, p.today),
            }
        }
        Query::Report { by } => View::Report {
            runs: store.runs()?,
            attempts: store.attempts(None)?,
            by,
            speed: speed_line(store)?,
            scans: Vec::new(),
            changes: Vec::new(),
            repos: BTreeMap::new(),
        },
        Query::History { by, of } => {
            let (scans, changes) = scans_and_changes(store, &of)?;
            View::Report {
                runs: store.runs()?,
                attempts: store.attempts(None)?,
                by,
                speed: speed_line(store)?,
                scans,
                changes,
                repos: repos(store)?,
            }
        }
        Query::Inbox { of } => {
            settle_interrupted(store)?;
            // The first view a new store shows: it says to scan rather
            // than failing, and still lists runs and jobs.
            let (header, lists) = match store.last_scan()? {
                None => (
                    "nothing scanned yet; `c` scans every root".to_string(),
                    next::Next::default(),
                ),
                Some(_) => {
                    let p = portfolio(store, &of, false)?;
                    (p.header(), next_lists(store, &p)?)
                }
            };
            View::Inbox {
                header,
                lists,
                repos: repos(store)?,
                state: store::state_home()?,
                jobs: waited(store, store.jobs(50)?)?,
                runs: store.runs()?,
                now: dates::now(),
                notes: store.notes()?,
            }
        }
        Query::Activity { finished } => View::Activity {
            state: store::state_home()?,
            jobs: waited(store, store.jobs(50)?)?,
            instances: store.workflow_instances()?,
            runs: store.runs()?,
            finished,
            now: dates::now(),
        },
        Query::Library => View::Library {
            revisions: store.workflow_revisions()?,
            campaigns: store.campaigns()?,
        },
        Query::Runs => {
            settle_interrupted(store)?;
            View::Runs(
                store
                    .runs()?
                    .into_iter()
                    .filter(|r| !r.state.is_final())
                    .collect(),
            )
        }
        Query::Run { id } => {
            let run = store.run(id)?;
            let home = store::state_home()?;
            // The tree on both sides of the diff, so an approval can require
            // what was shown. A tree that moved meanwhile is not recorded.
            let approvable = matches!(run.state, RunState::Ready | RunState::Approved);
            let before = approvable.then(|| dispatch::tree(&run).ok()).flatten();
            // A workflow node that is not an `edit` has no branch, and its tree
            // is gone once its output is read.
            if run.state == RunState::Ready {
                store.start_review(run.id, crate::dates::now())?;
            }
            let diff = if run.branch.is_empty() {
                "(none: this node changes no files)".to_string()
            } else {
                dispatch::diff(&run).unwrap_or_else(|e| format!("(no diff: {e})"))
            };
            let after = approvable.then(|| dispatch::tree(&run).ok()).flatten();
            let moved = match (before, after) {
                (Some(a), Some(b)) if a == b => {
                    store.set_reviewed_tree(run.id, &a)?;
                    false
                }
                (Some(_), Some(_)) => true,
                _ => false,
            };
            View::Run {
                attempts: store.attempts(Some(run.id))?,
                changelog: changelog(&home, &run),
                repo: store
                    .project(&run.project)?
                    .and_then(|r| r.slug)
                    .as_deref()
                    .and_then(crate::scan::github_url),
                run: Box::new(run),
                diff,
                moved,
            }
        }
        Query::Agents => View::Agents {
            state: store::state_home()?,
            jobs: store.jobs(50)?,
            runs: store.runs()?,
            now: dates::now(),
        },
        Query::Jobs => View::Jobs(waited(store, store.jobs(20)?)?),
        Query::JobLog { id } => {
            let job = waited(store, vec![store.job(id)?])?.remove(0);
            let awaiting = job.state == "awaiting-approval";
            let step = match &job.waits {
                _ if awaiting => Some(screen::Step {
                    label: "approve its plan".into(),
                    pick: screen::Pick::Job { id, awaiting },
                    act: Some(Act::ApproveJob),
                    command: Some(format!("pma job approve {id}")),
                }),
                Some(wait) => {
                    let holder = match wait {
                        jobs::Wait::Clone { run } => Some(store.run(*run)?),
                        _ => None,
                    };
                    screen::wait_step(wait, holder.as_ref())
                }
                None => None,
            };
            View::JobLog {
                id,
                text: crate::agent::read_log(&jobs::log_path(id)?),
                awaiting,
                waits: job.waits.as_ref().map(jobs::Wait::text),
                step,
            }
        }
        Query::Instance { id } => View::Instance(Box::new(instance_view(store, id)?)),
        Query::Help {
            words,
            project,
            selected,
        } => {
            let cwd = match &project {
                Some(p) => store.project(p)?.map(|r| r.path).unwrap_or(outside()?),
                None => outside()?,
            };
            let mut text = cli_help(&words, &cwd)?;
            if let Some(row) = selected {
                text = format!("Selected: {row}, as %.\n{text}");
            }
            View::Help {
                command: words.join(" "),
                text,
            }
        }
        Query::Notes => View::Notes(store.notes()?),
        Query::Workflows => View::Workflows {
            revisions: store.workflow_revisions()?,
            instances: store.workflow_instances()?,
        },
        Query::Campaigns => View::Campaigns(store.campaigns()?),
        Query::Campaign { name } => View::Campaign {
            campaign: store.campaign(&name)?,
            runs: store.runs()?,
        },
        Query::Task { project, line, key } => task_view(store, &project, line, key.as_deref())?,
        Query::Settings => {
            let rows = store.config_rows()?;
            let cfg = Config::with_overrides(rows.iter().map(|(k, v)| (k.as_str(), v.as_str())))?;
            let mut settings: Vec<(String, String, &'static str)> = Config::keys()
                .into_iter()
                .map(|key| {
                    let set = rows.iter().any(|(k, _)| *k == key);
                    let value = cfg.get(&key).unwrap_or_default();
                    (key, value, if set { "set" } else { "default" })
                })
                .collect();
            settings.extend(
                rows.iter()
                    .filter(|(k, _)| k.starts_with("projects."))
                    .map(|(k, v)| (k.clone(), v.clone(), "set")),
            );
            settings.extend(
                rows.iter()
                    .filter(|(k, _)| {
                        Config::default().get(k).is_none() && !k.starts_with("projects.")
                    })
                    .map(|(k, v)| (k.clone(), v.clone(), "unknown")),
            );
            View::Settings {
                settings,
                roots: store.roots()?,
                agents: store.agents()?,
                default_agent: cfg.agent.clone(),
                presets: store.presets()?,
                default_preset: cfg.preset.clone(),
                routes: store.route_revisions()?,
                revisions: store.workflow_revisions()?,
                campaigns: store.campaigns()?,
            }
        }
        Query::Scan { id } => {
            let scan = store
                .scans(crate::history::KEPT as usize)?
                .into_iter()
                .find(|s| s.id == id)
                .ok_or_else(|| format!("no scan {id}"))?;
            View::Scan {
                scan,
                changes: store.scan_changes(id)?,
            }
        }
        Query::RouteDoc { revision } => View::RouteDoc {
            revision: store
                .route_revisions()?
                .into_iter()
                .find(|r| r.revision == revision)
                .ok_or_else(|| format!("no route revision {revision}"))?,
        },
        Query::Project { name } => {
            let row = store
                .project(&name)?
                .ok_or_else(|| format!("unknown project `{name}`"))?;
            let p = portfolio(
                store,
                &Selection {
                    projects: vec![name.clone()],
                    tags: Vec::new(),
                },
                true,
            )?;
            let status = p.projects.first().and_then(|(project, row)| {
                let r = crate::report::StatusRow {
                    project,
                    tiered: row.tier.is_some(),
                    has_todo: row.has_todo,
                    lint_errors: row.lint_errors,
                    faults: &row.faults,
                };
                crate::report::status_rows(&p.cfg, &[r]).into_iter().next()
            });
            let mut runs: Vec<Run> = store
                .runs()?
                .into_iter()
                .filter(|r| r.project == name)
                .collect();
            runs.sort_by_key(|r| std::cmp::Reverse(r.id));
            let jobs = waited(
                store,
                store
                    .jobs(50)?
                    .into_iter()
                    .filter(|j| j.project.as_deref() == Some(name.as_str()))
                    .collect(),
            )?;
            let todo = row
                .has_todo
                .then(|| std::fs::read_to_string(row.path.join("TODO.md")).ok())
                .flatten()
                .map(|text| todo_notes(&text));
            View::Project {
                jobs,
                todo,
                repo: row.slug.as_deref().and_then(crate::scan::github_url),
                state: store::state_home()?,
                scanned_at: row.scanned_at,
                path: row.path,
                tags: store
                    .project_tags()?
                    .into_iter()
                    .filter(|(p, _)| *p == name)
                    .map(|(_, t)| t)
                    .collect(),
                verify: p.cfg.project(&name).verify,
                status,
                placed: rank::place(&p.cfg, p.tasks, p.today),
                today: p.today,
                runs,
                name,
            }
        }
    })
}

/// The task in `project` on `line`, or with `key`, with everything the
/// store and its TODO.md know about it.
fn task_view(store: &Store, project: &str, line: Option<i64>, key: Option<&str>) -> Result<View> {
    let row = store
        .project(project)?
        .ok_or_else(|| format!("unknown project `{project}`"))?;
    let p = portfolio(
        store,
        &Selection {
            projects: vec![project.to_string()],
            tags: Vec::new(),
        },
        true,
    )?;
    let today = p.today;
    let placed = rank::place(&p.cfg, p.tasks, today)
        .into_iter()
        .find(|t| match (line, key) {
            (Some(l), _) => t.task.line == Some(l),
            (None, Some(k)) => t.task.line.is_none() && t.task.key.as_deref() == Some(k),
            (None, None) => false,
        })
        .ok_or_else(|| match (line, key) {
            (Some(l), _) => format!("{project} has no open task on line {l}; rescan it"),
            _ => format!("{project} has no `{}` signal now", key.unwrap_or("")),
        })?;
    let item = line.and_then(|l| {
        let text = std::fs::read_to_string(row.path.join("TODO.md")).ok()?;
        todo::parse(&text)
            .items
            .into_iter()
            .find(|i| i.line as i64 == l)
    });
    let signal = match key {
        Some("ci") => {
            let mut lines = match &row.ci {
                crate::scan::Ci::Failing(workflows) => workflows
                    .iter()
                    .map(|w| {
                        let url = row
                            .ci_runs
                            .iter()
                            .find(|(name, _)| name == w)
                            .map(|(_, u)| format!("  {u}"))
                            .unwrap_or_default();
                        format!("{w}{url}")
                    })
                    .collect(),
                _ => Vec::new(),
            };
            let since = store.failing_since()?;
            let latest = store.last_scan()?;
            lines.push(format!(
                "failing {}",
                crate::history::since_text(since.get(project), latest, dates::now())
            ));
            // So a fix that did not take is seen before another is paid for.
            let runs = store.runs()?;
            let last = runs
                .iter()
                .filter(|r| r.project == project && r.task_key == "ci" && r.landed_at.is_some())
                .max_by_key(|r| (r.landed_at, r.id));
            if let Some(r) = last {
                let what = r.ci_verdict.map_or("waiting for CI", |v| v.text());
                lines.push(format!("last fix #{} landed: {what}", r.id));
            }
            lines
        }
        Some("deps") => row.deps_detail.lines().map(str::to_string).collect(),
        _ => Vec::new(),
    };
    let task_key = placed.task.key.clone();
    Ok(View::Task {
        held_by: store
            .runs()?
            .into_iter()
            .filter(|r| {
                r.project == project
                    && !r.state.is_final()
                    && Some(&r.task_key) == task_key.as_ref()
            })
            .collect(),
        placed,
        today,
        item,
        signal,
        repo: row.slug.as_deref().and_then(crate::scan::github_url),
    })
}

/// Refuses a run that left the state a front end showed it in.
fn unmoved(run: &Run, seen: Option<&str>) -> Result<()> {
    match seen {
        Some(s) if s != run.state.name() => Err(format!(
            "run #{} is now {}, not {s}; read it again",
            run.id,
            run.state.name()
        )
        .into()),
        _ => Ok(()),
    }
}

/// Approves the ready runs among `ids`, for `target` to publish, or none of
/// them. A bundle's approver must have said which items are done: `drop`.
pub fn approve_ready(
    store: &Store,
    ids: &[i64],
    target: publish::Target,
    drop: Option<&[usize]>,
) -> Result<()> {
    let by = whoami();
    let runs = ids
        .iter()
        .map(|id| store.run(*id))
        .collect::<Result<Vec<_>>>()?;
    for run in runs.iter().filter(|r| r.state == RunState::Ready) {
        match drop {
            Some(drop) => dispatch::check_drops(run, drop)?,
            None => {
                if let Some(why) = dispatch::needs_approval(run) {
                    return Err(why.into());
                }
            }
        }
    }
    if let Some(why) = runs.iter().find_map(|r| publish::keeps_pr(r, target)) {
        return Err(why.into());
    }
    for mut run in runs {
        if run.state == RunState::Ready {
            if let Some(drop) = drop.filter(|_| !run.items.is_empty()) {
                store.set_dropped(run.id, drop)?;
            }
            dispatch::approve(store, &mut run, &by)?;
        }
    }
    Ok(())
}

pub fn act(store: &Store, a: Action) -> Result<Outcome> {
    // A reviewer who commits, pushes or opens a pull request for a ready
    // run from a view has read it: it is approved first, as one act. Staging
    // is the review itself and takes a ready run as it is.
    if let Action::Publish {
        ids,
        all_approved: false,
        target,
        drop,
        ..
    } = &a
        && *target != publish::Target::Stage
    {
        publish::settle_interactive(store)?;
        approve_ready(store, ids, *target, drop.as_deref())?;
    }
    let note_text = |t: String| -> Result<String> {
        let t = t.trim().to_string();
        if t.is_empty() {
            return Err("a note needs text".into());
        }
        Ok(t)
    };
    Ok(match a {
        Action::ApproveRun { id, seen, drop } => {
            let mut run = store.run(id)?;
            unmoved(&run, seen.as_deref())?;
            dispatch::check_drops(&run, &drop)?;
            // Before the approval: an approved run must never hold an
            // earlier choice. A failed approval leaves the run ready, and the
            // next one writes the choice again.
            if !run.items.is_empty() {
                store.set_dropped(id, &drop)?;
            }
            dispatch::approve(store, &mut run, &whoami())?;
            Outcome::default()
        }
        Action::CloseRuns { ids } => {
            let mut out = Outcome::default();
            for id in ids {
                let closed = act(
                    store,
                    Action::RejectRun {
                        id,
                        keep_git_changes: false,
                        leave_files: true,
                        infra: false,
                        seen: None,
                    },
                );
                match closed {
                    Ok(o) => {
                        out.said.extend(o.said);
                        out.warnings.extend(o.warnings);
                    }
                    Err(e) => out.warnings.push(format!("#{id}: {e}")),
                }
            }
            out
        }
        Action::ApproveRuns { ids } => {
            let mut runs = Vec::new();
            for id in &ids {
                let run = store.run(*id)?;
                let reasons = crate::accept::review_reasons(&run);
                if !reasons.is_empty() {
                    return Err(format!(
                        "#{id} is not clean, so it is not a batch approval: {}. \
                         Approve it on its own after reading it.",
                        reasons.join("; ")
                    )
                    .into());
                }
                runs.push(run);
            }
            let by = whoami();
            let mut out = Outcome::default();
            for mut run in runs {
                dispatch::approve(store, &mut run, &by)?;
                out.said
                    .push(format!("#{} {}: approved", run.id, run.project));
            }
            out
        }
        Action::RejectRun {
            id,
            keep_git_changes,
            leave_files,
            infra,
            seen,
        } => {
            // Rejecting changes the worktree, so it holds the project.
            let project = store.run(id)?.project;
            let session = Session::acquire_projects(&store::home()?, &[project])?;
            store.fail_interrupted_runs(&session)?;
            let mut run = store.run(id)?;
            unmoved(&run, seen.as_deref())?;
            // Closing judges neither the task nor the agent.
            let judged_by_none = infra || leave_files;
            let files = dispatch::reject(
                store,
                &mut run,
                keep_git_changes,
                judged_by_none,
                leave_files,
            )?;
            let plural = if files == 1 { "" } else { "s" };
            Outcome::said(match run.workspace {
                Workspace::Clone if leave_files => {
                    format!("Run #{id} closed; its files were left as they are.")
                }
                _ if run.state == RunState::PrOpen => format!(
                    "Fix of run #{id} rejected; its pull request stays open: {}",
                    run.outcome.as_deref().unwrap_or_default()
                ),
                _ if files == 0 => format!("Run #{id} rejected; it changed no files."),
                Workspace::Clone => format!(
                    "Run #{id} rejected; reverted {files} file{plural} in {}.",
                    run.repo.display()
                ),
                Workspace::Worktree => {
                    format!("Run #{id} rejected; removed its worktree of {files} file{plural}.")
                }
            })
        }
        Action::AddReviewTime { id, minutes } => {
            store.run(id)?;
            store.add_review_seconds(id, i64::from(minutes) * 60)?;
            Outcome::default()
        }
        Action::FocusPane { id } => {
            let run = store.run(id)?;
            // A room is entered from the person's minos client, not raised.
            if let (None, Some(room)) = (&run.pane, &run.room) {
                return Ok(Outcome {
                    said: vec![format!(
                        "Run #{id} is in minos room {room} ({}); enter it from `minos`.",
                        run.project
                    )],
                    ..Outcome::default()
                });
            }
            let pane = run
                .pane
                .ok_or_else(|| format!("run #{id} has no herdr pane"))?;
            crate::herdr::focus(&pane)?;
            Outcome::default()
        }
        Action::TakeOver { id } => {
            let run = taken_over(store, id)?;
            // The change is on disk, so any agent can read it: the run's own
            // when it has an interactive form, else the default one.
            let own = store
                .agent(&run.agent)
                .ok()
                .filter(|w| !w.interactive_args.is_empty());
            let (worker, model) = match own {
                Some(w) => (w, run.model.as_deref()),
                None => (store.agent(&config(store)?.agent)?, None),
            };
            // A job holds the session, as a pane would, so a front end is not
            // held by it.
            if config(store)?.integration == Integration::Minos {
                let args = ["take-over".to_string(), id.to_string()];
                let job = jobs::queue(store, &args, &run.repo, Some(&run.project))?;
                return Ok(Outcome {
                    said: vec![format!(
                        "job {job} queued: take over run #{id} in its minos room. An edit made \
                         there changes run #{id}: read it again before approving."
                    )],
                    ..Outcome::default()
                });
            }
            let prompt = take_over_prompt(&run.text, &run.prompt);
            let title = format!("#{id} take over");
            let cmd = worker
                .build_interactive(&prompt, &run.worktree, model, &[], None)
                .ok_or_else(|| crate::dispatch::no_interactive(&worker.name))?;
            let cfg = config(store)?;
            crate::herdr::take_over(&cfg, &run.project, &title, &run.worktree, &cmd)?;
            Outcome {
                said: vec![format!(
                    "An edit made there changes run #{id}: read it again before approving."
                )],
                ..Outcome::default()
            }
        }
        Action::Shell { project } if !config(store)?.integration.panes() => {
            return Err(format!(
                "a shell for {project} needs a terminal: S in `pma tui`, \
                 or `pma integrate herdr`, `herdr-app` or `rex`"
            )
            .into());
        }
        Action::StartRunner => Outcome::said(jobs::start_runner()?),
        Action::SettlePrs => {
            let mut out = Outcome::default();
            publish::settle(store, |run, outcome| match outcome {
                Ok(o) => out.said.push(format!("#{} {}: {o}", run.id, run.project)),
                Err(e) => out.warnings.push(format!(
                    "#{} {}: pull request state unknown: {e}",
                    run.id, run.project
                )),
            })?;
            out
        }
        Action::StopJob { id } => Outcome::said(jobs::stop(store, id)?),
        Action::ApproveJob { id } => Outcome::said(jobs::approve(store, id)?),
        Action::StopWorkflow { instance } => {
            let _session = Session::acquire(&store::home()?)?;
            let found = store
                .workflow_instance(instance)?
                .ok_or_else(|| format!("no workflow instance {instance}"))?;
            if found.finished_at.is_some() {
                return Err(format!(
                    "instance {instance} is already {}",
                    found.outcome.as_deref().unwrap_or("finished")
                )
                .into());
            }
            store.finish_instance(instance, "stopped")?;
            let _ = std::fs::remove_dir_all(
                store::state_home()?
                    .join("workflow-trees")
                    .join(instance.to_string()),
            );
            Outcome::said(format!(
                "instance {instance} stopped; runs it made stand in `pma review`"
            ))
        }
        Action::AddNote { text } => {
            let id = store.add_note(&note_text(text)?, dates::now())?;
            Outcome::said(format!("#{id}"))
        }
        Action::EditNote { id, text } => {
            if !store.edit_note(id, &note_text(text)?, dates::now())? {
                return Err(format!("no note #{id}").into());
            }
            Outcome::default()
        }
        Action::RemoveNote { id } => {
            if !store.remove_note(id)? {
                return Err(format!("no note #{id}").into());
            }
            Outcome::default()
        }
        Action::SetConfig { key, value } => {
            Config::default()
                .set(&key, &value)
                .map_err(|e| format!("{key}: {e}"))?;
            store.set_config(&key, value.trim())?;
            Outcome::said(format!("{key} = {}", value.trim()))
        }
        Action::ResetConfig { key } => match store.reset_config(&key)? {
            true => Outcome::said(format!("{key} is at its default")),
            false => Outcome::said(format!("{key} was not set")),
        },
        Action::AddRoot { path } => {
            let dir = PathBuf::from(&path);
            let dir = dir
                .canonicalize()
                .map_err(|e| format!("{}: {e}", dir.display()))?;
            if !dir.is_dir() {
                return Err(format!("{} is not a directory", dir.display()).into());
            }
            match store.add_root(&dir)? {
                true => Outcome::said(format!("{} is a root; `c` scans it", dir.display())),
                false => Outcome::said(format!("{} is already a root", dir.display())),
            }
        }
        Action::RemoveRoot { path } => {
            let dir = PathBuf::from(&path);
            let canonical = dir.canonicalize().unwrap_or_else(|_| dir.clone());
            if !store.remove_root(&canonical)? && !store.remove_root(&dir)? {
                return Err(format!("{} is not a root", dir.display()).into());
            }
            Outcome::said(format!(
                "{} removed; the next full scan marks its projects absent",
                dir.display()
            ))
        }
        Action::SetAgentField { name, field, value } => {
            let mut w = store
                .agent(&name)
                .unwrap_or_else(|_| crate::worker::blank(&name));
            crate::worker::set_field(&mut w, &field, value)?;
            store.set_agent(&w)?;
            Outcome::said(format!("{name}: {field} set"))
        }
        Action::RemoveAgent { name } => {
            if !store.remove_agent(&name)? {
                return Err(format!("unknown agent `{name}`").into());
            }
            Outcome::default()
        }
        Action::SetPreset {
            name,
            agent,
            model,
            args,
        } => {
            if !store.agents()?.iter().any(|w| w.name == agent) {
                return Err(format!("unknown agent `{agent}`; the agents list names them").into());
            }
            store.set_preset(&Preset {
                name: name.clone(),
                agent: agent.clone(),
                model: model.clone().filter(|m| !m.is_empty()),
                args,
            })?;
            Outcome::said(format!(
                "preset `{name}`: {agent}{}",
                model.map(|m| format!(" at {m}")).unwrap_or_default()
            ))
        }
        Action::RemovePreset { name } => {
            if !store.remove_preset(&name)? {
                return Err(format!("unknown preset `{name}`").into());
            }
            Outcome::default()
        }
        Action::ActivateRoute { revision } => {
            store.activate_route(revision, &whoami(), false)?;
            Outcome::said(format!("route revision {revision} is in effect"))
        }
        Action::ProposeRoute { path } => {
            let text = std::fs::read_to_string(&path).map_err(|e| format!("{path}: {e}"))?;
            crate::route::Policy::parse(&text)?;
            let n = store.add_route_revision(&text, &whoami())?;
            Outcome::said(format!("route revision {n} stored as a draft"))
        }
        Action::AddCampaign {
            name,
            text,
            projects,
            class,
        } => {
            let known = store.projects()?;
            for p in &projects {
                if !known.iter().any(|r| &r.name == p) {
                    return Err(format!("unknown project `{p}`; run `pma scan`").into());
                }
            }
            let class = match class.as_deref() {
                None => crate::class::Class::Specified,
                Some(c) => crate::class::Class::parse(c)
                    .ok_or_else(|| format!("unknown class `{c}`; expected A, A-, B, C or D"))?,
            };
            if !class.dispatchable() {
                return Err(format!("class {} is never dispatched", class.name()).into());
            }
            let mut members: Vec<(String, Option<i64>)> =
                projects.iter().map(|p| (p.clone(), None)).collect();
            members.sort();
            members.dedup();
            store.add_campaign(&Campaign {
                name: name.clone(),
                text,
                description: String::new(),
                class,
                created_at: dates::now(),
                members,
            })?;
            Outcome::said(format!("campaign `{name}` defined; `r` runs it"))
        }
        Action::RemoveCampaign { name } => {
            if !store.remove_campaign(&name)? {
                return Err(format!("unknown campaign `{name}`").into());
            }
            Outcome::default()
        }
        Action::ForgetProject { name } => {
            let f = forgettable(store, &name)?;
            store.forget_project(&name)?;
            let mut line = format!(
                "{name} is forgotten: {} tasks, {} tags, {} campaign memberships",
                f.tasks, f.tags, f.campaigns
            );
            if f.runs > 0 {
                line.push_str(&format!("; its {} finished runs are kept", f.runs));
            }
            Outcome::said(line)
        }
        Action::SetTier { projects, tier } => {
            let mut out = Outcome::default();
            for project in projects {
                let row = store
                    .project(&project)?
                    .ok_or_else(|| format!("unknown project `{project}`"))?;
                store.set_tier(&project, &row.path, tier)?;
                out.said.push(match tier {
                    Some(t) => format!("{project}: tier {t}"),
                    None => format!("{project}: untiered"),
                });
            }
            out
        }
        Action::Tag { projects, tag, add } => {
            let tag = crate::projects::normal_tag(&tag)?;
            let mut out = Outcome::default();
            for project in projects {
                store
                    .project(&project)?
                    .ok_or_else(|| format!("unknown project `{project}`"))?;
                out.said.push(match add {
                    true if store.add_project_tag(&project, &tag)? => format!("{project}: #{tag}"),
                    true => format!("{project} already carries `{tag}`"),
                    false if store.remove_project_tag(&project, &tag)? => {
                        format!("{project}: `{tag}` removed")
                    }
                    false => format!("{project} does not carry `{tag}`"),
                });
            }
            out
        }
        Action::Prune { project } => {
            let row = store
                .project(&project)?
                .ok_or_else(|| format!("unknown project `{project}`"))?;
            let file = row.path.join("TODO.md");
            let text =
                std::fs::read_to_string(&file).map_err(|e| format!("{}: {e}", file.display()))?;
            if todo::parse(&text).has_errors() {
                return Err(format!("{}: lint errors; fix them first", file.display()).into());
            }
            let pruned = todo::prune(&text);
            let removals = pruned.done_sections.len() + pruned.items.len();
            if removals == 0 {
                return Ok(Outcome::said("nothing to prune"));
            }
            todo::replace(&file, &text, &pruned.text)
                .map_err(|e| format!("{}: {e}", file.display()))?;
            Outcome::said(format!(
                "{removals} removals made in {}; the edit is uncommitted",
                file.display()
            ))
        }
        Action::FixTodo { project } => {
            let row = store
                .project(&project)?
                .ok_or_else(|| format!("unknown project `{project}`"))?;
            let file = row.path.join("TODO.md");
            let text =
                std::fs::read_to_string(&file).map_err(|e| format!("{}: {e}", file.display()))?;
            let fixed = todo::fix(&text);
            if fixed.fixes.is_empty() {
                return Ok(Outcome::said("nothing to fix"));
            }
            todo::replace(&file, &text, &fixed.text)
                .map_err(|e| format!("{}: {e}", file.display()))?;
            Outcome::said(format!(
                "{} lines rewritten in {}; the edit is uncommitted",
                fixed.fixes.len(),
                file.display()
            ))
        }
        Action::RefreshDeps { project } => {
            let row = store
                .project(&project)?
                .ok_or_else(|| format!("unknown project `{project}`"))?;
            let args = vec![
                "deps".to_string(),
                "refresh".into(),
                row.path.to_string_lossy().into_owned(),
            ];
            let id = jobs::queue(store, &args, &outside()?, Some(&project))?;
            Outcome::said(format!("job {id} queued: pma {}", args.join(" ")))
        }
        Action::Scan {
            offline: true,
            deps: true,
            ..
        } => return Err("a scan is offline or reads dependencies, not both".into()),
        // Interactive runs wait on a person. One job over several projects
        // would lock them all until every session ends; one job per project
        // opens the sessions side by side.
        Action::Dispatch {
            targets,
            interactive: true,
            auto: false,
            prompt: None,
            tags,
            count,
            retry,
            worker,
            push,
        } if one_project(&targets).is_none() && !targets.is_empty() => {
            let mut out = Outcome::default();
            for targets in by_project(targets) {
                let one = act(
                    store,
                    Action::Dispatch {
                        targets,
                        tags: tags.clone(),
                        auto: false,
                        count,
                        retry,
                        worker: worker.clone(),
                        prompt: None,
                        push,
                        interactive: true,
                    },
                )?;
                out.said.extend(one.said);
                out.warnings.extend(one.warnings);
            }
            out
        }
        Action::Cli { args, project } => {
            let cwd = match &project {
                Some(p) => {
                    store
                        .project(p)?
                        .ok_or_else(|| format!("unknown project `{p}`"))?
                        .path
                }
                None => outside()?,
            };
            let id = jobs::queue(store, &args, &cwd, project.as_deref())?;
            Outcome::said(format!("job {id} queued: pma {}", args.join(" ")))
        }
        queued => {
            let args = command_line(&queued).expect("every other action is queued");
            let project = project_of(&queued).or(run_project(store, &queued)?);
            let wait = wait_note(store, &queued, project.as_deref())?;
            let id = jobs::queue(store, &args, &outside()?, project.as_deref())?;
            Outcome::said(format!("job {id} queued{wait}: pma {}", args.join(" ")))
        }
    })
}

/// Where a front end's job runs: in no project, so a command that names
/// none means every project, wherever the front end was started.
fn outside() -> Result<std::path::PathBuf> {
    let dir = crate::store::state_home()?;
    std::fs::create_dir_all(&dir)?;
    Ok(dir)
}

/// The one project the runs a queued action names are in, when they are in one.
fn run_project(store: &Store, a: &Action) -> Result<Option<String>> {
    let ids = match a {
        Action::Publish { ids, .. } => ids.clone(),
        Action::ReworkRun { id, .. } | Action::RetryRun { id } | Action::MergePr { id } => {
            vec![*id]
        }
        _ => return Ok(None),
    };
    let mut projects = Vec::new();
    for id in ids {
        projects.push(store.run(id)?.project);
    }
    projects.dedup();
    Ok(match projects.as_slice() {
        [one] => Some(one.clone()),
        _ => None,
    })
}

/// What a queued job will wait for, so a pause reads as work and not a hang.
/// `jobs` with each queued one's reason for waiting.
fn waited(store: &Store, mut jobs: Vec<Job>) -> Result<Vec<Job>> {
    jobs::fill_waits(store, &mut jobs)?;
    Ok(jobs)
}

fn wait_note(store: &Store, action: &Action, project: Option<&str>) -> Result<String> {
    let ahead = store
        .jobs(50)?
        .iter()
        .filter(|j| matches!(j.state.as_str(), "queued" | "running"))
        .count();
    let mut notes = Vec::new();
    if let (Action::Dispatch { .. }, Some(project)) = (action, project)
        && config(store)?.workspace == crate::config::Workspace::Clone
        && let Some(row) = store.project(project)?
        && let Some(held) = dispatch::clone_busy(&store.runs()?, &row.path)
    {
        notes.push(jobs::Wait::Clone { run: held }.text());
    }
    if ahead > 0 {
        notes.push(format!("{ahead} ahead of it"));
    }
    if let (
        Action::Dispatch {
            interactive: false, ..
        },
        Some(project),
    ) = (action, project)
        && let Some(seconds) = store.last_base_seconds(project)?
    {
        notes.push(format!("verifies its base first, last took {seconds} s"));
    }
    Ok(match notes.is_empty() {
        true => String::new(),
        false => format!(" ({})", notes.join("; ")),
    })
}

/// One line of how long each step took, as medians, for `pma report`. Key to
/// agent is known for a job about one project; a run started from the command
/// line has no key press.
pub fn speed_line(store: &Store) -> Result<Option<String>> {
    let median = |mut v: Vec<i64>| -> Option<i64> {
        v.sort();
        v.get(v.len().checked_sub(1)? / 2).copied()
    };
    let runs = store.runs()?;
    let gaps = |from: fn(&Run) -> Option<i64>, to: fn(&Run) -> Option<i64>| {
        runs.iter()
            .filter_map(|r| Some(to(r)? - from(r)?))
            .filter(|s| *s >= 0)
            .collect::<Vec<_>>()
    };
    let steps = [
        ("key to agent", store.key_to_agent()?),
        ("ready to decided", gaps(|r| r.ready_at, |r| r.decided_at)),
        (
            "decided to pushed",
            gaps(|r| r.decided_at, |r| r.published_at),
        ),
    ];
    let parts: Vec<String> = steps
        .into_iter()
        .filter_map(|(name, v)| {
            let n = v.len();
            Some(format!("{name} {} s (n={n})", median(v)?))
        })
        .collect();
    Ok((!parts.is_empty()).then(|| format!("median: {}", parts.join(", "))))
}

/// The project every name or `name:task` target names, when they name one.
pub fn one_project(names: &[String]) -> Option<String> {
    let mut projects = names.iter().map(|n| n.split(':').next().unwrap_or(n));
    let first = projects.next()?;
    projects.all(|p| p == first).then(|| first.to_string())
}

/// A shell in `project`'s clone, for a fix by hand: a herdr pane, Herdr.app
/// tab or Rex window under `pma integrate`, else `$SHELL` on this terminal. Waits for it to end, then
/// re-reads the project, as the 5-second refresh would not see an unstaged edit.
pub fn shell(project: &str) -> Result<()> {
    let mut store = Store::open_default()?;
    let row = store
        .project(project)?
        .ok_or_else(|| format!("unknown project `{project}`"))?;
    let ended: Result<()> = match config(&store)?.integration {
        Integration::Herdr => crate::herdr::open(project, "shell", &row.path)
            .and_then(|pane| {
                // Asked for by name, unlike a run: it comes to the front.
                crate::herdr::focus(&pane)?;
                crate::herdr::wait_closed(&pane);
                Ok(())
            })
            .map_err(Into::into),
        Integration::HerdrApp => {
            let argv: [String; 0] = [];
            let show = crate::herdr_app::Show::Front;
            crate::herdr_app::start(project, "shell", &row.path, &argv, show)
                .map(|pane| crate::herdr::wait_closed(&pane))
                .map_err(Into::into)
        }
        Integration::Rex => {
            let argv: [String; 0] = [];
            let show = crate::rex::Show::Front;
            let sessions = config(&store)?.rex_sessions;
            crate::rex::start(sessions, project, "shell", &row.path, &argv, show)
                .map(|pane| crate::herdr::wait_closed(&pane))
                .map_err(Into::into)
        }
        Integration::None | Integration::Minos => {
            let shell = std::env::var_os("SHELL").unwrap_or_else(|| "sh".into());
            // A shell exits with its last command's status, which says
            // nothing about the session.
            std::process::Command::new(&shell)
                .current_dir(&row.path)
                .status()
                .map(|_| ())
                .map_err(|e| format!("could not start {}: {e}", shell.to_string_lossy()).into())
        }
    };
    crate::refresh::reread(&mut store, &[(project.to_string(), row.path)])?;
    ended
}

/// `targets` grouped by project, in the order each project first appears.
fn by_project(targets: Vec<String>) -> Vec<Vec<String>> {
    let mut groups: Vec<(String, Vec<String>)> = Vec::new();
    for t in targets {
        let project = t.split(':').next().unwrap_or(&t).to_string();
        match groups.iter_mut().find(|(p, _)| *p == project) {
            Some((_, ts)) => ts.push(t),
            None => groups.push((project, vec![t])),
        }
    }
    groups.into_iter().map(|(_, ts)| ts).collect()
}

/// The one project a queued action is about, when every name it holds is
/// that project, so the job shows in that project's view.
fn project_of(a: &Action) -> Option<String> {
    match a {
        Action::Run { projects, .. } => one_project(projects),
        Action::Dispatch { targets, .. } => one_project(targets),
        Action::WorkflowRun { projects, .. } => one_project(projects),
        Action::Shell { project } => Some(project.clone()),
        Action::Scan { of, .. } | Action::Sync { of, .. } | Action::Verify { of } => {
            one_project(&of.projects)
        }
        _ => None,
    }
}

/// Whether `action` runs over a tagged set, which its job queues with
/// `--yes`: a front end shows the plan first, as the CLI would.
pub fn needs_plan(action: &Action) -> bool {
    matches!(action, Action::Run { tags, .. } if !tags.is_empty())
}

/// What a front end asks before it queues `action`. For a `pma` command
/// with `-d`, its plan follows: `pma <args> -d` in the job's context.
pub fn confirm_question(store: &Store, action: &Action) -> Result<String> {
    let (args, project) = match action {
        Action::Cli { args, project } => (args.clone(), project.clone()),
        a if needs_plan(a) => (command_line(a).ok_or("no command line")?, None),
        _ => return Err("only a `pma` command has a plan".into()),
    };
    let line = args.join(" ");
    let mut question = format!("queue `pma {line}` as a job?");
    if !args
        .first()
        .is_some_and(|w| crate::keys::CLI_PLANS.contains(&w.as_str()))
    {
        return Ok(question);
    }
    let cwd = match &project {
        Some(p) => store.project(p)?.map(|r| r.path).unwrap_or(outside()?),
        None => outside()?,
    };
    // `-y` conflicts with `-d`, and `-d` may be typed already.
    let plan: Vec<&String> = args
        .iter()
        .filter(|a| !["-y", "--yes", "-d", "--dry-run"].contains(&a.as_str()))
        .collect();
    let out = std::process::Command::new(std::env::current_exe()?)
        .args(plan)
        .arg("-d")
        .current_dir(cwd)
        .env_remove(crate::context::VAR)
        // A job's `-d` would otherwise act.
        .env_remove(crate::jobs::JOB_VAR)
        .stdin(std::process::Stdio::null())
        .output()?;
    let plan = String::from_utf8_lossy(&out.stdout);
    if out.status.success() && !plan.trim().is_empty() {
        question.push_str("\n\n");
        question.push_str(plan.trim_end());
    }
    Ok(question)
}

/// `pma help <words>`, as this binary prints it. A front end runs inside
/// `pma`, so the help is clap's own.
fn cli_help(words: &[String], cwd: &std::path::Path) -> Result<String> {
    let known = words.first().is_some_and(|w| {
        crate::keys::CLI.contains(&w.as_str()) || crate::keys::CLI_TERMINAL.contains(&w.as_str())
    });
    let plain = words
        .iter()
        .all(|w| !w.is_empty() && w.chars().all(|c| c.is_ascii_lowercase() || c == '-'));
    if !known || !plain {
        return Err(format!("no pma command `{}`", words.join(" ")).into());
    }
    let out = std::process::Command::new(std::env::current_exe()?)
        .arg("help")
        .args(words)
        .current_dir(cwd)
        .env_remove(crate::context::VAR)
        .stdin(std::process::Stdio::null())
        .output()?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr)
            .trim()
            .to_string()
            .into());
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// The CLI command a queued action runs; `None` for one that runs in place.
pub fn command_line(a: &Action) -> Option<Vec<String>> {
    let mut v: Vec<String> = Vec::new();
    let mut push = |s: &str| v.push(s.to_string());
    let flag = |v: &mut Vec<String>, on: bool, name: &str| {
        if on {
            v.push(name.to_string());
        }
    };
    // `--name=value`, so a value that starts with `-` is not read as a flag.
    let opt = |v: &mut Vec<String>, name: &str, value: &Option<String>| {
        if let Some(x) = value {
            v.push(format!("{name}={x}"));
        }
    };
    let worker = |v: &mut Vec<String>, w: &WorkerChoice| {
        opt(v, "--agent", &w.agent);
        opt(v, "--model", &w.model);
        opt(v, "--preset", &w.preset);
    };
    let tags = |v: &mut Vec<String>, tags: &[String]| {
        for t in tags {
            v.push(format!("--tag={t}"));
        }
    };
    match a {
        Action::Cli { args, .. } => v.extend(args.iter().cloned()),
        Action::Scan { of, offline, deps } => {
            push("scan");
            v.extend(of.projects.iter().cloned());
            tags(&mut v, &of.tags);
            flag(&mut v, *offline, "--offline");
            flag(&mut v, *deps, "--deps");
        }
        Action::Dispatch {
            targets,
            tags: t,
            auto,
            count,
            retry,
            worker: w,
            prompt,
            push: publish,
            interactive,
        } => {
            push("dispatch");
            v.extend(targets.iter().cloned());
            tags(&mut v, t);
            flag(&mut v, *auto, "--auto");
            opt(&mut v, "--count", &count.map(|n| n.to_string()));
            flag(&mut v, *retry, "--retry");
            opt(&mut v, "--prompt", prompt);
            flag(&mut v, *publish, "--push");
            flag(&mut v, *interactive, "--interactive");
            worker(&mut v, w);
        }
        Action::WorkflowRun {
            name,
            projects,
            tag,
            instance,
            set,
            approve,
            unattended,
            local,
            cap,
            worker: w,
        } => {
            v.extend(["workflow".to_string(), "run".into(), name.clone()]);
            v.extend(projects.iter().cloned());
            opt(&mut v, "--tag", tag);
            opt(&mut v, "--instance", &instance.map(|n| n.to_string()));
            for s in set {
                v.push(format!("--set={s}"));
            }
            opt(&mut v, "--approve", approve);
            flag(&mut v, *unattended, "--unattended");
            flag(&mut v, *local, "--local");
            for c in cap {
                v.push(format!("--cap={c}"));
            }
            worker(&mut v, w);
        }
        Action::Shell { project } => {
            push("shell");
            v.push(project.clone());
        }
        Action::Run {
            name,
            projects,
            tags: by_tag,
            review,
            worktree,
            push,
            worker: w,
        } => {
            v.extend(["run".to_string(), name.clone()]);
            v.extend(projects.iter().cloned());
            tags(&mut v, by_tag);
            // A bulk selection stops at its plan unless told not to; a job
            // has no one to answer.
            flag(&mut v, !by_tag.is_empty(), "--yes");
            flag(&mut v, *review, "--review");
            flag(&mut v, *worktree, "--worktree");
            flag(&mut v, *push, "--push");
            if let Some(agent) = &w.agent {
                let model = w
                    .model
                    .as_deref()
                    .map_or(String::new(), |m| format!(":{m}"));
                v.push(format!("--worker={agent}{model}"));
            }
        }
        Action::ReworkRun { id, feedback } => {
            v.extend([
                "review".to_string(),
                id.to_string(),
                format!("--rework={feedback}"),
            ]);
        }
        Action::FixConflicts { id } => {
            v.extend(["merge".to_string(), id.to_string(), "--fix".into()]);
        }
        Action::RetryRun { id } => {
            v.extend(["review".to_string(), id.to_string(), "--retry".into()]);
        }
        Action::Publish {
            ids,
            all_approved,
            target,
            subject,
            drop: _,
        } => {
            push(target.name());
            v.extend(ids.iter().map(i64::to_string));
            flag(&mut v, *all_approved, "--all-approved");
            opt(&mut v, "--subject", subject);
        }
        Action::RunCampaign { name, count } => {
            v.extend(["campaign".to_string(), "run".into(), name.clone()]);
            opt(&mut v, "--count", &count.map(|n| n.to_string()));
        }
        // A network call with no timeout: a job, so a front end does not wait on it.
        Action::MergePr { id } => v.extend(["merge".to_string(), id.to_string()]),
        Action::Sync { of, apply } => {
            push("sync");
            v.extend(of.projects.iter().cloned());
            tags(&mut v, &of.tags);
            // A job is approved; without `apply`, only the plan.
            flag(&mut v, !*apply, "--dry-run");
        }
        Action::Verify { of } => {
            push("verify");
            v.extend(of.projects.iter().cloned());
            tags(&mut v, &of.tags);
        }
        Action::ApproveRun { .. }
        | Action::ApproveRuns { .. }
        | Action::CloseRuns { .. }
        | Action::RejectRun { .. }
        | Action::AddReviewTime { .. }
        | Action::SettlePrs
        | Action::StartRunner
        | Action::StopJob { .. }
        | Action::ApproveJob { .. }
        | Action::StopWorkflow { .. }
        | Action::AddNote { .. }
        | Action::EditNote { .. }
        | Action::RemoveNote { .. }
        | Action::SetConfig { .. }
        | Action::ResetConfig { .. }
        | Action::AddRoot { .. }
        | Action::RemoveRoot { .. }
        | Action::SetAgentField { .. }
        | Action::RemoveAgent { .. }
        | Action::SetPreset { .. }
        | Action::RemovePreset { .. }
        | Action::ActivateRoute { .. }
        | Action::ProposeRoute { .. }
        | Action::AddCampaign { .. }
        | Action::RemoveCampaign { .. }
        | Action::ForgetProject { .. }
        | Action::SetTier { .. }
        | Action::Tag { .. }
        | Action::Prune { .. }
        | Action::FixTodo { .. }
        // Queued by `act` itself, with the project's path resolved.
        | Action::RefreshDeps { .. }
        | Action::FocusPane { .. }
        | Action::TakeOver { .. } => return None,
    }
    Some(v)
}

/// What a person's agent is told on taking over a run: the task, and the
/// earlier agent's instructions, which carry context such as a failing CI log.
/// A run that can be taken over. Seconds are added once an agent finishes, so
/// a failed run without them never started one and left nothing to take over.
fn taken_over(store: &Store, id: i64) -> Result<Run> {
    let run = store.run(id)?;
    if run.state == RunState::Failed && run.seconds.is_none() {
        let why = run.error.as_deref().unwrap_or("no reason recorded");
        return Err(format!(
            "run #{id} failed before its agent started ({why}); dispatch it again"
        )
        .into());
    }
    Ok(run)
}

/// `pma take-over <id>` under minos: the session in the run's room, held
/// until it ends. `T` queues this as a job.
pub fn take_over_in_room(store: &Store, id: i64) -> Result<String> {
    let run = taken_over(store, id)?;
    let prompt = take_over_prompt(&run.text, &run.prompt);
    crate::dispatch::take_over_in_room(store, &config(store)?, &run, &prompt)
}

fn take_over_prompt(task: &str, earlier: &str) -> String {
    format!(
        "An earlier agent worked on this task in this directory. Its change, if any, \
         is uncommitted. Read the diff, then wait for my instructions.\n\nTask: {task}\n\n\
         For context, the earlier agent was given the instructions below. They were \
         for it, not for you.\n\n<earlier-instructions>\n{earlier}\n</earlier-instructions>"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A job shows in a project's view when everything it names is in that
    /// project: several of its tasks too.
    /// A take-over carries the earlier instructions, so a fix-CI run's log
    /// reaches the person's agent.
    #[test]
    fn a_take_over_carries_the_earlier_instructions() {
        let p = take_over_prompt("fix CI: ci", "Workflow `ci`, run 9:\n\nassert failed");
        assert!(p.contains("Task: fix CI: ci"), "{p}");
        assert!(p.contains("Its change, if any, is uncommitted"), "{p}");
        assert!(p.contains("<earlier-instructions>\nWorkflow `ci`, run 9:\n\nassert failed\n</earlier-instructions>"), "{p}");
    }

    #[test]
    fn a_job_is_about_one_project_when_every_name_is() {
        let names = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(
            one_project(&names(&["a:5", "a:9", "a"])).as_deref(),
            Some("a")
        );
        assert_eq!(one_project(&names(&["a:5", "b:2"])), None);
        assert_eq!(one_project(&[]), None);
    }

    /// A shell is queued as the CLI command it is.
    #[test]
    fn a_shell_is_queued_as_pma_shell() {
        let a = Action::Shell {
            project: "p".into(),
        };
        assert_eq!(command_line(&a).expect("queued"), ["shell", "p"]);
        assert_eq!(
            project_of(&a).as_deref(),
            Some("p"),
            "in its project's view"
        );
    }

    /// Interactive dispatches over several projects become one job each.
    #[test]
    fn targets_group_by_project_in_order() {
        let names = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(
            by_project(names(&["b:ci", "a:4", "b:7", "a"])),
            [names(&["b:ci", "b:7"]), names(&["a:4", "a"])]
        );
    }

    /// A queued action's command line is one the CLI parses, with each flag
    /// spelled as the CLI spells it.
    #[test]
    fn queued_actions_name_their_cli_command() {
        let line = |a: Action| command_line(&a).expect("queued");
        let w = WorkerChoice {
            agent: None,
            model: Some("haiku".into()),
            preset: None,
        };
        assert_eq!(
            line(Action::Run {
                name: "fix-ci".into(),
                projects: vec!["spore".into()],
                tags: vec![],
                review: false,
                worktree: true,
                push: true,
                worker: WorkerChoice {
                    agent: Some("claude".into()),
                    model: Some("opus".into()),
                    preset: None,
                },
            }),
            [
                "run",
                "fix-ci",
                "spore",
                "--worktree",
                "--push",
                "--worker=claude:opus"
            ]
        );
        assert_eq!(
            line(Action::WorkflowRun {
                name: "review-fix".into(),
                projects: vec!["argdec".into()],
                tag: None,
                instance: Some(3),
                set: vec!["breadth=5".into()],
                approve: Some("abc".into()),
                unattended: false,
                local: true,
                cap: vec![],
                worker: w.clone(),
            }),
            [
                "workflow",
                "run",
                "review-fix",
                "argdec",
                "--instance=3",
                "--set=breadth=5",
                "--approve=abc",
                "--local",
                "--model=haiku"
            ]
        );
        assert_eq!(
            line(Action::Dispatch {
                targets: vec![],
                tags: vec!["py".into()],
                auto: true,
                count: Some(2),
                retry: false,
                worker: w.clone(),
                prompt: None,
                interactive: false,
                push: false,
            }),
            [
                "dispatch",
                "--tag=py",
                "--auto",
                "--count=2",
                "--model=haiku"
            ]
        );
        assert_eq!(
            line(Action::Publish {
                ids: vec![4],
                all_approved: false,
                target: publish::Target::Pr,
                subject: None,
                drop: None,
            }),
            ["pr", "4"]
        );
        assert_eq!(
            line(Action::Dispatch {
                targets: vec!["a:5".into()],
                tags: vec![],
                auto: false,
                count: None,
                retry: false,
                worker: WorkerChoice::default(),
                prompt: None,
                interactive: false,
                push: true,
            }),
            ["dispatch", "a:5", "--push"]
        );
    }

    /// A run refused before its agent started has nothing to take over; the
    /// refusal says why it failed.
    #[test]
    fn a_run_that_never_started_is_not_taken_over() {
        let dir = std::env::temp_dir().join(format!("pma-take-over-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let store = Store::open(&dir.join("p.db")).unwrap();
        let mut run = Run {
            project: "a".into(),
            state: RunState::Failed,
            error: Some("claude: Herdr.app is not running: start it and try again".into()),
            ..Run::default()
        };
        store.insert_run(&mut run).unwrap();
        // Recorded on failure, after the run was inserted.
        store.update_run(&run).unwrap();
        let err = act(&store, Action::TakeOver { id: run.id })
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("failed before its agent started (claude: Herdr.app is not running"),
            "{err}"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    /// A checkout deleted since the last full scan can be forgotten; one on
    /// disk, or one with an open run, cannot.
    #[test]
    fn only_a_deleted_project_is_forgotten() {
        let dir = std::env::temp_dir().join(format!("pma-forget-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let checkout = dir.join("a");
        std::fs::create_dir_all(&checkout).unwrap();
        let store = Store::open(&dir.join("p.db")).unwrap();
        store.set_tier("a", &checkout, Some(2)).unwrap();
        let forget = || act(&store, Action::ForgetProject { name: "a".into() });

        let err = forget().unwrap_err().to_string();
        assert!(err.contains("still under a root"), "{err}");

        std::fs::remove_dir_all(&checkout).unwrap();
        let mut run = Run {
            project: "a".into(),
            state: RunState::Ready,
            ..Run::default()
        };
        store.insert_run(&mut run).unwrap();
        let err = forget().unwrap_err().to_string();
        assert!(err.contains("runs still open"), "{err}");

        run.state = RunState::Rejected;
        store.update_run(&run).unwrap();
        let out = forget().unwrap();
        assert!(out.said[0].contains("a is forgotten"), "{:?}", out.said);
        assert!(out.said[0].contains("1 finished runs are kept"));
        assert!(store.project("a").unwrap().is_none());
        assert!(
            store
                .config_rows()
                .unwrap()
                .iter()
                .all(|(k, _)| !k.starts_with("projects.a."))
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    /// The projects tab lists failing CI only while a workflow fails.
    #[test]
    fn failing_ci_shows_only_when_a_workflow_fails() {
        let dir = std::env::temp_dir().join(format!("pma-ci-pane-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut store = Store::open(&dir.join("p.db")).unwrap();
        let mut facts = crate::scan::Facts {
            name: "a".into(),
            path: dir.clone(),
            slug: None,
            todo: None,
            todo_unread: false,
            dirty: 0,
            pma_branches: vec![],
            ahead: None,
            behind: None,
            last_activity: None,
            ci: crate::scan::Ci::Passing,
            ci_runs: vec![],
            ci_alone: vec![],
            ci_seen: vec![],
            ci_pending: vec![],
            lock_at: None,
            deps: None,
            faults: vec![],
            ci_read: true,
            held: false,
            stamp: String::new(),
        };
        let titles = |store: &Store| {
            let q = Query::Status {
                of: Selection::default(),
                explain: false,
                all: true,
            };
            match crate::screen::screen(query(store, q).unwrap()).body {
                crate::screen::Body::Panes(p) => p.into_iter().map(|p| p.title).collect::<Vec<_>>(),
                b => panic!("{b:?}"),
            }
        };
        store.save_scan(&[facts.clone()], true, 1000).unwrap();
        assert_eq!(titles(&store), ["Projects, worst first"]);
        facts.ci = crate::scan::Ci::Failing(vec!["test".into()]);
        store.save_scan(&[facts], true, 2000).unwrap();
        assert_eq!(titles(&store), ["Projects, worst first", "Failing CI"]);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// A watch sees a commit by another connection, and names the runs that
    /// reached review or left it; what it saw first is not news.
    #[test]
    fn a_watch_names_runs_that_reach_review() {
        let dir = std::env::temp_dir().join(format!("pma-watch-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("p.db");
        let writer = Store::open(&path).unwrap();
        let mut run = Run {
            project: "p".into(),
            task_key: "k".into(),
            text: "Fix it".into(),
            agent: "claude".into(),
            repo: PathBuf::from("/r"),
            worktree: PathBuf::from("/w"),
            state: RunState::Running,
            ..Run::default()
        };
        writer.insert_run(&mut run).unwrap();

        let reader = Store::open(&path).unwrap();
        let mut watch = Watch::new(&reader).unwrap();
        assert!(watch.busy);
        assert_eq!(
            watch.poll(&reader).unwrap(),
            None,
            "nothing committed since"
        );

        run.state = RunState::Ready;
        writer.update_run(&run).unwrap();
        let moved = watch.poll(&reader).unwrap().expect("a commit was seen");
        assert_eq!(moved.len(), 1);
        assert_eq!(
            (moved[0].kind, moved[0].id, moved[0].state.as_str()),
            ("run", 1, "ready")
        );
        assert_eq!(moved[0].project, "p");
        assert!(!watch.busy);

        // A new run starting is a change, but not a notice.
        let mut second = Run {
            state: RunState::Running,
            ..run.clone()
        };
        writer.insert_run(&mut second).unwrap();
        assert_eq!(watch.poll(&reader).unwrap(), Some(Vec::new()));
        assert!(watch.busy);

        // A staged run says what comes next.
        run.state = RunState::Staged;
        writer.update_run(&run).unwrap();
        let moved = watch.poll(&reader).unwrap().expect("a commit was seen");
        assert_eq!(moved.len(), 1);
        assert!(
            moved[0].line().contains("staged in its clone, commit next"),
            "{}",
            moved[0].line()
        );

        // An agent waiting on a person is news each time it starts to wait,
        // and the notice's row still offers what a running run does.
        writer.set_agent_state(second.id, "blocked").unwrap();
        let moved = watch.poll(&reader).unwrap().expect("a commit was seen");
        assert_eq!(moved.len(), 1);
        assert_eq!(moved[0].id, second.id);
        assert!(moved[0].line().contains("needs you"));
        assert!(screen::fits(crate::keys::Act::OpenPane, &moved[0].pick()));
        assert_eq!(
            Watch::new(&reader).unwrap().poll(&reader).unwrap(),
            None,
            "one already blocked at the first look is no news"
        );
        writer.set_agent_state(second.id, "working").unwrap();
        assert_eq!(watch.poll(&reader).unwrap(), Some(Vec::new()));
        writer.set_agent_state(second.id, "blocked").unwrap();
        assert_eq!(watch.poll(&reader).unwrap().unwrap().len(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
