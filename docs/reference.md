# pma reference

Every command, option and key. Generated from the code by `make reference`; do not edit by hand. Curated examples: [cheatsheet.md](cheatsheet.md).

## Global options

| Argument | Description |
|-|-|
| `-A, --all-projects` | Every project, ignoring the one the cwd or `$PMA_PROJECT` names |
| `--json` | Print the view as JSON, for a script or an agent. Read commands only; what a command says besides goes to standard error |

## The loop

### `pma next`

Tasks for agents, and what waits on you. The default.

Agents' tasks are listed in the order `pma dispatch --auto` takes them. Yours are runs to review, publish or merge, then critical or urgent tasks no agent may take. `pma` alone runs this.

| Argument | Description |
|-|-|
| `<PROJECTS>` | Limit to these projects |
| `--tag <TAG>` | Also select every project carrying this tag; repeatable |
| `--all` | Show every row instead of the top `quadrant_limit` of each list |

### `pma run`

Run a review, a CI fix or an upgrade over projects, by name.

Bare, it lists the names. A review runs to the end and prints what it found. `fix-ci` and `deps-upgrade` write each edit that passes verify into the clone, unstaged. A target is a project's name or its path. `--all` and `--tag` show the plan and ask before running it. A review asks `claude` for its strongest model unless `-w`, a route or a default preset names another.

| Argument | Description |
|-|-|
| `<NAME>` | What to run; omit to list the names |
| `<TARGETS>` | Projects, by name or path |
| `--all` | Every scanned project; for `fix-ci` and `deps-upgrade`, every one with the signal at the last scan |
| `--tag <TAG>` | Every project carrying this tag; repeatable |
| `-w, --worker <AGENT[:MODEL]>` | The worker, and optionally its model: `claude` or `claude:haiku` |
| `--set <NAME=VALUE>` | Set a workflow parameter: `--set breadth=5`. Repeatable |
| `-y, --yes` | Go ahead without asking |
| `-d, --dry-run` | Show what would happen, and change nothing |
| `--review` | With `--worktree`, or `workspace = worktree`: leave each edit of `fix-ci` and `deps-upgrade` in `pma review` instead of writing it into the clone. A run in the clone waits in `pma review` either way |
| `--worktree` | Edit in a worktree of the remote default branch rather than in the clone, whatever `pma config workspace` says |
| `--push` | Approve each run whose recorded gates are clean and push it; the rest wait in `pma review` |

### `pma scan`

Read TODO.md, git state and CI into the database.

Only the TODO.md at a repository's root is read; one in a subdirectory is not a task file. With no names, scans every project and marks those no longer found as absent, keeping their records.

| Argument | Description |
|-|-|
| `<PROJECTS>` | Project names; defaults to every project |
| `--tag <TAG>` | Also select every project carrying this tag; repeatable |
| `--offline` | Skip GitHub; CI is recorded as unknown |
| `--deps` | Also measure outdated dependencies (cargo, uv, go, npm, pnpm); seconds per project. Without it, the last measurement is kept |

### `pma matrix`

Every tiered project's tasks, ranked, in one view

| Argument | Description |
|-|-|
| `<PROJECTS>` | Limit to these projects |
| `--tag <TAG>` | Also select every project carrying this tag; repeatable |
| `-q, --quadrant <QUADRANT>` | Show one quadrant: q1, q2, q3 or q4 |
| `--all` | Show every task instead of the top `quadrant_limit` |

### `pma dispatch`

Run an agent on tasks, each in its own worktree.

A target is `project:line`, a TODO.md line from the last scan, `project:ci` for failing CI, `project:deps` for outdated dependencies, `project:critical` and the other headings, or `project:q1` to `project:q4`. A bare `project` opens its tasks in a list. Blocks until every agent has finished.

| Argument | Description |
|-|-|
| `<TARGETS>` | Targets; with --auto, projects to draw from |
| `-a, --agent <AGENT>` | The agent to run; defaults to `pma config agent` |
| `-m, --model <MODEL>` | The model to ask it for; defaults to the agent's own |
| `-p, --preset <PRESET>` | A named preset; `-a` or `-m` beside it wins |
| `--tag <TAG>` | With --auto, also draw from every project carrying this tag; repeatable |
| `--auto` | Draw eligible tasks in matrix order: the ci and deps signals, and items tagged #agent |
| `-n, --count <COUNT>` | With --auto, how many tasks; defaults to `max_parallel` |
| `--retry` | Clear the named target's consumed attempts and dispatch it again |
| `--local` | Start from each clone's working tree, never the remote, and write each edit that passes verify into the clone as unstaged changes; one that fails is discarded, its patch kept. Worktree runs only: a clone run already edits the clone, and waits there for review |
| `--worktree` | Edit in a worktree of the remote default branch rather than in the clone, whatever `pma config workspace` says |
| `--push` | Approve each run whose recorded gates are clean and push it; the rest wait in `pma review` |
| `--interactive` | Run `claude` for you to drive in a herdr pane, not headless. It needs `pma integrate herdr`, `herdr-app` or `rex`, and reports no cost or summary |
| `--separate` | One run per task named. Without it, the TODO.md items named in one project are one run, a bundle, reviewed and published together |
| `--prompt <TEXT>` | Run an agent over the one project named with this prompt, in place of a task: `pma dispatch cynn --prompt "audit error handling"`. Reviewed and published as any run; nothing is ticked |
| `--detach` | Queue the command and return at once; `pma job` follows it |

### `pma review`

Runs awaiting a decision; show one, or act on it

| Argument | Description |
|-|-|
| `-y, --yes` | Go ahead without asking |
| `-d, --dry-run` | Show what would happen, and change nothing |
| `<IDS>` | Run ids; omit to list runs. Several are allowed with --approve |
| `--approve` | Mark ready runs for `pma pr` or `pma push` |
| `--reject` | Remove the run's worktree and branch |
| `--keep-git-changes` | With --reject, accept hooks or git settings the run found changed as your own. Without it, such a run is rejected once they are restored |
| `--infra` | With --reject, the check or the machine failed, not the agent. The run is left out of the accepted share and uses no attempt |
| `--rework <FEEDBACK>` | Run the agent again in the same worktree with this feedback |
| `--retry` | Reject a failed run and dispatch its task again, with the same agent and model, its used attempts reset |
| `--minutes <N>` | Minutes spent reviewing, added to the total of each run named |
| `--drop <N,...>` | With --approve on a bundle, the items left open, by the numbers `pma review <id>` shows: `--drop 2,3` |

### `pma take-over`

Open an interactive agent on a finished run's directory.

Under `herdr`, `herdr-app` or `rex`, in a tab, as `T` does. Under `minos`, in the run's room, held here until the agent exits; `T` queues this as a job. An edit made there changes the run: read it again before approving.

| Argument | Description |
|-|-|
| `<ID>` | The run's id, as `pma review` lists it |

### `pma close`

End a run and leave your files as they are.

For a change that already landed, or a clone that has moved on, where a rejection would refuse. The run is left out of the accepted share and uses no attempt. A worktree run's worktree is still removed.

| Argument | Description |
|-|-|
| `-y, --yes` | Go ahead without asking |
| `-d, --dry-run` | Show what would happen, and change nothing |
| `<IDS>` | Run ids, as `pma review` lists them |

### `pma stage`

Write each run named into its clone's index, for review.

Takes a ready or approved run: staging is the review, so no approval is needed. The clone must be at the run's base with nothing staged. The item is marked done in `TODO.md`, the worktree is removed, and the run becomes `staged`. `git diff --cached` shows the change.

| Argument | Description |
|-|-|
| `<IDS>` | Run ids, as `pma review` lists them |
| `--all-approved` | Every approved run instead of named ones |

### `pma commit`

Commit each run named in its clone, staging it first.

Takes a staged run, or an approved one. The run becomes `committed`.

| Argument | Description |
|-|-|
| `<IDS>` | Run ids, as `pma review` lists them |
| `--all-approved` | Every approved run instead of named ones |
| `--subject <SUBJECT>` | The commit's subject line, for one run; the task text by default |

### `pma push`

Push each run named to the default branch, committing first.

Takes a committed, staged or approved run. Pushes the run's commit only, never other local commits; git refuses it when origin has moved past the run's base. The run becomes `pushed`.

| Argument | Description |
|-|-|
| `-y, --yes` | Go ahead without asking |
| `-d, --dry-run` | Show what would happen, and change nothing |
| `<IDS>` | Run ids, as `pma review` lists them |
| `--all-approved` | Every approved run instead of named ones |
| `--approve` | Approve each ready run named first, as `u` does. A bundle needs `--drop`, or `pma review <id> --approve` when every item is done |
| `--drop <DROP>` | With --approve on a bundle, the items left open, as `pma review` numbers them |

### `pma pr`

Open a pull request for each approved run named.

Commits the run, pushes its `pma/` branch and opens a pull request against the default branch. The run stays `pr-open`, holding its task, until the pull request is merged (`merged`) or closed without merging (`closed`); `pma review` and `pma dispatch` read that from GitHub.

| Argument | Description |
|-|-|
| `-y, --yes` | Go ahead without asking |
| `-d, --dry-run` | Show what would happen, and change nothing |
| `<IDS>` | Run ids, as `pma review` lists them |
| `--all-approved` | Every approved run instead of named ones |

### `pma merge`

Merge a run's open pull request, or fix its conflicts.

With `--fix`, the agent resolves the conflicts with the default branch and the run returns to review. `pma pr` then updates the pull request.

| Argument | Description |
|-|-|
| `-y, --yes` | Go ahead without asking |
| `-d, --dry-run` | Show what would happen, and change nothing |
| `<ID>` | Run id, as `pma review` lists it |
| `--fix` | Resolve the pull request's conflicts instead of merging |

## Tasks

### `pma task`

One task in full, as Enter opens it in the TUI and web.

Its description, placement, who may take it, and the runs holding it. `myproject:12` is TODO.md line 12; `myproject:ci` the CI signal.

| Argument | Description |
|-|-|
| `<TARGET>` | `project:line` or `project:ci`, as `pma dispatch` names it |

### `pma lint`

Check TODO.md files against the format.

Each path is a TODO.md file or a directory containing one. A directory's subdirectories are not searched: a project's task file is its root TODO.md. Exits 1 when any file has errors or cannot be read; warnings alone exit 0.

| Argument | Description |
|-|-|
| `<PATHS>` | Files, directories or project names; defaults to the current directory |
| `--ids` | Give each open item with no id one, which keeps an item's identity when its text changes: `- [ ] text ^k3f9q` |
| `--fix` | Rewrite the mechanical errors: the title, a section heading, a plain bullet or an odd checkbox where an item belongs. Dates, issue numbers, duplicates and fences stay for you |
| `-y, --yes` | Go ahead without asking |
| `-d, --dry-run` | Show what would happen, and change nothing |

### `pma prune`

Remove finished items and `Done` sections.

Each path is a TODO.md file or a directory containing one, whose subdirectories are not searched. A file with lint errors is skipped. Edits stay uncommitted; it asks first only to remove text that `HEAD` lacks.

| Argument | Description |
|-|-|
| `<PATHS>` | Files, directories or project names; defaults to the current directory |
| `-y, --yes` | Go ahead without asking |
| `-d, --dry-run` | Show what would happen, and change nothing |

### `pma stale`

Open items by age, oldest first

| Argument | Description |
|-|-|
| `<PROJECTS>` | Limit to these projects |
| `--tag <TAG>` | Also select every project carrying this tag; repeatable |
| `-n, --count <COUNT>` | How many to show; defaults to `quadrant_limit` |

### `pma sync`

Mirror `Critical` items to GitHub Issues.

Opens an issue per Critical item and writes `gh:N` into its line, marks items done when their issue is closed, keeps issue titles and the `pma:critical` label in line with TODO.md, and lists open issues by other people that no item links. TODO.md edits stay uncommitted.

| Argument | Description |
|-|-|
| `<PROJECTS>` | Limit to these projects; defaults to every scanned project |
| `--tag <TAG>` | Also select every project carrying this tag; repeatable |
| `-y, --yes` | Go ahead without asking |
| `-d, --dry-run` | Show what would happen, and change nothing |

### `pma note`

Portfolio notes, which belong to no one project

### `pma note add`

Add a note; the words are joined by spaces

| Argument | Description |
|-|-|
| `<TEXT>` |  |

### `pma note edit`

Replace a note's text

| Argument | Description |
|-|-|
| `<ID>` |  |
| `<TEXT>` |  |

### `pma note rm`

Remove a note

| Argument | Description |
|-|-|
| `<ID>` |  |

### `pma deps`

Dependency locks

### `pma deps refresh`

Move each lock in a directory within its declared constraints.

Runs `cargo update`, `uv lock --upgrade`, `go get -u ./...` with `go mod tidy`, `npm update` or `pnpm update`, for each lock present. The `refresh` worker runs this in a dispatch's worktree, where the project's check decides what is kept.

| Argument | Description |
|-|-|
| `<DIR>` | The project directory; defaults to the project you are in |

### `pma shell`

A shell in a project's clone, for a fix by hand.

In a herdr pane, Herdr.app tab or Rex window under `pma integrate`, else on this terminal. When it ends the project is re-read, so an unstaged edit shows at once.

| Argument | Description |
|-|-|
| `<PROJECT>` | The project's name; defaults to the one you are in |

## Reading

### `pma status`

Projects worst first, by what needs attention.

Each tiered project is placed by the worst state it is in: failing CI, git settings changed, git unreadable, CI unknown, unpublished work, unpublished unknown, critical items, TODO unreadable, TODO lint, stale deps, scan partial, then idle. Tier breaks ties.

| Argument | Description |
|-|-|
| `<PROJECTS>` | Limit to these projects |
| `--tag <TAG>` | Also select every project carrying this tag; repeatable |
| `--explain` | Name every state each project is in, and what put it there |
| `--all` | Include untiered projects, ranked as tier 5 |
| `--html <FILE>` | Write the view, with the latest scan's changes and the recent scans, to FILE as a self-contained HTML page |

### `pma history`

Past scans, or what one scan changed.

Each scan records every project's state and what changed since the scan before: items opened and closed, CI failing or passing again, a fault found or mended, a project new or absent.

| Argument | Description |
|-|-|
| `<SCAN>` | A scan's number, to list what it changed; the latest with `last` |
| `-n, --count <COUNT>` | How many scans to list |

### `pma report`

What dispatching produced: outcomes, cost, time

| Argument | Description |
|-|-|
| `--by <DIMENSION>` | Group by `project`, `class` or `agent`. Default: class |

### `pma usage`

Which tabs, panes and acts the TUI and web were used for.

Reads the usage log (`usage_log` in settings). It holds no project names, so it can be shared as printed.

| Argument | Description |
|-|-|
| `--since <SINCE>` | Days back to read |

### `pma tui`

Every view and action, in the terminal

### `pma web`

The same views and actions, in a local browser.

Listens on 127.0.0.1 at a random port behind a token made for this launch, and opens the page. Runs until Ctrl-C.

| Argument | Description |
|-|-|
| `--no-open` | Print the address rather than opening a browser |
| `--app` | Open the page as an app window in Chrome or Chromium, with no browser controls |
| `--port <PORT>` | Listen on this port rather than one the kernel picks, so an SSH forward can name it: `ssh -L 9000:127.0.0.1:9000 host` |

### `pma watch`

What running agents are doing, read from their logs.

Redraws every 2 seconds until no job or agent is left running, or prints once with --once.

| Argument | Description |
|-|-|
| `--once` |  |

## Setup

### `pma root`

Directories whose git repos are projects

### `pma root add`

Add a directory: the git repos directly under it, or the directory itself if it is one, become projects

| Argument | Description |
|-|-|
| `<DIR>` |  |

### `pma root rm`

Remove a directory; the next full scan marks its projects absent

| Argument | Description |
|-|-|
| `<DIR>` |  |
| `-y, --yes` | Go ahead without asking |
| `-d, --dry-run` | Show what would happen, and change nothing |

### `pma project`

A project's record: its tier, its tags, or its removal

### `pma project show`

One project: its state, its open tasks and its runs

| Argument | Description |
|-|-|
| `<NAME>` | Defaults to the project you are in |

### `pma project tier`

Set the tier of one project or many: 1 (most important) to 5, or `none`.

`pma project` lists every project's tier.

| Argument | Description |
|-|-|
| `<TIER>` | 1 to 5, or `none` |
| `<PROJECTS>` | Project directory names under a root; defaults to the project you are in |

### `pma project export`

Write every project's tier and tags to a file to edit in bulk.

The extension picks the format: `.csv` holds one project per line as `name,tier,tag,tag`; `.json` holds a list of objects.

| Argument | Description |
|-|-|
| `<FILE>` | The file to write, ending `.csv` or `.json` |

### `pma project import`

Read tiers and tags back from an edited `export` file.

A project the file leaves out keeps the tier and tags it has; a project it names gets exactly the tags in its row.

| Argument | Description |
|-|-|
| `<FILE>` | The file to read, ending `.csv` or `.json` |
| `-y, --yes` | Go ahead without asking |
| `-d, --dry-run` | Show what would happen, and change nothing |

### `pma project tag`

Group projects with private tags. A project may carry several.

Tags are kept in `settings.toml` and are never read from or written to GitHub. Commands that take project names also take `--tag`.

### `pma project tag add`

Give projects a tag

| Argument | Description |
|-|-|
| `<TAG>` |  |
| `<PROJECTS>` | Defaults to the project you are in |

### `pma project tag rm`

Take a tag off projects

| Argument | Description |
|-|-|
| `<TAG>` |  |
| `<PROJECTS>` | Defaults to the project you are in |

### `pma project tag show`

List the projects carrying a tag

| Argument | Description |
|-|-|
| `<TAG>` |  |

### `pma project forget`

Delete an absent project's record: its tasks, tags, attempt counters and campaign memberships.

Only a project that no full scan can find is forgotten, since one that is still under a root returns on the next scan. Its runs are kept: their worktrees may still exist.

| Argument | Description |
|-|-|
| `<PROJECT>` | The project's name, as `pma status` shows it |
| `-y, --yes` | Go ahead without asking |
| `-d, --dry-run` | Show what would happen, and change nothing |

### `pma project clone`

Check out projects whose record exists but whose working tree does not, from the GitHub `owner/name` the last scan recorded, with `gh repo clone`

| Argument | Description |
|-|-|
| `<PROJECTS>` | Project names |
| `--tag <TAG>` | Every project with this tag; may repeat |
| `--root <ROOT>` | The root to clone into; needed when several are registered |
| `-y, --yes` | Go ahead without asking |
| `-d, --dry-run` | Show what would happen, and change nothing |

### `pma config`

List a setting, show one, or set one, in `settings.toml`

| Argument | Description |
|-|-|
| `<KEY>` | A setting such as `tiers.2` or `signals.ci`; omit to list all |
| `<VALUE>` | The new value; omit to show the current one |
| `--reset` | Restore the default for KEY |

### `pma verify`

Run each project's check where a dispatch would.

Checks out the head of the remote default branch in a fresh worktree and runs the verify command there, under the agent's environment. The result is what the next dispatch at that commit reads as its base.

| Argument | Description |
|-|-|
| `<PROJECTS>` | Project names |
| `--tag <TAG>` | Also select every project carrying this tag; repeatable |

### `pma integrate`

Where agents run: herdr, herdr-app, rex, minos or none

Bare, it says which is on; one at a time. Under `herdr`, `herdr-app` or `rex`, each run gets a tab in a `pma: <project>` workspace. Under `minos`, each run gets a room where a person reads and corrects it between turns, and `I` and `T` are driven from the room. With no server, an unattended run goes on without a pane or room and warns.

| Argument | Description |
|-|-|
| `<NAME>` | `herdr` (the TUI's server), `herdr-app` (Herdr.app over herdr-core), `rex`, `minos` or `none` |
| `--off` | Turn the one named off |

## Agents

### `pma agent`

The workers `pma dispatch` can run

### `pma agent set`

Set one field, creating the worker when `command` is set first

| Argument | Description |
|-|-|
| `<NAME>` |  |
| `<FIELD>` | One of: command, args, interactive-args, allow, parse, reports-cost, enforces-budget, sandbox, resumes, env |
| `<VALUE>` | The value; for `args`, a JSON array such as `["-p","{prompt}"]` |

### `pma agent show`

Print every field of one worker

| Argument | Description |
|-|-|
| `<NAME>` |  |

### `pma agent rm`

Remove a worker

| Argument | Description |
|-|-|
| `<NAME>` |  |
| `-y, --yes` | Go ahead without asking |
| `-d, --dry-run` | Show what would happen, and change nothing |

### `pma preset`

A named worker, model and configuration.

List them, name one, or make one the default.

### `pma preset set`

Name a worker, a model and the arguments that configure it, replacing one of that name. An empty model leaves the worker its own

| Argument | Description |
|-|-|
| `<NAME>` |  |
| `<AGENT>` |  |
| `<MODEL>` |  |
| `<ARGS>` | Arguments the worker's `{extra}` stands in for, such as `--thinking high`. Leading dashes are taken literally |

### `pma preset use`

Make a preset the default, as `pma config preset` does

| Argument | Description |
|-|-|
| `<NAME>` |  |

### `pma preset rm`

Forget a preset. The worker it named is untouched

| Argument | Description |
|-|-|
| `<NAME>` |  |
| `-y, --yes` | Go ahead without asking |
| `-d, --dry-run` | Show what would happen, and change nothing |

### `pma route`

Which worker and how much autonomy, per kind of task.

Propose a revision, put one into effect, or replay a candidate over the runs already recorded.

### `pma route propose`

Store a policy document as a draft revision

| Argument | Description |
|-|-|
| `<FILE>` | A JSON policy file, or `-` for stdin |
| `--by <BY>` | Who proposed it; defaults to the local user |

### `pma route activate`

Put a revision into effect

| Argument | Description |
|-|-|
| `<REVISION>` |  |
| `--shadow` | Compute and record the route without applying it |
| `--by <BY>` | Who approved it; defaults to the local user |

### `pma route replay`

Show what a candidate would have routed differently

| Argument | Description |
|-|-|
| `<FILE>` | A JSON policy file, `-` for stdin, or a stored revision number |

### `pma route show`

Print a revision's document

| Argument | Description |
|-|-|
| `<REVISION>` |  |

## Many at once

### `pma campaign`

One task across many repositories

### `pma campaign add`

Define a campaign over a fixed set of projects

| Argument | Description |
|-|-|
| `<NAME>` |  |
| `<TEXT>` | The task, as every repository's agent will read it |
| `--projects <PROJECTS>` | The projects to apply it to |
| `--describe <TEXT>` | Extra prompt lines: acceptance, constraints, an example |
| `--class <CLASS>` | Maintenance class; default B. A- for `.github/**` work |

### `pma campaign show`

Show a campaign's members and what took them

| Argument | Description |
|-|-|
| `<NAME>` |  |

### `pma campaign run`

Dispatch the members that have no run

| Argument | Description |
|-|-|
| `<NAME>` |  |
| `-n, --count <COUNT>` | How many to start; defaults to every remaining member |

### `pma campaign rm`

Remove a campaign. Its runs are untouched

| Argument | Description |
|-|-|
| `<NAME>` |  |
| `-y, --yes` | Go ahead without asking |
| `-d, --dry-run` | Show what would happen, and change nothing |

### `pma workflow`

A graph of agents over a project.

Read a document, store a revision, or put one into effect.

### `pma workflow propose`

Store a document as a draft revision, printing its worst case

| Argument | Description |
|-|-|
| `<FILE>` | A workflow file: JSON, or a Rhai script (`.rhai`) that builds one |
| `--by <BY>` | Who proposed it; defaults to the local user |

### `pma workflow activate`

Put a revision into effect, unless its worst case exceeds `workflow_budget`

| Argument | Description |
|-|-|
| `<REVISION>` |  |
| `--by <BY>` | Who approved it; defaults to the local user |

### `pma workflow show`

Print a revision's document, as `pma` read it

| Argument | Description |
|-|-|
| `<REVISION>` |  |

### `pma workflow status`

What an instance did: each step's units, runs, cost and time, its runs, its cost against the revision's worst case, and its findings

| Argument | Description |
|-|-|
| `<INSTANCE>` |  |

### `pma workflow run`

Advance one pass of a workflow over a target, then exit. Nodes a rule decides run; nodes an agent decides are planned, priced and left for you to approve by the plan's id.

An instance is frozen at the revision it started under, so activating another does not change a pass already under way. A node runs once every node before it has finished, so it sees its whole bag.

| Argument | Description |
|-|-|
| `<NAME>` | A workflow named by the revision in effect |
| `<PROJECTS>` | What to run it over, in `pma dispatch`'s target syntax: `cynn`, `cynn:31`, `cynn:critical`, `cynn:ci`. The element type must be the one the workflow reads |
| `--tag <TAG>` | Add every project carrying this tag |
| `--instance <ID>` | Resume an instance instead of starting one |
| `--set <NAME=VALUE>` | Set a declared parameter: `--set severity=high`. Repeatable. An instance records what it was given, so a replay reads the same |
| `--dry-run` | Plan and price the pass without running anything at all |
| `--approve <PLAN>` | Run the plan with this id, as the last pass or `--dry-run` printed it. A plan that has changed since is refused |
| `--unattended` | Approve each plan as it is reached and run until the instance finishes. `batch_budget` sizes each plan; the caps still hold |
| `--local` | Work from each clone's `HEAD`, never the remote, and write each edit that passes verify into the clone as unstaged changes; one that fails is discarded. Recorded on the instance. Worktree runs only: a clone run edits the clone and waits there for review |
| `--worktree` | Edit nodes run in worktrees of the remote default branch rather than in the clone, whatever `pma config workspace` says. Recorded on the instance |
| `--detach` | Queue the command and return at once; `pma job` follows it |
| `--cap <NAME=N>` | Raise a cap of a capped instance and resume it: `--cap max_units=80`. Repeatable; recorded on the instance |
| `-a, --agent <AGENT>` | Run agent nodes with this worker, whatever a route names |
| `-m, --model <MODEL>` | And this model. A cheap one is how to try a workflow out |
| `-p, --preset <PRESET>` | A named preset; `-a` or `-m` beside it wins |

### `pma workflow stop`

Stop an instance: no further node runs. Runs it already made stand

| Argument | Description |
|-|-|
| `<INSTANCE>` | The instance, as `pma workflow` lists it |

### `pma workflow library`

Print the runnable library as one document: `pma workflow library \| pma workflow propose -`. Edit or merge it first to keep your own

### `pma workflow check`

Read a document and print the worst case each workflow can cost. Nothing is stored and nothing runs

| Argument | Description |
|-|-|
| `<FILE>` | A workflow file: JSON, or a Rhai script (`.rhai`) that builds one. `-` reads stdin as JSON |
| `--units <N>` | Size of the argument bag the estimate assumes |
| `--emit-json` | Print the document a script built, instead of the estimate |

### `pma job`

Commands queued with `--detach`, newest first.

`pma job log <id>` prints one's output, `pma job stop <id>` ends one, and `pma job approve <id>` runs the plan a job stopped at.

### `pma job log`

Print a job's output so far

| Argument | Description |
|-|-|
| `<ID>` |  |

### `pma job stop`

Stop a queued job, or kill a running one and its agents

| Argument | Description |
|-|-|
| `<ID>` |  |

### `pma job approve`

Queue the approval of the plan a job stopped at

| Argument | Description |
|-|-|
| `<ID>` |  |

## In words

### `pma ask`

Ask claude to do something in pma, and print its answer.

claude gets pma's MCP tools and no others: it reads views, scans, dispatches, verifies and reworks, and is refused anything that publishes, discards or reconfigures, which it hands back as a command for you. Runs the default agent, which must be claude. The cost goes to standard error.

| Argument | Description |
|-|-|
| `<REQUEST>` | The request; the words are joined by spaces |
| `--budget <BUDGET>` | The most it may spend, in dollars |

### `pma chat`

Talk to claude about pma, with the tools `pma ask` gives it

| Argument | Description |
|-|-|
| `<REQUEST>` | The first message; the words are joined by spaces |

### `pma mcp`

Serve pma's views and actions as MCP tools, on stdio.

Three tools: `read` a view, `act` on a row, and `job` to follow or wait on a queued job. Acts that publish, discard or reconfigure are refused with the command a person runs. Add it to an agent as a stdio server: `claude mcp add pma -- pma mcp`.

## Keys

The same keys in `pma tui` and `pma web`. `:` takes a binding's label or a `pma` command.

| Key | Tabs | Does |
|-|-|-|
| `1` | every | the inbox tab |
| `2` | every | the projects tab |
| `3` | every | the activity tab |
| `4` | every | the history tab |
| `5` | every | the setup tab |
| `6` | every | the matrix tab |
| `j`, `ArrowDown` | every | down |
| `k`, `ArrowUp` | every | up |
| `g`, `Home` | every | first |
| `G`, `End` | every | last |
| `PageDown` | every | page down |
| `PageUp` | every | page up |
| `/` | every | filter |
| `O` | every | go to project |
| `#` | every | scope to a tag |
| `E` | every | edit project in $EDITOR |
| `Tab`, `l` | every | next list |
| `BackTab`, `h` | every | previous list |
| `Enter` | every | open |
| `o` | inbox, projects, activity, matrix, history | open project |
| `Escape` | every | back |
| `b` | history | by |
| `b` | activity | finished state |
| `?` | every | keys |
| `:` | every | command |
| `q` | every | quit |
| `c` | every | scan |
| `i` | every | sync issues |
| `n` | every | add note |
| `!` | every | run pma command |
| `r` | project | rescan project |
| `e` | project, projects | project settings |
| `P` | project | prompt an agent |
| `f` | project | tidy TODO.md |
| `z` | project, projects, inbox, matrix | run |
| `Space` | inbox, matrix, project, projects | mark |
| `*` | inbox, matrix, project, projects | mark all shown |
| `d` | inbox, matrix, project, projects | dispatch |
| `D` | inbox, matrix, project, projects | dispatch and push |
| `v` | inbox, matrix, project, projects | verify project |
| `v` | inbox, project | diff in pager |
| `I` | inbox, matrix, project, projects | dispatch to drive yourself |
| `a` | inbox, project | approve |
| `b` | inbox, project | approve clean |
| `x` | inbox, project | reject |
| `w` | inbox, project | rework |
| `R` | inbox, project | retry as it was |
| `t` | inbox, project | review time |
| `s` | inbox, project | stage |
| `m` | inbox, project | commit |
| `p` | inbox, project | pull request |
| `u` | inbox, project | push |
| `U` | inbox, project | push approved |
| `y` | inbox, project | check PRs |
| `M` | inbox, project | merge PR |
| `F` | inbox, project | fix conflicts |
| `H` | inbox, project | open in herdr |
| `T` | inbox, project | take over |
| `S` | inbox, projects, matrix, project | shell in project |
| `X` | inbox, project | close, leave files |
| `x` | projects | forget deleted project |
| `a` | inbox, activity, project | approve plan |
| `s` | inbox, activity, project | stop |
| `R` | activity | start job runner |
| `r` | activity | resume |
| `f` | activity | start workflow |
| `s` | activity | stop |
| `z` | setup | run campaign |
| `C` | setup | add campaign |
| `x` | setup | remove |
| `e` | inbox | edit |
| `x` | inbox | remove |
| `e` | setup | edit |
| `e` | setup | set field |
| `x` | setup | reset |
| `a` | setup | make default |
| `a` | setup | activate |
| `r` | setup | add root |
| `p` | setup | add preset |
| `f` | setup | propose route |
