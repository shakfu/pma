//! Jobs: a `pma` command queued to run detached. `--detach` stores the
//! command's arguments and starts a runner unless one holds `runner.lock`.
//! The runner runs each job as a child `pma`, oldest first and side by side
//! where their projects differ, and exits once the queue is empty. Design:
//! `docs/dev/async_dispatch.md`, `docs/dev/project-locks.md`.
//!
//! A job runs under the agent watchdog, so the runner exiting kills the job,
//! and the job exiting kills its agents: nothing outlives the process that
//! recorded it as running.

use std::fs::OpenOptions;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::Duration;

use crate::store::{self, Job, Result, Session, Store};

const RUNNER_LOCK: &str = "runner.lock";

/// Set by the runner on the `pma` it starts for a job.
pub const JOB_VAR: &str = "PMA_JOB";

/// The job this process runs for, if a runner started it.
pub fn current() -> Option<i64> {
    std::env::var(JOB_VAR).ok()?.parse().ok()
}

/// Queues this invocation, less `--detach`, and makes sure a runner will
/// take it. `targets` are the command's project arguments; one names the
/// job's project, for that project's view.
pub fn enqueue(store: &Store, targets: &[String]) -> Result<()> {
    let args: Vec<String> = std::env::args()
        .skip(1)
        .filter(|a| a != "--detach")
        .collect();
    let project = crate::api::one_project(targets);
    // The job runs where the context is, so it reads the same one.
    let cwd = match crate::context::detect(store)? {
        Some(c) if c.source == crate::context::VAR => c.path,
        _ => std::env::current_dir()?,
    };
    let id = queue(store, &args, &cwd, project.as_deref())?;
    println!("job {id} queued; `pma job` lists jobs and `pma job log {id}` shows its output");
    Ok(())
}

/// `project` is the one the command is about, for the project's view.
pub fn queue(
    store: &Store,
    args: &[String],
    cwd: &std::path::Path,
    project: Option<&str>,
) -> Result<i64> {
    let id = store.add_job(args, cwd, project)?;
    spawn_runner()?;
    Ok(id)
}

/// Queues the command that approves the plan a job stopped at. The plan is
/// checked when that job runs: one that changed since is refused, as it is
/// in the foreground.
pub fn approve(store: &Store, id: i64) -> Result<String> {
    let job = store.job(id)?;
    let Some(args) = job.awaiting.filter(|_| job.state == "awaiting-approval") else {
        return Err(format!("job {id} is {}, not awaiting approval", job.state).into());
    };
    if !store.approve_job(id)? {
        return Err(format!("job {id} was approved already").into());
    }
    let next = queue(store, &args, &job.cwd, job.project.as_deref())?;
    Ok(format!("job {next} queued: pma {}", args.join(" ")))
}

/// Starts `pma runner` in a process group of its own, with no terminal, so
/// closing the terminal does not end it. One that finds the lock held exits.
fn spawn_runner() -> Result<()> {
    use std::os::unix::process::CommandExt;

    let state = store::state_home()?;
    std::fs::create_dir_all(&state).map_err(|e| format!("{}: {e}", state.display()))?;
    let path = state.join("runner.log");
    let log = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .map_err(|e| format!("{}: {e}", path.display()))?;
    // A job's context is its cwd; the runner's own would reach every job.
    Command::new(std::env::current_exe()?)
        .env_remove(crate::context::VAR)
        .arg("runner")
        .stdin(Stdio::null())
        .stdout(log.try_clone()?)
        .stderr(log)
        .process_group(0)
        .spawn()?;
    Ok(())
}

/// What a job needs to itself while it runs.
#[derive(Debug, Clone, PartialEq)]
enum Needs {
    /// Reads and writes no worktree a run holds.
    Nothing,
    Project(String),
    Everything,
}

/// A command takes a project's lock only if it is listed here, and only a job
/// about one project can use it. Anything else takes every project, as a
/// workflow, whose nodes may touch any of them, must.
fn needs(job: &Job) -> Needs {
    let command = job.args.first().map_or("", String::as_str);
    match (command, &job.project) {
        // A person in a shell or a take-over: it holds no lock, so other
        // work goes on. Reads, queued from a `:` line, need no lock either.
        (
            "scan" | "shell" | "take-over" | "next" | "status" | "stale" | "report" | "usage"
            | "history" | "matrix" | "task" | "job" | "help",
            _,
        ) => Needs::Nothing,
        (
            "dispatch" | "review" | "push" | "pr" | "stage" | "commit" | "merge" | "verify"
            | "deps",
            Some(project),
        ) => Needs::Project(project.clone()),
        _ => Needs::Everything,
    }
}

fn interactive(job: &Job) -> bool {
    job.args.first().is_some_and(|c| c == "take-over")
        || job.args.iter().any(|a| a == "--interactive")
}

/// Why a queued job has not started. `plan` gives it, and the runner starts
/// whatever `plan` leaves unexplained, so what a screen says is what the
/// runner does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Wait {
    /// No runner is alive to start it.
    NoRunner,
    /// A run holds the project's clone until it is published or rejected.
    Clone { run: i64 },
    /// A job running in the same project.
    Project { job: i64, project: String },
    /// An earlier queued job that later ones may not overtake.
    Behind { job: i64 },
    /// Every `max_parallel` slot is in use.
    Slots { used: usize, max: usize },
    /// A running job: this one needs every project, or that one does.
    Running { job: i64 },
}

impl Wait {
    pub fn text(&self) -> String {
        match self {
            Wait::NoRunner => "waits for a job runner, and none is running".into(),
            Wait::Clone { run } => format!("waits until run #{run} is published or rejected"),
            Wait::Project { job, project } => {
                format!("waits for job #{job} in {project} to finish")
            }
            Wait::Behind { job } => format!("waits behind job #{job}, queued before it"),
            Wait::Slots { used, max } => {
                format!("waits for a free slot: {used} of max_parallel {max} in use")
            }
            Wait::Running { job } => {
                format!("waits for job #{job} to finish: one of them needs every project")
            }
        }
    }
}

/// A job the runner has started, as `plan` reads it.
#[derive(Debug, Clone, PartialEq)]
struct Taken {
    id: i64,
    needs: Needs,
    /// A person is driving it, so it takes none of `max_parallel`.
    interactive: bool,
}

impl Taken {
    fn of(job: &Job) -> Taken {
        Taken {
            id: job.id,
            needs: needs(job),
            interactive: interactive(job),
        }
    }
}

/// What the runner does with each queued job, in queue order: `None` starts
/// it, `Some` says why it waits. Jobs in a project keep their order, and one
/// that needs everything stops later ones from overtaking it, so it cannot
/// wait forever. A job that starts counts as running for those after it, as
/// it does once the runner has claimed it. `clone` names the run whose clone
/// a job waits for; a later job in its project, which may be the push that
/// frees the clone, may go first.
fn plan(
    queued: &[Job],
    running: &[Taken],
    slots: usize,
    clone: impl Fn(&Job) -> Option<i64>,
) -> Vec<(i64, Option<Wait>)> {
    let mut running = running.to_vec();
    // Each project's first holder: a running job, or a queued one that waits.
    let mut held: Vec<(String, i64)> = running
        .iter()
        .filter_map(|r| match &r.needs {
            Needs::Project(p) => Some((p.clone(), r.id)),
            _ => None,
        })
        .collect();
    let mut stopped: Option<i64> = None;
    let mut out = Vec::new();
    for job in queued {
        if let Some(first) = stopped {
            out.push((job.id, Some(Wait::Behind { job: first })));
            continue;
        }
        let taken = Taken::of(job);
        let everything = running.iter().find(|r| r.needs == Needs::Everything);
        let wait = match &taken.needs {
            Needs::Nothing => None,
            Needs::Everything => running.first().map(|r| Wait::Running { job: r.id }),
            Needs::Project(_) if everything.is_some() => {
                everything.map(|r| Wait::Running { job: r.id })
            }
            Needs::Project(p) => {
                let used = running
                    .iter()
                    .filter(|r| !r.interactive && matches!(r.needs, Needs::Project(_)))
                    .count();
                if let Some(run) = clone(job) {
                    Some(Wait::Clone { run })
                } else if let Some((_, h)) = held.iter().find(|(q, _)| q == p) {
                    Some(match running.iter().any(|r| r.id == *h) {
                        true => Wait::Project {
                            job: *h,
                            project: p.clone(),
                        },
                        false => Wait::Behind { job: *h },
                    })
                } else if !taken.interactive && used >= slots {
                    held.push((p.clone(), job.id));
                    Some(Wait::Slots { used, max: slots })
                } else {
                    held.push((p.clone(), job.id));
                    None
                }
            }
        };
        match &wait {
            None => running.push(taken),
            Some(Wait::Running { .. }) => stopped = Some(job.id),
            Some(_) => {}
        }
        out.push((job.id, wait));
    }
    out
}

/// The run whose clone each queued dispatch waits for, by job id.
fn clone_holders(store: &Store, queued: &[Job]) -> Result<Vec<(i64, i64)>> {
    let dispatches: Vec<&Job> = queued
        .iter()
        .filter(|j| {
            j.args.first().is_some_and(|c| c == "dispatch")
                && !j.args.iter().any(|a| a == "--worktree" || a == "--local")
        })
        .collect();
    if dispatches.is_empty()
        || crate::api::config(store)?.workspace != crate::config::Workspace::Clone
    {
        return Ok(Vec::new());
    }
    let runs = store.runs()?;
    let mut out = Vec::new();
    for job in dispatches {
        let Some(project) = &job.project else {
            continue;
        };
        let Some(row) = store.project(project)? else {
            continue;
        };
        if let Some(run) = crate::dispatch::clone_busy(&runs, &row.path) {
            out.push((job.id, run));
        }
    }
    Ok(out)
}

/// `plan` over the store's jobs: what runs now, as the runner keeps it.
fn planned(store: &Store, queued: &[Job], running: &[Taken]) -> Result<Vec<(i64, Option<Wait>)>> {
    let slots = crate::api::config(store)?.max_parallel.max(1) as usize;
    let holders = clone_holders(store, queued)?;
    let clone = |j: &Job| holders.iter().find(|(id, _)| *id == j.id).map(|(_, r)| *r);
    Ok(plan(queued, running, slots, clone))
}

/// Whether a runner is alive: the pid it wrote into its lock file runs.
/// Read rather than locked, so a check never makes a starting runner find
/// the lock held and exit.
fn runner_alive(home: &std::path::Path) -> bool {
    let pid = std::fs::read_to_string(home.join(RUNNER_LOCK)).unwrap_or_default();
    let pid = pid.trim();
    if pid.is_empty() || !pid.bytes().all(|b| b.is_ascii_digit()) {
        return false;
    }
    Command::new("kill")
        .args(["-0", pid])
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

/// How long a queued job may go unclaimed before a missing runner is named:
/// the one its queueing spawned takes a moment to start.
const RUNNER_GRACE: i64 = 10;

/// Sets `waits` on each queued job in `jobs`.
pub fn fill_waits(store: &Store, jobs: &mut [Job]) -> Result<()> {
    if !jobs.iter().any(|j| j.state == "queued") {
        return Ok(());
    }
    let all = store.jobs(i64::MAX)?;
    let mut queued: Vec<Job> = all
        .iter()
        .filter(|j| j.state == "queued")
        .cloned()
        .collect();
    queued.sort_by_key(|j| j.id);
    let running: Vec<Taken> = all
        .iter()
        .filter(|j| j.state == "running")
        .map(Taken::of)
        .collect();
    let plan = planned(store, &queued, &running)?;
    let alive = runner_alive(&store::home()?);
    let now = crate::dates::now();
    for job in jobs.iter_mut().filter(|j| j.state == "queued") {
        job.waits = match alive || now - job.created_at < RUNNER_GRACE {
            false => Some(Wait::NoRunner),
            true => plan
                .iter()
                .find(|(id, _)| *id == job.id)
                .and_then(|(_, w)| w.clone()),
        };
    }
    Ok(())
}

/// Starts a runner for jobs queued while none was alive. One already running
/// keeps the lock, and this one exits.
pub fn start_runner() -> Result<String> {
    spawn_runner()?;
    Ok("job runner started".into())
}

/// A job taken, on its own thread.
struct Running {
    taken: Taken,
    thread: std::thread::JoinHandle<()>,
}

/// The oldest queued job that can start now, as `plan` decides.
fn next_job(store: &Store, running: &[Running]) -> Result<Option<Job>> {
    let queued = store.queued_jobs()?;
    let taken: Vec<Taken> = running.iter().map(|r| r.taken.clone()).collect();
    let start = planned(store, &queued, &taken)?
        .into_iter()
        .find(|(_, wait)| wait.is_none())
        .map(|(id, _)| id);
    Ok(queued.into_iter().find(|j| Some(j.id) == start))
}

/// Runs queued jobs until none can ever start: none left, and none running. A
/// dispatch waiting for its clone keeps this alive, polling. The lock is
/// released before the last check, so a job queued while it was held is not
/// stranded: its command's runner found the lock held and exited.
pub fn run() -> Result<()> {
    let home = store::home()?;
    loop {
        let Some(lock) = Session::try_lock(&home, RUNNER_LOCK)? else {
            return Ok(());
        };
        let store = Store::open_default()?;
        store.fail_running_jobs()?;
        let mut running: Vec<Running> = Vec::new();
        loop {
            running.retain(|r| !r.thread.is_finished());
            if let Some(job) = next_job(&store, &running)? {
                let Some(job) = store.claim_job(job.id)? else {
                    continue;
                };
                let taken = Taken::of(&job);
                let scope = match &taken.needs {
                    Needs::Nothing => Scope::None,
                    Needs::Project(p) => Scope::Project(p.clone()),
                    Needs::Everything => Scope::All,
                };
                let home = home.clone();
                let thread = std::thread::spawn(move || {
                    // Each thread its own connection: a `Store` is not shared.
                    let Ok(store) = Store::open_default() else {
                        return;
                    };
                    if let Err(e) = run_one(&store, &home, &job, &scope) {
                        eprintln!("job {}: {e}", job.id);
                        let _ = store.finish_job(job.id, None);
                    }
                    if let Err(e) = notify(&store, job.id) {
                        eprintln!("job {}: notify: {e}", job.id);
                    }
                });
                running.push(Running { taken, thread });
                continue;
            }
            if running.is_empty() && !store.has_queued_jobs()? {
                break;
            }
            std::thread::sleep(Duration::from_millis(500));
        }
        drop(lock);
        if !store.has_queued_jobs()? {
            return Ok(());
        }
    }
}

/// What a job's command will lock when it starts.
enum Scope {
    None,
    Project(String),
    All,
}

fn run_one(store: &Store, home: &std::path::Path, job: &Job, scope: &Scope) -> Result<()> {
    // A command run in the foreground may hold the lock. Waiting here rather
    // than in the job keeps the job from failing on it.
    loop {
        let free = match scope {
            Scope::None => true,
            Scope::Project(p) => Session::try_projects(home, std::slice::from_ref(p))?.is_some(),
            Scope::All => Session::try_acquire(home)?.is_some(),
        };
        if free {
            break;
        }
        if store.job(job.id)?.state == "stopped" {
            return Ok(());
        }
        std::thread::sleep(Duration::from_secs(2));
    }
    let log = log_path(job.id)?;
    let mut cmd = Command::new(std::env::current_exe()?);
    cmd.args(&job.args)
        .current_dir(&job.cwd)
        .env(JOB_VAR, job.id.to_string());
    let (mut child, lifeline) = crate::agent::spawn_guarded(cmd, None, &log)?;
    store.set_job_pid(job.id, child.id())?;
    // `stop` read no pid if it ran before the line above; it kills here.
    if store.job(job.id)?.state == "stopped" {
        kill_group(child.id().into());
    }
    let status = child.wait()?;
    // The watchdog's reader is still waiting on the pipe; closing it ends
    // the group.
    drop(lifeline);
    store.finish_job(job.id, status.code())?;
    Ok(())
}

/// Runs `notify` once a job has ended. Bounded and logged like an agent, so
/// a hung command cannot hold the queue.
fn notify(store: &Store, id: i64) -> Result<()> {
    let rows = store.config_rows()?;
    let cfg =
        crate::config::Config::with_overrides(rows.iter().map(|(k, v)| (k.as_str(), v.as_str())))?;
    let Some(command) = cfg.notify.filter(|c| !c.trim().is_empty()) else {
        return Ok(());
    };
    let job = store.job(id)?;
    let mut summary = format!("pma job {id} {}: pma {}", job.state, job.args.join(" "));
    if job.state == "awaiting-approval" {
        summary.push_str(&format!("; `pma job approve {id}` runs its plan"));
    }
    if job.state == "failed"
        && let Some(why) = reason(id)
    {
        summary.push_str(&format!(": {why}"));
    }
    let mut cmd = Command::new("sh");
    cmd.args(["-c", &command])
        .env("PMA_JOB_ID", id.to_string())
        .env("PMA_JOB_STATE", &job.state)
        .env("PMA_JOB_SUMMARY", &summary);
    let log = log_path(id)?.with_extension("notify.log");
    crate::agent::run_limited(cmd, None, &log, Duration::from_secs(30))?;
    Ok(())
}

/// Why a failed job failed, from the last 16 KiB of its log.
pub fn reason(id: i64) -> Option<String> {
    use std::io::{Read, Seek, SeekFrom};
    let mut file = std::fs::File::open(log_path(id).ok()?).ok()?;
    let len = file.metadata().ok()?.len();
    file.seek(SeekFrom::Start(len.saturating_sub(16 * 1024)))
        .ok()?;
    let mut tail = Vec::new();
    file.read_to_end(&mut tail).ok()?;
    last_error(&String::from_utf8_lossy(&tail))
}

/// The last `error:` or `pma:` line, as clap and pma print one, else the
/// last line; 200 characters at most.
fn last_error(log: &str) -> Option<String> {
    let lines: Vec<&str> = log
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    let said = lines
        .iter()
        .rev()
        .find_map(|l| {
            l.strip_prefix("error: ")
                .or_else(|| l.strip_prefix("pma: "))
        })
        .or(lines.last().copied())?;
    Some(match said.chars().count() > 200 {
        true => format!("{}...", said.chars().take(197).collect::<String>()),
        false => said.to_string(),
    })
}

pub fn log_path(id: i64) -> Result<PathBuf> {
    let dir = store::state_home()?.join("jobs");
    std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    Ok(dir.join(format!("{id}.log")))
}

/// Stops a queued job, or kills a running one's process group. Its agents
/// die with it; its runs are marked failed when the next session starts.
pub fn stop(store: &Store, id: i64) -> Result<String> {
    let job = store.job(id)?;
    let was = store.stop_job(id)?;
    Ok(match was.as_str() {
        "queued" => format!("job {id} stopped before it ran"),
        "running" => {
            if let Some(pid) = job.pid {
                kill_group(pid);
            }
            format!("job {id} stopped; its agents were killed")
        }
        other => format!("job {id} is {other}; nothing to stop"),
    })
}

fn kill_group(pid: i64) {
    let _ = Command::new("kill")
        .args(["-TERM", "--", &format!("-{pid}")])
        .status();
}

/// One line per job: id, state, exit code, and the command.
pub fn list(jobs: &[Job]) -> String {
    if jobs.is_empty() {
        return "no jobs. `--detach` on `pma dispatch` or `pma workflow run` queues one\n".into();
    }
    let mut out = String::new();
    for j in jobs {
        let exit = j.exit_code.map_or("-".into(), |c| c.to_string());
        out.push_str(&format!(
            "#{:<4} {:<17} exit {:<3} {}  pma {}\n",
            j.id,
            j.state,
            exit,
            crate::dates::format(crate::dates::day(j.created_at)),
            j.args.join(" ")
        ));
        if j.state == "awaiting-approval" {
            out.push_str(&format!(
                "      `pma job log {}` shows the plan; `pma job approve {}` runs it\n",
                j.id, j.id
            ));
        }
        if let Some(w) = &j.waits {
            out.push_str(&format!("      it {}\n", w.text()));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_failed_job_says_why_from_its_log() {
        let clap = "error: unexpected argument '--bogus' found\n\n  tip: to pass '--bogus' as a value, use '-- --bogus'\n\nUsage: pma prune [OPTIONS] [PATHS]...\n\nFor more information, try '--help'.\n";
        assert_eq!(
            last_error(clap).as_deref(),
            Some("unexpected argument '--bogus' found")
        );
        let pma = "scanning\npma: nothing scanned yet; run `pma scan`\n";
        assert_eq!(
            last_error(pma).as_deref(),
            Some("nothing scanned yet; run `pma scan`")
        );
        assert_eq!(last_error("one\ntwo\n\n").as_deref(), Some("two"));
        assert_eq!(last_error(""), None);
        let long = format!("pma: {}", "x".repeat(300));
        let said = last_error(&long).unwrap();
        assert_eq!(said.chars().count(), 200);
        assert!(said.ends_with("..."));
    }

    fn job(args: &[&str], project: Option<&str>) -> Job {
        Job {
            id: 1,
            args: args.iter().map(|a| a.to_string()).collect(),
            cwd: "/".into(),
            state: "queued".into(),
            created_at: 0,
            started_at: None,
            finished_at: None,
            pid: None,
            exit_code: None,
            awaiting: None,
            project: project.map(String::from),
            waits: None,
        }
    }

    fn queued(id: i64, args: &[&str], project: Option<&str>) -> Job {
        Job {
            id,
            ..job(args, project)
        }
    }

    fn taken(id: i64, args: &[&str], project: Option<&str>) -> Taken {
        Taken::of(&queued(id, args, project))
    }

    const NO_CLONE: fn(&Job) -> Option<i64> = |_| None;

    /// A job in a project waits for the one running there, a full set of
    /// slots holds back another project, and a job queued behind that one
    /// stays behind it. A job that needs no lock starts.
    #[test]
    fn plan_says_why_each_queued_job_waits() {
        let running = [taken(1, &["dispatch", "a:1"], Some("a"))];
        let q = [
            queued(2, &["dispatch", "a:2"], Some("a")),
            queued(3, &["dispatch", "b:1"], Some("b")),
            queued(4, &["dispatch", "b:2"], Some("b")),
            queued(5, &["scan"], None),
        ];
        assert_eq!(
            plan(&q, &running, 1, NO_CLONE),
            [
                (
                    2,
                    Some(Wait::Project {
                        job: 1,
                        project: "a".into()
                    })
                ),
                (3, Some(Wait::Slots { used: 1, max: 1 })),
                (4, Some(Wait::Behind { job: 3 })),
                (5, None),
            ]
        );
        // With a slot free, #3 starts, and #4 then waits for it to finish.
        assert_eq!(
            plan(&q, &running, 2, NO_CLONE)[1..3],
            [
                (3, None),
                (
                    4,
                    Some(Wait::Project {
                        job: 3,
                        project: "b".into()
                    })
                ),
            ]
        );
    }

    /// A dispatch waits for the run holding its clone, and a later job in its
    /// project, which may be the push that frees the clone, goes first.
    #[test]
    fn a_held_clone_lets_a_later_job_overtake() {
        let q = [
            queued(2, &["dispatch", "a:2"], Some("a")),
            queued(3, &["push", "9"], Some("a")),
        ];
        let held = |j: &Job| (j.id == 2).then_some(9);
        assert_eq!(
            plan(&q, &[], 2, held),
            [(2, Some(Wait::Clone { run: 9 })), (3, None)]
        );
    }

    /// A job that needs every project waits for whatever runs, and nothing
    /// queued after it overtakes it; while one runs, a project's job waits.
    #[test]
    fn a_job_over_every_project_runs_alone() {
        let workflow = ["workflow", "run", "review", "a"];
        let q = [queued(2, &workflow, None), queued(3, &["scan"], None)];
        assert_eq!(
            plan(&q, &[taken(1, &["scan"], None)], 2, NO_CLONE),
            [
                (2, Some(Wait::Running { job: 1 })),
                (3, Some(Wait::Behind { job: 2 })),
            ]
        );
        assert_eq!(plan(&q[..1], &[], 2, NO_CLONE), [(2, None)]);
        let q = [queued(2, &["dispatch", "a:1"], Some("a"))];
        assert_eq!(
            plan(&q, &[taken(1, &workflow, None)], 2, NO_CLONE),
            [(2, Some(Wait::Running { job: 1 }))]
        );
    }

    /// A person drives an interactive dispatch, so it takes no slot.
    #[test]
    fn an_interactive_job_takes_no_slot() {
        let running = [taken(1, &["dispatch", "a:1"], Some("a"))];
        let q = [queued(2, &["dispatch", "b:1", "--interactive"], Some("b"))];
        assert_eq!(plan(&q, &running, 1, NO_CLONE), [(2, None)]);
    }

    /// The runner is alive while the pid in its lock file runs; a missing
    /// file or a pid that exited is none.
    #[test]
    fn a_runner_is_alive_while_its_pid_runs() {
        let dir = std::env::temp_dir().join(format!("pma-runner-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        assert!(!runner_alive(&dir), "no lock file");
        std::fs::write(dir.join(RUNNER_LOCK), std::process::id().to_string()).unwrap();
        assert!(runner_alive(&dir), "this process");
        let mut gone = Command::new("true").spawn().unwrap();
        let pid = gone.id();
        gone.wait().unwrap();
        std::fs::write(dir.join(RUNNER_LOCK), pid.to_string()).unwrap();
        assert!(!runner_alive(&dir), "an exited pid");
        let _ = std::fs::remove_dir_all(dir);
    }

    /// A shell waits on a person for as long as they like, so it holds no
    /// lock: the project's runs and other jobs go on beside it.
    #[test]
    fn a_shell_holds_no_lock() {
        assert!(matches!(
            needs(&job(&["shell", "p"], Some("p"))),
            Needs::Nothing
        ));
        assert!(matches!(
            needs(&job(&["dispatch", "p:1"], Some("p"))),
            Needs::Project(_)
        ));
    }
}
