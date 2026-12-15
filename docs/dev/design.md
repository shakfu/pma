# pma design (draft)

Status: stages 1, 2, 4 and 5 are built. Stage 3 is built for `claude` only.

This document describes what `pma` does today. `implementation-plan.md` changes several of these decisions. Sections it supersedes carry a **Superseded** note naming the phase; the text below them remains the current behaviour until that phase lands.

## Problem

94 repositories under `~/projects/personal`, all on GitHub. 64 keep a root `TODO.md`. Checking what needs attention means opening each one.

Measured on 2026-09-14:

- 34 repos last committed on 2026-09-06. The commits only touched `.github/workflows/**` (for example `cysox`: "update wflws"). Last-commit date is therefore not a maintenance signal.

- Dirty working trees: `gnotes` 50 files, `playr` 36, `avocat` 12.

## Goals

1. Place every task across all projects in one Eisenhower matrix.

2. Dispatch coding agents to tasks, isolated from the user's work.

3. Review agent output, then commit and push in batches from `pma`.

4. Portfolio notes that belong to no single project.

5. Run the manager layer as an agent, under the rule that an LLM step proposes and code acts.

Non-goals: replacing GitHub Issues, and a general task manager.

**Two agent layers, and "agent" alone does not distinguish them.** A **worker** is one sub-agent on one task in one worktree: the command templates under [Agents](#agents). **`pma-agent`** is the manager layer. It classifies a task, writes its specification, reads a worker's output and instructs it mid-run, and proposes what to approve. `pma` the tool executes; `pma-agent` mints nothing, commits nothing and pushes nothing.

Goal 5 is not built. The manager is deterministic today, in scoring formulas and route matching. `design-review.md` states the split under "Manager and workers"; implementation plan 3.7 is its first LLM step and phase 2b is the channel it needs to instruct a worker at all.

## Decisions taken

| Question | Decision |
|-|-|
| Task source of truth | `TODO.md` in each repo |
| Task view | Eisenhower matrix |
| Importance | Project tier (1 most important to 5) multiplied by item priority |
| Thresholds and weights | Configurable; the defaults below are the starting point |
| Agent quadrants | Q1 and Q2; Q3 optional once Q1 and Q2 are exhausted |
| Signal tasks | In the matrix alongside written tasks |
| Portfolio store | SQLite at `~/.config/pma/projects.db`; one user, one machine, one session |
| Agents | `claude`, `opencode`, `omp`, `sanduk` and `refresh` seeded; `codex`, `cursor-agent` by an `agent` record |
| Agent output | Uncommitted changes, reviewed, then committed and pushed by `pma` |
| Publish | Per run, by command: `pma stage`, `pma commit`, `pma push` in the clone, or `pma pr` for a branch and a PR |
| Attribution | Configurable, default the user only |
| Issues sync | Hybrid, `Critical` items only |
| Language | Rust |

## The matrix

Quadrants, as defined in [Columbia SPS, The Eisenhower Matrix](https://sps.columbia.edu/sites/default/files/2023-08/Eisenhower%20Matrix.pdf):

| | Urgent | Not urgent |
|-|-|-|
| **Important** | Q1 Do right away | Q2 Schedule for later |
| **Not important** | Q3 Delegate or avoid | Q4 Remove |

The two axes are independent. `TODO.md` stores importance. Urgency is computed, because it changes with time: a task due in 3 months becomes urgent without anyone editing the file. A stored quadrant would go stale.

### Importance

`importance = tier[t] * priority[p]`. A task is important when `importance >= important_threshold` (default 0.4).

With the default weights:

| Priority (weight) | Tier 1 (1.0) | Tier 2 (0.8) | Tier 3 (0.6) | Tier 4 (0.4) | Tier 5 (0.2) |
|-|-|-|-|-|-|
| Critical (1.0) | 1.0 | 0.8 | 0.6 | 0.4 | 0.2 |
| High (0.5) | 0.5 | 0.4 | 0.3 | 0.2 | 0.1 |
| Medium (0.2) | 0.2 | 0.16 | 0.12 | 0.08 | 0.04 |
| Low (0.05) | 0.05 | 0.04 | 0.03 | 0.02 | 0.01 |

Values at or above 0.4 are important: `Critical` in tiers 1-4, `High` in tiers 1-2. Nothing at `Medium` or `Low` is ever important. This is the direct consequence of the multiplier and the threshold.

### Urgency

**Superseded by implementation plan 3.4.** The `stale_after` rule is replaced by sequencing: `due:`, a blocking signal, and `#urgent`. With no due dates in the portfolio, "older than 30 days" admits most tier-1 tasks within a month, and the queue already sorts by age. Age becomes a tiebreak and a rotting-backlog report. The five `stale_after` settings are retired.

A task is urgent when any of these hold:

- `due:` is past or within `urgent_within` days (default 7).

- It carries `#urgent`.

- It is a signal task marked urgent (see Signals).

- It has no `due:` and has been open longer than `stale_after[tier]` days.

Default `stale_after`: tier 1 30 days, tier 2 60, tier 3 90, tiers 4 and 5 never. Without the last rule, Q1 would depend on remembering to write `due:`.

Age is the earlier of two times: the commit where the item's text first appeared in `TODO.md`'s history, and the first scan that saw it. Text is compared without list markers, checkbox, heading marks, trailing tokens, case or repeated spaces. An item therefore keeps its age when it moves between sections, gains a tag, or changes from a `###` heading into an item. Rewording resets it, so a reworded item counts as a new task.

`git blame -M` was the first choice and was rejected on real data. Migrating a file to v1 adds a tag to every item line, and blame then dates each line to the migration commit. Every migrated repo's ages restarted at 0.

Days are UTC calendar days, so a due date turns at UTC midnight.

The rule also applies to tasks that are not important. An old `Low` item in a tier-1 project moves from Q4 to Q3 after 30 days.

### Ordering and limits

Within a quadrant: importance, then days to due (dated tasks first), then age. The matrix view shows the top `quadrant_limit` tasks (default 10, as the source advises) and a count of the rest.

### Quadrant actions

**Superseded by implementation plan 3.1.** Eligibility replaces quadrant gating. An agent may take the `ci` and `deps` signals at any tier, plus items tagged `#agent`; `activity` and `hygiene` stay undispatchable. Importance orders the queue, eligibility decides what may be dispatched. `dispatch_quadrants` and `overflow_quadrants` are retired. The 2x2 remains a view.

| Quadrant | `pma` action |
|-|-|
| Q1 | Dispatched first. |
| Q2 | Dispatched after Q1. |
| Q3 | Dispatched only when `overflow_quadrants` includes it and Q1 and Q2 are exhausted. |
| Q4 | Never dispatched. Offered for removal from `TODO.md`, committed as a batch. |

`dispatch_quadrants` (default `["Q1", "Q2"]`) sets what `pma dispatch --auto` draws from. `overflow_quadrants` (default `[]`) is drawn from only when every task in `dispatch_quadrants` is dispatched, in review, or not dispatchable.

This departs from the source, which says to do Q1 yourself and delegate Q3. Agents here work on the important tasks, so the review stage is the control.

## TODO.md format, v2

```markdown
# TODO

## Critical

- [ ] segfault on empty input #bug gh:42

## High

- [ ] support ggml 0.9 due:2026-10-01

## Medium

- [ ] flaky test on linux #urgent

## Low

- [x] drop python 3.9
```

Rules. `pma lint` reports errors (E), which exit 1, and warnings (W), which do not.

- The first non-blank line is `# TODO` (E). No second `#` heading (E).

- Priority comes from the enclosing `##` section: `Critical`, `High`, `Medium`, `Low`. Names are exact, including case (E), and each appears at most once (E).

- Other `##` sections are allowed and ignored. A checkbox item in one, or before the first `##`, is ignored (W). A file with no items but with plain bullets in other sections is flagged once (W): its tasks are invisible to `pma`.

- A `###` heading sets the group of the items below it, until the next `###` or `##`. `pma matrix` shows it. A bare `###` clears the group. `####` and deeper headings change neither section nor group.

- An item is one line: `- [ ] text` or `- [x] text`. Other checkbox spellings (`* [ ]`, `- [X]`, `1. [ ]`) (E). A plain bullet in a known section (E). Prose in a known section (W).

- Indented lines under an item are its description, carried verbatim, including blank lines between them. An indented line with no item above it (W).

- Unindented fenced code blocks are skipped.

- `- [x]` marks a finished item, which stays in its section. `pma prune` removes finished items and their descriptions; a file with errors is skipped.

- `## Done`, from v1, is an unknown section whose checkbox items warn (W). `pma prune` removes the section whole, whatever it holds, and lists any open item in it.

- Trailing tokens, read from the end of the line until a word is not a token:

  - `#tag`: a letter, then letters, digits, `-` or `_`. `#urgent` is a tag.

  - `due:YYYY-MM-DD`: a real calendar date (E), at most one (E).

  - `gh:N`: a positive issue number (E), at most one (E).

  - `^k3f9q`: an optional id, five characters of lowercase Crockford base32 without `i`, `l`, `o` or `u`, unique in the file (E), at most one (E). The caret is Obsidian's mark for a block id, and GitHub renders it as text. A caret word that is not an id, such as `^1.2`, is text. `pma` writes ids, at random so two branches do not mint the same one: `pma lint --ids --apply` for every open item, and the workflow `todo` sink for an item it adds. Not at dispatch: publishing ticks the same line on origin, so an uncommitted id in the clone would conflict on every pull.

  - A token-shaped word earlier in the line is text. A trailing `#42` is text, with a hint to write `gh:42` (W).

- An item needs text besides tokens (E).

- Identity is the id, else `gh:N`, else the text, compared case-insensitively. A scan carries an item's age by key, so a reworded item with an id keeps it. The attempt counter stays keyed on the text: a reworded task is a new specification. Two open items with the same text (E), or two items with the same `gh:N` (E), break that identity. An agent that rewords an item is caught at review, where the diff is shown.

Headings over inline priority markers (todo.txt `(A)`): a human moves an item by cut and paste, and the file renders cleanly on GitHub.

The parser is line-based and edits lines in place. A markdown AST parser would re-render the file and reformat content `pma` does not own.

`pma lint` validates the format. Migrating the existing files is a scripted agent run, checked by `pma lint`.

Baseline, `pma lint */` on 2026-09-14: 29 of 94 repos have no root `TODO.md`. Of the 65 files, 3 are clean and none of those 3 has an item. The rest report 63 errors and 1492 warnings. 1415 of the warnings are checkbox items under sections other than the five known ones, so about 1400 existing tasks need moving into priority sections. 25 files have no items at all, only plain bullets.

## Signals

Project-level conditions become signal tasks in the matrix, so one view covers written tasks and maintenance. They are never written to `TODO.md`.

| Signal | Source | Signal task | Urgent | Priority | Dispatchable |
|-|-|-|-|-|-|
| ci | `gh run list` on the default branch | fix CI | when failing | High | yes |
| deps | per ecosystem, dry runs: `cargo update`, `uv lock --upgrade`, `go list -u -m all`; lock age from `git log` | update dependencies | no | Medium | yes |
| activity | `git log`, excluding commits whose paths all match `activity.ignore` | review project, once idle beyond the tier's horizon | no | Low | no |
| hygiene | changed files (`git status`), unpushed commits, leftover `pma/` branches | resolve local changes | no | Medium | no |

A review-project task is as old as the time since the horizon was crossed, not the time since the last commit. Otherwise it would reach `stale_after` on the day it appears.

CI looks at each workflow's latest run on the default branch that succeeded or failed. Cancelled and skipped runs are passed over.

Priorities are configurable per signal. With `High`, failing CI is important in tiers 1 and 2 (0.5, 0.4) and urgent, so it lands in Q1. In tiers 3-5 it lands in Q3.

Hygiene and activity tasks concern the user's working tree or judgement, which agents never touch, so they are not dispatchable.

Every `pma` worktree is made with a `pma/` branch, so counting branches finds worktrees too, and branches whose worktree is gone. A branch is leftover when no open run of that project owns it at scan time. Publishing and reject remove the branch before a run becomes final, so leftovers come from interrupted dispatches or a lost database.

A fix-CI dispatch includes, for each workflow failing at the last scan, the `gh run view --log-failed` output of that workflow's latest decisive run, the run scan judged. A workflow that passes by dispatch time refuses the task until the next scan. A startup failure has no job log; the prompt says so. `pma` fetches it, because the agent environment has no GitHub credentials. The local `verify` passing does not prove CI passes on other platforms. With `pma pr`, CI runs before merge.

The deps signal measures how far each lock can move within its declared constraints. Each measure is its fix run as a dry run, so a refresh clears it. The tools write nothing to the project:

| Ecosystem | Applies with | Command | Counts |
|-|-|-|-|
| cargo | `Cargo.lock` | `cargo update --dry-run` | lock updates, additions and removals, transitive included |
| uv | `uv.lock` | `uv lock --upgrade --dry-run` | lock updates, additions and removals, transitive included |
| go | `go.mod` | `go list -u -m all`, direct modules | modules with a newer version |
| npm | `package-lock.json` | `npm update --package-lock-only` on a copy | packages whose locked versions change, transitive included |
| pnpm | `pnpm-lock.yaml` | `pnpm update --lockfile-only` on a copy | as npm |

cargo also reports crates its constraints hold back, which `status --explain` shows and nothing ranks.

Measuring takes 0.6s (uv) to 10s (go) per project, and 44s for 80 repos on 2026-10-21. It runs only with `pma scan --deps`. Other scans keep the last measurement and its date. Every scan reads lock age: the oldest lock's newest commit on HEAD or its upstream, or now for a lock with uncommitted changes. A project with none of the three files, or whose tools all fail, is unmeasured. A tool's failure is kept in the detail. A deps task is dispatched with that detail as the list to update. The rule and the `refresh` worker are in [deps-refresh.md](deps-refresh.md).

### Project state

`pma status` ranks projects rather than tasks. Each project is placed by the worst state it is in, then by tier, then by name:

| Order | State | When |
|-|-|-|
| 1 | failing CI | a workflow's latest decisive run on the default branch failed |
| 2 | git settings changed | a failed run left hooks or git settings changed; pma runs no git there |
| 3 | git unreadable | `git status` failed or timed out; nothing after it was read |
| 4 | CI unknown | `gh` failed or timed out, or the default branch is unknown; not offline or off GitHub |
| 5 | unpublished | commits not pushed, or `pma/` branches no open run owns |
| 6 | unpublished unknown | the upstream is gone, or the `pma/` branches could not be listed |
| 7 | critical | open items under `## Critical` |
| 8 | TODO unreadable | `TODO.md` exists but could not be read |
| 9 | TODO lint | `TODO.md` has lint errors; the first is named |
| 10 | stale deps | a measurement within `deps.days` finds the lock can move, and the lock has not changed for `deps.days` |
| 11 | scan partial | another git call failed or timed out; the detail names each fact lost: activity, lock age, task ages, origin |
| 12 | idle | no counted commit within the tier's horizon, or none at all |
| 13 | clear | none of the above |

A fault whose missing fact could hide a state ranks just below that state: a known state outranks a possible one. The git faults hide every state, so they rank first. A git call fails as an answer only where `git status --porcelain=v2 --branch` says it will: no commit yet, or no upstream; no origin is also an answer. Any other failure loses its fact.

The order is what to do first: a failing check blocks the repository, unpublished work is at risk, then the work itself, then upkeep. A signal not measured, such as CI offline or dependencies never counted, places a project in no state. Changed files alone place it nowhere either, since an uncommitted `TODO.md` edit is routine. `pma status --explain` lists every state a project is in and what put it there.

It replaces a health score, `tier * sum(w_i * s_i) / sum(w_i)` over five signals. The score prompted no action, its five weights were never calibrated, it counted again signals the matrix already lists as tasks, and `status` was its only reader. Migration 27 drops the stored `weights.*` settings.

## Storage

SQLite at `~/.config/pma/projects.db`, via `rusqlite`. It holds projects, tiers, settings, notes, the scanned task index, the dispatch queue, and agent run history. Worktrees, logs and artifacts live apart from it, under `~/.local/state/pma`, so the database directory holds only the database and the session lock.

This assumes one user. Commands that run agents or change worktrees (`dispatch`, `stage`, `commit`, `push`, `pr`, `review --reject`, `review --rework`) hold an exclusive `flock` on `session.lock` for their whole run. A second one refuses to start and names the holder's pid. The kernel releases the lock when the process exits, so a crash leaves no stale lock, unlike a pid file. Other commands run alongside, and SQLite waits up to 5s for a write lock. `pma review` holds the lock for milliseconds to fail runs of an ended session, so a command that needs the lock waits up to 2s before refusing.

- `journal_mode=DELETE`, not WAL. The file on disk is complete whenever no transaction is open, so it can be copied as a backup. WAL lets readers run during a write; here writes are single rows, and the busy timeout covers them.

- Sharing the database between machines is not supported. Git cannot merge two copies of it, and nothing detects that they diverged.

Tiers, settings and notes are edited through `pma` commands, not a text editor.

Notes are portfolio-wide, with no project field: a note about one project belongs in its repo. `pma note add`, `pma note edit <id>`, `pma note rm <id>`, and `pma note` to list.

Schema changes are applied in order on open, inside one transaction, from the file's `user_version`. Steps that edit `settings.toml` run after it is loaded, from their own level in `settings_level`, which rises only once they all succeed.

## Configuration

```toml
important_threshold = 0.4
urgent_within       = 7                  # days
quadrant_limit      = 10
dispatch_quadrants  = ["Q1", "Q2"]
overflow_quadrants  = []                 # ["Q3"] to continue past Q1 and Q2
attribution         = "user"             # or "co-author"
max_parallel        = 2                  # agents at once
batch_budget        = 5.0                # USD per dispatch batch
agent_budget        = 1.0                # USD per agent run
timeout             = 30                 # minutes per agent run, and per verify

[tiers]
1 = 1.0
2 = 0.8
3 = 0.6
4 = 0.4
5 = 0.2

[priorities]
critical = 1.0
high     = 0.5
medium   = 0.2
low      = 0.05

[stale_after]                            # days open without due: before urgent
1 = 30
2 = 60
3 = 90

[signals]
ci       = "high"
deps     = "medium"
activity = "low"
hygiene  = "medium"

[activity]
ignore  = [".github/**", "*.lock", "TODO.md"]
horizon = { 1 = 30, 2 = 60, 3 = 120, 4 = 240, 5 = 365 }   # days

[deps]
days = 30   # a lock unchanged this long is stale; a measurement this old expires

[projects.cyllama]
tier    = 1
verify  = "make test"                     # default: detected; "none" disables
```

Shown as TOML for readability. The values are stored in `projects.db` and set with `pma config <key> <value>`, using dotted keys such as `tiers.2` or `activity.horizon.1`. `activity.ignore` takes a comma-separated list.

`TODO.md` is in `activity.ignore` so that editing the list is not maintenance. Adding an empty `TODO.md` to 19 repos in one run would otherwise have marked all of them active.

A glob without `/` matches a file name in any directory. `*` matches within one path segment, and `**` matches any number of segments.

Projects are the git repos directly under each root, named by directory. A project under a root with no tier is listed as untiered and ranked at `default_tier`, 5 unless set; `never` leaves it out of the matrix. A full `pma scan` marks projects it no longer finds as absent and says so, keeping the row, its tier and its tasks; commands that need a working tree refuse an absent project. `pma project forget` deletes an absent project's record when the repository is gone for good; it refuses one with an unsettled run, whose worktree may still exist. Leaving a root is usually a move, and a rescan cannot rebuild a tier or a task's `first_seen`. Tags group projects for selection: a project carries several, and `--tag` on a name-taking command adds every project carrying it. They are private to the database, since GitHub topics describe a repository for search rather than organise a portfolio. `PMA_HOME` overrides `~/.config/pma`.

## Agents

The worker layer. For the manager layer, see goal 5.

Each agent is a command template run in the worktree. Flags below were checked against each tool's `--help` on 2026-09-14.

| Agent | Headless invocation | Budget cap | Seeded |
|-|-|-|-|
| `claude` | `claude -p <prompt> --output-format json --permission-mode acceptEdits --model <m> --max-budget-usd <n>` | native | yes, schema 11 |
| `opencode` | `opencode run --dir <dir> --format json --auto --model <m> <prompt>` | timeout only | yes, schema 21 |
| `omp` | `omp -p --mode json --cwd <dir> --model <m> <prompt>` | timeout only | yes, schema 21 |
| `codex` | `codex exec -C <dir> -s workspace-write --json -o <file> <prompt>` | timeout only | no |
| `cursor-agent` | `cursor-agent -p --output-format json --workspace <dir> --force <prompt>` | timeout only | no |

Checked against each tool's `--help`: `claude`, `codex` and `cursor-agent` on 2026-09-14, `opencode` 1.18.27 and `omp` 18.1.18 on 2026-09-19. A seeded template is a starting point, not a fixed record: the migration writes it only when no row has that name, so an edited one survives an upgrade.

Unverified: which permissions each agent needs to run the project's tests unattended, and whether `opencode` and `omp` report a cost in their JSON. Both are seeded with `text-tail`, which takes the verdict from the exit status and leaves the cost unknown rather than guessing at a field name. Reading a cost from one is then a setting rather than a code change: `parse` accepts `json:<summary>:<cost>[:<error>]`, dotted paths into the last JSON value the run printed.

### Models and providers

`pma` runs agents; it is not an API client and holds no keys. `{model}` is passed to the worker verbatim, so a provider-qualified name reaches the agent's own provider configuration: `pma dispatch -a opencode -m openai/gpt-5.2`, or `-m openrouter/anthropic/claude-sonnet-4.5`. Which providers exist, and where their endpoints are, is the agent's own configuration.

### Presets

**A worker, a model and the configuration that goes with them, under one name.** A preset takes part in no matching, so it competes with no route; what it buys is a name for a combination worth returning to.

```sh
pma preset set claude        claude
pma preset set claude-haiku  claude haiku
pma preset set omp-luna      omp    gpt-5.6-luna
pma preset set omp-luna-high omp    gpt-5.6-luna --thinking high
pma preset                                  # every preset; * is the default
pma dispatch -p claude-haiku cynn:31        # one command with that preset
pma workflow run review alpha -p omp-luna
pma preset use omp-luna-high                # the default, as `pma config preset`
```

Effort is arguments rather than a field, because what expresses it differs per agent: `--thinking` for `omp`, `--variant` for `opencode`, and nothing at all on the `claude` command line. A worker's `args` template says where they go with `{extra}`, which stands for however many a preset adds, and sits before a positional prompt for a worker that takes its message last.

A preset naming a worker that does not exist is refused where it is set. A preset naming no model leaves the worker its own. The name and the arguments are recorded on each run, so a replay reads back what ran rather than what the preset says today.

`pma agent` lists the workers: a worker is how to run a program, and which model it runs at is a preset. `pma agent show <name>` prints one worker's whole record. `pma` cannot enumerate what models a provider offers -- that is the agent's own business, through its provider configuration -- so the preset list is the list of combinations you actually use.

Which worker runs, at which model, with which configuration, highest first: the `-a` and `-m` flags, then `-p`, then an applied route's `agent` and `model`, then `pma config preset`, then `pma config agent` and that worker's own `model`. A flag is the most specific statement; a route is policy about the work; a preset's own `args` follow the preset that named them, since a route names a worker and a model but never a flag. A model named nowhere is a model this dispatch does not state: the worker is run without a `--model` argument at all -- `Worker::build` drops an argument whose placeholder has no value, and the flag before it -- so the agent uses its own default and `runs.model` is null.

Two retirements got to that rule. The `model` setting sat beside the choice of worker, so naming another worker had to drop it; migration 22 moved it onto the worker record. A worker's own `model` then said the same thing a preset says, and less, so migration 24 turns each into a preset of that worker's name, makes it the default when that worker was the configured one, and drops the column. A retirement that leaves the old place writable is not one.

Provider keys are inherited from the session, on purpose. `agent::restrict` strips what lets a child push -- `GH_TOKEN`, `GITHUB_TOKEN`, `SSH_AUTH_SOCK`, the credential helpers and the push URL -- and nothing else, so `ANTHROPIC_API_KEY`, `OPENAI_API_KEY` and `OPENROUTER_API_KEY` pass through. A worker that needs something else, such as a base URL for an OpenAI-compatible endpoint or its own config path, carries it in the record:

```sh
pma agent set opencode env '{"OPENAI_BASE_URL": "http://localhost:11434/v1"}'
```

`restrict` is applied after that environment, so a record cannot put back a credential the pipeline took away. There is one test for exactly that.

`claude` reports `total_cost_usd`. Its budget cap is checked between turns, so a run can exceed it: a one-word reply under a $0.05 cap cost $0.09 on 2026-09-15. `batch_budget` therefore bounds how many runs start, not what they spend.

Only `codex` has a sandbox. `cursor-agent --force` and `opencode --auto` auto-approve every command; opencode's own help calls this "dangerous". A worktree limits where an agent starts, not what it can reach.

`claude` runs with `--permission-mode auto` (`acceptEdits` until schema 44) and one exact `Bash(...)` allow rule per subcommand of the verify command, so it can run the check `pma` runs afterwards. Claude Code checks each part of `a && b` against the rules separately ([permissions](https://code.claude.com/docs/en/permissions.md#compound-commands)), hence one rule per part. In `-p` mode other shell commands are denied, unless the user's own settings allow them. The permission mode is not an isolation boundary: the agent edits the files that verify executes, so allowing verify to the agent adds no reach that verify lacks. Isolation would need a container around both.

Because `pma` owns commits and pushes, the agent environment drops push credentials: `GH_TOKEN` and `GITHUB_TOKEN` unset, `GH_CONFIG_DIR` pointed at an empty directory, `SSH_AUTH_SOCK` unset, and `GIT_TERMINAL_PROMPT=0`. Through `GIT_CONFIG_*`, appended after any the user set, credential helpers are cleared, an empty-prefix `pushInsteadOf` rewrites every push URL to an unusable one, and `core.hooksPath` names a `pre-push` hook that refuses, for a remote with an explicit `pushurl`, which git exempts from `pushInsteadOf`. This makes an accidental push fail. `git push --no-verify` to such a remote, or a credential read from disk, still gets through. The verify command runs in the same environment.

`pma`'s own git calls in a worktree do carry credentials. Each first checks that the worktree's `.git` is still the file `git worktree add` wrote, and runs with `core.fsmonitor=false`. Publishing refuses a run whose repository gained or changed a hook, or a setting that runs a program or redirects a push, since dispatch, because neither is in the diff the reviewer read. The user's own hooks still run.

An agent and its verify run under a `sh` watchdog holding a pipe from `pma`. When `pma` exits for any reason, the pipe closes and the watchdog kills the process group, so no agent outlives the session lock it ran under. The group is also killed after a normal exit.

## Dispatch

`pma dispatch cynn:31` names a TODO.md line from the last scan, and `pma dispatch cynn:ci` names failing CI. `pma dispatch --auto -n N` takes the top N dispatchable tasks of tiered projects, as ordered in the matrix. A task with a run that is not final is skipped.

1. `git fetch`, then `git worktree add` from the remote default branch into `<state>/worktrees/<project>/<slug>`, on branch `pma/<slug>`. The user's working tree is never touched, so a dirty tree does not block dispatch. The slug is the task text's first words, up to 40 bytes, with `-2`, `-3` on collision with a worktree, a local branch, or a remote `pma/` branch left by a pull request. The item must be open in the remote `TODO.md`, checked before the worktree exists; otherwise publishing could not mark it done. A refusal names the cause: not in the remote file (commit and push it), or already done there (pull the clone). With `--auto`, a refused task gives its place to the next one in matrix order. A project-level failure, such as a failed fetch, skips that project's other tasks.

2. Run the agent template with a timeout and, where supported, a budget, allowed to run the verify command (see Agents).

3. The prompt carries the task, its description, and "do not commit". The project's own `CLAUDE.md` or `AGENTS.md` still applies.

4. If the branch has commits beyond its base, `pma` flags the run. The output was meant to be uncommitted.

5. `pma` runs the project's `verify` command itself. The agent's report is not trusted as proof. Without `projects.<name>.verify`, the first match wins: a Makefile `test:` target, `Cargo.toml`, `go.mod`, a `package.json` with a `test` script, `pyproject.toml` (`uv run pytest` with `uv.lock`, `poetry run pytest` with `poetry.lock`, else `uv run --isolated --all-extras --all-groups --with pytest pytest`, or `python3 -m pytest` without uv). A failed verify still leaves the run ready; the reviewer decides.

6. Record: agent, diffstat, verify result, agent summary, cost where reported, duration.

Limits: `max_parallel` agents, and `batch_budget`. A run starts only while the batch's spent cost plus `agent_budget` for each running and starting run stays within `batch_budget`. A run that does not start is marked failed, with its worktree kept for rework or rejection.

`pma dispatch` blocks until every run finishes. A run left queued or running by an interrupted session is marked failed at the next dispatch or review, but only by a command that holds the session lock or finds it free. A run of a live session is left alone.

## Review

States: `queued -> running -> ready | failed`, then `approved`, or `rejected`. `pma stage` takes `ready | approved -> staged`, `pma commit` `staged -> committed`, `pma push` `committed -> pushed`; each runs the earlier steps first, and from `ready` only `stage` does. `pma pr` takes `approved -> pr-open`, then `merged` when the pull request is merged, or `closed` when it is closed unmerged. Final states: `rejected`, `pushed`, `merged`, `closed`; `staged` and `committed` hold their task until pushed or rejected. Rework returns a ready, failed or approved run to `running`.

`pr-open` is not final, so the task is not dispatched again while its pull request is open. The item is still open on the default branch until the merge, which alone would admit it. `pma review` and `pma dispatch` read each open pull request's state with `gh pr view`. A run whose state cannot be read stays `pr-open`. An open pull request with a review decision, comments or reviews shows them in `pma review`.

`pma review` lists runs not in a final state. `pma review <id>` shows task text, quadrant, verify result, cost, agent summary, and `git diff` against the base, untracked files included. Actions:

- `--approve`, from ready

- `--reject`, removing the worktree and branch; not from `pr-open`, where the pull request is closed on GitHub instead

- `--rework <feedback>`, running the agent again in the same worktree, with the feedback after the original prompt

## Publish

**Superseded by implementation plan 4.7 and 4.8.** Publishing runs no verification after approval, so an edited worktree, or a clean but semantically incompatible rebase, can publish content no verify run ever saw. Approval will carry evidence (verified tree, base SHA, verify command, scope revision, approver) that the integrated tree is rechecked against after the rebase. A `pma pr` run will also gain a merge lifecycle gated on positive green CI for the current head, rather than only observing whether a person merged it.

`pma stage`, `pma commit` and `pma push` work in the user's clone; `docs/dev/stage-commit-push.md` has the rules. The item is ticked in the staged change. No check runs at publishing: the clone must be at the run's base, and git refuses a push that does not fast-forward.

`pma pr <id>...` publishes approved runs from their worktrees. Per run:

1. Commit the approved tree on the base, with the task text as the subject. Add `Closes #N` when `gh:N` is set. Author is the user. With `attribution = "co-author"`, a trailer names the agent.

2. Mark the item `[x]` in place and amend the commit. A fix-CI run has no item and skips this step.

3. Push `pma/<slug>` and `gh pr create`. `gh` is required up front. The run becomes `pr-open`.

4. Remove the worktree and branch.

A failure in one project stops that project and does not stop the batch. Each run stays in the last state it reached, so the command can be run again. With `pr`, an open pull request for the branch is reused instead of creating another, and a failure to remove the worktree afterwards is a warning.

## Sync (hybrid)

- `TODO.md` to Issues: `Critical` items without `gh:N` get an issue labelled `pma:critical`. `pma` writes `gh:N` back into the line.

- Issues to `TODO.md`: an issue closed on GitHub marks its line `[x]`.

- Conflicts: `TODO.md` wins on text and priority. GitHub wins on closed state. A linked open item whose issue title differs retitles the issue. A linked item moved out of `Critical` loses the label; one moved in gains it.

- Issues opened by other people are listed as untriaged, not imported.

- A `gh:N` that names no issue is a warning. A finished item whose issue is still open is left alone; `Closes #N` in the published commit closes it.

Sync keys on the `Critical` heading, not on Q1. A quadrant shifts as due dates approach, which would open and close issues without any edit.

`pma sync` lists the plan; `pma sync --apply` carries it out. Every project whose last scan recorded a GitHub `owner/name` is synced, tiered or not: `Critical` is a property of the file, tiers only rank. A `TODO.md` with lint errors is skipped, since duplicate text or `gh:N` breaks item identity.

Each `gh:N` is written to the file right after its issue is created. A sync that stops between the two leaves an open, labelled issue with the item's title and no link. The next sync links that issue instead of opening another.

Write-backs are uncommitted edits to `TODO.md` in the user's clone, not a published batch: `pma pr` commits worktrees, and the clone is the file the matrix reads. `scripts/commit_todo.py` commits them.

Adding `gh:N` changes an item's key from its text to the issue number. Dispatch, publishing, and the one-run-per-task check therefore match a task by key or by text.

## Implementation

- CLI: `clap`. Config: `toml_edit`, which keeps comments on rewrite; JSON: `serde_json`. Store: `rusqlite` (bundled).

- Git: run the `git` binary, not `git2` or `gix`, so the user's config, hooks and credentials apply.

- GitHub: run `gh`, not `octocrab`, so its existing authentication is reused.

- Processes: `std::process` and threads. The parallelism is child processes, so an async runtime is not needed.

- TUI: `ratatui` with only its crossterm backend, 69 crates rather than the default features' 152. `pma tui` shows the matrix as a 2x2 layout, Q1 top left, and the selected task with its `pma dispatch` target. It reads the last scan and changes nothing. Focus is a thick border and selection a `>` marker in reverse video, so neither depends on colour.

## Stages

Each stage is used before the next one is built.

1. Format spec, `pma lint`, and migration of the 64 files.

2. `pma scan`, `pma matrix`, `pma status --explain`, with tiers and weights.

3. `pma dispatch`, `pma review`, `pma pr` and `pma push`, with `claude` first, then the other three agent templates. Built: `claude`, and leftover worktrees in the hygiene signal. Not built: the other three agents, and offering Q4 items for removal.

4. `pma sync` with Issues. Built.

5. Notes commands, deps signal, TUI. Built. The deps signal covers cargo, uv, go, npm and pnpm.

## Open questions

Open questions, what to cut, and the sequencing model for urgency: `design-review.md`. Sequenced work, with the phase that supersedes each decision above: `implementation-plan.md`. Review of that plan against this code: `plan-review.md`. Stage sequences over one project: `workflows.md`.
