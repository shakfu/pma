//! pma: portfolio maintenance across many repositories.
//!
//! Design: `docs/dev/design.md`.

use pma_core::{
    api, class, config, context, dates, deps, dispatch, history, jobs, next, pass, progress,
    projects, publish, rank, report, report_runs, route, scan, screen, script, store, sync, todo,
    watch, worker, workflow,
};
use pma_tui::{choose, tui};

mod mcp;
mod run;

use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Instant;

use clap::{CommandFactory, FromArgMatches, Parser, Subcommand};

use api::{Action, Query, Selection, View, has_run, select, whoami};
use config::Config;
use context::Context;
use store::{Result, RunState, Session, Store};
use todo::Priority;

/// The commands, in the order someone reaching for one would look. Generated
/// against clap's own list, so a command missing from here is a test failure
/// rather than a command missing from the help.
const GROUPS: [(&str, &[&str]); 7] = [
    (
        "The loop",
        &[
            "next",
            "run",
            "scan",
            "matrix",
            "dispatch",
            "review",
            "take-over",
            "close",
            "stage",
            "commit",
            "push",
            "pr",
            "merge",
        ],
    ),
    (
        "Tasks",
        &[
            "task", "lint", "prune", "stale", "sync", "note", "deps", "shell",
        ],
    ),
    (
        "Reading",
        &[
            "status", "history", "report", "usage", "tui", "web", "watch",
        ],
    ),
    (
        "Setup",
        &["root", "project", "config", "verify", "integrate"],
    ),
    ("Agents", &["agent", "preset", "route"]),
    ("Many at once", &["campaign", "workflow", "job"]),
    ("In words", &["ask", "chat", "mcp"]),
];

/// The template that leaves the command list to `grouped_commands`.
const HELP: &str = "\
{before-help}{about-with-newline}
{usage-heading} {usage}{after-help}
Options:
{options}";

/// One section per group, each command with the first line of its own help, so
/// there is one place a description is written.
fn grouped_commands(cmd: &clap::Command) -> String {
    let width = cmd
        .get_subcommands()
        .map(|s| s.get_name().len())
        .max()
        .unwrap_or(0);
    let mut out = String::new();
    for (heading, names) in GROUPS {
        if !out.is_empty() {
            out.push('\n');
        }
        out.push_str(heading);
        out.push('\n');
        for name in names {
            let Some(sub) = cmd.get_subcommands().find(|s| s.get_name() == *name) else {
                continue;
            };
            let about = sub
                .get_about()
                .map(|a| a.to_string())
                .unwrap_or_default()
                .lines()
                .next()
                .unwrap_or_default()
                .to_string();
            out.push_str(&format!("  {name:width$}  {about}\n"));
        }
    }
    out.push_str("\n`pma help <command>` explains one.\n");
    out
}

#[derive(Parser)]
#[command(name = "pma", version, about = "Maintain many projects from one place")]
struct Cli {
    /// With no command, `pma next`.
    #[command(subcommand)]
    command: Option<Command>,
    /// Every project, ignoring the one the cwd or `$PMA_PROJECT` names.
    #[arg(short = 'A', long, global = true)]
    all_projects: bool,
    /// Print the view as JSON, for a script or an agent. Read commands only;
    /// what a command says besides goes to standard error.
    #[arg(long, global = true)]
    json: bool,
}

/// Set once from `--json`, before the command runs.
static JSON: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

fn json_out() -> bool {
    JSON.load(std::sync::atomic::Ordering::Relaxed)
}

/// Whether `command` prints a view `--json` can encode. Checked before it
/// runs, so a command that would act is refused rather than run unencoded.
fn reads_json(command: &Command) -> bool {
    match command {
        Command::Next { .. }
        | Command::Matrix { .. }
        | Command::Status { html: None, .. }
        | Command::Stale { .. }
        | Command::Task { .. }
        | Command::Report { .. }
        | Command::Watch { .. }
        | Command::Note { action: None }
        | Command::Workflow {
            action: None | Some(WorkflowAction::Status { .. }),
        }
        | Command::Campaign {
            action: None | Some(CampaignAction::Show { .. }),
        }
        | Command::Project {
            action: Some(ProjectAction::Show { .. }),
        }
        | Command::Job {
            action: None | Some(JobAction::Log { .. }),
        } => true,
        Command::Review {
            ids,
            approve,
            reject,
            rework,
            retry,
            minutes,
            confirm,
            ..
        } => {
            ids.len() <= 1
                && !(*approve || *reject || *retry || confirm.yes || confirm.dry_run)
                && rework.is_none()
                && minutes.is_none()
        }
        _ => false,
    }
}

/// Whether to go ahead with what cannot be undone. Design:
/// `docs/dev/cli-context.md`.
#[derive(clap::Args, Debug, Clone, Copy, Default)]
struct Confirm {
    /// Go ahead without asking.
    #[arg(short = 'y', long)]
    yes: bool,
    /// Show what would happen, and change nothing.
    #[arg(short = 'd', long, conflicts_with = "yes")]
    dry_run: bool,
}

impl Confirm {
    /// Asks whether to do `what`, after its plan is printed. A job is
    /// approved: whoever queued it confirmed. With no terminal, refuses.
    fn approve(self, what: &str) -> Result<bool> {
        use std::io::{BufRead, IsTerminal, Write};
        if self.dry_run {
            println!("dry run; nothing changed");
            return Ok(false);
        }
        if self.yes || jobs::current().is_some() {
            return Ok(true);
        }
        if !std::io::stdin().is_terminal() {
            return Err(
                format!("{what}: no terminal to ask on; -y goes ahead, -d previews").into(),
            );
        }
        eprint!("{what}? [y/N] ");
        std::io::stderr().flush()?;
        let mut line = String::new();
        std::io::stdin().lock().read_line(&mut line)?;
        let yes = matches!(line.trim(), "y" | "Y" | "yes");
        if !yes {
            println!("cancelled; nothing changed");
        }
        Ok(yes)
    }
}

#[derive(Subcommand)]
enum Command {
    /// Check TODO.md files against the format.
    ///
    /// Each path is a TODO.md file or a directory containing one. A directory's
    /// subdirectories are not searched: a project's task file is its root
    /// TODO.md. Exits 1 when any file has errors or cannot be read; warnings
    /// alone exit 0.
    Lint {
        /// Files, directories or project names; defaults to the current
        /// directory.
        paths: Vec<PathBuf>,
        /// Give each open item with no id one, which keeps an item's identity
        /// when its text changes: `- [ ] text ^k3f9q`.
        #[arg(long)]
        ids: bool,
        /// Rewrite the mechanical errors: the title, a section heading, a
        /// plain bullet or an odd checkbox where an item belongs. Dates, issue
        /// numbers,
        /// duplicates and fences stay for you.
        #[arg(long, conflicts_with = "ids")]
        fix: bool,
        /// With --ids or --fix. The edits stay uncommitted.
        #[command(flatten)]
        confirm: Confirm,
    },
    /// Remove finished items and `Done` sections.
    ///
    /// Each path is a TODO.md file or a directory containing one, whose
    /// subdirectories are not searched. A file with lint errors is skipped. Edits stay uncommitted; it asks first only to remove text that `HEAD` lacks.
    Prune {
        /// Files, directories or project names; defaults to the current
        /// directory.
        paths: Vec<PathBuf>,
        #[command(flatten)]
        confirm: Confirm,
    },
    /// Directories whose git repos are projects.
    Root {
        #[command(subcommand)]
        action: Option<RootAction>,
    },
    /// A project's record: its tier, its tags, or its removal.
    Project {
        #[command(subcommand)]
        action: Option<ProjectAction>,
    },
    /// List a setting, show one, or set one, in `settings.toml`.
    Config {
        /// A setting such as `tiers.2` or `signals.ci`; omit to list all.
        key: Option<String>,
        /// The new value; omit to show the current one.
        value: Option<String>,
        /// Restore the default for KEY.
        #[arg(long, requires = "key", conflicts_with = "value")]
        reset: bool,
    },
    /// Read TODO.md, git state and CI into the database.
    ///
    /// Only the TODO.md at a repository's root is read; one in a subdirectory
    /// is not a task file. With no names, scans every project and marks those no longer found as
    /// absent, keeping their records.
    Scan {
        /// Project names; defaults to every project.
        projects: Vec<String>,
        /// Also select every project carrying this tag; repeatable.
        #[arg(long = "tag", value_name = "TAG")]
        tags: Vec<String>,

        /// Skip GitHub; CI is recorded as unknown.
        #[arg(long)]
        offline: bool,
        /// Also measure outdated dependencies (cargo, uv, go, npm, pnpm); seconds per
        /// project. Without it, the last measurement is kept.
        #[arg(long, conflicts_with = "offline")]
        deps: bool,
    },
    /// Tasks for agents, and what waits on you. The default.
    ///
    /// Agents' tasks are listed in the order `pma dispatch --auto` takes
    /// them. Yours are runs to review, publish or merge, then critical or urgent
    /// tasks no agent may take. `pma` alone runs this.
    Next {
        /// Limit to these projects.
        projects: Vec<String>,
        /// Also select every project carrying this tag; repeatable.
        #[arg(long = "tag", value_name = "TAG")]
        tags: Vec<String>,
        /// Show every row instead of the top `quadrant_limit` of each list.
        #[arg(long)]
        all: bool,
    },
    /// Every tiered project's tasks, ranked, in one view.
    Matrix {
        /// Limit to these projects.
        projects: Vec<String>,
        /// Also select every project carrying this tag; repeatable.
        #[arg(long = "tag", value_name = "TAG")]
        tags: Vec<String>,

        /// Show one quadrant: q1, q2, q3 or q4.
        #[arg(short, long, value_parser = parse_quadrant)]
        quadrant: Option<rank::Quadrant>,
        /// Show every task instead of the top `quadrant_limit`.
        #[arg(long)]
        all: bool,
    },
    /// Projects worst first, by what needs attention.
    ///
    /// Each tiered project is placed by the worst state it is in: failing CI,
    /// git settings changed, git unreadable, CI unknown, unpublished work,
    /// unpublished unknown, critical items, TODO unreadable, TODO lint, stale
    /// deps, scan partial, then idle. Tier breaks ties.
    Status {
        /// Limit to these projects.
        projects: Vec<String>,
        /// Also select every project carrying this tag; repeatable.
        #[arg(long = "tag", value_name = "TAG")]
        tags: Vec<String>,

        /// Name every state each project is in, and what put it there.
        #[arg(long)]
        explain: bool,
        /// Include untiered projects, ranked as tier 5.
        #[arg(long)]
        all: bool,
        /// Write the view, with the latest scan's changes and the recent
        /// scans, to FILE as a self-contained HTML page.
        #[arg(long, value_name = "FILE", conflicts_with = "explain")]
        html: Option<PathBuf>,
    },
    /// Past scans, or what one scan changed.
    ///
    /// Each scan records every project's state and what changed since the
    /// scan before: items opened and closed, CI failing or passing again, a
    /// fault found or mended, a project new or absent.
    History {
        /// A scan's number, to list what it changed; the latest with `last`.
        scan: Option<String>,
        /// How many scans to list.
        #[arg(short = 'n', long, default_value_t = 20)]
        count: usize,
    },
    /// Run a review, a CI fix or an upgrade over projects, by name.
    ///
    /// Bare, it lists the names. A review runs to the end and prints what it
    /// found. `fix-ci` and `deps-upgrade` write each edit that passes verify
    /// into the clone, unstaged. A target is a project's
    /// name or its path. `--all` and `--tag` show the plan and ask
    /// before running it. A review asks `claude` for its strongest model unless `-w`, a
    /// route or a default preset names another.
    Run {
        /// What to run; omit to list the names.
        name: Option<String>,
        /// Projects, by name or path.
        targets: Vec<String>,
        /// Every scanned project; for `fix-ci` and `deps-upgrade`, every one
        /// with the signal at the last scan.
        #[arg(long)]
        all: bool,
        /// Every project carrying this tag; repeatable.
        #[arg(long = "tag", value_name = "TAG")]
        tags: Vec<String>,
        /// The worker, and optionally its model: `claude` or `claude:haiku`.
        #[arg(short = 'w', long, value_name = "AGENT[:MODEL]")]
        worker: Option<String>,
        /// Set a workflow parameter: `--set breadth=5`. Repeatable.
        #[arg(long = "set", value_name = "NAME=VALUE")]
        set: Vec<String>,
        /// `-y` runs a bulk selection without asking; `-d` shows what would
        /// run and its worst case.
        #[command(flatten)]
        confirm: Confirm,
        /// With `--worktree`, or `workspace = worktree`: leave each edit of
        /// `fix-ci` and `deps-upgrade` in `pma review` instead of writing it
        /// into the clone. A run in the clone waits in `pma review` either
        /// way.
        #[arg(long)]
        review: bool,
        /// Edit in a worktree of the remote default branch rather than in
        /// the clone, whatever `pma config workspace` says.
        #[arg(long)]
        worktree: bool,
        /// Approve each run whose recorded gates are clean and push it; the
        /// rest wait in `pma review`.
        #[arg(long)]
        push: bool,
    },
    /// Run an agent on tasks, each in its own worktree.
    ///
    /// A target is `project:line`, a TODO.md line from the last scan,
    /// `project:ci` for failing CI, `project:deps` for outdated dependencies,
    /// `project:critical` and the other headings, or `project:q1` to
    /// `project:q4`. A bare `project` opens its tasks in a list. Blocks until
    /// every agent has finished.
    Dispatch {
        /// Targets; with --auto, projects to draw from.
        targets: Vec<String>,
        /// The agent to run; defaults to `pma config agent`.
        #[arg(short = 'a', long)]
        agent: Option<String>,
        /// The model to ask it for; defaults to the agent's own.
        #[arg(short = 'm', long)]
        model: Option<String>,
        /// A named preset; `-a` or `-m` beside it wins.
        #[arg(short = 'p', long)]
        preset: Option<String>,
        /// With --auto, also draw from every project carrying this tag;
        /// repeatable.
        #[arg(long = "tag", value_name = "TAG", requires = "auto")]
        tags: Vec<String>,
        /// Draw eligible tasks in matrix order: the ci and deps signals,
        /// and items tagged #agent.
        #[arg(long)]
        auto: bool,
        /// With --auto, how many tasks; defaults to `max_parallel`.
        #[arg(short = 'n', long, requires = "auto")]
        count: Option<usize>,
        /// Clear the named target's consumed attempts and dispatch it again.
        #[arg(long, conflicts_with = "auto")]
        retry: bool,
        /// Start from each clone's working tree, never the remote, and write
        /// each edit that passes verify into the clone as unstaged changes;
        /// one that fails is discarded, its patch kept. Worktree runs only:
        /// a clone run already edits the clone, and waits there for review.
        #[arg(long)]
        local: bool,
        /// Edit in a worktree of the remote default branch rather than in
        /// the clone, whatever `pma config workspace` says.
        #[arg(long)]
        worktree: bool,
        /// Approve each run whose recorded gates are clean and push it; the
        /// rest wait in `pma review`.
        #[arg(long, conflicts_with = "local")]
        push: bool,
        /// Run `claude` for you to drive in a herdr pane, not headless. It
        /// needs `pma integrate herdr`, `herdr-app` or `rex`, and reports no cost or
        /// summary.
        #[arg(long, conflicts_with = "push")]
        interactive: bool,
        /// One run per task named. Without it, the TODO.md items named in one
        /// project are one run, a bundle, reviewed and published together.
        #[arg(long, conflicts_with = "auto")]
        separate: bool,
        /// Run an agent over the one project named with this prompt, in
        /// place of a task: `pma dispatch cynn --prompt "audit error
        /// handling"`. Reviewed and published as any run; nothing is ticked.
        #[arg(long, conflicts_with_all = ["auto", "separate"], value_name = "TEXT")]
        prompt: Option<String>,
        /// Queue the command and return at once; `pma job` follows it.
        #[arg(long)]
        detach: bool,
    },
    /// Runs awaiting a decision; show one, or act on it.
    Review {
        #[command(flatten)]
        confirm: Confirm,
        /// Run ids; omit to list runs. Several are allowed with --approve.
        ids: Vec<i64>,
        /// Mark ready runs for `pma pr` or `pma push`.
        #[arg(long, requires = "ids", conflicts_with_all = ["reject", "rework"])]
        approve: bool,
        /// Remove the run's worktree and branch.
        #[arg(long, requires = "ids", conflicts_with = "rework")]
        reject: bool,
        /// With --reject, accept hooks or git settings the run found changed
        /// as your own. Without it, such a run is rejected once they are
        /// restored.
        #[arg(long, requires = "reject")]
        keep_git_changes: bool,
        /// With --reject, the check or the machine failed, not the agent. The
        /// run is left out of the accepted share and uses no attempt.
        #[arg(long, requires = "reject")]
        infra: bool,
        /// Run the agent again in the same worktree with this feedback.
        #[arg(long, requires = "ids", value_name = "FEEDBACK")]
        rework: Option<String>,
        /// Reject a failed run and dispatch its task again, with the same
        /// agent and model, its used attempts reset.
        #[arg(long, requires = "ids", conflicts_with_all = ["approve", "reject", "rework"])]
        retry: bool,
        /// Minutes spent reviewing, added to the total of each run named.
        #[arg(long, requires = "ids", value_name = "N")]
        minutes: Option<u32>,
        /// With --approve on a bundle, the items left open, by the numbers
        /// `pma review <id>` shows: `--drop 2,3`.
        #[arg(
            long,
            requires = "approve",
            value_delimiter = ',',
            value_name = "N,..."
        )]
        drop: Vec<usize>,
    },
    /// One task in full, as Enter opens it in the TUI and web.
    ///
    /// Its description, placement, who may take it, and the runs holding it.
    /// `myproject:12` is TODO.md line 12; `myproject:ci` the CI signal.
    Task {
        /// `project:line` or `project:ci`, as `pma dispatch` names it.
        target: String,
    },
    /// Open items by age, oldest first.
    Stale {
        /// Limit to these projects.
        projects: Vec<String>,
        /// Also select every project carrying this tag; repeatable.
        #[arg(long = "tag", value_name = "TAG")]
        tags: Vec<String>,
        /// How many to show; defaults to `quadrant_limit`.
        #[arg(short = 'n', long)]
        count: Option<usize>,
    },
    /// Which tabs, panes and acts the TUI and web were used for.
    ///
    /// Reads the usage log (`usage_log` in settings). It holds no project
    /// names, so it can be shared as printed.
    Usage {
        /// Days back to read.
        #[arg(long, default_value_t = 30)]
        since: i64,
    },
    /// One task across many repositories.
    Campaign {
        #[command(subcommand)]
        action: Option<CampaignAction>,
    },
    /// Which worker and how much autonomy, per kind of task.
    ///
    /// Propose a revision, put one into effect, or replay a candidate over the
    /// runs already recorded.
    Route {
        #[command(subcommand)]
        action: Option<RouteAction>,
    },
    /// A graph of agents over a project.
    ///
    /// Read a document, store a revision, or put one into effect.
    Workflow {
        #[command(subcommand)]
        action: Option<WorkflowAction>,
    },
    /// A named worker, model and configuration.
    ///
    /// List them, name one, or make one the default.
    Preset {
        #[command(subcommand)]
        action: Option<PresetAction>,
    },
    /// The workers `pma dispatch` can run.
    Agent {
        #[command(subcommand)]
        action: Option<AgentAction>,
    },
    /// What dispatching produced: outcomes, cost, time.
    Report {
        /// Group by `project`, `class` or `agent`. Default: class.
        #[arg(long, value_name = "DIMENSION")]
        by: Option<String>,
    },
    /// Run each project's check where a dispatch would.
    ///
    /// Checks out the head of the remote default branch in a fresh worktree
    /// and runs the verify command there, under the agent's environment. The
    /// result is what the next dispatch at that commit reads as its base.
    Verify {
        /// Project names.
        projects: Vec<String>,
        /// Also select every project carrying this tag; repeatable.
        #[arg(long = "tag", value_name = "TAG")]
        tags: Vec<String>,
    },
    /// Open a pull request for each approved run named.
    ///
    /// Commits the run, pushes its `pma/` branch and opens a pull request
    /// against the default branch. The run stays `pr-open`, holding its task,
    /// until the pull request is merged (`merged`) or closed without merging
    /// (`closed`); `pma review` and `pma dispatch` read that from GitHub.
    Pr {
        #[command(flatten)]
        confirm: Confirm,
        /// Run ids, as `pma review` lists them.
        #[arg(required_unless_present = "all_approved")]
        ids: Vec<i64>,
        /// Every approved run instead of named ones.
        #[arg(long, conflicts_with = "ids")]
        all_approved: bool,
    },
    /// Merge a run's open pull request, or fix its conflicts.
    ///
    /// With `--fix`, the agent resolves the conflicts with the default branch
    /// and the run returns to review. `pma pr` then updates the pull request.
    Merge {
        #[command(flatten)]
        confirm: Confirm,
        /// Run id, as `pma review` lists it.
        id: i64,
        /// Resolve the pull request's conflicts instead of merging.
        #[arg(long)]
        fix: bool,
    },
    /// Write each run named into its clone's index, for review.
    ///
    /// Takes a ready or approved run: staging is the review, so no approval
    /// is needed. The clone must be at the run's base with nothing staged.
    /// The item is marked done in `TODO.md`, the worktree is removed, and the
    /// run becomes `staged`. `git diff --cached` shows the change.
    Stage {
        /// Run ids, as `pma review` lists them.
        #[arg(required_unless_present = "all_approved")]
        ids: Vec<i64>,
        /// Every approved run instead of named ones.
        #[arg(long, conflicts_with = "ids")]
        all_approved: bool,
    },
    /// Commit each run named in its clone, staging it first.
    ///
    /// Takes a staged run, or an approved one. The run becomes `committed`.
    Commit {
        /// Run ids, as `pma review` lists them.
        #[arg(required_unless_present = "all_approved")]
        ids: Vec<i64>,
        /// Every approved run instead of named ones.
        #[arg(long, conflicts_with = "ids")]
        all_approved: bool,
        /// The commit's subject line, for one run; the task text by default.
        #[arg(long, conflicts_with = "all_approved")]
        subject: Option<String>,
    },
    /// Push each run named to the default branch, committing first.
    ///
    /// Takes a committed, staged or approved run. Pushes the run's commit
    /// only, never other local commits; git refuses it when origin has moved
    /// past the run's base. The run becomes `pushed`.
    Push {
        #[command(flatten)]
        confirm: Confirm,
        /// Run ids, as `pma review` lists them.
        #[arg(required_unless_present = "all_approved")]
        ids: Vec<i64>,
        /// Every approved run instead of named ones.
        #[arg(long, conflicts_with = "ids")]
        all_approved: bool,
        /// Approve each ready run named first, as `u` does. A bundle needs
        /// `--drop`, or `pma review <id> --approve` when every item is done.
        #[arg(long, conflicts_with = "all_approved")]
        approve: bool,
        /// With --approve on a bundle, the items left open, as `pma review`
        /// numbers them.
        #[arg(long, value_delimiter = ',', requires = "approve")]
        drop: Vec<usize>,
    },
    /// End a run and leave your files as they are.
    ///
    /// For a change that already landed, or a clone that has moved on, where a
    /// rejection would refuse. The run is left out of the accepted share and
    /// uses no attempt. A worktree run's worktree is still removed.
    Close {
        #[command(flatten)]
        confirm: Confirm,
        /// Run ids, as `pma review` lists them.
        #[arg(required = true)]
        ids: Vec<i64>,
    },
    /// Where agents run: herdr, herdr-app, rex, minos or none
    ///
    /// Bare, it says which is on; one at a time. Under `herdr`, `herdr-app`
    /// or `rex`, each run gets a tab in a `pma: <project>` workspace. Under `minos`, each
    /// run gets a room where a person reads and corrects it between turns, and
    /// `I` and `T` are driven from the room. With no server, an unattended
    /// run goes on without a pane or room and warns.
    Integrate {
        /// `herdr` (the TUI's server), `herdr-app` (Herdr.app over
        /// herdr-core), `rex`, `minos` or `none`.
        name: Option<String>,
        /// Turn the one named off.
        #[arg(long, requires = "name")]
        off: bool,
    },
    /// Open an interactive agent on a finished run's directory.
    ///
    /// Under `herdr`, `herdr-app` or `rex`, in a tab, as `T` does. Under `minos`, in
    /// the run's room, held here until the agent exits; `T` queues this as a
    /// job. An edit made there changes the run: read it again before approving.
    TakeOver {
        /// The run's id, as `pma review` lists it.
        id: i64,
    },
    /// Renders a headless agent's output, in the pane it runs in.
    #[command(hide = true)]
    PaneView,
    /// Closes a pane if the `pma` that opened it dies.
    #[command(hide = true)]
    PaneStop {
        owner: u32,
        status: PathBuf,
        pane: String,
    },
    /// Dependency locks.
    Deps {
        #[command(subcommand)]
        action: DepsAction,
    },
    /// Portfolio notes, which belong to no one project.
    Note {
        #[command(subcommand)]
        action: Option<NoteAction>,
    },
    /// Ask claude to do something in pma, and print its answer.
    ///
    /// claude gets pma's MCP tools and no others: it reads views, scans,
    /// dispatches, verifies and reworks, and is refused anything that
    /// publishes, discards or reconfigures, which it hands back as a command
    /// for you. Runs the default agent, which must be claude. The cost goes to
    /// standard error.
    Ask {
        /// The request; the words are joined by spaces.
        #[arg(required = true)]
        request: Vec<String>,
        /// The most it may spend, in dollars.
        #[arg(long, default_value_t = 1.0)]
        budget: f64,
    },
    /// Talk to claude about pma, with the tools `pma ask` gives it.
    Chat {
        /// The first message; the words are joined by spaces.
        request: Vec<String>,
    },
    /// Serve pma's views and actions as MCP tools, on stdio.
    ///
    /// Three tools: `read` a view, `act` on a row, and `job` to follow or wait
    /// on a queued job. Acts that publish, discard or reconfigure are refused
    /// with the command a person runs. Add it to an agent as a stdio server:
    /// `claude mcp add pma -- pma mcp`.
    Mcp,
    /// Every view and action, in the terminal.
    Tui,
    /// The same views and actions, in a local browser.
    ///
    /// Listens on 127.0.0.1 at a random port behind a token made for this
    /// launch, and opens the page. Runs until Ctrl-C.
    #[cfg(feature = "web")]
    Web {
        /// Print the address rather than opening a browser.
        #[arg(long)]
        no_open: bool,
        /// Open the page as an app window in Chrome or Chromium, with no
        /// browser controls.
        #[arg(long, conflicts_with = "no_open")]
        app: bool,
        /// Listen on this port rather than one the kernel picks, so an SSH
        /// forward can name it: `ssh -L 9000:127.0.0.1:9000 host`.
        #[arg(long, default_value_t = 0)]
        port: u16,
    },
    /// Commands queued with `--detach`, newest first.
    ///
    /// `pma job log <id>` prints one's output, `pma job stop <id>` ends one,
    /// and `pma job approve <id>` runs the plan a job stopped at.
    Job {
        #[command(subcommand)]
        action: Option<JobAction>,
    },
    /// A shell in a project's clone, for a fix by hand.
    ///
    /// In a herdr pane, Herdr.app tab or Rex window under `pma integrate`, else on this
    /// terminal.
    /// When it ends the project is re-read, so an unstaged edit shows at once.
    Shell {
        /// The project's name; defaults to the one you are in.
        project: Option<String>,
    },
    /// What running agents are doing, read from their logs.
    ///
    /// Redraws every 2 seconds until no job or agent is left running, or
    /// prints once with --once.
    Watch {
        #[arg(long)]
        once: bool,
    },
    /// Run queued jobs until none is left. `--detach` starts it.
    #[command(hide = true)]
    Runner,
    /// Mirror `Critical` items to GitHub Issues.
    ///
    /// Opens an issue per Critical item and writes `gh:N` into its line,
    /// marks items done when their issue is closed, keeps issue titles and
    /// the `pma:critical` label in line with TODO.md, and lists open issues
    /// by other people that no item links. TODO.md edits stay uncommitted.
    Sync {
        /// Limit to these projects; defaults to every scanned project.
        projects: Vec<String>,
        /// Also select every project carrying this tag; repeatable.
        #[arg(long = "tag", value_name = "TAG")]
        tags: Vec<String>,
        #[command(flatten)]
        confirm: Confirm,
    },
}

#[derive(Subcommand)]
enum JobAction {
    /// Print a job's output so far.
    Log { id: i64 },
    /// Stop a queued job, or kill a running one and its agents.
    Stop { id: i64 },
    /// Queue the approval of the plan a job stopped at.
    Approve { id: i64 },
}

#[derive(Subcommand)]
enum ProjectAction {
    /// One project: its state, its open tasks and its runs.
    Show {
        /// Defaults to the project you are in.
        name: Option<String>,
    },
    /// Set the tier of one project or many: 1 (most important) to 5, or `none`.
    ///
    /// `pma project` lists every project's tier.
    Tier {
        /// 1 to 5, or `none`.
        tier: String,
        /// Project directory names under a root; defaults to the project you
        /// are in.
        projects: Vec<String>,
    },
    /// Write every project's tier and tags to a file to edit in bulk.
    ///
    /// The extension picks the format: `.csv` holds one project per line as
    /// `name,tier,tag,tag`; `.json` holds a list of objects.
    Export {
        /// The file to write, ending `.csv` or `.json`.
        file: PathBuf,
    },
    /// Read tiers and tags back from an edited `export` file.
    ///
    /// A project the file leaves out keeps the tier and tags it has; a
    /// project it names gets exactly the tags in its row.
    Import {
        /// The file to read, ending `.csv` or `.json`.
        file: PathBuf,
        #[command(flatten)]
        confirm: Confirm,
    },
    /// Group projects with private tags. A project may carry several.
    ///
    /// Tags are kept in `settings.toml` and are never read from or written to
    /// GitHub. Commands that take project names also take `--tag`.
    Tag {
        #[command(subcommand)]
        action: Option<TagAction>,
    },
    /// Delete an absent project's record: its tasks, tags, attempt counters
    /// and campaign memberships.
    ///
    /// Only a project that no full scan can find is forgotten, since one that
    /// is still under a root returns on the next scan. Its runs are kept:
    /// their worktrees may still exist.
    Forget {
        /// The project's name, as `pma status` shows it.
        project: String,
        #[command(flatten)]
        confirm: Confirm,
    },
    /// Check out projects whose record exists but whose working tree does
    /// not, from the GitHub `owner/name` the last scan recorded, with
    /// `gh repo clone`.
    Clone {
        /// Project names.
        projects: Vec<String>,
        /// Every project with this tag; may repeat.
        #[arg(long = "tag", value_name = "TAG")]
        tags: Vec<String>,
        /// The root to clone into; needed when several are registered.
        #[arg(long)]
        root: Option<PathBuf>,
        #[command(flatten)]
        confirm: Confirm,
    },
}

#[derive(Subcommand)]
enum TagAction {
    /// Give projects a tag.
    Add {
        tag: String,
        /// Defaults to the project you are in.
        projects: Vec<String>,
    },
    /// Take a tag off projects.
    Rm {
        tag: String,
        /// Defaults to the project you are in.
        projects: Vec<String>,
    },
    /// List the projects carrying a tag.
    Show { tag: String },
}

#[derive(Subcommand)]
enum DepsAction {
    /// Move each lock in a directory within its declared constraints.
    ///
    /// Runs `cargo update`, `uv lock --upgrade`, `go get -u ./...` with
    /// `go mod tidy`, `npm update` or `pnpm update`, for each lock present. The `refresh` worker runs this in
    /// a dispatch's worktree, where the project's check decides what is kept.
    Refresh {
        /// The project directory; defaults to the project you are in.
        dir: Option<PathBuf>,
    },
}

#[derive(Subcommand)]
enum NoteAction {
    /// Add a note; the words are joined by spaces.
    Add {
        #[arg(required = true)]
        text: Vec<String>,
    },
    /// Replace a note's text.
    Edit {
        id: i64,
        #[arg(required = true)]
        text: Vec<String>,
    },
    /// Remove a note.
    Rm { id: i64 },
}

#[derive(Subcommand)]
enum RootAction {
    /// Add a directory: the git repos directly under it, or the directory
    /// itself if it is one, become projects.
    Add { dir: PathBuf },
    /// Remove a directory; the next full scan marks its projects absent.
    Rm {
        dir: PathBuf,
        #[command(flatten)]
        confirm: Confirm,
    },
}

fn parse_quadrant(s: &str) -> std::result::Result<rank::Quadrant, String> {
    rank::Quadrant::ALL
        .into_iter()
        .find(|q| format!("{q:?}").eq_ignore_ascii_case(s))
        .ok_or_else(|| "expected q1, q2, q3 or q4".into())
}

#[derive(Subcommand)]
enum CampaignAction {
    /// Define a campaign over a fixed set of projects.
    Add {
        name: String,
        /// The task, as every repository's agent will read it.
        text: String,
        /// The projects to apply it to.
        #[arg(long, value_delimiter = ',', required = true)]
        projects: Vec<String>,
        /// Extra prompt lines: acceptance, constraints, an example.
        #[arg(long, value_name = "TEXT")]
        describe: Option<String>,
        /// Maintenance class; default B. A- for `.github/**` work.
        #[arg(long)]
        class: Option<String>,
    },
    /// Show a campaign's members and what took them.
    Show { name: String },
    /// Dispatch the members that have no run.
    Run {
        name: String,
        /// How many to start; defaults to every remaining member.
        #[arg(short = 'n', long)]
        count: Option<usize>,
    },
    /// Remove a campaign. Its runs are untouched.
    Rm {
        name: String,
        #[command(flatten)]
        confirm: Confirm,
    },
}

#[derive(Subcommand)]
enum RouteAction {
    /// Store a policy document as a draft revision.
    Propose {
        /// A JSON policy file, or `-` for stdin.
        file: String,
        /// Who proposed it; defaults to the local user.
        #[arg(long)]
        by: Option<String>,
    },
    /// Put a revision into effect.
    Activate {
        revision: i64,
        /// Compute and record the route without applying it.
        #[arg(long)]
        shadow: bool,
        /// Who approved it; defaults to the local user.
        #[arg(long)]
        by: Option<String>,
    },
    /// Show what a candidate would have routed differently.
    Replay {
        /// A JSON policy file, `-` for stdin, or a stored revision number.
        file: String,
    },
    /// Print a revision's document.
    Show { revision: Option<i64> },
}

#[derive(Subcommand)]
enum PresetAction {
    /// Name a worker, a model and the arguments that configure it, replacing
    /// one of that name. An empty model leaves the worker its own.
    Set {
        name: String,
        agent: String,
        model: Option<String>,
        /// Arguments the worker's `{extra}` stands in for, such as
        /// `--thinking high`. Leading dashes are taken literally.
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// Make a preset the default, as `pma config preset` does.
    Use { name: String },
    /// Forget a preset. The worker it named is untouched.
    Rm {
        name: String,
        #[command(flatten)]
        confirm: Confirm,
    },
}

#[derive(Subcommand)]
enum WorkflowAction {
    /// Store a document as a draft revision, printing its worst case.
    Propose {
        /// A workflow file: JSON, or a Rhai script (`.rhai`) that builds one.
        file: String,
        /// Who proposed it; defaults to the local user.
        #[arg(long)]
        by: Option<String>,
    },
    /// Put a revision into effect, unless its worst case exceeds
    /// `workflow_budget`.
    Activate {
        revision: i64,
        /// Who approved it; defaults to the local user.
        #[arg(long)]
        by: Option<String>,
    },
    /// Print a revision's document, as `pma` read it.
    Show { revision: Option<i64> },
    /// What an instance did: each step's units, runs, cost and time, its
    /// runs, its cost against the revision's worst case, and its findings.
    Status { instance: i64 },
    /// Advance one pass of a workflow over a target, then exit. Nodes a rule
    /// decides run; nodes an agent decides are planned, priced and left for
    /// you to approve by the plan's id.
    ///
    /// An instance is frozen at the revision it started under, so activating
    /// another does not change a pass already under way. A node runs once
    /// every node before it has finished, so it sees its whole bag.
    Run {
        /// A workflow named by the revision in effect.
        name: String,
        /// What to run it over, in `pma dispatch`'s target syntax: `cynn`,
        /// `cynn:31`, `cynn:critical`, `cynn:ci`. The element type must be
        /// the one the workflow reads.
        projects: Vec<String>,
        /// Add every project carrying this tag.
        #[arg(long)]
        tag: Option<String>,
        /// Resume an instance instead of starting one.
        #[arg(long, value_name = "ID")]
        instance: Option<i64>,
        /// Set a declared parameter: `--set severity=high`. Repeatable. An
        /// instance records what it was given, so a replay reads the same.
        #[arg(long = "set", value_name = "NAME=VALUE")]
        set: Vec<String>,
        /// Plan and price the pass without running anything at all.
        #[arg(long)]
        dry_run: bool,
        /// Run the plan with this id, as the last pass or `--dry-run` printed
        /// it. A plan that has changed since is refused.
        #[arg(long, value_name = "PLAN")]
        approve: Option<String>,
        /// Approve each plan as it is reached and run until the instance
        /// finishes. `batch_budget` sizes each plan; the caps still hold.
        #[arg(long, conflicts_with_all = ["approve", "dry_run"])]
        unattended: bool,
        /// Work from each clone's `HEAD`, never the remote, and write each
        /// edit that passes verify into the clone as unstaged changes; one
        /// that fails is discarded. Recorded on the instance. Worktree runs
        /// only: a clone run edits the clone and waits there for review.
        #[arg(long, conflicts_with = "instance")]
        local: bool,
        /// Edit nodes run in worktrees of the remote default branch rather
        /// than in the clone, whatever `pma config workspace` says. Recorded
        /// on the instance.
        #[arg(long, conflicts_with = "instance")]
        worktree: bool,
        /// Queue the command and return at once; `pma job` follows it.
        #[arg(long, conflicts_with = "dry_run")]
        detach: bool,
        /// Raise a cap of a capped instance and resume it: `--cap
        /// max_units=80`. Repeatable; recorded on the instance.
        #[arg(long = "cap", value_name = "NAME=N", requires = "instance")]
        cap: Vec<String>,
        /// Run agent nodes with this worker, whatever a route names.
        #[arg(short = 'a', long)]
        agent: Option<String>,
        /// And this model. A cheap one is how to try a workflow out.
        #[arg(short = 'm', long)]
        model: Option<String>,
        /// A named preset; `-a` or `-m` beside it wins.
        #[arg(short = 'p', long)]
        preset: Option<String>,
    },
    /// Stop an instance: no further node runs. Runs it already made stand.
    Stop {
        /// The instance, as `pma workflow` lists it.
        instance: i64,
    },
    /// Print the runnable library as one document: `pma workflow library |
    /// pma workflow propose -`. Edit or merge it first to keep your own.
    Library,
    /// Read a document and print the worst case each workflow can cost.
    /// Nothing is stored and nothing runs.
    Check {
        /// A workflow file: JSON, or a Rhai script (`.rhai`) that builds one.
        /// `-` reads stdin as JSON.
        file: String,
        /// Size of the argument bag the estimate assumes.
        #[arg(long, default_value_t = 1, value_name = "N")]
        units: i64,
        /// Print the document a script built, instead of the estimate.
        #[arg(long)]
        emit_json: bool,
    },
}

#[derive(Subcommand)]
enum AgentAction {
    /// Set one field, creating the worker when `command` is set first.
    Set {
        name: String,
        /// One of: command, args, interactive-args, allow, parse,
        /// reports-cost, enforces-budget, sandbox, resumes, env.
        field: String,
        /// The value; for `args`, a JSON array such as `["-p","{prompt}"]`.
        value: String,
    },
    /// Print every field of one worker.
    Show { name: String },
    /// Remove a worker.
    Rm {
        name: String,
        #[command(flatten)]
        confirm: Confirm,
    },
}

/// `pma scan | head` exits as a shell tool does when `head` closes the pipe:
/// status 141 and no panic. A SIGPIPE default would also kill pma on a write
/// to an agent's or job's pipe, so only a print to stdout is caught.
fn quiet_on_closed_stdout() {
    let report = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let said = info
            .payload()
            .downcast_ref::<String>()
            .map(String::as_str)
            .unwrap_or("");
        if said.starts_with("failed printing to stdout") && said.contains("Broken pipe") {
            std::process::exit(141);
        }
        report(info)
    }));
}

fn main() -> ExitCode {
    quiet_on_closed_stdout();
    // The command list is grouped rather than alphabetical, which needs the
    // template and the list built before parsing.
    let command = with_here(Cli::command());
    let help = grouped_commands(&command);
    let matches = command.help_template(HELP).after_help(help).get_matches();
    let cli = match Cli::from_arg_matches(&matches) {
        Ok(cli) => cli,
        Err(e) => e.exit(),
    };
    let mut command = cli.command.unwrap_or(Command::Next {
        projects: Vec::new(),
        tags: Vec::new(),
        all: false,
    });
    if let Err(e) = contextualize(&mut command, cli.all_projects, &mut Here::default()) {
        eprintln!("pma: {e}");
        return ExitCode::FAILURE;
    }
    if cli.json {
        if !reads_json(&command) {
            eprintln!(
                "pma: --json applies to commands that only read; this one acts or prints no view"
            );
            return ExitCode::FAILURE;
        }
        JSON.store(true, std::sync::atomic::Ordering::Relaxed);
    }
    // What reads the task lists sees what the files say now.
    if matches!(
        command,
        Command::Next { .. }
            | Command::Matrix { .. }
            | Command::Status { .. }
            | Command::Task { .. }
            | Command::Dispatch { detach: false, .. }
    ) && let Err(e) = Store::open_default().and_then(|mut s| pma_core::refresh::changed(&mut s))
    {
        eprintln!("warning: projects not refreshed: {e}");
    }
    let result = match command {
        Command::Next {
            projects,
            tags,
            all,
        } => show_next(&projects, &tags, all),
        Command::Lint {
            paths,
            ids,
            fix,
            confirm,
        } => {
            return match (ids, fix) {
                (true, _) => add_ids(&paths, !confirm.dry_run),
                (_, true) => fix_todos(&paths, confirm),
                _ if confirm.yes || confirm.dry_run => {
                    eprintln!("pma: -y and -d need --ids or --fix");
                    ExitCode::FAILURE
                }
                _ => lint(&paths),
            };
        }
        Command::Prune { paths, confirm } => return prune(&paths, confirm),
        Command::Root { action } => root(action),
        Command::Project { action } => project_command(action),
        Command::Config { key, value, reset } => configure(key.as_deref(), value.as_deref(), reset),
        Command::Scan {
            projects,
            tags,
            offline,
            deps,
        } => run_scan(&projects, &tags, offline, deps),
        Command::Matrix {
            projects,
            tags,
            quadrant,
            all,
        } => show_matrix(&projects, &tags, quadrant, all),
        Command::Status {
            projects,
            tags,
            explain: _,
            all,
            html: Some(file),
        } => write_status_html(&projects, &tags, all, &file),
        Command::Status {
            projects,
            tags,
            explain,
            all,
            html: None,
        } => show_status(&projects, &tags, explain, all),
        Command::History { scan, count } => show_history(scan.as_deref(), count),
        Command::Run {
            name,
            targets,
            all,
            tags,
            worker,
            set,
            confirm,
            review,
            worktree,
            push,
        } => run::run(run::Request {
            name,
            targets,
            all,
            tags,
            worker,
            set,
            confirm,
            review,
            worktree,
            push,
        }),
        Command::Dispatch {
            detach: true,
            targets,
            ..
        } => Store::open_default().and_then(|store| jobs::enqueue(&store, &targets)),
        Command::Dispatch {
            targets,
            agent,
            model,
            preset,
            tags,
            auto,
            count,
            retry,
            local,
            worktree,
            push,
            interactive,
            separate,
            prompt,
            detach: false,
        } => overrides(agent, model, preset).and_then(|over| {
            run_dispatch(
                &targets,
                &tags,
                auto,
                count,
                retry,
                DispatchFlags {
                    separate,
                    interactive,
                    ..dispatch_flags(local, worktree, push)
                },
                &over,
                prompt.as_deref(),
            )
        }),
        Command::Review {
            ids, retry: true, ..
        } => match ids[..] {
            [id] => retry_run(id),
            _ => Err("--retry names one run".into()),
        },
        Command::Review {
            ids,
            approve,
            reject,
            keep_git_changes,
            infra,
            rework,
            minutes,
            drop,
            retry: false,
            confirm,
        } => {
            let asked = match (reject, confirm.yes || confirm.dry_run) {
                (true, _) => approve_runs("reject", &ids, false, None, confirm),
                // A plan run must not approve or rework.
                (false, true) => Err("-y and -d apply to --reject".into()),
                (false, false) => Ok(true),
            };
            gated(asked, || {
                run_review(
                    &ids,
                    approve,
                    reject,
                    keep_git_changes,
                    infra,
                    rework.as_deref(),
                    minutes,
                    &drop,
                )
            })
        }
        Command::Task { target } => match target.rsplit_once(':') {
            Some((project, _)) => show(Query::task(project, &target)),
            None => Err("name a task as `project:line` or `project:ci`".into()),
        },
        Command::Stale {
            projects,
            tags,
            count,
        } => show_stale(&projects, &tags, count),
        Command::Usage { since } => show_usage(since),
        Command::Campaign { action } => campaign_command(action),
        Command::Route { action } => route_command(action),
        Command::Workflow { action } => workflow_command(action),
        Command::Preset { action } => preset_command(action),
        Command::Agent { action } => agent_command(action),
        Command::Report { by } => run_report(by.as_deref()),
        Command::Pr {
            ids,
            all_approved,
            confirm,
        } => gated(
            approve_runs(
                "open a pull request for",
                &ids,
                all_approved,
                Some(publish::Target::Pr),
                confirm,
            ),
            || run_publish(&ids, all_approved, publish::Target::Pr, None),
        ),
        Command::Merge { id, fix, confirm } => {
            let asked = match (fix, confirm.yes || confirm.dry_run) {
                (true, true) => Err("-y and -d apply to a merge, not --fix".into()),
                (true, false) => Ok(true),
                (false, _) => {
                    approve_runs("merge the pull request of", &[id], false, None, confirm)
                }
            };
            gated(asked, || run_merge(id, fix))
        }
        Command::Stage { ids, all_approved } => {
            run_publish(&ids, all_approved, publish::Target::Stage, None)
        }
        Command::Commit {
            ids,
            all_approved,
            subject,
        } => run_publish(&ids, all_approved, publish::Target::Commit, subject),
        Command::Push {
            ids,
            all_approved,
            approve,
            drop,
            confirm,
        } => gated(
            approve_runs(
                "push",
                &ids,
                all_approved,
                // `--approve` takes a ready run, which a push alone refuses.
                (!approve).then_some(publish::Target::Push),
                confirm,
            ),
            || {
                let approve = approve.then_some(drop);
                run_publish_approving(&ids, all_approved, publish::Target::Push, None, approve)
            },
        ),
        Command::TakeOver { id } => (|| {
            let store = Store::open_default()?;
            let said = match api::config(&store)?.integration {
                config::Integration::Minos => vec![api::take_over_in_room(&store, id)?],
                _ => api::act(&store, Action::TakeOver { id })?.said,
            };
            said.iter().for_each(|s| println!("{s}"));
            Ok(())
        })(),
        Command::Close { ids, confirm } => {
            gated(approve_runs("close", &ids, false, None, confirm), || {
                run_close(&ids)
            })
        }
        Command::Integrate { name, off } => run_integrate(name.as_deref(), off),
        Command::PaneView => run_pane_view(),
        Command::PaneStop {
            owner,
            status,
            pane,
        } => {
            pma_core::herdr::guard_until(owner, &status, &pane);
            Ok(())
        }
        Command::Verify { projects, tags } => run_verify(&projects, &tags),
        Command::Sync {
            projects,
            tags,
            confirm,
        } => run_sync(&projects, &tags, confirm),
        Command::Deps {
            action: DepsAction::Refresh { dir },
        } => match dir {
            Some(dir) => deps::refresh(&dir).map_err(Into::into),
            None => Err("name a project directory, or run inside a project".into()),
        },
        Command::Note { action } => note(action),

        Command::Tui => run_tui(),
        #[cfg(feature = "web")]
        Command::Web { no_open, app, port } => run_web(no_open, app, port),
        Command::Job { action } => run_job(action),
        Command::Runner => jobs::run(),
        Command::Watch { once } => run_watch(once),
        Command::Ask { request, budget } => mcp::ask(&request.join(" "), budget),
        Command::Chat { request } => {
            mcp::chat(Some(request.join(" ")).filter(|r| !r.is_empty()).as_deref())
        }
        Command::Mcp => mcp::serve(),
        Command::Shell { project } => named(project).and_then(|p| api::shell(&p)),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("pma: {e}");
            ExitCode::FAILURE
        }
    }
}

/// Help that says what each command acts on here. The store is read only
/// when help is asked for.
fn with_here(command: clap::Command) -> clap::Command {
    let args: Vec<String> = std::env::args().collect();
    let asked =
        args.iter().any(|a| a == "-h" || a == "--help") || args.get(1).is_some_and(|a| a == "help");
    if !asked {
        return command;
    }
    let ctx = Here::default().get().ok().flatten().cloned();
    let at = ctx.as_ref().map(|c| (c.project.as_str(), c.source));
    let top = match at {
        Some((p, how)) => format!("Context: {p} ({how}); -A for every project."),
        None => "Context: none (every project).".into(),
    };
    let names: Vec<String> = command
        .get_subcommands()
        .map(|c| c.get_name().to_string())
        .collect();
    names.iter().fold(
        command.before_help(top),
        |command, name| match pma_core::keys::here(name, at) {
            Some(line) => command.mut_subcommand(name, |c| c.before_help(line)),
            None => command,
        },
    )
}

/// Runs `act` if the answer was yes.
fn gated(asked: Result<bool>, act: impl FnOnce() -> Result<()>) -> Result<()> {
    match asked? {
        true => act(),
        false => Ok(()),
    }
}

/// Lists the runs `verb` would act on, the approved ones for `all`, and
/// asks. A run that does not exist, or that the command refuses, is left
/// for the command to refuse; it checks the whole list before it acts.
fn approve_runs(
    verb: &str,
    ids: &[i64],
    all: bool,
    target: Option<publish::Target>,
    confirm: Confirm,
) -> Result<bool> {
    // `-d` first: a job is approved, but a previewed one still acts on nothing.
    if !confirm.dry_run && (confirm.yes || jobs::current().is_some()) {
        return Ok(true);
    }
    let store = Store::open_default()?;
    let runs: Vec<store::Run> = match all {
        true => store
            .runs()?
            .into_iter()
            .filter(|r| r.state == RunState::Approved)
            .filter(|r| target.is_none_or(|t| publish::refuses(r, t).is_none()))
            .collect(),
        // An unknown id fails here: the commands act run by run, so one left
        // to fail later would follow the others, unasked.
        false => ids.iter().map(|id| store.run(*id)).collect::<Result<_>>()?,
    };
    // A run the command will refuse is refused before anything is asked.
    let refused = target.is_some_and(|t| {
        runs.iter()
            .any(|r| !t.takes(r.state) || publish::refuses(r, t).is_some())
    });
    if runs.len() < ids.len() || runs.is_empty() || refused {
        return Ok(!confirm.dry_run);
    }
    for r in &runs {
        println!("#{} {}: {}", r.id, r.project, r.text);
    }
    let what = match runs.len() {
        1 => format!("{verb} run #{}", runs[0].id),
        n => format!("{verb} {n} runs"),
    };
    confirm.approve(&what)
}

/// The context, found once and only when a command asks.
#[derive(Default)]
struct Here(Option<Option<Context>>);

impl Here {
    fn get(&mut self) -> Result<Option<&Context>> {
        if self.0.is_none() {
            // No store yet is no context; a bad `$PMA_PROJECT` is an error.
            let found = match Store::open_default() {
                Ok(store) => context::detect(&store)?,
                Err(_) => None,
            };
            self.0 = Some(found);
        }
        Ok(self.0.as_ref().and_then(Option::as_ref))
    }
}

/// A project argument that defaults to the context; `None` is left for the
/// handler to refuse.
fn named(name: Option<String>) -> Result<String> {
    name.ok_or_else(|| "name a project, or run inside one".into())
}

/// Fills in what the context supplies: `.` and `:12` references, and the
/// context project where a command names none. Design:
/// `docs/dev/cli-context.md`.
fn contextualize(command: &mut Command, all: bool, here: &mut Here) -> Result<()> {
    // The store is opened only for a command the context can change.
    let uses = matches!(
        command,
        Command::Next { .. }
            | Command::Matrix { .. }
            | Command::Status { .. }
            | Command::Stale { .. }
            | Command::Sync { .. }
            | Command::Scan { .. }
            | Command::Verify { .. }
            | Command::Dispatch { .. }
            | Command::Run { name: Some(_), .. }
            | Command::Workflow {
                action: Some(WorkflowAction::Run { .. })
            }
            | Command::Task { .. }
            | Command::Shell { .. }
            | Command::Project {
                action: Some(
                    ProjectAction::Show { .. }
                        | ProjectAction::Tier { .. }
                        | ProjectAction::Tag { .. }
                )
            }
            | Command::Deps { .. }
            | Command::Lint { .. }
            | Command::Prune { .. }
    );
    if !uses {
        return Ok(());
    }
    let ctx = here.get()?;
    let scope = |names: &mut Vec<String>, tagged: bool| -> Result<()> {
        *names = context::scope(names, tagged, all, ctx)?;
        Ok(())
    };
    let one = |name: &mut Option<String>| -> Result<()> {
        *name = match name.take() {
            Some(n) => Some(context::reference(&n, ctx)?),
            None => ctx.map(|c| c.project.clone()),
        };
        Ok(())
    };
    // `.` is a path as well; in a project it is the project's directory.
    let paths = |paths: &mut Vec<PathBuf>| {
        let Some(c) = ctx else { return };
        if paths.is_empty() {
            paths.push(c.path.clone());
        }
        for p in paths.iter_mut().filter(|p| p.as_os_str() == ".") {
            *p = c.path.clone();
        }
    };
    match command {
        Command::Next { projects, tags, .. }
        | Command::Matrix { projects, tags, .. }
        | Command::Status { projects, tags, .. }
        | Command::Stale { projects, tags, .. }
        | Command::Sync { projects, tags, .. }
        | Command::Scan { projects, tags, .. }
        | Command::Verify { projects, tags } => scope(projects, !tags.is_empty())?,
        Command::Dispatch { targets, tags, .. } => scope(targets, !tags.is_empty())?,
        Command::Run {
            name: Some(_),
            targets,
            all: every,
            tags,
            ..
        } => scope(targets, *every || !tags.is_empty())?,
        Command::Workflow {
            action:
                Some(WorkflowAction::Run {
                    projects,
                    tag,
                    instance,
                    ..
                }),
        } => scope(projects, tag.is_some() || instance.is_some())?,
        Command::Task { target } => *target = context::reference(target, ctx)?,
        Command::Shell { project } => one(project)?,
        Command::Project {
            action: Some(ProjectAction::Show { name }),
        } => one(name)?,
        Command::Project {
            action: Some(ProjectAction::Tier { projects, .. }),
        }
        | Command::Project {
            action:
                Some(ProjectAction::Tag {
                    action: Some(TagAction::Add { projects, .. } | TagAction::Rm { projects, .. }),
                }),
        } => {
            scope(projects, false)?;
            if projects.is_empty() {
                return Err("name a project, or run inside one".into());
            }
        }
        Command::Deps {
            action: DepsAction::Refresh { dir },
        } => {
            if dir.is_none() {
                *dir = ctx.map(|c| c.path.clone());
            }
        }
        Command::Lint { paths: p, .. } | Command::Prune { paths: p, .. } => paths(p),
        _ => {}
    }
    Ok(())
}

/// The TODO.md each path names: the file itself, or the one in a directory.
/// The flag says the path was a directory, where a missing file is skipped: a
/// glob over a root names every repository, and not every one keeps a list.
/// A path that does not exist and names a known project is that project's
/// directory, so `pma prune argdec` works from anywhere, as a `:` line needs.
fn todo_files(paths: &[PathBuf]) -> Vec<(PathBuf, bool)> {
    if paths.is_empty() {
        return vec![(PathBuf::from("./TODO.md"), false)];
    }
    let mut store = None;
    let mut known = |p: &Path| -> Option<PathBuf> {
        if p.exists() || p.components().count() != 1 {
            return None;
        }
        let s = store.get_or_insert_with(|| Store::open_default().ok());
        let row = s.as_ref()?.project(p.to_str()?).ok()??;
        Some(row.path)
    };
    paths
        .iter()
        .map(|p| match known(p) {
            Some(dir) => (dir.join("TODO.md"), true),
            None if p.is_dir() => (p.join("TODO.md"), true),
            None => (p.clone(), false),
        })
        .collect()
}

/// Reads a TODO.md. `Ok(None)` for one a directory argument does not hold.
fn read_todo(file: &Path, from_dir: bool) -> std::io::Result<Option<String>> {
    match std::fs::read_to_string(file) {
        Ok(text) => Ok(Some(text)),
        Err(e) if from_dir && e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

/// Lists each line `todo::fix` would rewrite, and with `apply` writes the
/// files. A file lint cannot read is an error; one with nothing to fix is
/// passed over in silence.
fn fix_todos(paths: &[PathBuf], confirm: Confirm) -> ExitCode {
    let (mut count, mut failed, mut writes) = (0, false, Vec::new());
    for (file, from_dir) in todo_files(paths) {
        let text = match read_todo(&file, from_dir) {
            Ok(Some(text)) => text,
            Ok(None) => {
                println!("{}: skipped: no TODO.md", file.display());
                continue;
            }
            Err(err) => {
                println!("{}: error: {err}", file.display());
                failed = true;
                continue;
            }
        };
        let fixed = todo::fix(&text);
        for (line, was, now) in &fixed.fixes {
            println!("{}:{line}: `{was}` -> `{now}`", file.display());
        }
        count += fixed.fixes.len();
        if !fixed.fixes.is_empty() {
            writes.push((file, text, fixed.text));
        }
    }
    if count == 0 {
        println!("nothing to fix");
    } else if confirm.dry_run {
        println!("{count} rewrites; dry run, nothing changed");
    } else if rewrite(&writes, confirm, &mut failed) {
        println!("{count} lines rewritten; TODO.md edits are uncommitted");
    }
    if failed {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    }
}

fn lint(paths: &[PathBuf]) -> ExitCode {
    let (mut errors, mut warnings, mut failed) = (0, 0, false);
    for (file, from_dir) in todo_files(paths) {
        let text = match read_todo(&file, from_dir) {
            Ok(Some(text)) => text,
            Ok(None) => {
                println!("{}: skipped: no TODO.md", file.display());
                continue;
            }
            Err(err) => {
                println!("{}: error: {err}", file.display());
                errors += 1;
                failed = true;
                continue;
            }
        };
        let mut parsed = todo::parse(&text);
        parsed.diagnostics.sort_by_key(|d| d.line);
        for d in &parsed.diagnostics {
            println!(
                "{}:{}: {}: {}",
                file.display(),
                d.line,
                d.severity,
                d.message
            );
            match d.severity {
                todo::Severity::Error => errors += 1,
                todo::Severity::Warning => warnings += 1,
            }
        }
        failed |= parsed.has_errors();
    }

    if errors + warnings > 0 {
        eprintln!("{errors} errors, {warnings} warnings");
    }
    if failed {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    }
}

/// Writes an id, a trailing `^k3f9q`, into each open item that has none, so the item keeps its
/// age and its open run when its text is reworded later. A file with lint
/// errors is skipped: an item there cannot be told from its duplicate. Runs
/// still open on an item move to its id, so the run check keeps finding them.
fn add_ids(paths: &[PathBuf], apply: bool) -> ExitCode {
    let store = Store::open_default().ok();
    let projects = store
        .as_ref()
        .and_then(|s| s.projects().ok())
        .unwrap_or_default();
    let (mut count, mut failed) = (0, false);
    for (file, from_dir) in todo_files(paths) {
        let text = match read_todo(&file, from_dir) {
            Ok(Some(text)) => text,
            Ok(None) => {
                println!("{}: skipped: no TODO.md", file.display());
                continue;
            }
            Err(err) => {
                println!("{}: error: {err}", file.display());
                failed = true;
                continue;
            }
        };
        let parsed = todo::parse(&text);
        if parsed.has_errors() {
            println!("{}: skipped: lint errors; see `pma lint`", file.display());
            continue;
        }
        let mut edited = text.clone();
        let mut minted = Vec::new();
        for item in parsed.items.iter().filter(|i| !i.done && i.id.is_none()) {
            let key = item.key();
            let Some((next, id)) = todo::mint_id(&edited, &key, &item.text) else {
                continue;
            };
            println!("{}:{}: ^{id}  {}", file.display(), item.line, item.text);
            minted.push((key, item.text.clone(), format!("id:{id}")));
            edited = next;
        }
        count += minted.len();
        if !apply || minted.is_empty() {
            continue;
        }
        if let Err(err) = todo::replace(&file, &text, &edited) {
            println!("{}: error: {err}", file.display());
            failed = true;
            continue;
        }
        let here = file.canonicalize().ok();
        let project = projects
            .iter()
            .find(|p| p.path.join("TODO.md").canonicalize().ok() == here);
        if let (Some(store), Some(project)) = (&store, project) {
            for (old, text, new) in &minted {
                if let Err(e) = store.rekey_runs(&project.name, old, text, new) {
                    println!("{}: error: {e}", file.display());
                    failed = true;
                }
            }
        }
    }
    match (count, apply) {
        (0, _) => println!("every open item has an id"),
        (n, true) => println!("{n} ids written; TODO.md edits are uncommitted"),
        (n, false) => println!("{n} items without an id; dry run, nothing changed"),
    }
    match failed {
        true => ExitCode::FAILURE,
        false => ExitCode::SUCCESS,
    }
}

/// Writes each `(file, was, now)`. It asks first only when a
/// rewrite removes a line the file's `HEAD` lacks, which git cannot bring
/// back. Whether it wrote them all.
fn rewrite(writes: &[(PathBuf, String, String)], confirm: Confirm, failed: &mut bool) -> bool {
    let unsaved: Vec<&PathBuf> = writes
        .iter()
        .filter(|(file, was, now)| !committed(file, &todo::removed_lines(was, now)))
        .map(|(file, ..)| file)
        .collect();
    for file in &unsaved {
        println!("{}: removes text not in git's HEAD", file.display());
    }
    if !unsaved.is_empty() {
        match confirm.approve("remove it") {
            Ok(true) => {}
            Ok(false) => return false,
            Err(e) => {
                eprintln!("pma: {e}");
                *failed = true;
                return false;
            }
        }
    }
    let mut all = true;
    // Read again: the question may have waited while the file was edited.
    for (file, was, now) in writes {
        if let Err(err) = todo::replace(file, was, now) {
            println!("{}: error: {err}", file.display());
            *failed = true;
            all = false;
        }
    }
    all
}

/// Whether every one of `lines` is in the file's `HEAD`, counting a ticked
/// item as its unticked self: ticking is not text git would lose.
fn committed(file: &Path, lines: &[String]) -> bool {
    let dir = file
        .parent()
        .filter(|d| !d.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let name = file
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let head = std::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["show", &format!("HEAD:./{name}")])
        .stderr(std::process::Stdio::null())
        .output();
    let Some(head) = head.ok().filter(|o| o.status.success()) else {
        return lines.is_empty();
    };
    let mut have: std::collections::HashMap<String, usize> = Default::default();
    for l in String::from_utf8_lossy(&head.stdout).lines() {
        *have.entry(todo::unticked(l)).or_default() += 1;
    }
    lines.iter().all(|l| {
        let n = have.entry(todo::unticked(l)).or_default();
        let ok = *n > 0;
        *n = n.saturating_sub(1);
        ok
    })
}

fn prune(paths: &[PathBuf], confirm: Confirm) -> ExitCode {
    let (mut count, mut failed, mut writes) = (0, false, Vec::new());
    for (file, from_dir) in todo_files(paths) {
        let fail = |why: String| println!("{}: error: {why}", file.display());
        let text = match read_todo(&file, from_dir) {
            Ok(Some(text)) => text,
            Ok(None) => {
                println!("{}: skipped: no TODO.md", file.display());
                continue;
            }
            Err(err) => {
                fail(err.to_string());
                failed = true;
                continue;
            }
        };
        if todo::parse(&text).has_errors() {
            println!("{}: skipped: lint errors; see `pma lint`", file.display());
            failed |= !confirm.dry_run;
            continue;
        }
        let pruned = todo::prune(&text);
        for done in &pruned.done_sections {
            println!(
                "{}:{}: remove `## Done`, lines {}-{}",
                file.display(),
                done.first,
                done.first,
                done.last
            );
            for (n, line) in &done.open {
                println!(
                    "{}:{n}: remove open item with `## Done`: `{line}`",
                    file.display()
                );
            }
        }
        for item in &pruned.items {
            println!("{}:{}: remove `{}`", file.display(), item.line, item.text);
        }
        for (item, open) in &pruned.held {
            println!(
                "{}:{}: kept `{}`: line {open} under it is open",
                file.display(),
                item.line,
                item.text
            );
        }
        let removals = pruned.done_sections.len() + pruned.items.len();
        if removals > 0 {
            writes.push((file.clone(), text, pruned.text));
        }
        count += removals;
    }

    if count == 0 {
        println!("nothing to prune");
    } else if confirm.dry_run {
        println!("{count} removals; dry run, nothing changed");
    } else if rewrite(&writes, confirm, &mut failed) {
        println!("{count} removals made; TODO.md edits are uncommitted");
    }
    if failed {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    }
}

fn root(action: Option<RootAction>) -> Result<()> {
    let store = Store::open_default()?;
    match action {
        None => {
            for r in store.roots()? {
                println!("{}", r.display());
            }
        }
        Some(RootAction::Add { dir }) => {
            let dir = dir
                .canonicalize()
                .map_err(|e| format!("{}: {e}", dir.display()))?;
            if !dir.is_dir() {
                return Err(format!("{} is not a directory", dir.display()).into());
            }
            if !store.add_root(&dir)? {
                println!("{} is already a root", dir.display());
            }
        }
        Some(RootAction::Rm { dir, confirm }) => {
            if !confirm.approve(&format!("remove root {}", dir.display()))? {
                return Ok(());
            }
            let canonical = dir.canonicalize().unwrap_or_else(|_| dir.clone());
            if !store.remove_root(&canonical)? && !store.remove_root(&dir)? {
                return Err(format!("{} is not a root", dir.display()).into());
            }
        }
    }
    Ok(())
}

fn forget(name: &str, confirm: Confirm) -> Result<()> {
    let store = Store::open_default()?;
    let f = api::forgettable(&store, name)?;

    println!(
        "{name}: {} tasks, {} tags, {} campaign memberships",
        f.tasks, f.tags, f.campaigns
    );
    if !f.settings.is_empty() {
        println!("{name}: settings {}", f.settings.join(", "));
    }
    if f.runs > 0 {
        println!("{name}: {} finished runs are kept", f.runs);
    }
    if !confirm.approve(&format!("forget {name}"))? {
        return Ok(());
    }
    store.forget_project(name)?;
    println!("{name} is forgotten");
    Ok(())
}

fn clone_projects(
    names: &[String],
    tags: &[String],
    root: Option<&Path>,
    confirm: Confirm,
) -> Result<()> {
    let store = Store::open_default()?;
    let names = select(&store, names, tags)?;
    if names.is_empty() {
        return Err("name a project, or --tag".into());
    }
    let roots = store.roots()?;
    let root = match (root, roots.as_slice()) {
        (Some(r), _) => {
            let r = std::fs::canonicalize(r).map_err(|e| format!("{}: {e}", r.display()))?;
            if !roots.contains(&r) {
                return Err(
                    format!("{} is not a root; `pma root add` it first", r.display()).into(),
                );
            }
            r
        }
        (None, [only]) => only.clone(),
        (None, []) => return Err("no root registered; `pma root add <dir>`".into()),
        (None, _) => return Err("several roots are registered; name one with --root".into()),
    };
    let mut planned = Vec::new();
    for name in &names {
        let row = store
            .project(name)?
            .ok_or_else(|| format!("unknown project `{name}`"))?;
        if row.absent_since.is_none() && row.path.exists() {
            println!("{name}: already checked out at {}", row.path.display());
            continue;
        }
        let Some(slug) = row.slug.as_deref() else {
            println!("{name}: no GitHub owner/name recorded; not cloned");
            continue;
        };
        // A directory of that name may be another project's, or anything.
        let target = root.join(name);
        if target.exists() {
            println!("{name}: {} already exists; not cloned", target.display());
            continue;
        }
        println!("{name}: clone {slug} into {}", target.display());
        planned.push((name, slug.to_string(), target));
    }
    if planned.is_empty() || !confirm.approve(&format!("clone {}", planned.len()))? {
        return Ok(());
    }
    for (name, slug, target) in &planned {
        let out = std::process::Command::new("gh")
            .args(["repo", "clone", slug])
            .arg(target)
            .args(["--", "-q"])
            .output()
            .map_err(|e| format!("gh: {e}"))?;
        if !out.status.success() {
            return Err(format!(
                "{name}: gh repo clone {slug} failed: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            )
            .into());
        }
        println!("{name}: cloned {slug} into {}", target.display());
    }
    println!("run `pma scan` to read them");
    Ok(())
}

fn tag(action: Option<TagAction>) -> Result<()> {
    let store = Store::open_default()?;
    let known = |names: &[String]| -> Result<()> {
        let rows = store.projects()?;
        for n in names {
            if !rows.iter().any(|r| &r.name == n) {
                return Err(format!("unknown project `{n}`; run `pma scan`").into());
            }
        }
        Ok(())
    };
    match action {
        None => {
            let pairs = store.project_tags()?;
            if pairs.is_empty() {
                println!("no tags; add one with `pma project tag add <tag> <project>...`");
                return Ok(());
            }
            let mut counts: Vec<(String, usize)> = Vec::new();
            for (_, t) in pairs {
                match counts.iter_mut().find(|(name, _)| name == &t) {
                    Some((_, n)) => *n += 1,
                    None => counts.push((t, 1)),
                }
            }
            counts.sort();
            for (t, n) in counts {
                println!("{t}  {n}");
            }
        }
        Some(TagAction::Add { tag, projects }) => {
            let tag = projects::normal_tag(&tag)?;
            known(&projects)?;
            for p in &projects {
                if !store.add_project_tag(p, &tag)? {
                    println!("{p} already carries `{tag}`");
                }
            }
        }
        Some(TagAction::Rm { tag, projects }) => {
            let tag = projects::normal_tag(&tag)?;
            for p in &projects {
                if !store.remove_project_tag(p, &tag)? {
                    println!("{p} does not carry `{tag}`");
                }
            }
        }
        Some(TagAction::Show { tag }) => {
            let tag = projects::normal_tag(&tag)?;
            for p in store.projects_tagged(&[tag])? {
                println!("{p}");
            }
        }
    }
    Ok(())
}

/// Tags are matched exactly, so they are lowercased once here rather than
/// leaving `ai` and `AI` as two groups.
fn set_tier(tier: &str, names: &[String]) -> Result<()> {
    let store = Store::open_default()?;
    let tier = match tier {
        "none" => None,
        t => Some(
            t.parse::<u8>()
                .ok()
                .filter(|t| (1..=5).contains(t))
                .ok_or("tier must be 1 to 5, or none")?,
        ),
    };
    // Every project is resolved before any is written, so a name typed wrong
    // does not leave half the list retiered.
    let mut paths = Vec::with_capacity(names.len());
    for name in names {
        paths.push(match store.project(name)? {
            Some(row) => row.path,
            None => find_project(&store, name)?,
        });
    }
    for (name, path) in names.iter().zip(paths) {
        store.set_tier(name, &path, tier)?;
    }
    Ok(())
}

fn export_projects(file: &Path) -> Result<()> {
    let store = Store::open_default()?;
    let format = projects::Format::of(file)?;
    let tags = store.project_tags()?;
    let entries: Vec<projects::Entry> = store
        .projects()?
        .into_iter()
        .map(|p| projects::Entry {
            tier: p.tier,
            tags: tags
                .iter()
                .filter(|(project, _)| *project == p.name)
                .map(|(_, tag)| tag.clone())
                .collect(),
            name: p.name,
        })
        .collect();
    if entries.is_empty() {
        return Err("no projects; `pma root add <dir>` then `pma scan`".into());
    }
    std::fs::write(file, projects::write(&entries, format)?)
        .map_err(|e| format!("{}: {e}", file.display()))?;
    println!(
        "{} projects to {}; edit it, then `pma project import {}`",
        entries.len(),
        file.display(),
        file.display()
    );
    Ok(())
}

/// Prints what `file` would change, asks, then changes it.
fn import_projects(file: &Path, confirm: Confirm) -> Result<()> {
    let changes = import_pass(file, false)?;
    if changes > 0 && confirm.approve(&format!("make {changes} changes"))? {
        import_pass(file, true)?;
    }
    Ok(())
}

/// The changes `file` makes: listed, or with `apply` made. How many.
fn import_pass(file: &Path, apply: bool) -> Result<usize> {
    let store = Store::open_default()?;
    let format = projects::Format::of(file)?;
    let text = std::fs::read_to_string(file).map_err(|e| format!("{}: {e}", file.display()))?;
    let entries = projects::read(&text, format)?;
    let rows = store.projects()?;
    let tags = store.project_tags()?;

    // The whole file is checked first: a name that is not a project usually
    // means the wrong file, and half of it applied is worse than none.
    let unknown: Vec<&str> = entries
        .iter()
        .map(|e| e.name.as_str())
        .filter(|n| !rows.iter().any(|r| r.name == *n))
        .collect();
    if !unknown.is_empty() {
        return Err(format!(
            "not projects: {}; `pma project` lists them, `pma scan` finds new ones",
            unknown.join(", ")
        )
        .into());
    }

    let mut changes = 0;
    for entry in &entries {
        let row = rows.iter().find(|r| r.name == entry.name).expect("checked");
        let was: Vec<String> = tags
            .iter()
            .filter(|(project, _)| *project == entry.name)
            .map(|(_, tag)| tag.clone())
            .collect();
        if row.tier != entry.tier {
            changes += 1;
            if !apply {
                println!(
                    "{}: tier {} -> {}",
                    entry.name,
                    show_tier(row.tier),
                    show_tier(entry.tier)
                );
            } else {
                store.set_tier(&entry.name, &row.path, entry.tier)?;
            }
        }
        let gone: Vec<&String> = was.iter().filter(|t| !entry.tags.contains(t)).collect();
        let new: Vec<&String> = entry.tags.iter().filter(|t| !was.contains(t)).collect();
        if !gone.is_empty() || !new.is_empty() {
            changes += 1;
            if !apply {
                println!(
                    "{}: tags {} -> {}",
                    entry.name,
                    show_tags(&was),
                    show_tags(&entry.tags)
                );
            } else {
                for tag in gone {
                    store.remove_project_tag(&entry.name, tag)?;
                }
                for tag in new {
                    store.add_project_tag(&entry.name, tag)?;
                }
            }
        }
    }

    let absent = rows.len() - entries.len();
    let kept = match absent {
        0 => String::new(),
        n => format!("; {n} projects the file leaves out keep what they have"),
    };
    println!(
        "{}",
        match (changes, apply) {
            (0, _) => format!("{} projects, nothing to change{kept}", entries.len()),
            (n, true) => format!("{n} changes applied{kept}"),
            (n, false) => format!("{n} changes{kept}"),
        }
    );
    Ok(changes)
}

fn show_tier(tier: Option<u8>) -> String {
    tier.map_or("none".into(), |t| t.to_string())
}

fn show_tags<T: std::fmt::Display>(tags: &[T]) -> String {
    match tags.is_empty() {
        true => "none".into(),
        false => tags
            .iter()
            .map(|t| t.to_string())
            .collect::<Vec<String>>()
            .join(","),
    }
}

fn find_project(store: &Store, name: &str) -> Result<PathBuf> {
    let (found, _) = scan::discover(&store.roots()?);
    found
        .into_iter()
        .find(|(n, _)| n == name)
        .map(|(_, p)| p)
        .ok_or_else(|| format!("no project `{name}` under the roots (pma root)").into())
}

fn configure(key: Option<&str>, value: Option<&str>, reset: bool) -> Result<()> {
    let store = Store::open_default()?;
    let rows = store.config_rows()?;
    match (key, value) {
        (None, _) => {
            let cfg = Config::with_overrides(rows.iter().map(|(k, v)| (k.as_str(), v.as_str())))?;
            for key in Config::keys() {
                let set = rows.iter().any(|(k, _)| *k == key);
                println!(
                    "{key} = {}{}",
                    cfg.get(&key).unwrap_or_default(),
                    if set { "  (set)" } else { "" }
                );
            }
            for (k, v) in rows.iter().filter(|(k, _)| k.starts_with("projects.")) {
                println!("{k} = {v}  (set)");
            }
            for (k, v) in rows
                .iter()
                .filter(|(k, _)| Config::default().get(k).is_none())
            {
                println!("{k} = {v}  (unknown; pma config {k} --reset)");
            }
        }
        (Some(key), _) if reset => {
            if !store.reset_config(key)? {
                println!("{key} was not set");
            }
        }
        (Some(key), None) => {
            let cfg = Config::with_overrides(rows.iter().map(|(k, v)| (k.as_str(), v.as_str())))?;
            println!(
                "{}",
                cfg.get(key)
                    .ok_or_else(|| pma_core::config::not_a_setting(key))?
            );
        }
        (Some(key), Some(value)) => {
            Config::default()
                .set(key, value)
                .map_err(|e| format!("{key}: {e}"))?;
            store.set_config(key, value.trim())?;
        }
    }
    Ok(())
}

fn run_scan(names: &[String], tags: &[String], offline: bool, deps: bool) -> Result<()> {
    let mut store = Store::open_default()?;
    let names = &select(&store, names, tags)?;
    let roots = store.roots()?;
    if roots.is_empty() {
        return Err("no roots; add one with `pma root add <dir>`".into());
    }
    let (found, warnings) = scan::discover(&roots);
    for w in warnings {
        eprintln!("warning: {w}");
    }
    let selected: Vec<(String, PathBuf)> = if names.is_empty() {
        found
    } else {
        names
            .iter()
            .map(|n| {
                found
                    .iter()
                    .find(|(f, _)| f == n)
                    .cloned()
                    .ok_or_else(|| format!("no project `{n}` under the roots"))
            })
            .collect::<std::result::Result<_, _>>()?
    };

    let started = Instant::now();
    // `git status` in a clone holding a setting a failed run found would run it.
    let bar = progress::Bar::new(selected.len());
    let facts = pma_core::refresh::read(&store, selected, offline, deps, &|name| bar.done(name))?;
    bar.finish();
    // Lint errors are listed after the scan, under "needs attention".
    for f in &facts {
        for (fault, why) in f.faults.iter().filter(|(k, _)| *k != scan::Fault::TodoLint) {
            eprintln!("warning: {}: {}: {why}", f.name, fault.name());
        }
    }
    for name in store.save_scan(&facts, names.is_empty(), dates::now())? {
        eprintln!("absent: {name} is no longer under a root; its record is kept");
    }

    let with_todo = facts.iter().filter(|f| f.todo.is_some()).count();
    let items: usize = facts
        .iter()
        .filter_map(|f| f.todo.as_ref())
        .map(|t| t.items.len())
        .sum();
    let failing = facts
        .iter()
        .filter(|f| matches!(f.ci, scan::Ci::Failing(_)))
        .count();
    let mut summary = format!(
        "scanned {} projects in {:.1}s: {with_todo} with TODO.md, {items} open items",
        facts.len(),
        started.elapsed().as_secs_f64()
    );
    if !offline {
        let unknown = facts
            .iter()
            .filter(|f| matches!(f.ci, scan::Ci::Unknown(_)))
            .count();
        summary.push_str(&format!(", CI failing in {failing}, unknown in {unknown}"));
    }
    if deps {
        let outdated = facts
            .iter()
            .filter(|f| f.deps.as_ref().is_some_and(|d| d.outdated > Some(0)))
            .count();
        summary.push_str(&format!(", outdated dependencies in {outdated}"));
    }
    println!("{summary}");
    print!("{}", scan_review(&store, &facts)?);
    Ok(())
}

/// After a scan: what changed since the scan before, and the projects with
/// failing CI or a fault, with how long CI has failed.
fn scan_review(store: &Store, facts: &[scan::Facts]) -> Result<String> {
    let now = dates::now();
    let scans = store.scans(2)?;
    let mut out = String::new();
    // The first recorded scan also compares against the rows it replaced.
    let changes = match scans.first() {
        Some(latest) => store.scan_changes(latest.id)?,
        None => Vec::new(),
    };
    if !changes.is_empty() {
        out.push_str(&format!(
            "\nsince the scan before:\n{}",
            report::changes_brief(&changes)
        ));
    }
    let since = store.failing_since()?;
    let rows = store.projects()?;
    let mut attention: Vec<Vec<String>> = Vec::new();
    for f in facts {
        let Some(row) = rows.iter().find(|r| r.name == f.name) else {
            continue;
        };
        if let scan::Ci::Failing(names) = &row.ci {
            let when = history::since_text(since.get(&row.name), scans.first().map(|s| s.at), now);
            // One line per workflow, with its failed run to open.
            for w in names {
                let run = row
                    .ci_runs
                    .iter()
                    .find(|(n, _)| n == w)
                    .map(|(_, u)| u.clone())
                    .or_else(|| {
                        row.slug
                            .as_deref()
                            .and_then(scan::github_url)
                            .map(|u| format!("{u}/actions"))
                    })
                    .unwrap_or_default();
                attention.push(vec![
                    row.name.clone(),
                    "failing CI".into(),
                    format!("{w}; {when}"),
                    run,
                ]);
            }
        }
        for (fault, why) in &row.faults {
            attention.push(vec![row.name.clone(), fault.name().into(), why.clone()]);
        }
    }
    if !attention.is_empty() {
        out.push_str(&format!(
            "\nneeds attention:\n{}",
            report::table(&attention, "  ")
        ));
    }
    out.push_str(
        "\nevery project: `pma status --all`; earlier scans: `pma history`; \
         a page: `pma status --all --html <file>`\n",
    );
    Ok(out)
}

fn show_matrix(
    names: &[String],
    tags: &[String],
    quadrant: Option<rank::Quadrant>,
    all: bool,
) -> Result<()> {
    show(Query::Matrix {
        of: selection(names, tags),
        quadrant,
        all,
    })
}

fn show_next(names: &[String], tags: &[String], all: bool) -> Result<()> {
    show(Query::Next {
        of: selection(names, tags),
        all,
    })
}

#[cfg(feature = "web")]
fn write_status_html(names: &[String], tags: &[String], all: bool, file: &Path) -> Result<()> {
    let store = Store::open_default()?;
    let view = api::query(
        &store,
        Query::Status {
            of: selection(names, tags),
            explain: false,
            all,
        },
    )?;
    let mut screen = pma_core::screen::screen(view);
    // The scans are the history tab's in the TUI and web; a report adds
    // them. It is read top down: failing CI, the changes and the scans
    // before the long project list.
    let history = pma_core::screen::screen(api::query(
        &store,
        Query::History {
            by: pma_core::report_runs::By::Class,
            of: selection(names, tags),
        },
    )?);
    if let (pma_core::screen::Body::Panes(panes), pma_core::screen::Body::Panes(mut scans)) =
        (&mut screen.body, history.body)
    {
        scans.remove(0);
        panes.rotate_left(1);
        let at = panes.len() - 1;
        panes.splice(at..at, scans);
    }
    let now = dates::now();
    let html = pma_web::page(&screen, "pma status", &dates::format(dates::day(now)));
    std::fs::write(file, html).map_err(|e| format!("write {}: {e}", file.display()))?;
    println!("wrote {}", file.display());
    Ok(())
}

#[cfg(not(feature = "web"))]
fn write_status_html(_: &[String], _: &[String], _: bool, _: &Path) -> Result<()> {
    Err("this pma was built without the `web` feature, which writes HTML".into())
}

/// The recorded scans, or what one of them changed.
fn show_history(scan: Option<&str>, count: usize) -> Result<()> {
    let store = Store::open_default()?;
    let now = dates::now();
    let scans = store.scans(count)?;
    let Some(scan) = scan else {
        if scans.is_empty() {
            println!("no scan recorded yet; run `pma scan`");
        } else {
            print!("{}", report::scans(&scans, now));
        }
        return Ok(());
    };
    let id = match scan {
        "last" => store
            .scans(1)?
            .first()
            .map(|s| s.id)
            .ok_or("no scan recorded yet")?,
        n => n
            .parse()
            .map_err(|_| format!("`{n}` is not a scan number; `pma history` lists them"))?,
    };
    let Some(s) = store
        .scans(history::KEPT as usize)?
        .into_iter()
        .find(|s| s.id == id)
    else {
        return Err(format!("no scan {id}; `pma history` lists them").into());
    };
    println!(
        "scan {id}, {}, {}: {} projects, CI failing in {}, {}{} open items",
        report::ago(now - s.at),
        if s.full { "full" } else { "partial" },
        s.projects,
        s.failing,
        scan::Fault::ALL
            .iter()
            .zip(s.faults)
            .filter(|(_, n)| *n > 0)
            .map(|(f, n)| format!("{n} {}, ", f.name()))
            .collect::<String>(),
        s.open
    );
    let changes = store.scan_changes(id)?;
    match changes.is_empty() {
        true => println!("no change since the scan before"),
        false => print!("\n{}", report::changes(&changes)),
    }
    Ok(())
}

fn show_status(names: &[String], tags: &[String], explain: bool, all: bool) -> Result<()> {
    show(Query::Status {
        of: selection(names, tags),
        explain,
        all,
    })
}

/// The flags of a dispatch that say where it edits and what becomes of the
/// edit.
#[derive(Debug, Clone, Copy, Default)]
pub struct DispatchFlags {
    /// Worktree runs only: start from the working tree and land a verified
    /// edit unstaged.
    pub local: bool,
    /// A worktree whatever the setting says.
    pub worktree: bool,
    /// Approve and push each run whose gates are clean.
    pub push: bool,
    /// One run per task, not one bundle per project.
    pub separate: bool,
    /// A person drives each agent in a herdr pane.
    pub interactive: bool,
}

pub fn dispatch_flags(local: bool, worktree: bool, push: bool) -> DispatchFlags {
    DispatchFlags {
        local,
        worktree,
        push,
        separate: false,
        interactive: false,
    }
}

#[allow(clippy::too_many_arguments)]
pub fn run_dispatch(
    targets: &[String],
    tags: &[String],
    auto: bool,
    count: Option<usize>,
    retry: bool,
    flags: DispatchFlags,
    over: &dispatch::Overrides,
    prompt: Option<&str>,
) -> Result<()> {
    let mut store = Store::open_default()?;
    let home = store::state_home()?;
    if let Some(name) = &over.agent {
        let known = store.agents()?;
        if !known.iter().any(|w| &w.name == name) {
            return Err(format!(
                "unknown agent `{name}`; `pma agent` lists {}",
                known
                    .iter()
                    .map(|w| w.name.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            )
            .into());
        }
    }
    // Named targets hold only their projects, so other work goes on.
    let session = match (auto || targets.is_empty() || !tags.is_empty(), targets) {
        (true, _) => Session::acquire(&store::home()?)?,
        (false, targets) => {
            let projects: Vec<String> = targets
                .iter()
                .map(|t| t.split(':').next().unwrap_or(t).to_string())
                .collect();
            Session::acquire_projects(&store::home()?, &projects)?
        }
    };
    store.fail_interrupted_runs(&session)?;
    say(api::act(&store, Action::SettlePrs)?);
    // A prompt is no CI task.
    let ci_read = match prompt {
        Some(_) => Vec::new(),
        None => refresh_ci(&mut store, targets, auto)?,
    };
    let active = store.runs()?;
    let rows = store.projects()?;
    let p = api::portfolio(
        &store,
        &Selection {
            projects: if auto { targets.to_vec() } else { Vec::new() },
            tags: if auto { tags.to_vec() } else { Vec::new() },
        },
        false,
    )?;
    let placed = rank::place(&p.cfg, p.tasks, p.today);
    let quadrant = |project: &str, key: &str| {
        placed
            .iter()
            .find(|x| x.task.project == project && x.task.key.as_deref() == Some(key))
            .map(|x| format!("{:?}", x.quadrant))
    };
    let row = |project: &str| {
        rows.iter()
            .find(|r| r.name == project)
            .ok_or_else(|| format!("unknown project `{project}`").into())
            .map_err(|e: Box<dyn std::error::Error>| e)
    };

    // With --auto, every candidate in matrix order; `wanted` of them are
    // queued, so a refused candidate gives its place to the next.
    let mut picks = Vec::new();
    // Whether any target named a task at all, which decides whether running
    // nothing is a quiet result or a failure.
    let mut named_any = auto;
    let wanted = match auto {
        true => count.unwrap_or(p.cfg.max_parallel as usize),
        false => targets.len(),
    };
    if auto {
        // Importance orders the queue; eligibility decides what is taken from
        // it. A quadrant is a view, not a dispatch policy: `Medium` and `Low`
        // are never important at any tier, so quadrant gating hid the
        // maintenance work agents are best at.
        for x in placed.iter().filter(|x| x.task.eligible) {
            let Some(key) = &x.task.key else { continue };
            let taken = picks
                .iter()
                .any(|q: &dispatch::Pick| q.project == x.task.project && &q.key == key);
            if taken || has_run(&active, &x.task.project, key, &x.task.text) {
                continue;
            }
            let spent =
                store.consumed_attempts(&x.task.project, &dispatch::revision(&x.task.text))?;
            if spent >= dispatch::ATTEMPT_LIMIT {
                continue;
            }
            let r = row(&x.task.project)?;
            if r.absent_since.is_some() {
                continue;
            }
            picks.push(dispatch::Pick {
                workflow: None,
                project: x.task.project.clone(),
                repo: r.path.clone(),
                key: key.clone(),
                text: x.task.text.clone(),
                gh: None,
                tier: r.tier,
                class: None,
                details: None,
                quadrant: Some(format!("{:?}", x.quadrant)),
                local: false,
                interactive: false,
                workspace: config::Workspace::Worktree,
                items: Vec::new(),
            });
        }
        let tasks = store.tasks()?;
        for pick in &mut picks {
            pick.gh = tasks
                .iter()
                .find(|t| t.project == pick.project && t.key == pick.key)
                .and_then(|t| t.gh);
        }
    } else if let Some(text) = prompt.map(str::trim) {
        let [target] = targets else {
            return Err("--prompt runs over one project; name it, such as `cynn`".into());
        };
        let (project, what) = dispatch::target(target)?;
        if what != dispatch::Target::Project {
            return Err(
                format!("--prompt runs over a whole project; name `{project}` alone").into(),
            );
        }
        if text.is_empty() {
            return Err("--prompt needs text".into());
        }
        let r = row(project)?;
        if r.absent_since.is_some() {
            return Err(
                format!("{project} is not under a root; clone it back and run `pma scan`").into(),
            );
        }
        let title = dispatch::prompt_title(text);
        let spent = store.consumed_attempts(project, &dispatch::revision(&title))?;
        if !retry && spent >= dispatch::ATTEMPT_LIMIT {
            return Err(format!(
                "{spent} attempts on `{title}` were used without an accepted result; \
                 reword the prompt, or add --retry"
            )
            .into());
        }
        named_any = true;
        picks.push(dispatch::Pick {
            workflow: None,
            project: project.into(),
            repo: r.path.clone(),
            key: dispatch::PROMPT.into(),
            text: title,
            gh: None,
            tier: r.tier,
            class: None,
            details: Some(format!("{text}\n")),
            quadrant: None,
            local: false,
            interactive: false,
            workspace: config::Workspace::Worktree,
            items: Vec::new(),
        });
    } else {
        if targets.is_empty() {
            return Err(
                "name a project such as `cynn`, a target such as `cynn:31`, \
                        or use --auto"
                    .into(),
            );
        }
        let tasks = store.tasks()?;
        for target in targets {
            let (project, what) = dispatch::target(target)?;
            let row = rows
                .iter()
                .find(|r| r.name == project)
                .ok_or_else(|| format!("unknown project `{project}`"))?;
            if row.absent_since.is_some() {
                return Err(format!(
                    "{project} is not under a root; it was last seen at {}. \
                     Clone it back and run `pma scan`",
                    row.path.display()
                )
                .into());
            }
            let named = match &what {
                dispatch::Target::Project => {
                    let mut all = task_rows(&tasks, project, None);
                    all.extend(signal_rows(row));
                    // `#manual` is already on the row, from the last scan.
                    // The list is a view: it does not fetch to confirm it.
                    for r in &mut all {
                        if r.blocked.is_none() {
                            r.blocked = blocked(&store, &active, project, r, retry)?;
                        }
                    }
                    match chosen(project, all)? {
                        Some(rows) => rows,
                        // Cancelled: the other targets are left alone too.
                        None => return Ok(()),
                    }
                }
                dispatch::Target::Line(line) => {
                    let t = tasks
                        .iter()
                        .find(|t| t.project == project && t.line == *line)
                        .ok_or_else(|| match ticked_by_a_run(&store, row, *line) {
                            true => format!("{project}:{line} already has a run; see `pma review`"),
                            false => format!("{project}:{line} is not an open item"),
                        })?;
                    vec![task_row(t)]
                }
                dispatch::Target::Signal(which) => {
                    let found = signal_rows(row).into_iter().find(|r| &r.key == which);
                    match (found, which.as_str()) {
                        (Some(r), _) => vec![r],
                        (None, "ci") => {
                            let why = match (&row.ci, ci_read.iter().any(|p| p == project)) {
                                (scan::Ci::Unknown(why), true) => format!("CI is unknown: {why}"),
                                (_, true) => "CI no longer fails".into(),
                                (_, false) => "CI was not failing at the last scan".into(),
                            };
                            return Err(format!("{project}: {why}").into());
                        }
                        (None, _) => {
                            return Err(format!(
                                "{project}: no outdated dependencies at the last \
                                 `pma scan --deps`"
                            )
                            .into());
                        }
                    }
                }
                dispatch::Target::Priority(want) => {
                    let named = task_rows(&tasks, project, Some(*want));
                    if named.is_empty() {
                        return Err(format!(
                            "{project}: no open {} items at the last scan",
                            want.name()
                        )
                        .into());
                    }
                    named
                }
                // Quadrants are a ranking of tiered projects, so an untiered
                // one has none rather than an empty one.
                dispatch::Target::Quadrant(want) => {
                    if row.tier.is_none() && p.cfg.default_tier.is_none() {
                        return Err(format!(
                            "{project} has no tier, so it is in no quadrant; \
                             `pma project tier <1-5> {project}`, or name the tasks"
                        )
                        .into());
                    }
                    let named: Vec<choose::Row> = placed
                        .iter()
                        .filter(|x| x.task.project == project && x.quadrant == *want)
                        .filter_map(placed_row)
                        .collect();
                    if named.is_empty() {
                        return Err(format!(
                            "{project}: no tasks in {want:?} at the last scan; `pma matrix`"
                        )
                        .into());
                    }
                    named
                }
            };
            named_any |= !named.is_empty();
            // One named task that cannot run is an error; one of many is
            // passed over, so a selector is not held up by a single task.
            let one = what.is_one();
            for candidate in named {
                let choose::Row { key, text, gh, .. } = candidate.clone();
                if let Some(why) = blocked(&store, &active, project, &candidate, retry)? {
                    let at = at(project, &candidate);
                    if one {
                        return Err(format!("{at}: {why}").into());
                    }
                    eprintln!("warning: {at}: {why}");
                    continue;
                }
                picks.push(dispatch::Pick {
                    workflow: None,
                    project: project.into(),
                    repo: row.path.clone(),
                    tier: row.tier,
                    class: None,
                    details: None,
                    quadrant: quadrant(project, &key),
                    key,
                    text,
                    gh,
                    local: false,
                    interactive: false,
                    workspace: config::Workspace::Worktree,
                    items: Vec::new(),
                });
            }
        }
        // A task a heading and a line both name is one task.
        let mut seen = std::collections::HashSet::new();
        picks.retain(|p| seen.insert((p.project.clone(), p.key.clone())));
        if !flags.separate {
            let warnings;
            (picks, warnings) = bundled(picks);
            for w in warnings {
                eprintln!("warning: {w}");
            }
            // A bundle's failures count against its own text, which no item's
            // check reads.
            let mut kept = Vec::new();
            for pick in picks {
                if pick.key == dispatch::BUNDLE && !retry {
                    let spent =
                        store.consumed_attempts(&pick.project, &dispatch::revision(&pick.text))?;
                    if spent >= dispatch::ATTEMPT_LIMIT {
                        eprintln!(
                            "warning: {}: {spent} attempts on the bundle `{}` were used \
                             without an accepted result; name fewer items, or add --retry",
                            pick.project, pick.text
                        );
                        continue;
                    }
                }
                kept.push(pick);
            }
            picks = kept;
        }
    }
    // A selector expands to as many tasks as it names; `max_parallel` and
    // `batch_budget` bound what runs at once, not what is queued.
    let wanted = match auto {
        true => wanted,
        false => picks.len(),
    };
    if picks.is_empty() || wanted == 0 {
        // A draw that finds nothing is a quiet day, and so is a list nothing
        // was checked in. A target that named tasks and ran none of them did
        // not do what was asked, and the warnings above say why.
        if !named_any {
            println!("nothing to dispatch");
            return Ok(());
        }
        return Err("nothing to dispatch: every task named was passed over".into());
    }
    let workspace = match flags.worktree {
        true => config::Workspace::Worktree,
        false => p.cfg.workspace,
    };
    for pick in &mut picks {
        pick.local = flags.local;
        pick.interactive = flags.interactive;
        pick.workspace = workspace;
    }
    let (looping, refused) = ci_loop_picks(&p.cfg, flags, &mut picks);
    let mut finished = run_picks(&store, &home, &p.cfg, over, &picks, wanted, retry)?;
    // On the run as well, so `pma review` says why it waits there: a job's
    // output reaches no front end.
    for run in &mut finished {
        let why = refused.iter().find(|(p, _)| *p == run.project);
        if let Some((_, why)) = why.filter(|_| run.task_key == "ci" && run.error.is_none()) {
            run.error = Some(format!("no CI loop: {why}"));
            store.update_run(run)?;
        }
    }
    let (looped, finished): (Vec<store::Run>, Vec<store::Run>) = finished
        .into_iter()
        .partition(|r| r.task_key == "ci" && looping.contains(&r.project));
    let mut held = match flags.push {
        true => push_clean(&store, &home, &p.cfg, finished)?,
        false => 0,
    };
    if !looped.is_empty() {
        // Each round takes the project's lock while it works, not while CI runs.
        drop(session);
        let stopped = drive_ci_loops(&home, &p.cfg, looped)?;
        if flags.push {
            held += stopped;
        }
    }
    // A job's output reaches no front end; a failed job shows its last line.
    match held {
        0 => Ok(()),
        n => Err(format!("{n} run(s) asked to push wait in `pma review`").into()),
    }
}

/// The fix-CI picks that loop on a pull request, each moved to a worktree,
/// and each other one's project with why it does not. A headless run loops
/// unless `--local` keeps it on this machine; `--push` ends it at a green
/// pull request. docs/dev/ci-loop.md.
fn ci_loop_picks(
    cfg: &config::Config,
    flags: DispatchFlags,
    picks: &mut [dispatch::Pick],
) -> (Vec<String>, Vec<(String, String)>) {
    let (mut looping, mut refused) = (Vec::new(), Vec::new());
    if cfg.ci_loop_max == 0 || flags.local || flags.interactive {
        return (looping, refused);
    }
    for pick in picks.iter_mut().filter(|p| p.key == "ci") {
        match pma_core::ci_loop::refused(&pick.repo) {
            None => {
                pick.workspace = config::Workspace::Worktree;
                looping.push(pick.project.clone());
            }
            Some(why) => {
                println!("{}: no CI loop: {why}", pick.project);
                refused.push((pick.project.clone(), why));
            }
        }
    }
    (looping, refused)
}

/// Runs each project's fix-CI loop, in parallel, each with its own store.
/// Returns how many stopped before a pull request, still `ready`.
fn drive_ci_loops(
    home: &std::path::Path,
    cfg: &config::Config,
    runs: Vec<store::Run>,
) -> store::Result<usize> {
    use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
    let (failed, held) = (AtomicUsize::new(0), AtomicUsize::new(0));
    std::thread::scope(|s| {
        for run in runs {
            let (failed, held) = (&failed, &held);
            s.spawn(move || {
                let (id, project) = (run.id, run.project.clone());
                let mut say = |line: String| println!("#{id} {project}: {line}");
                let driven = Store::open_default().and_then(|store| {
                    pma_core::ci_loop::drive(&store, home, cfg, run, &mut say)?;
                    Ok(store.run(id)?.state)
                });
                match driven {
                    Err(e) => {
                        say(e.to_string());
                        failed.fetch_add(1, Relaxed);
                    }
                    Ok(store::RunState::Ready) => {
                        held.fetch_add(1, Relaxed);
                    }
                    Ok(_) => {}
                }
            });
        }
    });
    match failed.into_inner() {
        0 => Ok(held.into_inner()),
        n => Err(format!("{n} CI loop(s) stopped on an error").into()),
    }
}

/// Each project's TODO.md items as one bundle pick, in the order named; a
/// project with one item, and every signal, keeps its own pick. A project
/// with more items than a bundle takes is passed over, with a warning, so
/// the other targets still run.
fn bundled(picks: Vec<dispatch::Pick>) -> (Vec<dispatch::Pick>, Vec<String>) {
    let mut warnings = Vec::new();
    let mut out: Vec<dispatch::Pick> = Vec::new();
    let mut items: Vec<(String, Vec<dispatch::Pick>)> = Vec::new();
    for pick in picks {
        if dispatch::without_item(&pick.key) {
            out.push(pick);
        } else if let Some((_, group)) = items.iter_mut().find(|(p, _)| *p == pick.project) {
            group.push(pick);
        } else {
            items.push((pick.project.clone(), vec![pick]));
        }
    }
    for (project, mut group) in items {
        if group.len() == 1 {
            out.extend(group);
            continue;
        }
        if group.len() > dispatch::BUNDLE_MAX {
            warnings.push(format!(
                "{project}: {} tasks named; a bundle takes at most {}. Name fewer, \
                 or dispatch them one run each with --separate",
                group.len(),
                dispatch::BUNDLE_MAX
            ));
            continue;
        }
        let items: Vec<store::RunItem> = group
            .iter()
            .map(|p| store::RunItem {
                key: p.key.clone(),
                text: p.text.clone(),
                gh: p.gh,
                dropped: false,
            })
            .collect();
        let mut pick = group.swap_remove(0);
        pick.key = dispatch::BUNDLE.into();
        pick.text = dispatch::bundle_text(&items);
        pick.gh = None;
        pick.quadrant = None;
        pick.items = items;
        out.push(pick);
    }
    (out, warnings)
}

/// Approves and pushes each finished run whose recorded gates are clean;
/// names why each other one waits in `pma review`. Returns how many changed
/// something and were not pushed.
fn push_clean(
    store: &Store,
    home: &std::path::Path,
    cfg: &config::Config,
    finished: Vec<store::Run>,
) -> Result<usize> {
    let by = api::whoami();
    let mut approved = Vec::new();
    let mut held = 0;
    for mut run in finished {
        let mut reasons = pma_core::accept::review_reasons(&run);
        // A fix-CI run the loop refused does not go to the default branch
        // instead; `ci_loop.max 0` is what restores a direct push.
        if let Some(why) = run.error.as_ref().filter(|e| e.starts_with("no CI loop")) {
            reasons.push(why.clone());
        }
        if run.changed_nothing() {
            println!(
                "#{} {}: changed nothing; nothing to push",
                run.id, run.project
            );
            continue;
        }
        if !reasons.is_empty() {
            held += 1;
            println!(
                "#{} {}: waits in `pma review`: {}",
                run.id,
                run.project,
                reasons.join("; ")
            );
            continue;
        }
        dispatch::approve(store, &mut run, &by)?;
        approved.push(run);
    }
    let mut ticked = Vec::new();
    publish::publish(
        store,
        home,
        cfg,
        approved,
        publish::Target::Push,
        None,
        |run, outcome| match outcome {
            Ok(said) => {
                println!("#{} {}: {said}", run.id, run.project);
                ticked.push((run.project.clone(), run.repo.clone()));
            }
            Err(e) => {
                held += 1;
                println!("#{} {}: not pushed: {e}", run.id, run.project)
            }
        },
    )?;
    rescan_ticked(ticked);
    Ok(held)
}

/// Whether `line` is an item a run in review has ticked in its clone, which
/// has left the task list but is still that run's.
fn ticked_by_a_run(store: &Store, row: &store::ProjectRow, line: i64) -> bool {
    let Ok(text) = std::fs::read_to_string(row.path.join("TODO.md")) else {
        return false;
    };
    let Some(item) = text
        .lines()
        .nth((line - 1).max(0) as usize)
        .and_then(|l| l.trim_start().strip_prefix("- [x] "))
    else {
        return false;
    };
    let item = pma_core::todo::normal_text(item);
    store.runs().is_ok_and(|runs| {
        runs.iter().any(|r| {
            r.project == row.name
                && !r.state.is_final()
                && item.starts_with(&pma_core::todo::normal_text(&r.text))
        })
    })
}

/// Rereads `TODO.md` in each `(project, clone)` a publish just ticked, so the
/// task lists stop showing the item. A failure here leaves the publish done.
fn rescan_ticked(mut ticked: Vec<(String, PathBuf)>) {
    ticked.sort();
    ticked.dedup();
    if let Err(e) = rescan(&ticked) {
        eprintln!("warning: task list not refreshed: {e}; `pma scan` refreshes it");
    }
}

fn rescan(projects: &[(String, PathBuf)]) -> Result<()> {
    pma_core::refresh::rescan(&mut Store::open_default()?, projects)
}

/// The project's open items from the last scan, one priority or all of them.
fn task_rows(tasks: &[store::TaskRow], project: &str, want: Option<Priority>) -> Vec<choose::Row> {
    tasks
        .iter()
        .filter(|t| t.project == project && want.is_none_or(|p| t.priority == p))
        .map(task_row)
        .collect()
}

fn task_row(t: &store::TaskRow) -> choose::Row {
    choose::Row {
        key: t.key.clone(),
        text: t.text.clone(),
        line: Some(t.line),
        gh: t.gh,
        priority: t.priority.name().into(),
        blocked: t
            .tags
            .iter()
            .any(|g| g == "manual")
            .then(|| "tagged #manual, which is class D and never dispatched".to_string()),
    }
}

/// A placed task, dropped when it is a signal no agent can act on.
fn placed_row(x: &rank::Placed) -> Option<choose::Row> {
    Some(choose::Row {
        key: x.task.key.clone()?,
        text: x.task.text.clone(),
        line: x.task.line,
        gh: None,
        priority: x.task.priority.name().into(),
        blocked: None,
    })
}

/// The `ci` and `deps` signals the last scan left on a project. The text is
/// the task an agent is given, so it is built in one place only.
fn signal_rows(row: &store::ProjectRow) -> Vec<choose::Row> {
    let signal = |key: &str, text: String| choose::Row {
        key: key.into(),
        text,
        line: None,
        gh: None,
        priority: "signal".into(),
        blocked: None,
    };
    let mut rows = Vec::new();
    if let scan::Ci::Failing(w) = &row.ci {
        rows.push(signal("ci", format!("fix CI: {}", w.join(", "))));
    }
    if let Some(n) = row.deps.filter(|n| *n > 0) {
        rows.push(signal("deps", format!("update dependencies: {n} outdated")));
    }
    rows
}

/// Where a task is named on the command line: `project:line`, or
/// `project:ci` and the other signals.
fn at(project: &str, row: &choose::Row) -> String {
    match row.line {
        Some(line) => format!("{project}:{line}"),
        None => format!("{project}:{}", row.key),
    }
}

/// Why a task cannot be dispatched now, as the store knows it. `#manual` is
/// not here: the tags that decide a class are read from origin at dispatch,
/// not from the last local scan.
fn blocked(
    store: &Store,
    active: &[store::Run],
    project: &str,
    row: &choose::Row,
    retry: bool,
) -> Result<Option<String>> {
    if has_run(active, project, &row.key, &row.text) {
        return Ok(Some("already has a run; see `pma review`".into()));
    }
    let spent = store.consumed_attempts(project, &dispatch::revision(&row.text))?;
    if !retry && spent >= dispatch::ATTEMPT_LIMIT {
        let at = at(project, row);
        return Ok(Some(format!(
            "{spent} attempts on `{}` were used without an accepted result; \
             reword the task, or `pma dispatch {at} --retry`. Any worktree it \
             left is removed by `pma review <id> --reject`",
            row.text
        )));
    }
    Ok(None)
}

/// Opens the project's tasks in a list. `None` when the list was cancelled.
fn chosen(project: &str, rows: Vec<choose::Row>) -> Result<Option<Vec<choose::Row>>> {
    use std::io::IsTerminal;
    if rows.is_empty() {
        return Err(format!("{project}: nothing open at the last scan; run `pma scan`").into());
    }
    if !std::io::stdin().is_terminal() || !std::io::stdout().is_terminal() {
        return Err(format!(
            "`pma dispatch {project}` opens a list, which needs a terminal; \
             name tasks such as `{project}:31`, or `{project}:critical`"
        )
        .into());
    }
    let mut app = choose::App::new(project.to_string(), rows);
    Ok(choose::run(&mut app)?)
}

/// Where a finished clone run's change is, and what to do with it.
fn clone_outcome(run: &store::Run) -> String {
    match run.state {
        RunState::Ready => format!(
            "edited {} in place; `git diff` shows it, `pma review {}` approves or reverts it",
            run.repo.display(),
            run.id
        ),
        _ => format!(
            "{}; `pma review {} --reject` reverts what it left in {}",
            run.state.name(),
            run.id,
            run.repo.display()
        ),
    }
}

/// Reads CI again for each project a CI task may come from: one named whole
/// or by `:ci`, or with `auto`, any failing at the last scan. Returns the
/// projects read, so a CI task gone since reads as fixed.
fn refresh_ci(store: &mut Store, targets: &[String], auto: bool) -> Result<Vec<String>> {
    let named: Vec<(&str, dispatch::Target)> = targets
        .iter()
        .filter_map(|t| dispatch::target(t).ok())
        .collect();
    let due: Vec<(String, std::path::PathBuf)> = store
        .projects()?
        .into_iter()
        .filter(|r| r.absent_since.is_none())
        .filter(|r| {
            let failing = matches!(r.ci, scan::Ci::Failing(_));
            named.iter().any(|(p, what)| {
                *p == r.name
                    && match what {
                        dispatch::Target::Signal(s) => s == "ci",
                        dispatch::Target::Project => failing,
                        _ => false,
                    }
            }) || (auto && failing && (named.is_empty() || named.iter().any(|(p, _)| *p == r.name)))
        })
        .map(|r| (r.name, r.path))
        .collect();
    if due.is_empty() {
        return Ok(Vec::new());
    }
    for warning in pma_core::refresh::ci(store, &due)? {
        eprintln!("warning: {warning}");
    }
    Ok(due.into_iter().map(|(name, _)| name).collect())
}

/// Prepares up to `wanted` picks and runs them, reporting each. Returns the
/// finished runs, so a caller that owns a set of tasks can record them.
fn run_picks(
    store: &Store,
    home: &std::path::Path,
    cfg: &config::Config,
    over: &dispatch::Overrides,
    picks: &[dispatch::Pick],
    wanted: usize,
    retry: bool,
) -> Result<Vec<store::Run>> {
    let mut queued = Vec::new();
    // A project-level failure, such as a failed fetch, skips the project.
    let mut unreachable: Vec<&str> = Vec::new();
    for pick in picks {
        if queued.len() == wanted {
            break;
        }
        if unreachable.contains(&pick.project.as_str()) {
            continue;
        }
        match dispatch::prepare(store, home, cfg, over, pick) {
            Ok(dispatch::Prepared::Queued(run, dropped)) => {
                for why in dropped {
                    eprintln!("warning: {why}");
                }
                println!("#{} {}: {}", run.id, run.project, run.text);
                queued.push(*run);
            }
            Ok(dispatch::Prepared::Refused(why)) => eprintln!("warning: {why}"),
            Err(e) => {
                eprintln!("warning: {}: {e}", pick.project);
                unreachable.push(&pick.project);
            }
        }
    }
    if queued.is_empty() {
        return Err("no run started".into());
    }
    let mut finished = dispatch::execute(store, home, cfg, over, queued, retry, |run| {
        println!("{}", report::run_line(run));
    })?;
    if picks.iter().any(|p| p.local) {
        let mut applied = 0;
        for run in &mut finished {
            // A clone run already edited its clone; it waits there.
            if run.workspace == config::Workspace::Clone {
                println!("#{} {}: {}", run.id, run.project, clone_outcome(run));
                continue;
            }
            match publish::land_local(store, home, run) {
                Ok((landed, said)) => {
                    applied += (landed == publish::Landed::Applied) as usize;
                    println!("#{} {}: {said}", run.id, run.project);
                }
                Err(e) => println!("#{} {}: left in `pma review`: {e}", run.id, run.project),
            }
        }
        // From 0.0: `Sum` for f64 starts at -0.0, which prints as `$-0.00`.
        let spent = finished
            .iter()
            .filter_map(|r| r.cost_usd)
            .fold(0.0, |s, c| s + c);
        println!(
            "{applied} applied unstaged, {} not, ${spent:.2} spent; `git diff` in each clone",
            finished.len() - applied
        );
        return Ok(finished);
    }
    for run in finished
        .iter()
        .filter(|r| r.workspace == config::Workspace::Clone)
    {
        println!("#{} {}: {}", run.id, run.project, clone_outcome(run));
    }
    let ready = finished
        .iter()
        .filter(|r| r.state == RunState::Ready)
        .count();
    let spent = finished
        .iter()
        .filter_map(|r| r.cost_usd)
        .fold(0.0, |a, c| a + c);
    println!(
        "{ready} ready, {} failed, ${spent:.2} spent; see `pma review`",
        finished.len() - ready
    );
    Ok(finished)
}

#[allow(clippy::too_many_arguments)]
fn run_review(
    ids: &[i64],
    approve: bool,
    reject: bool,
    keep_git_changes: bool,
    infra: bool,
    rework: Option<&str>,
    minutes: Option<u32>,
    drop: &[usize],
) -> Result<()> {
    let store = Store::open_default()?;
    if ids.is_empty() {
        say(api::act(&store, Action::SettlePrs)?);
        return show_with(&store, Query::Runs);
    }
    if ids.len() > 1 {
        if !approve {
            return Err("name one run, or several ids with --approve".into());
        }
        if !drop.is_empty() {
            return Err("--drop names the items of one run; approve it on its own".into());
        }
        say(api::act(&store, Action::ApproveRuns { ids: ids.to_vec() })?);
        // After the approval, which refuses the whole list: a refused list
        // records nothing, so running it again does not count the time twice.
        if let Some(minutes) = minutes {
            for &id in ids {
                say(api::act(&store, Action::AddReviewTime { id, minutes })?);
            }
        }
        return Ok(());
    }
    let id = ids[0];
    // Added before the action, so a rework's own review time is not lost when
    // the run is reviewed again.
    if let Some(minutes) = minutes {
        say(api::act(&store, Action::AddReviewTime { id, minutes })?);
    }
    if approve {
        say(api::act(
            &store,
            Action::ApproveRun {
                id,
                seen: None,
                drop: drop.to_vec(),
            },
        )?);
    } else if reject {
        say(api::act(
            &store,
            Action::RejectRun {
                id,
                keep_git_changes,
                leave_files: false,
                infra,
                seen: None,
            },
        )?);
    } else if let Some(feedback) = rework {
        // In the foreground: a front end queues this command as a job.
        let project = store.run(id)?.project;
        let session = Session::acquire_projects(&store::home()?, &[project])?;
        store.fail_interrupted_runs(&session)?;
        let cfg = api::config(&store)?;
        let mut run = store.run(id)?;
        dispatch::rework(&store, &store::state_home()?, &cfg, &mut run, feedback)?;
        println!("{}", report::run_line(&run));
    } else {
        api::settle_interrupted(&store)?;
        show_with(&store, Query::Run { id })?;
    }
    Ok(())
}

/// Merges run `id`'s pull request; with `fix`, has an agent resolve its
/// conflicts, in the foreground: a front end queues this command as a job.
fn run_merge(id: i64, fix: bool) -> Result<()> {
    let store = Store::open_default()?;
    if !fix {
        // In the foreground: this is the command a front end's merge queues.
        let mut run = store.run(id)?;
        println!("{}", publish::merge(&store, &mut run)?);
        return Ok(());
    }
    let project = store.run(id)?.project;
    let session = Session::acquire_projects(&store::home()?, &[project])?;
    store.fail_interrupted_runs(&session)?;
    let cfg = api::config(&store)?;
    let mut run = store.run(id)?;
    dispatch::fix_conflicts(&store, &store::state_home()?, &cfg, &mut run)?;
    println!("{}", report::run_line(&run));
    Ok(())
}

/// Rejects failed run `id` and dispatches its task again with the agent and
/// model its last attempt ran. The target is found before the rejection, so
/// a task that cannot be found leaves the run as it was.
fn retry_run(id: i64) -> Result<()> {
    let store = Store::open_default()?;
    let run = store.run(id)?;
    if run.state != RunState::Failed {
        return Err(format!(
            "run #{id} is {}; --retry takes a failed run",
            run.state.name()
        )
        .into());
    }
    // A failed conflict fix runs again; the pull request still holds the task.
    if run.fixing_pr().is_some() {
        say(api::act(
            &store,
            Action::RejectRun {
                id,
                keep_git_changes: false,
                leave_files: false,
                infra: false,
                seen: Some(RunState::Failed.name().to_string()),
            },
        )?);
        return run_merge(id, true);
    }
    let line = |key: &str| -> Result<String> {
        store
            .tasks()?
            .into_iter()
            .find(|t| t.project == run.project && t.key == key)
            .map(|t| format!("{}:{}", run.project, t.line))
            .ok_or_else(|| {
                format!(
                    "run #{id}'s item is not in {}'s TODO.md as last scanned; `pma scan` it",
                    run.project
                )
                .into()
            })
    };
    // A prompt is dispatched again from the text the run kept.
    let prompt =
        match run.task_key == dispatch::PROMPT {
            true => Some(run.description.clone().ok_or_else(|| {
                format!("run #{id} kept no prompt; dispatch it again with --prompt")
            })?),
            false => None,
        };
    let targets = if dispatch::is_signal(&run.task_key) {
        vec![format!("{}:{}", run.project, run.task_key)]
    } else if prompt.is_some() {
        vec![run.project.clone()]
    } else if run.task_key == dispatch::BUNDLE {
        run.items
            .iter()
            .map(|i| line(&i.key))
            .collect::<Result<Vec<_>>>()?
    } else if dispatch::without_item(&run.task_key) {
        return Err(format!(
            "run #{id} is part of `{}`; run that again instead",
            run.task_key
        )
        .into());
    } else {
        vec![line(&run.task_key)?]
    };
    say(api::act(
        &store,
        Action::RejectRun {
            id,
            keep_git_changes: false,
            leave_files: false,
            infra: false,
            seen: Some(RunState::Failed.name().to_string()),
        },
    )?);
    let model = store
        .attempts(Some(id))?
        .last()
        .and_then(|a| a.model.clone());
    run_dispatch(
        &targets,
        &[],
        false,
        None,
        true,
        DispatchFlags {
            interactive: run.interactive,
            ..dispatch_flags(false, run.workspace == config::Workspace::Worktree, false)
        },
        &dispatch::Overrides {
            agent: Some(run.agent),
            model,
            preset: None,
        },
        prompt.as_deref(),
    )
}

fn show_usage(days: i64) -> Result<()> {
    use pma_core::usage;
    let store = Store::open_default()?;
    let events = usage::read_in(&usage::dir()?, dates::now() - days * 86_400)?;
    if !api::config(&store)?.usage_log {
        println!("usage_log is off; `pma config usage_log on` turns it back on");
    }
    print!("{}", usage::summary(&events, &usage::panes_now(&store)));
    Ok(())
}

fn show_stale(names: &[String], tags: &[String], count: Option<usize>) -> Result<()> {
    show(Query::Stale {
        of: selection(names, tags),
        count,
    })
}

fn campaign_command(action: Option<CampaignAction>) -> Result<()> {
    let store = Store::open_default()?;
    let Some(action) = action else {
        return show_with(&store, Query::Campaigns);
    };
    match action {
        CampaignAction::Add {
            name,
            text,
            projects,
            describe,
            class,
        } => {
            let known = store.projects()?;
            for p in &projects {
                if !known.iter().any(|r| &r.name == p) {
                    return Err(format!("unknown project `{p}`; run `pma scan`").into());
                }
            }
            let class = match class.as_deref() {
                None => class::Class::Specified,
                Some(c) => class::Class::parse(c)
                    .ok_or_else(|| format!("unknown class `{c}`; expected A, A-, B, C or D"))?,
            };
            if !class.dispatchable() {
                return Err(format!("class {} is never dispatched", class.name()).into());
            }
            let mut members: Vec<(String, Option<i64>)> =
                projects.iter().map(|p| (p.clone(), None)).collect();
            members.sort();
            members.dedup();
            store.add_campaign(&store::Campaign {
                name: name.clone(),
                text,
                description: describe.unwrap_or_default(),
                class,
                created_at: dates::now(),
                members,
            })?;
            println!("campaign `{name}` defined; `pma campaign run {name}` starts it");
        }
        CampaignAction::Rm { name, confirm } => {
            if !confirm.approve(&format!("remove campaign `{name}`"))? {
                return Ok(());
            }
            if !store.remove_campaign(&name)? {
                return Err(format!("unknown campaign `{name}`").into());
            }
        }
        CampaignAction::Show { name } => show_with(&store, Query::Campaign { name })?,
        CampaignAction::Run { name, count } => return run_campaign(&name, count),
    }
    Ok(())
}

/// Dispatches the members that have no live run. Repeating it is safe: a
/// member whose run is still open is passed over, so a restart after a
/// failure does not open a second pull request for it.
fn run_campaign(name: &str, count: Option<usize>) -> Result<()> {
    let store = Store::open_default()?;
    let home = store::state_home()?;
    let session = Session::acquire(&store::home()?)?;
    store.fail_interrupted_runs(&session)?;
    let cfg = api::config(&store)?;
    let campaign = store.campaign(name)?;
    let rows = store.projects()?;
    let active = store.runs()?;

    let mut picks = Vec::new();
    for (project, run) in &campaign.members {
        // A member with a run that is not final is left alone, whatever its
        // state. Dispatching over a failed run would leave its worktree
        // behind and could open a second pull request for the same work;
        // rejecting or reworking it is the reviewer's call, not this one.
        if let Some(open) = run
            .and_then(|id| active.iter().find(|r| r.id == id))
            .filter(|r| !r.state.is_final())
        {
            println!(
                "{project}: #{} is {}; reject or rework it to dispatch again",
                open.id,
                open.state.name()
            );
            continue;
        }
        let Some(row) = rows
            .iter()
            .find(|r| &r.name == project && r.absent_since.is_none())
        else {
            eprintln!("warning: {project} is not under a root; skipped");
            continue;
        };
        picks.push(dispatch::Pick {
            workflow: None,
            project: project.clone(),
            repo: row.path.clone(),
            key: format!("campaign:{name}"),
            text: campaign.text.clone(),
            gh: None,
            tier: row.tier,
            class: Some(campaign.class),
            details: (!campaign.description.trim().is_empty())
                .then(|| format!("{}\n", campaign.description.trim_end())),
            quadrant: None,
            local: false,
            interactive: false,
            workspace: cfg.workspace,
            items: Vec::new(),
        });
    }
    if picks.is_empty() {
        println!("every member of `{name}` has a run; see `pma campaign show {name}`");
        return Ok(());
    }
    let wanted = count.unwrap_or(picks.len());
    let finished = run_picks(
        &store,
        &home,
        &cfg,
        &Default::default(),
        &picks,
        wanted,
        false,
    )?;
    for run in &finished {
        store.set_campaign_run(name, &run.project, run.id)?;
    }
    println!("`pma campaign show {name}` lists what each repository did");
    Ok(())
}

/// A policy document from a file, stdin, or a stored revision number.
/// A document from a file: a script builds one, JSON is read as one. Both end
/// up as the same `Document`, so everything downstream is one path.
/// The flags, with a named preset read. A flag beside one wins: it is the more
/// specific statement of intent.
fn overrides(
    agent: Option<String>,
    model: Option<String>,
    preset: Option<String>,
) -> Result<dispatch::Overrides> {
    let preset = match preset {
        None => None,
        Some(name) => Some(Store::open_default()?.preset(&name)?),
    };
    Ok(dispatch::Overrides {
        agent,
        model,
        preset,
    })
}

/// A project's record. Bare, it lists the projects: what each is called, its
/// tier, its tags and when it was last scanned.
fn project_command(action: Option<ProjectAction>) -> Result<()> {
    let Some(action) = action else {
        let store = Store::open_default()?;
        let projects = store.projects()?;
        if projects.is_empty() {
            println!("no projects; `pma root add <dir>` then `pma scan`");
            return Ok(());
        }
        let tags = store.project_tags()?;
        let rows: Vec<Vec<String>> = projects
            .iter()
            .map(|p| {
                let mine: Vec<&str> = tags
                    .iter()
                    .filter(|(project, _)| *project == p.name)
                    .map(|(_, tag)| tag.as_str())
                    .collect();
                vec![
                    p.name.clone(),
                    match p.tier {
                        Some(t) => format!("tier {t}"),
                        None => "untiered".into(),
                    },
                    mine.join(","),
                    match p.absent_since {
                        Some(_) => "absent".into(),
                        None => String::new(),
                    },
                    match p.scanned_at {
                        Some(at) => report::ago(dates::now() - at),
                        None => "never scanned".into(),
                    },
                ]
            })
            .collect();
        print!("{}", report::table(&rows, ""));
        println!(
            "\n`pma project tier <1-5> <project>...` sets tiers; \
             `pma project export\n  <file.csv>` writes them all to edit at \
             once, `import` reads it back."
        );
        return Ok(());
    };
    match action {
        ProjectAction::Show { name } => show(Query::Project { name: named(name)? }),
        ProjectAction::Tier { tier, projects } => set_tier(&tier, &projects),
        ProjectAction::Export { file } => export_projects(&file),
        ProjectAction::Import { file, confirm } => import_projects(&file, confirm),
        ProjectAction::Tag { action } => tag(action),
        ProjectAction::Forget { project, confirm } => forget(&project, confirm),
        ProjectAction::Clone {
            projects,
            tags,
            root,
            confirm,
        } => clone_projects(&projects, &tags, root.as_deref(), confirm),
    }
}

fn preset_command(action: Option<PresetAction>) -> Result<()> {
    let store = Store::open_default()?;
    let cfg = api::config(&store)?;
    let Some(action) = action else {
        let presets = store.presets()?;
        if presets.is_empty() {
            println!(
                "no presets. `pma preset set <name> <agent> [model] [args...]` names one, \n\
                 and `pma agent` lists each worker and its own default model."
            );
            return Ok(());
        }
        let rows: Vec<Vec<String>> = presets
            .iter()
            .map(|p| {
                vec![
                    format!(
                        "{} {}",
                        if cfg.preset.as_deref() == Some(&p.name) {
                            "*"
                        } else {
                            " "
                        },
                        p.name
                    ),
                    p.agent.clone(),
                    p.model.clone().unwrap_or_else(|| "its own default".into()),
                    p.args.join(" "),
                    match store.agent(&p.agent) {
                        Ok(_) => String::new(),
                        Err(_) => "no such worker".into(),
                    },
                ]
            })
            .collect();
        print!("{}", report::table(&rows, ""));
        println!(
            "\n* is `pma config preset`. `-p <name>` uses one for a command; \
             `pma preset use <name>`\n  makes it the default, and `-a` or `-m` beside \
             either one wins."
        );
        return Ok(());
    };
    match action {
        PresetAction::Set {
            name,
            agent,
            model,
            args,
        } => {
            let p = store::Preset {
                name: name.clone(),
                agent: agent.clone(),
                model: model.clone().filter(|m| !m.is_empty()),
                args,
            };
            store.set_preset(&p)?;
            println!(
                "preset `{name}`: {agent}{}{}",
                p.model.map(|m| format!(" at {m}")).unwrap_or_default(),
                if p.args.is_empty() {
                    String::new()
                } else {
                    format!(" with {}", p.args.join(" "))
                }
            );
        }
        PresetAction::Use { name } => {
            // Read first, so naming one that does not exist changes nothing.
            store.preset(&name)?;
            store.set_config("preset", &name)?;
            println!("`{name}` is the default preset");
        }
        PresetAction::Rm { name, confirm } => {
            if !confirm.approve(&format!("remove preset `{name}`"))? {
                return Ok(());
            }
            if !store.remove_preset(&name)? {
                return Err(format!("no preset `{name}`").into());
            }
            if cfg.preset.as_deref() == Some(name.as_str()) {
                store.set_config("preset", "")?;
            }
        }
    }
    Ok(())
}

fn workflow_document(file: &str) -> Result<(workflow::Document, Option<String>)> {
    let text = if file == "-" {
        let mut text = String::new();
        std::io::Read::read_to_string(&mut std::io::stdin(), &mut text)?;
        text
    } else {
        std::fs::read_to_string(file).map_err(|e| format!("{file}: {e}"))?
    };
    if file.ends_with(".rhai") {
        Ok((workflow::Document::from_script(&text, file)?, Some(text)))
    } else {
        Ok((workflow::Document::parse(&text)?, None))
    }
}

/// Per node, and the total. `units` is the argument bag the estimate assumes.
fn workflow_estimate(
    doc: &workflow::Document,
    w: &workflow::Workflow,
    units: i64,
    budget: f64,
) -> Result<workflow::Estimate> {
    let estimate = doc.estimate(&w.name, units, budget)?;
    // The rows are the flat graph's nodes, so the op each one applies is read
    // from there rather than from the call site the document wrote.
    let flat = doc.flatten(&w.name)?;
    let effects = match w.effects.names().as_slice() {
        [] => "pure".to_string(),
        names => names.join(" "),
    };
    println!(
        "{}(in: [{}]{}) -> [{}]  {effects}",
        w.name,
        w.input,
        w.params
            .iter()
            .map(|(k, p)| format!(", {k} = {}", p.default))
            .collect::<String>(),
        w.output.as_deref().unwrap_or("")
    );
    let mut rows = vec![
        ["node", "op", "in", "out", "runs", "agent runs"]
            .iter()
            .map(|s| (*s).to_string())
            .collect::<Vec<_>>(),
    ];
    for b in &estimate.per_node {
        let op = match flat.node(&b.node).map(|n| &n.op) {
            Some(workflow::Op::Map(m)) => format!("map {}", m.out.name()),
            Some(op) => op.name().to_string(),
            None => String::new(),
        };
        rows.push(vec![
            b.node.clone(),
            op,
            b.units_in.to_string(),
            b.units_out.to_string(),
            b.runs.to_string(),
            b.agent_runs.to_string(),
        ]);
    }
    print!("{}", report::table(&rows, "  "));
    println!(
        "  worst case: {} agent runs, {} edits, ${:.2} at ${:.2} per run\n",
        estimate.agent_runs, estimate.edits, estimate.cost, budget
    );
    Ok(estimate)
}

fn workflow_command(action: Option<WorkflowAction>) -> Result<()> {
    let Some(action) = action else {
        return show(Query::Workflows);
    };
    match action {
        WorkflowAction::Library => {
            print!("{}", workflow::LIBRARY);
            Ok(())
        }
        WorkflowAction::Check {
            file,
            units,
            emit_json,
        } => {
            if emit_json {
                if !file.ends_with(".rhai") {
                    return Err(
                        "--emit-json prints what a script built; this is already JSON".into(),
                    );
                }
                let text = std::fs::read_to_string(&file).map_err(|e| format!("{file}: {e}"))?;
                println!(
                    "{}",
                    serde_json::to_string_pretty(&script::script_json(&text, &file)?)?
                );
                return Ok(());
            }
            let (doc, _) = workflow_document(&file)?;
            // A document is read without a store when there is none; the
            // budget only scales the estimate.
            let budget = Store::open_default()
                .and_then(|s| api::config(&s))
                .map_or(Config::default().agent_budget, |c| c.agent_budget);
            for w in &doc.workflows {
                workflow_estimate(&doc, w, units, budget)?;
            }
            if let Ok(store) = Store::open_default() {
                for w in &doc.workflows {
                    warn_unrouted(&store, &doc.flatten(&w.name)?)?;
                }
            }
            let unbuilt = doc.unbuilt();
            if !unbuilt.is_empty() {
                println!("not runnable yet, so `propose` refuses it:");
                for u in &unbuilt {
                    println!("  {u}");
                }
            }
            Ok(())
        }
        WorkflowAction::Propose { file, by } => {
            let store = Store::open_default()?;
            let cfg = api::config(&store)?;
            let (doc, source) = workflow_document(&file)?;
            // A revision is what runs. One that states a construct the
            // runtime does not take would run as something other than its
            // text, so it is refused here rather than ignored there.
            let unbuilt = doc.unbuilt();
            if !unbuilt.is_empty() {
                return Err(format!(
                    "not runnable yet:\n  {}\n`pma workflow check` still prices it",
                    unbuilt.join("\n  ")
                )
                .into());
            }
            // Over one unit of input: the argument bag is not known until a
            // pass names its target, so the stored figure is per unit and a
            // pass multiplies it.
            let mut runs = 0;
            let mut cost = 0.0f64;
            for w in &doc.workflows {
                let estimate = workflow_estimate(&doc, w, 1, cfg.agent_budget)?;
                runs = runs.max(estimate.agent_runs);
                cost = cost.max(estimate.cost);
            }
            let n = store.add_workflow_revision(
                &doc,
                source.as_deref(),
                &by.unwrap_or_else(whoami),
                runs,
                cost,
            )?;
            println!(
                "revision {n} stored as a draft: at most ${cost:.2} per unit of input.\n\
                 `pma workflow activate {n}` puts it in effect."
            );
            Ok(())
        }
        WorkflowAction::Activate { revision, by } => {
            let store = Store::open_default()?;
            let cfg = api::config(&store)?;
            let found = store
                .workflow_revisions()?
                .into_iter()
                .find(|r| r.revision == revision)
                .ok_or_else(|| format!("no workflow revision {revision}"))?;
            // The ceiling is per unit of input, and it is checked here rather
            // than at parse: the document is not wrong, the budget is a
            // setting.
            if let Some(cost) = found.worst_case_cost
                && cost > cfg.workflow_budget
            {
                return Err(format!(
                    "revision {revision} could cost ${cost:.2} per unit of input, over \
                     workflow_budget of ${:.2}. Lower a cap, or raise the budget with \
                     `pma config workflow_budget <n>`.",
                    cfg.workflow_budget
                )
                .into());
            }
            store.activate_workflow(revision, &by.unwrap_or_else(whoami))?;
            println!("revision {revision} is in effect");
            let doc = found.document()?;
            for w in &doc.workflows {
                warn_unrouted(&store, &doc.flatten(&w.name)?)?;
            }
            Ok(())
        }
        WorkflowAction::Run {
            name,
            projects,
            tag,
            instance,
            set,
            dry_run,
            approve,
            unattended,
            local,
            worktree,
            detach,
            cap,
            agent,
            model,
            preset,
        } => {
            if detach {
                return jobs::enqueue(&Store::open_default()?, &projects);
            }
            let store = Store::open_default()?;
            // A pass runs agents and edits worktrees, so it holds the session
            // lock for its whole run, as `pma dispatch` does.
            let session = Session::acquire(&store::home()?)?;
            store.fail_interrupted_runs(&session)?;
            let cfg = api::config(&store)?;
            // The flags cover the whole pass and are not stored: a pass
            // resolves its worker exactly as a dispatch does.
            // Kept for a job that stops at a plan: its approval must resolve
            // the same worker, or the plan id differs.
            let flags: Vec<String> = [("-a", &agent), ("-m", &model), ("-p", &preset)]
                .into_iter()
                .filter_map(|(f, v)| v.as_ref().map(|v| [f.to_string(), v.clone()]))
                .flatten()
                .collect();
            let over = overrides(agent, model, preset)?;
            // An instance is frozen at the revision it started under. Reading
            // the active revision instead would walk units one graph wrote
            // with another graph's edge indexes.
            let revision = match instance {
                Some(id) => {
                    let found = store.workflow_instance(id)?.ok_or_else(|| {
                        format!("no workflow instance {id}; `pma workflow` lists them")
                    })?;
                    if found.workflow != name {
                        return Err(format!(
                            "instance {id} runs `{}`, not `{name}`",
                            found.workflow
                        )
                        .into());
                    }
                    match found.outcome.as_deref() {
                        Some("stopped") => {
                            return Err(format!("instance {id} was stopped").into());
                        }
                        Some("capped") if cap.is_empty() => {
                            return Err(format!(
                                "instance {id} stopped: capped. Resume it with a higher cap: \
                                 `--cap max_units=<n>` or `--cap max_edits=<n>`"
                            )
                            .into());
                        }
                        _ => {}
                    }
                    if !projects.is_empty() || tag.is_some() || !set.is_empty() {
                        return Err(format!(
                            "instance {id} holds the target and arguments it started with; \
                             `--instance` takes no projects, no `--tag` and no `--set`"
                        )
                        .into());
                    }
                    store.workflow_revision(found.revision)?.ok_or_else(|| {
                        format!(
                            "instance {id} ran under revision {}, which is gone",
                            found.revision
                        )
                    })?
                }
                None => store
                    .active_workflow()?
                    .ok_or("no workflow revision is in effect; `pma workflow activate <rev>`")?,
            };
            let doc = revision.document()?;
            if doc.workflow(&name).is_none() {
                return Err(
                    format!("revision {} has no workflow `{name}`", revision.revision).into(),
                );
            }
            // A pass walks the flat graph: a call is resolved before anything
            // runs, so the frontier, the caps and the edge indexes a move is
            // keyed by are all one graph's.
            let mut w = doc.flatten(&name)?;

            let (instance, args) = match instance {
                Some(id) => {
                    let found = store.workflow_instance(id)?.expect("loaded above");
                    let mut args: serde_json::Value =
                        serde_json::from_str(&found.args).unwrap_or(serde_json::json!({}));
                    if !cap.is_empty() {
                        raise_caps(&mut args, &w.caps, &cap)?;
                        store.reopen_instance(id, &args.to_string())?;
                        println!("instance {id}: caps raised, recorded on the instance");
                    }
                    w = w.with_arguments(&w.arguments(&args));
                    (id, args)
                }
                None => {
                    let mut names = projects.clone();
                    if let Some(tag) = &tag {
                        for (project, t) in store.project_tags()? {
                            if t == *tag && !names.contains(&project) {
                                names.push(project);
                            }
                        }
                    }
                    let mut args = serde_json::to_value(w.bind(&set)?)?;
                    if local {
                        args["@local"] = serde_json::Value::Bool(true);
                    }
                    if worktree {
                        args["@worktree"] = serde_json::Value::Bool(true);
                    }
                    // Guards hold against unit data alone, so the arguments
                    // go into them here, before any unit enters the graph.
                    w = w.with_arguments(&w.arguments(&args));
                    let units = pass::root_units(&store, &doc, &name, &names)?;
                    // The per-unit ceiling was weighed at activation. What a
                    // pass spends is bounded by `batch_budget` and by the plan
                    // approved for it.
                    let estimate = doc.estimate(&name, units.len() as i64, cfg.agent_budget)?;
                    // A dry run plans and prices and writes nothing: an
                    // instance it left behind would be an open instance
                    // nobody meant to start.
                    if dry_run {
                        let moves: Vec<(String, usize, bool)> = units
                            .iter()
                            .flat_map(|u| {
                                pass::entry_moves(&w, u)
                                    .into_iter()
                                    .map(move |(edge, taken, _)| (u.id.clone(), edge, taken))
                            })
                            .collect();
                        let (rules, plan) =
                            pass::plan_over(&store, &cfg, &over, &w, &args, &units, &moves)?;
                        println!(
                            "`{name}` over {} unit(s), at most ${:.2} in all",
                            units.len(),
                            estimate.cost
                        );
                        warn_unrouted(&store, &w)?;
                        print_dry_run(&rules, &plan);
                        return Ok(());
                    }
                    let target = match &tag {
                        Some(t) => format!("--tag {t}"),
                        None => names.join(" "),
                    };
                    // The instance and its argument bag are written together:
                    // a half-entered bag would be a frozen target missing units.
                    let id = store.atomically(|| {
                        let id = store.add_workflow_instance(
                            &name,
                            revision.revision,
                            &args.to_string(),
                            &target,
                        )?;
                        for unit in &units {
                            store.add_workflow_unit(id, unit)?;
                            pass::enter(&store, id, &w, unit)?;
                        }
                        Ok(id)
                    })?;
                    println!(
                        "instance {id} of `{name}`: {} unit(s), at most ${:.2} in all",
                        units.len(),
                        estimate.cost
                    );
                    if let Some(cap) = cfg.instance_budget
                        && estimate.cost > cap
                    {
                        println!(
                            "instance_budget is ${cap:.2}: an unattended pass stops approving \
                             plans before it is passed"
                        );
                    }
                    (id, args)
                }
            };
            if let Some(caps) = args.get("@caps") {
                w.caps.max_units = caps["max_units"].as_i64().unwrap_or(w.caps.max_units);
                w.caps.max_edits = caps["max_edits"].as_i64().unwrap_or(w.caps.max_edits);
            }

            if dry_run {
                let (rules, plan) = pass::plan(&store, &cfg, &over, &w, &args, instance)?;
                warn_unrouted(&store, &w)?;
                print_dry_run(&rules, &plan);
                return Ok(());
            }

            let home = store::state_home()?;
            let given = pass::Invocation {
                home: &home,
                args: &args,
                approve: approve.as_deref(),
                unattended,
            };
            let outcome = pass::advance(&store, &cfg, &over, &doc, &w, instance, &given)?;
            for refused in &outcome.refused {
                eprintln!("refused: {refused}");
            }
            if outcome.ran {
                if let Some(plan) = &approve {
                    store.settle_jobs_awaiting(plan)?;
                }
                println!("the approved plan ran; `pma review` lists any edits it made");
            }
            for line in &outcome.landed {
                println!("{line}");
            }
            if outcome.plan.is_empty() {
                if outcome.waiting.is_empty() {
                    store.finish_instance(instance, "finished")?;
                    let _ = std::fs::remove_dir_all(
                        home.join("workflow-trees").join(instance.to_string()),
                    );
                    println!("instance {instance}: nothing left to run");
                } else {
                    for (node, n) in &outcome.waiting {
                        println!("waiting at {node}: {n} unit(s)");
                    }
                    println!(
                        "instance {instance} is waiting on a check; run it again later with \
                         `pma workflow run {name} --instance {instance}`"
                    );
                }
                return Ok(());
            }
            let plan = &outcome.plan;
            if let Some(why) = &outcome.over_budget {
                println!("{why}");
            }
            let job = jobs::current();
            if let Some(job) = job {
                let mut approve = vec![
                    "workflow".to_string(),
                    "run".into(),
                    name.clone(),
                    "--instance".into(),
                    instance.to_string(),
                    "--approve".into(),
                    plan.id(),
                ];
                approve.extend(flags);
                store.set_job_awaiting(job, &approve)?;
            }
            print!("{}", pass::describe(&plan.steps, "next: "));
            let how = match job {
                Some(job) => format!("pma job approve {job}"),
                None => format!(
                    "pma workflow run {name} --instance {instance} --approve {}",
                    plan.id()
                ),
            };
            println!(
                "\nplan {}: at most ${:.2}. Nothing was spent on it. Approve it with `{how}`.",
                plan.id(),
                plan.cost(),
            );
            Ok(())
        }
        WorkflowAction::Stop { instance } => {
            say(api::act(
                &Store::open_default()?,
                Action::StopWorkflow { instance },
            )?);
            Ok(())
        }
        WorkflowAction::Status { instance } => {
            let store = Store::open_default()?;
            print_view(api::query(&store, Query::Instance { id: instance })?);
            Ok(())
        }
        WorkflowAction::Show { revision } => {
            let store = Store::open_default()?;
            let found = match revision {
                Some(n) => store
                    .workflow_revisions()?
                    .into_iter()
                    .find(|r| r.revision == n),
                None => store.active_workflow()?,
            }
            .ok_or("no such workflow revision; `pma workflow` lists them")?;
            println!("{}", found.document);
            Ok(())
        }
    }
}

/// Names each agent node the routing policy in effect would refuse.
fn warn_unrouted(store: &Store, w: &workflow::Workflow) -> Result<()> {
    for warning in pass::unrouted(store, w)? {
        eprintln!("warning: {warning}");
    }
    Ok(())
}

/// What a dry run shows: the rule nodes that would run, then the agent runs,
/// with the plan's id when a first pass would print the same plan.
fn print_dry_run(rules: &[pass::Planned], plan: &pass::Plan) {
    let mut steps = rules.to_vec();
    steps.extend(plan.steps.iter().cloned());
    print!("{}", pass::describe(&steps, "would run: "));
    if rules.is_empty() && !plan.is_empty() {
        println!(
            "plan {}: at most ${:.2}; `--approve {}` runs it",
            plan.id(),
            plan.cost(),
            plan.id()
        );
    }
}

/// Records raised caps on an instance's arguments, under `@caps`, which no
/// parameter can be named. A cap may only go up: lowering one under work
/// already written would describe an instance that never existed.
fn raise_caps(
    args: &mut serde_json::Value,
    declared: &workflow::Caps,
    given: &[String],
) -> Result<()> {
    let mut caps = args
        .get("@caps")
        .cloned()
        .unwrap_or_else(|| serde_json::json!({}));
    for g in given {
        let (key, value) = g
            .split_once('=')
            .ok_or_else(|| format!("`{g}`: expected max_units=N or max_edits=N"))?;
        let current = match key {
            "max_units" => declared.max_units,
            "max_edits" => declared.max_edits,
            _ => {
                return Err(
                    format!("`{key}` is not a cap; expected max_units or max_edits").into(),
                );
            }
        };
        let current = caps[key].as_i64().unwrap_or(current);
        let n: i64 = value
            .parse()
            .map_err(|_| format!("`{g}`: expected a whole number"))?;
        if n <= current {
            return Err(format!("`{key}` is {current}; a raised cap must be higher").into());
        }
        caps[key] = serde_json::Value::from(n);
    }
    if !args.is_object() {
        *args = serde_json::json!({});
    }
    args["@caps"] = caps;
    Ok(())
}

fn policy_text(store: &Store, from: &str) -> Result<String> {
    if from == "-" {
        let mut text = String::new();
        std::io::Read::read_to_string(&mut std::io::stdin(), &mut text)?;
        return Ok(text);
    }
    if let Ok(n) = from.parse::<i64>() {
        return store
            .route_revisions()?
            .into_iter()
            .find(|r| r.revision == n)
            .map(|r| r.document)
            .ok_or_else(|| format!("no policy revision {n}").into());
    }
    std::fs::read_to_string(from).map_err(|e| format!("{from}: {e}").into())
}

fn route_command(action: Option<RouteAction>) -> Result<()> {
    let store = Store::open_default()?;
    let Some(action) = action else {
        let revisions = store.route_revisions()?;
        if revisions.is_empty() {
            println!(
                "no routing policy; dispatch uses `pma config agent` and each task's class.\n\
                 `pma route propose <file>` stores one."
            );
            return Ok(());
        }
        let rows: Vec<Vec<String>> = revisions
            .iter()
            .map(|r| {
                let state = match (r.activated_at, r.shadow) {
                    (None, _) => "draft".to_string(),
                    (Some(_), true) => {
                        format!("shadow, by {}", r.activated_by.as_deref().unwrap_or("?"))
                    }
                    (Some(_), false) => {
                        format!("active, by {}", r.activated_by.as_deref().unwrap_or("?"))
                    }
                };
                let routes = r.policy().map(|p| p.routes.len()).unwrap_or(0);
                vec![
                    format!("{}", r.revision),
                    state,
                    format!("{routes} routes"),
                    format!("proposed by {}", r.proposed_by),
                    report::ago(dates::now() - r.created_at),
                ]
            })
            .collect();
        print!("{}", report::table(&rows, ""));
        return Ok(());
    };
    match action {
        RouteAction::Propose { file, by } => {
            let text = policy_text(&store, &file)?;
            let n = store.add_route_revision(&text, &by.unwrap_or_else(whoami))?;
            println!("revision {n} stored as a draft; `pma route activate {n}` puts it in effect");
        }
        RouteAction::Activate {
            revision,
            shadow,
            by,
        } => {
            store.activate_route(revision, &by.unwrap_or_else(whoami), shadow)?;
            println!(
                "revision {revision} is {}",
                if shadow {
                    "in shadow: routes are recorded, not applied"
                } else {
                    "in effect"
                }
            );
        }
        RouteAction::Show { revision } => {
            let doc = match revision {
                Some(n) => policy_text(&store, &n.to_string())?,
                None => {
                    store
                        .active_route()?
                        .ok_or("no revision is in effect; name one")?
                        .document
                }
            };
            print!("{doc}");
            if !doc.ends_with('\n') {
                println!();
            }
        }
        RouteAction::Replay { file } => {
            let policy = route::Policy::parse(&policy_text(&store, &file)?)?;
            let runs = store.runs()?;
            let (differences, compared) = route::replay(&policy, &runs);
            if compared == 0 {
                println!("no run carries a class and a complexity to replay against");
                return Ok(());
            }
            println!(
                "{compared} runs replayed, {} routed differently",
                differences.len()
            );
            if !differences.is_empty() {
                let rows: Vec<Vec<String>> = differences
                    .iter()
                    .map(|d| {
                        vec![
                            format!("  #{}", d.run),
                            d.was.clone(),
                            "->".into(),
                            d.would_be.clone(),
                        ]
                    })
                    .collect();
                print!("{}", report::table(&rows, ""));
            }
            println!(
                "\nCost is not projected. What a different model would spend, or whether it \n\
                 would succeed, is not in this data; only a canary settles that."
            );
        }
    }
    Ok(())
}

fn agent_command(action: Option<AgentAction>) -> Result<()> {
    let store = Store::open_default()?;
    let Some(action) = action else {
        let cfg = api::config(&store)?;
        let rows: Vec<Vec<String>> = store
            .agents()?
            .iter()
            .map(|w| {
                let mut flags: Vec<&str> = Vec::new();
                if w.reports_cost {
                    flags.push("cost");
                }
                if w.enforces_budget {
                    flags.push("budget");
                }
                if w.sandbox {
                    flags.push("sandbox");
                }
                if w.allow.is_some() {
                    flags.push("allowlist");
                }
                if w.resumes {
                    flags.push("resumes");
                }
                vec![
                    if w.name == cfg.agent {
                        format!("* {}", w.name)
                    } else {
                        format!("  {}", w.name)
                    },
                    w.command.clone(),
                    w.parse.name(),
                    if flags.is_empty() {
                        "-".into()
                    } else {
                        flags.join(",")
                    },
                ]
            })
            .collect();
        if rows.is_empty() {
            println!("no agents; `pma agent set <name> command <program>` adds one");
        } else {
            print!("{}", report::table(&rows, ""));
            println!(
                "\n* is `pma config agent`. A worker is how to run a program; which model \
                 it runs\n  at is a preset (`pma preset`). Flags are cost reported, budget \
                 enforced, sandbox,\n  allowlist and resume; `pma agent show <name>` prints \
                 the rest."
            );
        }
        return Ok(());
    };
    match action {
        AgentAction::Show { name } => {
            let w = store.agent(&name)?;
            let rows = vec![
                vec!["command".into(), w.command.clone()],
                vec![
                    "args".into(),
                    serde_json::to_string(&w.args).unwrap_or_default(),
                ],
                vec![
                    "interactive-args".into(),
                    serde_json::to_string(&w.interactive_args).unwrap_or_default(),
                ],
                vec![
                    "relay".into(),
                    w.relay.clone().unwrap_or_else(|| "none".into()),
                ],
                vec![
                    "relay-args".into(),
                    serde_json::to_string(&w.relay_args).unwrap_or_default(),
                ],
                vec![
                    "allow".into(),
                    w.allow.clone().unwrap_or_else(|| "none".into()),
                ],
                vec!["parse".into(), w.parse.name()],
                vec!["reports-cost".into(), w.reports_cost.to_string()],
                vec!["enforces-budget".into(), w.enforces_budget.to_string()],
                vec!["sandbox".into(), w.sandbox.to_string()],
                vec!["resumes".into(), w.resumes.to_string()],
                vec![
                    "env".into(),
                    serde_json::to_string(&w.env).unwrap_or_default(),
                ],
            ];
            print!("{}", report::table(&rows, ""));
        }
        AgentAction::Rm { name, confirm } => {
            if !confirm.approve(&format!("remove agent `{name}`"))? {
                return Ok(());
            }
            if !store.remove_agent(&name)? {
                return Err(format!("unknown agent `{name}`").into());
            }
        }
        AgentAction::Set { name, field, value } => {
            let mut w = store.agent(&name).unwrap_or_else(|_| worker::blank(&name));
            worker::set_field(&mut w, &field, value)?;
            store.set_agent(&w)?;
        }
    }
    Ok(())
}

fn run_report(by: Option<&str>) -> Result<()> {
    let by = match by {
        None => report_runs::By::Class,
        Some(s) => report_runs::By::parse(s).ok_or_else(|| {
            let names: Vec<&str> = report_runs::By::ALL.iter().map(|(n, _)| *n).collect();
            format!("unknown dimension `{s}`; expected {}", names.join(", "))
        })?,
    };
    show(Query::Report { by })
}

fn run_verify(projects: &[String], tags: &[String]) -> Result<()> {
    let store = Store::open_default()?;
    let home = store::state_home()?;
    // It adds and removes a worktree, as a dispatch does.
    let _session = match (projects.is_empty(), tags.is_empty()) {
        (false, true) => Session::acquire_projects(&store::home()?, projects)?,
        _ => Session::acquire(&store::home()?)?,
    };
    let cfg = api::config(&store)?;
    let names = select(&store, projects, tags)?;
    if names.is_empty() {
        return Err("name a project, or --tag".into());
    }
    let rows = store.projects()?;
    let mut failed = 0;
    for name in &names {
        let row = rows
            .iter()
            .find(|r| &r.name == name)
            .ok_or_else(|| format!("unknown project `{name}`"))?;
        if row.absent_since.is_some() {
            return Err(format!("{name} is not under a root; run `pma scan`").into());
        }
        let p = dispatch::preflight(&store, &home, &cfg, name, &row.path)?;
        let at = &p.base[..p.base.len().min(7)];
        let log = p
            .log
            .as_ref()
            .map_or(String::new(), |l| format!("; log: {}", l.display()));
        let line = match (&p.command, p.ok) {
            (None, _) => {
                format!("no verify command; set `pma config projects.{name}.verify <command>`")
            }
            (Some(c), Some(true)) => format!("`{c}` passed at {at} in {}s", p.seconds),
            (Some(c), Some(false)) => format!("`{c}` FAILED at {at} in {}s{log}", p.seconds),
            (Some(c), None) => {
                format!("`{c}` did not finish at {at}: timed out or could not start{log}")
            }
        };
        if p.ok != Some(true) {
            failed += 1;
        }
        println!("{name}: {line}");
    }
    match failed {
        0 => Ok(()),
        n => Err(format!("{n} of {} projects did not pass their check", names.len()).into()),
    }
}

/// Publishes the named runs one way: `pma pr` or `pma push`. Every run is
/// checked before any is published, so a list with one run that is not
/// approved changes nothing. `all` takes every approved run instead.
fn run_close(ids: &[i64]) -> Result<()> {
    let store = Store::open_default()?;
    // Every id first, so a bad one closes none.
    for id in ids {
        dispatch::check_reject(&store.run(*id)?, false)?;
    }
    for id in ids {
        say(api::act(
            &store,
            Action::RejectRun {
                id: *id,
                keep_git_changes: false,
                leave_files: true,
                infra: false,
                seen: None,
            },
        )?);
    }
    Ok(())
}

/// Sets or shows `integration`, and says whether its server answers.
fn run_integrate(name: Option<&str>, off: bool) -> Result<()> {
    let store = Store::open_default()?;
    let set = |key: &str, value: &str| {
        api::act(
            &store,
            Action::SetConfig {
                key: key.into(),
                value: value.into(),
            },
        )
        .map(|_| ())
    };
    match (name, off) {
        (None, _) => {}
        (Some("none"), true) => return Err("`none` has nothing to turn off".into()),
        (Some(name), true) if config::Integration::parse(name).is_some() => {
            let on = api::config(&store)?.integration;
            if on.name() != name {
                return Err(format!("`{name}` is not on; `{}` is", on.name()).into());
            }
            set("integration", "none")?
        }
        (Some(name), false) if config::Integration::parse(name).is_some() => {
            set("integration", name)?
        }
        (Some(name), _) => {
            return Err(format!(
                "unknown integration `{name}`; expected herdr, herdr-app, rex, minos or none"
            )
            .into());
        }
    }
    let cfg = api::config(&store)?;
    println!("integration = {}", cfg.integration.name());
    use pma_core::herdr_app::Reach;
    let tui = pma_core::herdr::check();
    // `rex` is run with `--autostart=false`, so this never starts a server.
    let rex = pma_core::rex::check();
    // Only when chosen: `hc server status` may start a core.
    let app = match cfg.integration {
        config::Integration::HerdrApp => pma_core::herdr_app::check(),
        _ if pma_core::herdr_app::window_open() => Ok(Reach::Window),
        _ => Err(String::new()),
    };
    match cfg.integration {
        config::Integration::Herdr => match &tui {
            Ok(()) => println!("herdr answers; each run opens a tab in `pma: <project>`"),
            Err(e) => println!("herdr: {e}; runs go on without a pane until it answers"),
        },
        config::Integration::HerdrApp => match &app {
            Ok(Reach::Window) => {
                println!("Herdr.app answers; each run opens a tab in space `pma: <project>`")
            }
            Ok(Reach::CoreOnly) => println!(
                "Herdr.app's window is closed; runs go to herdr-core unseen until it opens"
            ),
            Err(e) => println!("herdr-app: {e}; runs go on without a pane until it answers"),
        },
        config::Integration::Rex => match &rex {
            Ok(()) => match cfg.rex_sessions {
                config::RexSessions::Single => println!(
                    "Rex answers; each run opens a tab `<project>: <task>` in session `pma`"
                ),
                config::RexSessions::Project => {
                    println!("Rex answers; each run opens a tab in session `pma: <project>`")
                }
            },
            Err(e) => println!("rex: {e}; runs go on without a pane until it answers"),
        },
        config::Integration::Minos => {
            let m = &cfg.minos;
            for note in pma_core::minos::dev_passwords(m) {
                println!("minos: {note}");
            }
            let extra: Vec<&str> = store
                .agents()?
                .iter()
                .filter_map(|w| w.relay.as_deref().and_then(pma_core::minos::relay_needs))
                .collect();
            match pma_core::minos::check(m, &extra).as_slice() {
                [] => println!(
                    "minos answers at {}; each run speaks as `{}` in a room per {}",
                    m.server,
                    m.user,
                    m.rooms.name()
                ),
                problems => {
                    for p in problems {
                        println!("minos: {p}");
                    }
                    println!(
                        "unattended runs go on without a room, and `I` and `T` fail, until these are fixed"
                    );
                }
            }
        }
        config::Integration::None => {}
    }
    // A hint, not a switch: a job runner keeps the environment it started in,
    // so a choice made from it would go stale.
    if cfg.integration != config::Integration::HerdrApp && app == Ok(Reach::Window) {
        println!("Herdr.app is running: `pma integrate herdr-app` uses it");
    }
    if cfg.integration != config::Integration::Herdr && tui.is_ok() {
        println!("a herdr server is running: `pma integrate herdr` uses it");
    }
    if cfg.integration != config::Integration::Rex && rex.is_ok() {
        println!("a Rex server is running: `pma integrate rex` uses it");
    }
    Ok(())
}

/// Reads an agent's output on stdin and prints what a person would read.
fn run_pane_view() -> Result<()> {
    for line in std::io::stdin().lines() {
        let line = line.map_err(|e| e.to_string())?;
        if let Some(text) = pma_core::herdr::view_line(&line) {
            println!("{text}");
        }
    }
    Ok(())
}

fn run_publish(
    ids: &[i64],
    all: bool,
    target: publish::Target,
    subject: Option<String>,
) -> Result<()> {
    run_publish_approving(ids, all, target, subject, None)
}

/// `run_publish`, approving each ready run named first when `approve` holds
/// the items to leave open.
fn run_publish_approving(
    ids: &[i64],
    all: bool,
    target: publish::Target,
    subject: Option<String>,
    approve: Option<Vec<usize>>,
) -> Result<()> {
    let subject = subject.map(|s| s.trim().to_string());
    if let Some(s) = &subject {
        if ids.len() != 1 {
            return Err("--subject names one run".into());
        }
        if s.is_empty() || s.contains('\n') {
            return Err("--subject is one line of text".into());
        }
    }
    let store = Store::open_default()?;
    let projects = ids
        .iter()
        .map(|id| store.run(*id).map(|r| r.project))
        .collect::<Result<Vec<_>>>()?;
    let _session = match projects.is_empty() {
        true => Session::acquire(&store::home()?)?,
        false => Session::acquire_projects(&store::home()?, &projects)?,
    };
    let cfg = api::config(&store)?;
    pma_core::publish::settle_interactive(&store)?;
    if let Some(drop) = &approve {
        if !drop.is_empty() && ids.len() != 1 {
            return Err("--drop names one run".into());
        }
        let drop = (!drop.is_empty()).then_some(drop.as_slice());
        api::approve_ready(&store, ids, target, drop)?;
    }
    let mut runs = Vec::new();
    if all {
        runs = store.runs()?;
        runs.retain(|r| r.state == RunState::Approved);
        // Left out, as `approve_runs` leaves them out of what it asks about.
        runs.retain(|r| match publish::refuses(r, target) {
            Some(why) => {
                println!("#{} {}: skipped: {why}", r.id, r.project);
                false
            }
            None => true,
        });
        if runs.is_empty() {
            println!("no approved runs");
            return Ok(());
        }
    }
    for id in ids {
        let run = store.run(*id)?;
        if !target.takes(run.state) {
            let wanted = match target {
                publish::Target::Stage => "a ready or approved run",
                publish::Target::Commit => "an approved or staged run",
                publish::Target::Push => "an approved, staged or committed run",
                publish::Target::Pr => "an approved run",
            };
            return Err(format!(
                "run #{id} is {}; `pma {}` takes {wanted}. `pma review {id}` shows it",
                run.state.name(),
                target.name()
            )
            .into());
        }
        // Refused here for the whole list; `publish` would skip it and go on.
        if let Some(why) = publish::refuses(&run, target) {
            return Err(why.into());
        }
        if !runs.iter().any(|r: &store::Run| r.id == run.id) {
            runs.push(run);
        }
    }
    runs.sort_by_key(|r| r.id);
    let mut failed = 0;
    let mut ticked = Vec::new();
    publish::publish(
        &store,
        &store::state_home()?,
        &cfg,
        runs,
        target,
        subject.as_deref(),
        |run, outcome| match outcome {
            // A run left part way says what takes it on.
            Ok(o) => {
                match target {
                    publish::Target::Stage => println!(
                        "#{} {}: {o}; next: `pma commit {}`",
                        run.id, run.project, run.id
                    ),
                    publish::Target::Commit => println!(
                        "#{} {}: {o}; next: `pma push {}`",
                        run.id, run.project, run.id
                    ),
                    _ => println!("#{} {}: {o}", run.id, run.project),
                }
                // Staged is undone by unstaging, and a pull request ticks its
                // branch, so only these two leave the clone's item closed.
                if matches!(target, publish::Target::Commit | publish::Target::Push) {
                    ticked.push((run.project.clone(), run.repo.clone()));
                }
            }
            Err(e) => {
                failed += 1;
                println!("#{} {}: {e}", run.id, run.project);
            }
        },
    )?;
    rescan_ticked(ticked);
    if failed > 0 {
        return Err(
            format!("{failed} runs stopped; each stays in the last state it reached").into(),
        );
    }
    Ok(())
}

fn run_sync(names: &[String], tags: &[String], confirm: Confirm) -> Result<()> {
    let store = Store::open_default()?;
    let names = &select(&store, names, tags)?;
    let rows = store.projects()?;
    for n in names {
        if !rows.iter().any(|r| &r.name == n) {
            return Err(format!("unknown project `{n}`").into());
        }
    }
    let me = sync::login()?;
    let (mut changes, mut failed, mut edited) = (0, 0, Vec::new());
    let mut plans = Vec::new();
    for row in rows
        .iter()
        .filter(|r| names.is_empty() || names.contains(&r.name))
    {
        if row.absent_since.is_some() {
            if !names.is_empty() {
                println!("{}: skipped: not under a root", row.name);
            }
            continue;
        }
        let path = row.path.join("TODO.md");
        let Ok(text) = std::fs::read_to_string(&path) else {
            continue;
        };
        let skip = |why: &str| println!("{}: skipped: {why}", row.name);
        let parsed = todo::parse(&text);
        if parsed.has_errors() {
            skip("TODO.md has lint errors; see `pma lint`");
            continue;
        }
        let Some(repo) = row.slug.as_deref() else {
            if !names.is_empty() {
                skip("no GitHub origin recorded; run `pma scan`");
            }
            continue;
        };
        let issues = match sync::issues(repo) {
            Ok(i) => i,
            Err(e) => {
                skip(&e);
                // A repository with issues turned off has nothing to sync.
                if !e.contains("disabled issues") {
                    failed += 1;
                }
                continue;
            }
        };
        let actions = sync::plan(&parsed, &issues, &me);
        for a in &actions {
            match a.line() {
                Some(line) => println!("{}:{line}: {}", row.name, a.describe()),
                None => println!("{}: {}", row.name, a.describe()),
            }
        }
        let planned = actions.iter().filter(|a| a.is_change()).count();
        changes += planned;
        if planned > 0 {
            plans.push((row.name.clone(), repo.to_string(), path, text, actions));
        }
    }
    if changes == 0 && failed == 0 {
        println!("in sync");
    } else if changes > 0 && confirm.dry_run {
        println!("{changes} changes; dry run, nothing changed");
    } else if changes > 0
        && confirm.approve(&format!("make {changes} changes on GitHub and in TODO.md"))?
    {
        let mut made = 0;
        for (name, repo, path, before, actions) in plans {
            match sync::apply(&repo, &path, &actions) {
                Ok(n) => made += n,
                Err(e) => {
                    println!("{name}: stopped: {e}");
                    failed += 1;
                }
            }
            if std::fs::read_to_string(&path).is_ok_and(|after| after != before) {
                edited.push(name);
            }
        }
        println!("{made} changes made");
    }
    if !edited.is_empty() {
        println!(
            "TODO.md changed, uncommitted, in: {}; commit, then `pma scan`",
            edited.join(", ")
        );
    }
    if failed > 0 {
        return Err(format!("{failed} projects not synced").into());
    }
    Ok(())
}

fn note(action: Option<NoteAction>) -> Result<()> {
    let store = Store::open_default()?;
    let words = |w: Vec<String>| w.join(" ");
    match action {
        None => print_view(api::query(&store, Query::Notes)?),
        Some(NoteAction::Add { text }) => {
            say(api::act(&store, Action::AddNote { text: words(text) })?)
        }
        Some(NoteAction::Edit { id, text }) => say(api::act(
            &store,
            Action::EditNote {
                id,
                text: words(text),
            },
        )?),
        Some(NoteAction::Rm { id }) => say(api::act(&store, Action::RemoveNote { id })?),
    }
    Ok(())
}

fn run_watch(once: bool) -> Result<()> {
    use std::io::IsTerminal;
    let store = Store::open_default()?;
    let tty = std::io::stdout().is_terminal();
    loop {
        let view = api::query(&store, Query::Agents)?;
        let View::Agents { jobs, runs, .. } = &view else {
            unreachable!("an agents query returns agents");
        };
        let busy = jobs
            .iter()
            .any(|j| matches!(j.state.as_str(), "queued" | "running"))
            || runs.iter().any(|r| r.state == store::RunState::Running);
        // Under --json it prints once, when nothing is left running: a
        // caller waits on it rather than polling.
        if json_out() {
            if once || !busy {
                print_view(view);
                return Ok(());
            }
        } else {
            if tty && !once {
                // Clear the screen and home the cursor.
                print!("\x1b[2J\x1b[H");
            }
            print!("{}", render(view));
            if once || !busy {
                return Ok(());
            }
        }
        std::thread::sleep(std::time::Duration::from_secs(2));
    }
}

fn run_job(action: Option<JobAction>) -> Result<()> {
    let store = Store::open_default()?;
    match action {
        None => print_view(api::query(&store, Query::Jobs)?),
        Some(JobAction::Log { id }) => print_view(api::query(&store, Query::JobLog { id })?),
        Some(JobAction::Stop { id }) => say(api::act(&store, Action::StopJob { id })?),
        Some(JobAction::Approve { id }) => say(api::act(&store, Action::ApproveJob { id })?),
    }
    Ok(())
}

fn run_tui() -> Result<()> {
    use std::io::IsTerminal;
    if !std::io::stdout().is_terminal() {
        return Err("pma tui needs a terminal; use `pma next` or `pma matrix` otherwise".into());
    }
    pma_core::refresh::start(Store::open_default);
    tui::run(&Store::open_default()?)
}

#[cfg(feature = "web")]
fn run_web(no_open: bool, app: bool, port: u16) -> Result<()> {
    // Opened here first, so a bad store or settings file fails now rather
    // than on the page's first request.
    Store::open_default()?;
    let server = pma_web::Server::bind(port)?;
    let url = server.url();
    println!("pma web: {url}\nCtrl-C stops it.");
    let opened = match (no_open, app) {
        (true, _) => Ok(()),
        (false, true) => pma_web::open_app(&url),
        (false, false) => pma_web::open_browser(&url),
    };
    if let Err(e) = opened {
        eprintln!("warning: {e}; open the address yourself");
    }
    pma_core::refresh::start(Store::open_default);
    server.serve()
}

fn selection(names: &[String], tags: &[String]) -> Selection {
    Selection {
        projects: names.to_vec(),
        tags: tags.to_vec(),
    }
}

/// Prints what an action said.
fn say(out: api::Outcome) {
    for line in out.said {
        // Under --json, standard output holds the view alone.
        match json_out() {
            true => eprintln!("{line}"),
            false => println!("{line}"),
        }
    }
    for line in out.warnings {
        eprintln!("warning: {line}");
    }
}

fn show(q: Query) -> Result<()> {
    show_with(&Store::open_default()?, q)
}

fn show_with(store: &Store, q: Query) -> Result<()> {
    let view = api::query(store, q)?;
    if let View::Run {
        run, moved: true, ..
    } = &view
    {
        eprintln!(
            "warning: run #{} changed while it was shown; read it again before approving",
            run.id
        );
    }
    print_view(view);
    Ok(())
}

/// A view as text, or under `--json` as `pma_core::json` encodes it.
fn print_view(view: View) {
    match json_out() {
        true => println!(
            "{}",
            pma_core::json::screen_json(&pma_core::screen::screen(view))
        ),
        false => print!("{}", render(view)),
    }
}

/// A view as the CLI prints it.
fn render(view: View) -> String {
    match view {
        View::Next {
            header,
            lists,
            limit,
            ..
        } => format!("{header}\n\n{}", next::render(&lists, limit)),
        View::Matrix {
            header,
            placed,
            limit,
            quadrant,
            today,
            ..
        } => format!(
            "{header}\n\n{}",
            report::matrix(&placed, limit, quadrant, today)
        ),
        View::Status {
            header,
            portfolio: p,
            explain,
            ..
        } => {
            let rows: Vec<report::StatusRow> = p
                .projects
                .iter()
                .map(|(project, row)| report::StatusRow {
                    project,
                    tiered: row.tier.is_some(),
                    has_todo: row.has_todo,
                    lint_errors: row.lint_errors,
                    faults: &row.faults,
                })
                .collect();
            format!("{header}\n\n{}", report::status(&p.cfg, &rows, explain))
        }
        View::Stale {
            header,
            placed,
            limit,
        } => format!("{header}\n\n{}", report::stale(&placed, limit)),
        View::Report {
            runs,
            attempts,
            by,
            speed,
            ..
        } => {
            let mut out = report_runs::report(&runs, &attempts, by);
            if let Some(speed) = speed {
                out.push_str(&format!("\n{speed}\n"));
            }
            out
        }
        View::Runs(runs) => match runs.is_empty() {
            true => "no runs to review\n".into(),
            false => report::runs(&runs),
        },
        View::Run {
            run,
            attempts,
            changelog,
            diff,
            ..
        } => report::run_detail(&run, &attempts, changelog.as_deref(), &diff),
        View::Agents {
            state,
            jobs,
            runs,
            now,
        } => watch::screen(&state, &jobs, &runs, now),
        View::Jobs(all) => jobs::list(&all),
        // The front ends' composite views, as their parts print.
        View::Inbox {
            header,
            lists,
            state,
            jobs,
            runs,
            now,
            repos,
            ..
        } => format!(
            "{}\n{}",
            render(View::Next {
                header,
                lists,
                limit: None,
                repos,
            }),
            watch::screen(&state, &jobs, &runs, now)
        ),
        View::Activity {
            state,
            jobs,
            instances,
            runs,
            now,
            ..
        } => format!(
            "{}\n{}",
            watch::screen(&state, &jobs, &runs, now),
            render(View::Workflows {
                revisions: Vec::new(),
                instances
            })
        ),
        View::Library {
            revisions,
            campaigns,
        } => format!(
            "{}\n{}",
            render(View::Workflows {
                revisions,
                instances: Vec::new()
            }),
            render(View::Campaigns(campaigns))
        ),
        View::Settings {
            settings,
            roots,
            agents,
            presets,
            routes,
            ..
        } => {
            let mut out = String::new();
            for (k, v, source) in settings {
                out.push_str(&format!("{k} = {v}  ({source})\n"));
            }
            out.push_str(&format!(
                "\nroots: {}\nagents: {}\npresets: {}\nroute revisions: {}\n",
                roots.len(),
                agents.len(),
                presets.len(),
                routes.len()
            ));
            out
        }
        View::Scan { scan, changes } => format!(
            "scan {}, {}: {} projects, CI failing in {}, {} open items\n{}",
            scan.id,
            report::ago(dates::now() - scan.at),
            scan.projects,
            scan.failing,
            scan.open,
            match changes.is_empty() {
                true => "no change since the scan before\n".to_string(),
                false => report::changes(&changes),
            }
        ),
        View::RouteDoc { revision } => revision.document,
        // A task in full, as the front ends' detail reads.
        task @ (View::Task { .. } | View::Instance(_)) => {
            let pma_core::screen::Body::Detail(d) = pma_core::screen::screen(task).body else {
                unreachable!("a task and an instance are details");
            };
            let mut out = format!(
                "{}  {}\n",
                d.title,
                d.badge.map(|b| b.text).unwrap_or_default()
            );
            let rows: Vec<Vec<String>> = d
                .fields
                .into_iter()
                .map(|(k, v)| vec![format!("  {k}"), v])
                .collect();
            out.push_str(&report::table(&rows, ""));
            for (title, _, text) in d.sections {
                out.push_str(&format!("\n{title}\n{text}\n"));
            }
            out
        }
        View::JobLog {
            id,
            text,
            waits,
            step,
            ..
        } => {
            let next = step
                .and_then(|s| s.command)
                .map(|c| {
                    let cancel = screen::cancel_job(id).command.unwrap_or_default();
                    format!("next: {c}\nor cancel it: {cancel}\n")
                })
                .unwrap_or_default();
            match (text, waits) {
                (Some(text), _) => text,
                (None, Some(w)) => format!("job {id} is queued: it {w}\n{next}"),
                (None, None) => format!("job {id} has no output yet\n"),
            }
        }
        View::Help { text, .. } => text,
        View::Notes(notes) => {
            let rows: Vec<Vec<String>> = notes
                .into_iter()
                .map(|n| {
                    vec![
                        format!("#{}", n.id),
                        dates::format(dates::day(n.updated_at)),
                        n.text,
                    ]
                })
                .collect();
            let none = match rows.is_empty() {
                true => "no notes; add one with `pma note add <text>`\n",
                false => "",
            };
            format!("{none}{}", report::table(&rows, ""))
        }
        View::Workflows {
            revisions,
            instances,
        } => {
            if revisions.is_empty() {
                return "no workflow revisions. `pma workflow check <file>` reads a document, \n\
                        `pma workflow propose <file>` stores one.\n"
                    .into();
            }
            let rows: Vec<Vec<String>> = revisions
                .iter()
                .map(|r| {
                    let state = match r.activated_at {
                        None => "draft".to_string(),
                        Some(_) => {
                            format!("active, by {}", r.activated_by.as_deref().unwrap_or("?"))
                        }
                    };
                    let names = r
                        .document()
                        .map(|d| {
                            d.workflows
                                .iter()
                                .map(|w| w.name.clone())
                                .collect::<Vec<_>>()
                                .join(", ")
                        })
                        .unwrap_or_default();
                    vec![
                        format!("{}", r.revision),
                        state,
                        names,
                        match (r.worst_case_runs, r.worst_case_cost) {
                            (Some(runs), Some(cost)) => {
                                format!("<= {runs} runs, ${cost:.2} per unit")
                            }
                            _ => String::new(),
                        },
                        format!("proposed by {}", r.proposed_by),
                        report::ago(dates::now() - r.created_at),
                    ]
                })
                .collect();
            let mut out = report::table(&rows, "");
            if !instances.is_empty() {
                let rows: Vec<Vec<String>> = instances
                    .iter()
                    .map(|i| {
                        vec![
                            format!("instance {}", i.id),
                            i.workflow.clone(),
                            i.target.clone(),
                            i.outcome.clone().unwrap_or_else(|| "open".into()),
                            report::ago(dates::now() - i.started_at),
                        ]
                    })
                    .collect();
                out.push('\n');
                out.push_str(&report::table(&rows, ""));
            }
            out
        }
        View::Campaigns(all) => {
            if all.is_empty() {
                return "no campaigns; `pma campaign add <name> <text> --projects a,b` defines one\n"
                    .into();
            }
            let rows: Vec<Vec<String>> = all
                .iter()
                .map(|c| {
                    let taken = c.members.iter().filter(|(_, r)| r.is_some()).count();
                    vec![
                        c.name.clone(),
                        format!("class {}", c.class.name()),
                        format!("{taken}/{} dispatched", c.members.len()),
                        report::truncate(&c.text, 50),
                    ]
                })
                .collect();
            report::table(&rows, "")
        }
        View::Project {
            name,
            path,
            scanned_at,
            tags,
            verify,
            status,
            placed,
            today,
            runs,
            ..
        } => {
            let mut out = format!("{name}  {}\n", path.display());
            match status {
                None => out.push_str("not found by the last scan\n"),
                Some((states, cells)) => {
                    let mut rows: Vec<Vec<String>> = report::STATUS_HEADINGS
                        .iter()
                        .zip(&cells)
                        .skip(1)
                        .map(|(h, c)| vec![format!("  {h}"), c.clone()])
                        .collect();
                    rows.extend(
                        states
                            .iter()
                            .filter(|(_, why)| !why.is_empty())
                            .map(|(st, why)| vec![format!("  {}", st.name()), why.clone()]),
                    );
                    out.push_str(&report::table(&rows, ""));
                }
            }
            out.push_str(&format!(
                "  verify  {}\n  scanned {}\n",
                verify.as_deref().unwrap_or("detected at dispatch"),
                scanned_at.map_or("never".into(), |t| report::ago(dates::now() - t))
            ));
            if !tags.is_empty() {
                out.push_str(&format!("  tags    {}\n", tags.join(", ")));
            }
            out.push_str(&format!("\nOpen tasks: {}\n", placed.len()));
            let tasks: Vec<Vec<String>> = placed
                .iter()
                .map(|p| {
                    vec![
                        format!(
                            "  {}",
                            p.task.line.map_or(p.task.project.clone(), |l| format!(
                                "{}:{l}",
                                p.task.project
                            ))
                        ),
                        p.task.priority.name().into(),
                        report::when(p, today),
                        report::truncate(&p.task.text, 70),
                    ]
                })
                .collect();
            out.push_str(&report::table(&tasks, ""));
            out.push_str(&format!("\nRuns: {}\n", runs.len()));
            match runs.is_empty() {
                true => out.push_str("  none yet\n"),
                false => out.push_str(&report::runs(&runs)),
            }
            out
        }
        View::Campaign { campaign: c, runs } => {
            let rows: Vec<Vec<String>> = c
                .members
                .iter()
                .map(|(project, run)| {
                    let state = match run.and_then(|id| runs.iter().find(|r| r.id == id)) {
                        None => "not dispatched".to_string(),
                        Some(r) => format!(
                            "#{} {}{}",
                            r.id,
                            r.state.name(),
                            r.outcome
                                .as_deref()
                                .map_or(String::new(), |o| format!("  {o}"))
                        ),
                    };
                    vec![format!("  {project}"), state]
                })
                .collect();
            format!("{}: {}\n{}", c.name, c.text, report::table(&rows, ""))
        }
    }
}

#[cfg(test)]
mod reference {
    //! `docs/reference.md`, generated from clap's commands and the key table,
    //! so it cannot fall behind either. `make reference` rewrites it.

    use super::*;
    use pma_core::keys::{self, Tab};

    /// One table cell: no line breaks, `|` escaped.
    fn cell(s: &str) -> String {
        s.split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .replace('|', "\\|")
    }

    fn arg_name(a: &clap::Arg) -> String {
        let value = || {
            a.get_value_names()
                .map(|v| {
                    v.iter()
                        .map(|n| format!("<{n}>"))
                        .collect::<Vec<_>>()
                        .join(" ")
                })
                .unwrap_or_else(|| format!("<{}>", a.get_id().as_str().to_uppercase()))
        };
        if a.is_positional() {
            return value();
        }
        let mut name = [
            a.get_short().map(|c| format!("-{c}")),
            a.get_long().map(|l| format!("--{l}")),
        ]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join(", ");
        if a.get_action().takes_values() {
            name.push(' ');
            name.push_str(&value());
        }
        name
    }

    fn args_table(out: &mut String, cmd: &clap::Command) {
        let args: Vec<&clap::Arg> = cmd
            .get_arguments()
            .filter(|a| !a.is_hide_set() && !a.is_global_set())
            .filter(|a| !matches!(a.get_id().as_str(), "help" | "version"))
            .collect();
        if args.is_empty() {
            return;
        }
        out.push_str("\n| Argument | Description |\n|-|-|\n");
        for a in args {
            let help = a.get_help().map(|h| h.to_string()).unwrap_or_default();
            out.push_str(&format!("| `{}` | {} |\n", arg_name(a), cell(&help)));
        }
    }

    fn command(out: &mut String, cmd: &clap::Command, path: &str) {
        let path = format!("{path} {}", cmd.get_name());
        out.push_str(&format!("\n### `{path}`\n\n"));
        let about = cmd
            .get_long_about()
            .or(cmd.get_about())
            .map(|a| a.to_string())
            .unwrap_or_default();
        let paras: Vec<String> = about.split("\n\n").map(cell).collect();
        out.push_str(&paras.join("\n\n"));
        out.push('\n');
        args_table(out, cmd);
        for sub in cmd.get_subcommands() {
            if sub.get_name() != "help" && !sub.is_hide_set() {
                command(out, sub, &path);
            }
        }
    }

    pub fn reference() -> String {
        let cli = Cli::command();
        let mut out = String::from(
            "# pma reference\n\nEvery command, option and key. Generated from the code by \
             `make reference`; do not edit by hand. Curated examples: \
             [cheatsheet.md](cheatsheet.md).\n\n## Global options\n\n\
             | Argument | Description |\n|-|-|\n",
        );
        for a in cli.get_arguments().filter(|a| a.is_global_set()) {
            let help = a.get_help().map(|h| h.to_string()).unwrap_or_default();
            out.push_str(&format!("| `{}` | {} |\n", arg_name(a), cell(&help)));
        }
        for (heading, names) in GROUPS {
            out.push_str(&format!("\n## {heading}\n"));
            for name in names {
                command(&mut out, cli.find_subcommand(name).expect("grouped"), "pma");
            }
        }
        out.push_str(
            "\n## Keys\n\nThe same keys in `pma tui` and `pma web`. `:` takes a binding's \
             label or a `pma` command.\n\n| Key | Tabs | Does |\n|-|-|-|\n",
        );
        // Keys that do the same thing on the same tabs share a row.
        let mut rows: Vec<(Vec<&str>, String, String)> = Vec::new();
        for b in keys::BINDINGS {
            let tabs = match b.tabs {
                [] => "every".to_string(),
                t if t.len() == Tab::ALL.len() => "every".to_string(),
                t => t.iter().map(|t| t.title()).collect::<Vec<_>>().join(", "),
            };
            let does = match b.command {
                keys::Command::Tab(_) => format!("the {} tab", b.label),
                _ => b.label.to_string(),
            };
            match rows.iter_mut().find(|r| r.1 == tabs && r.2 == does) {
                Some(row) if row.0.contains(&keys::shown(b.key)) => {}
                Some(row) => row.0.push(keys::shown(b.key)),
                None => rows.push((vec![keys::shown(b.key)], tabs, does)),
            }
        }
        for (keys, tabs, does) in rows {
            let keys: Vec<String> = keys.iter().map(|k| format!("`{k}`")).collect();
            out.push_str(&format!(
                "| {} | {tabs} | {} |\n",
                keys.join(", "),
                cell(&does)
            ));
        }
        out
    }

    /// `docs/reference.md` matches the code. `PMA_BLESS=1` rewrites it.
    #[test]
    fn reference_is_current() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/reference.md");
        let want = reference();
        if std::env::var_os("PMA_BLESS").is_some() {
            std::fs::write(&path, &want).unwrap();
        }
        let have = std::fs::read_to_string(&path).unwrap_or_default();
        assert!(
            have == want,
            "docs/reference.md is stale; run `make reference`"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A file saved since it was read keeps that save.
    #[test]
    fn rewrite_skips_a_file_changed_since_it_was_read() {
        let dir = std::env::temp_dir().join(format!("pma-rewrite-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let (stale, fresh) = (dir.join("stale.md"), dir.join("fresh.md"));
        std::fs::write(&stale, "saved since\n").unwrap();
        std::fs::write(&fresh, "read\n").unwrap();
        let writes = vec![
            (
                stale.clone(),
                "read\n".to_string(),
                "rewritten\n".to_string(),
            ),
            (
                fresh.clone(),
                "read\n".to_string(),
                "rewritten\n".to_string(),
            ),
        ];
        let mut failed = false;
        let yes = Confirm {
            yes: true,
            dry_run: false,
        };
        assert!(!rewrite(&writes, yes, &mut failed));
        assert!(failed);
        assert_eq!(std::fs::read_to_string(&stale).unwrap(), "saved since\n");
        assert_eq!(std::fs::read_to_string(&fresh).unwrap(), "rewritten\n");
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn pick(project: &str, key: &str) -> dispatch::Pick {
        dispatch::Pick {
            workflow: None,
            project: project.into(),
            repo: std::path::PathBuf::from("/r"),
            key: key.into(),
            text: format!("task {key}"),
            gh: None,
            tier: None,
            class: None,
            details: None,
            quadrant: None,
            local: false,
            interactive: false,
            workspace: config::Workspace::Clone,
            items: Vec::new(),
        }
    }

    /// One project's items are one run; a lone item and a signal keep their
    /// own.
    #[test]
    fn items_named_in_one_project_are_one_bundle() {
        let picks = vec![
            pick("a", "1"),
            pick("b", "1"),
            pick("a", "ci"),
            pick("a", "2"),
        ];
        let (out, warnings) = bundled(picks);
        assert!(warnings.is_empty());
        let got: Vec<(&str, &str, &str)> = out
            .iter()
            .map(|p| (p.project.as_str(), p.key.as_str(), p.text.as_str()))
            .collect();
        assert_eq!(
            got,
            [
                ("a", "ci", "task ci"),
                ("a", "bundle", "task 1; task 2"),
                ("b", "1", "task 1"),
            ]
        );
        let keys: Vec<&str> = out[1].items.iter().map(|i| i.key.as_str()).collect();
        assert_eq!(keys, ["1", "2"]);

        // Too many in one project passes that project over, not the rest.
        let mut many: Vec<_> = (0..=dispatch::BUNDLE_MAX)
            .map(|n| pick("a", &n.to_string()))
            .collect();
        many.push(pick("b", "1"));
        let (out, warnings) = bundled(many);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].project, "b");
        assert!(
            warnings[0].contains("9 tasks named; a bundle takes at most 8"),
            "{warnings:?}"
        );
    }

    /// A front end queues a long action as the CLI command it names, so each
    /// one must be a command the CLI accepts, or the job fails on start.
    #[test]
    fn every_queued_action_is_a_command_the_cli_parses() {
        let of = Selection {
            projects: vec!["a".into()],
            tags: vec!["t".into()],
        };
        let worker = api::WorkerChoice {
            agent: Some("claude".into()),
            model: Some("haiku".into()),
            preset: Some("p".into()),
        };
        let queued = [
            Action::Scan {
                of: of.clone(),
                offline: false,
                deps: true,
            },
            Action::Scan {
                of: of.clone(),
                offline: true,
                deps: false,
            },
            Action::Dispatch {
                targets: vec![],
                tags: vec!["t".into()],
                auto: true,
                count: Some(2),
                retry: false,
                worker: worker.clone(),
                prompt: None,
                push: false,
                interactive: false,
            },
            Action::Dispatch {
                targets: vec!["a:3".into()],
                tags: vec![],
                auto: false,
                count: None,
                retry: true,
                worker: worker.clone(),
                prompt: None,
                push: false,
                interactive: false,
            },
            Action::Dispatch {
                targets: vec!["a".into()],
                tags: vec![],
                auto: false,
                count: None,
                retry: false,
                worker: worker.clone(),
                prompt: Some("-audit the error paths\nand fix them".into()),
                push: false,
                interactive: false,
            },
            Action::WorkflowRun {
                name: "w".into(),
                projects: vec!["a".into()],
                tag: Some("t".into()),
                instance: None,
                set: vec!["x=1".into()],
                approve: None,
                unattended: true,
                local: true,
                cap: vec![],
                worker: worker.clone(),
            },
            Action::WorkflowRun {
                name: "w".into(),
                projects: vec![],
                tag: None,
                instance: Some(3),
                set: vec![],
                approve: Some("abc".into()),
                unattended: false,
                local: false,
                cap: vec!["max_units=9".into()],
                worker,
            },
            Action::ReworkRun {
                id: 4,
                feedback: "--not a flag".into(),
            },
            Action::RetryRun { id: 4 },
            Action::FixConflicts { id: 4 },
            Action::Publish {
                ids: vec![],
                all_approved: true,
                target: publish::Target::Push,
                subject: None,
                drop: None,
            },
            Action::Publish {
                ids: vec![4, 5],
                all_approved: false,
                target: publish::Target::Pr,
                subject: None,
                drop: None,
            },
            Action::Publish {
                ids: vec![4],
                all_approved: false,
                target: publish::Target::Commit,
                subject: Some("--fix: the parser".into()),
                drop: None,
            },
            Action::RunCampaign {
                name: "c".into(),
                count: Some(1),
            },
            Action::Sync {
                of: of.clone(),
                apply: true,
            },
            Action::Cli {
                args: vec!["prune".into(), "argdec".into(), "-d".into()],
                project: Some("argdec".into()),
            },
            Action::Verify { of },
        ];
        for a in &queued {
            let line = api::command_line(a).expect("a queued action");
            let args = std::iter::once("pma".to_string()).chain(line.iter().cloned());
            if let Err(e) = Cli::try_parse_from(args) {
                panic!("{line:?}: {e}");
            }
        }
        assert!(api::command_line(&Action::SettlePrs).is_none());
    }

    /// The grouped listing is the only listing, so a command missing from
    /// `GROUPS` would be a command missing from the help. This is what makes
    /// hand-written grouping safe.
    #[test]
    fn every_command_is_in_exactly_one_group() {
        let command = Cli::command();
        let grouped: Vec<&str> = GROUPS
            .iter()
            .flat_map(|(_, names)| *names)
            .copied()
            .collect();
        for sub in command.get_subcommands() {
            let name = sub.get_name();
            // A hidden command is kept out of the help on purpose.
            if name == "help" || sub.is_hide_set() {
                continue;
            }
            let count = grouped.iter().filter(|n| **n == name).count();
            assert_eq!(count, 1, "`{name}` appears in {count} groups, not 1");
        }
        for name in &grouped {
            assert!(
                command.get_subcommands().any(|s| s.get_name() == *name),
                "`{name}` is grouped but is not a command"
            );
        }
    }

    /// A `:` line knows every command clap does: each is queued as a job, or
    /// refused as needing a terminal. `project`'s subcommands decide whether
    /// `:project x` opens a project.
    #[test]
    fn the_command_line_knows_every_command() {
        use pma_core::keys::{CLI, CLI_TERMINAL, PROJECT_SUBCOMMANDS};
        let command = Cli::command();
        let mut clap: Vec<&str> = command
            .get_subcommands()
            .filter(|s| s.get_name() != "help" && !s.is_hide_set())
            .map(|s| s.get_name())
            .collect();
        let mut ours: Vec<&str> = CLI.iter().chain(CLI_TERMINAL).copied().collect();
        clap.sort();
        ours.sort();
        assert_eq!(ours, clap);
        for (name, about, _) in pma_core::keys::CLI_TABLE {
            let sub = command.find_subcommand(name).unwrap();
            let theirs = sub.get_about().map(|a| a.to_string()).unwrap_or_default();
            assert_eq!(theirs.trim_end_matches('.'), *about, "`{name}`'s one-liner");
        }
        let project = command.find_subcommand("project").unwrap();
        let mut subs: Vec<&str> = project
            .get_subcommands()
            .map(|s| s.get_name())
            .filter(|n| *n != "help")
            .collect();
        let mut ours = PROJECT_SUBCOMMANDS.to_vec();
        subs.sort();
        ours.sort();
        assert_eq!(ours, subs);
    }

    /// Every line fits a narrow terminal, which is why the one-liners are
    /// short and the long form lives in each command's own help.
    #[test]
    fn the_listing_does_not_wrap() {
        let command = Cli::command();
        for line in grouped_commands(&command).lines() {
            assert!(line.len() <= 72, "{} chars: {line}", line.len());
        }
    }
}
