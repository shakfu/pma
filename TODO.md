# TODO

## Critical

## High

- [ ] Add vim-like-commands: as in vim and neovim pressing `:` take the user to the command area with tab completion. 

- [ ] Add `view-presets`: for each `tab` like `projects`, I would like to to have multiple `view-presets`  here the user can select a preffered `view-preset`

- [ ] Add `pma integrate <name>`: pma should integration adapters to integrate with [herdr](https://herdr.dev/tui/docs/cli-reference/) and also see <https://herdr.dev/tui/docs/socket-api/>; and also with [minos](https://github.com/shakfu/minos). Such integrations are mutually exclusive.

- [ ] Finish the pilot cohort and apply its gate #manual 1 of 20 items shipped since 2026-09-24 (`docs/dev/pilot.md`). The `report` count was fixed 2026-11-15: hand-committed runs closed as infrastructure now settle as accepted. (REVIEW.md U1)

- [ ] Decide whether pma is the dashboard or the dispatch loop #manual The evidence supports `scan`/`status`/`history`; most of the code serves dispatch and workflows. pma is for other developers, one per install, so the adoption items below are in scope; multi-user use comes later. (REVIEW.md, Questions)

- [ ] npm or pnpm dependency signals, and a better Python verify fallback deps covers `cargo`, `uv` and `go` (`crates/pma-core/src/deps.rs:24-26`). Without `uv.lock`, verify detection picks `python3 -m pytest` (`crates/pma-core/src/agent.rs:263-268`), likely without the project's dependencies (unverified). The README's Requirements now state what is supported. (REVIEW.md U7)

- [ ] Install pma with schema 49 and the agent entries #manual Install this `pma`, then check that the upgrade wrote `agents.claude.interactive_args` to `~/.config/pma/settings.toml` and nothing else. `make install` gilda, minima, hax, myra and hilda: the installed minima is 0.4.0, and none of the installed five takes a positional prompt. Then append `docs/dev/agent-entries.md`. Each agent item below needs this first.

- [ ] Test each agent as a pma worker #manual For every agent below, on a scratch project, check four things. A headless `pma dispatch` gives a run with a non-empty summary, a cost where the entry says `reports_cost`, and a failed verdict when the model name is wrong. `--interactive` (`I`) opens a pane where the task is already the first turn, and the run ends when the agent exits. `T` on a finished run opens that agent with the take-over prompt. herdr raises "an agent needs you" when the agent waits for input; unknown for every agent but claude. Record the results in `docs/dev/agent-entries.md` and correct the entries.

- [ ] Test claude after the schema 49 upgrade #manual `--interactive` and `T` built their command from the headless one; both now read `interactive_args`. `T` now passes the run's model, which it did not.

- [ ] Test codex as a pma worker #manual Unverified: that `codex` and `codex exec` take `--` before the prompt; what `--approve-for-me` asks of a person in a pane; whether `exec`'s stdout gives a readable `text-tail` summary. Cost is unknown: `exec --json` exists, but its result shape has not been read.

- [ ] Test pi as a pma worker #manual Each positional word is a separate message and `@word` reads a file, so the entry passes `--` and the task as one word; check a task that starts with `@` or `-`. pi has no permission mode, so the worktree is its only bound. Cost is unknown.

- [ ] Test opencode interactively #manual `interactive_args` comes from `opencode --help`: `{dir} --auto --prompt`. The TUI takes no `--model`, so an interactive run ignores the preset's model.

- [ ] Decide omp's entry #manual omp is not installed. Install it and write `interactive_args`, or remove the worker.

- [ ] Test gilda as a pma worker #manual Parser `json:text:usage.cost:error`. A `truncated` outcome exits 0 with a null error, so pma counts it as a success. Headless `--permissions auto` asks before touching secrets or writing outside the root; check that with no terminal it denies rather than hangs.

- [ ] Test minima as a pma worker #manual Parser `json:text:cost:error`; a failed run's message is only in `.error`, which pma now shows as the summary. The entry leaves `--sandbox` off. With it on, `git` inside a linked worktree is probably denied, since the worktree's `.git` points outside the root (read from the code, untested).

- [ ] Test hax as a pma worker #manual Parser `json:text:cost:error`. `.cost` is omitted when spend is 0, which pma records as unknown. hax has no permission mode. A first word that names a hax preset is taken as `--preset`; pma's args start with `--model=`, so check a run with no model chosen and a one-word task.

- [ ] Test myra as a pma worker #manual Parser `json:text:cost:error`, with `-C {dir}` and `--json`. `truncated` covers a length cut and the 100-call cap, and exits 0. Cost is null on a local server. The Python port was tested only under Python 3.15.

- [ ] Test hilda as a pma worker #manual Parser `json:result:usage.cost:error`; cost is in OpenRouter credits. The entry runs `-M yolo`, the only mode that works unattended, so bash runs with the user's permissions. hilda has no `-C`; pma sets the directory. Exit 2 (`--max-turns`) and 3 (`--max-cost`) are failures to pma.

## Medium

- [ ] Confirm the defaults for a model that drives pma #manual Built 2026-12-16 as defaults, for you to confirm or change: the client is an agent session with a shell, running the CLI (`skills/pma/`); it runs as you, not under `agent::restrict`, which would strip the `gh` token `scan` and `pr` need; `skills/pma/permissions.json` allows reads, `scan`, `dispatch` and `run`, and asks before `-y`, `--push`, approve, reject, stage, commit, push, pr, merge, close, sync, `job approve` and every settings change.

- [x] `--json` on the query commands Built 2026-12-16: `pma_core::json`, shared with the web; no `Serialize` derives.

- [ ] Trial the pma skill for a week #manual Link `skills/pma` and merge `permissions.json` (README "Driving pma from an agent"). Record which commands the agent misreads or misuses, and which ask prompts you always accept; that list picks the MCP tools and trims the rules.

- [x] A job-status call for a driving model Built 2026-12-16: `pma job log <id> --json`, and `pma watch --json`, which returns once nothing runs.

- [x] Keep injected text away from the write gates Built 2026-12-16: `pma mcp` checks an allowlist of five acts on the act itself (`docs/dev/mcp.md`), and `pma ask` and `pma chat` give claude no other tools. A Bash-driven session still relies on `skills/pma/permissions.json`, which matches command text only.

- [x] Choose the driving session's environment As you, for an agent session you start (2026-12-16 defaults, above). Revisit for `pma ask`, which pma would start.

- [ ] Store the cost of `pma ask` `pma ask` prints `total_cost_usd` and caps it with `--budget`; nothing stores it, so `pma report` does not count it. `pma chat` and a session you start yourself report no cost to pma.

- [x] `pma ask "<request>"` and `pma chat` Built 2026-12-16: claude with `pma mcp` as its only tools; `:ask` in the TUI and web queues `pma ask`. Claude only. Voice input stays open.

- [x] `pma mcp`: a stdio MCP server Built 2026-12-16: `read`, `act` and `job`; design `docs/dev/mcp.md`. Open there: MCP elicitation for gated acts.

- [ ] One entry point for git in pma-core Five review findings (H2, H3, H8, M1, M2) were call sites that skipped the opt-in guard in `crates/pma-core/src/dispatch/git.rs`. A `SafeGit` type carrying the run's snapshot, with a test that fails on a raw `Command::new("git")` outside it, makes the guard the only path. (review 2026-12-13)

- [ ] Check in a browser that a tagged `z` run shows its plan #manual In `pma web`, scope to a tag, open no project, press `z`, choose a run with push: a dialog with the `-d` plan must come before anything is queued. Covered by a TUI test only. (review 2026-12-13 H6)

- [ ] Snapshot git's transport settings for the hook guard `runs_or_redirects` (`crates/pma-core/src/dispatch/git.rs:237`) omits `http.proxy`, `http.sslVerify`, `http.<url>.*` and `remote.*.proxy`, so an agent's local proxy setting routes pma's next fetch or push, credentials included. Global and XDG git config are not snapshotted either. (review 2026-12-13 M1)

- [ ] `settle_interactive` lifts a git-settings hold Its `by_tree` loop (`crates/pma-core/src/publish.rs:1061`) clears `run.error` without `clone_held`, removing the `GIT_CHANGED` hold while the changed config is still in the clone. Skip runs whose error holds `GIT_CHANGED`. (review 2026-12-13 M2)

- [ ] fix-CI exposure check misses `contents:  write` with extra whitespace `exposure` (`crates/pma-core/src/ci_loop.rs:368`) matches the literal `": write"`; two spaces or a tab pass. Normalise whitespace after `:`. (review 2026-12-13 M3)

- [ ] fix-CI exposure check fails open when `on:` does not parse An anchor, an alias or an indented `on:` yields no events (`crates/pma-core/src/ci_loop.rs:124-160`), so exposure is never examined. Treat no parsed events in a changed workflow as reached. (review 2026-12-13 M4)

- [ ] fix-CI loop gate reads workflows from the clone's working tree `refused` (`crates/pma-core/src/ci_loop.rs:32`) scans the checkout, which may be stale or on another branch, not what the pull request runs. Read them with `git show <base>:.github/workflows/...`. (review 2026-12-13 M5)

- [ ] Strip more token variables from the agent's environment `restrict` (`crates/pma-core/src/agent.rs:25-32`) misses `HOMEBREW_GITHUB_API_TOKEN`, `GITHUB_PAT`, `GITLAB_TOKEN`, `GL_TOKEN` and `CI_JOB_TOKEN`; the GitHub API writes contents without `git push`. Strip `*_TOKEN` and `*_PAT` by pattern, with an allowlist for model-provider keys. (review 2026-12-13 M6)

- [ ] Multiplexer sockets fall back to their defaults `restrict` unsets tmux, zellij, screen, WezTerm and `hc` variables (`crates/pma-core/src/agent.rs:33-57`), and each tool then finds its default socket. README.md:60 says the sockets are removed. Point each at a nonexistent path where the tool allows it, or narrow the README claim. Inferred from each tool's lookup, not run. (review 2026-12-13 M7)

- [ ] `settings.toml` writes drop its mode and replace a symlink `write` (`crates/pma-core/src/settings.rs:342-346`) renames a default-mode temp file over the path: a `chmod 600` is undone and a dotfiles symlink becomes a plain file. Agent `env` may hold API keys. Do what `todo::save` does: resolve the symlink, copy the mode, fsync. (review 2026-12-13 M8)

- [ ] herdr take-over types worker `env` values into the person's shell `take_over` (`crates/pma-core/src/herdr.rs:184-201`) types `KEY='value' prog ...`, so keys land in shell history and a tab in the prompt triggers completion. Write a 0700 script and type `sh '<path>'`, as `run_in` does. (review 2026-12-13 M9)

- [ ] `Store::open` sets `journal_mode` before `busy_timeout` An open that meets another process's commit fails at once (`crates/pma-core/src/store/mod.rs:106-111`); the TUI refresh thread then stops for the session without a word. Set `busy_timeout` first. (review 2026-12-13 M10)

- [ ] Concurrent opens after an upgrade can each run a migration `user_version` is read outside a DEFERRED transaction (`crates/pma-core/src/store/migrations.rs:779,839`); losers fail on "duplicate column". `BEGIN IMMEDIATE` and re-read the version inside. (review 2026-12-13 M11)

- [ ] A failed `migrate_settings` is never retried `user_version` commits before it runs (`crates/pma-core/src/store/migrations.rs:868,885`), so its `settings.toml` conversions are skipped for good. Keep a separate settings-migration version, advanced on success. (review 2026-12-13 M12)

- [ ] `sync` can leave orphan issues `gh issue create` runs before the line is re-validated (`crates/pma-core/src/sync.rs:308-327`), and sync takes no lock (`crates/pma/src/main.rs:5133`). An edit during the prompt or two syncs at once open issues nothing links, and `Untriaged` skips one's own. Re-validate before create; take `sync.lock`. (review 2026-12-13 M13)

- [ ] `sync` acts on repositories the user cannot write It uses any `owner/name` from origin (`crates/pma/src/main.rs:5164`), so a third-party clone gets labels and issues. `scripts/add_todo.py` refuses forks; sync does not. Require `viewerPermission` WRITE or ADMIN. (review 2026-12-13 M14)

- [ ] A mark rebinds to another task after a rescan Marks and picks are `project:line` (`crates/pma-tui/src/tui.rs:2675`, `crates/pma-core/src/screen.rs:490`); the confirmation shows only `proj:12`. Carry the item key or text in `Pick::Task` and show the text in the question. (review 2026-12-13 M16)

- [ ] The selection is kept by row index across refreshes `refilter` (`crates/pma-tui/src/tui.rs:409-418`) keeps the index; `I`, `s`, `v` and `T` act unconfirmed on whatever row moved under the cursor. Re-select by pick identity first. (review 2026-12-13 M17)

- [ ] TUI `f` prunes without the CLI's uncommitted-text check `f` (`crates/pma-core/src/keys.rs:653`, `crates/pma-core/src/api.rs:2195`) saves without confirmation or `committed()`. Move that check into `api` and confirm when it trips. (review 2026-12-13 M18)

- [ ] `z` and `S` off the project tab use the last project opened `in_view` (`crates/pma-core/src/screen.rs:2494`) falls back to it when the row names none; `Back` (`crates/pma-tui/src/tui.rs:1067`) does not clear it. Pass the project only on `Tab::Project`. (review 2026-12-13 M19)

- [ ] Retest live updates in the web after the blank-page fix #manual The event stream existed but was never opened (see High). Many of the out-of-sync views reported on 2026-10-27 likely came from that. Retest before building more.

- [ ] Show a hint of a workflow's state machine when it is selected in `z` The server would send a short form of the graph with each choice.

- [ ] Project settings as one field per setting, not one typed line Fields need a new `Ask` kind in `keys`, built in both front ends. Cheaper: one row per setting in the project view, each edited alone, as the settings tab does.

- [ ] Make the worktree option easier to find It exists: "edit in a worktree" in `z`, `--worktree`, and `pma config workspace worktree`. Colleagues asked to revisit the clone default; `docs/dev/clone-runs.md` holds why it was chosen. Ask which of its reasons fails for them before changing the default.

- [ ] Undo the last rework: return to the previous attempt rather than rejecting the run Reject reverts every attempt. Attempts are append-only rows, but a clone run reverts one patch, so this needs each attempt's patch kept. Open: is the need "discard the latest rework, keep the earlier one approvable"?

- [ ] Scheduled runs within a budget, finding issues and adding them to TODO.md with duplicates merged Proposal and open decisions: `docs/dev/scheduling-work.md`. Step 1, `instance_budget`, built 2026-10-27. Next: a week of `pma run review` by hand on 3 projects (cost per project, share of findings kept), then step 2, confirm by severity. Tapping into an agent's session is the session-id item below.

- [x] Click through the web page after the drawer removal #manual Done 2026-10-27 in headless Chromium (Playwright's cache), against a scratch store with two runs: tabs, the address, the chooser, prompts, a run's detail, the commit prompt and its notice's Open button, reject, the activity filter, More, and 1100 and 720 px. No console errors.

- [ ] Show open pull requests and issues opened by others as signal tasks `scan` reads only CI from GitHub (`crates/pma-core/src/scan.rs:680`), and `sync` lists issues by others as untriaged but ranks none. A project with unanswered contributor pull requests shows as `clear`. Read them with `gh pr list` and `gh issue list` during `scan`, rank them by age, and do not make them dispatchable by default. (REVIEW.md U6)

- [ ] A task source that is never pushed, for public repositories Dispatch needs the item in `TODO.md` on origin (`crates/pma-core/src/dispatch.rs:601`), so every task an agent takes on an OSS repository is published first. Options: a gitignored `.pma/TODO.md`, or items held in the database. This conflicts with "TODO.md is the only task file" (`docs/dev/design.md`); decide that first, or document the exposure. (REVIEW.md U5)

- [ ] A per-project setting that refuses host mode For private code, `projects.<name>.worker_mode = "container"` would stop a dispatch from running unconfined by accident. Host mode leaves `~/.ssh`, reads and the network open. (REVIEW.md U10)

- [ ] Propose `#agent` tags across the portfolio 15 of 1,201 open items carry `#agent`, so `dispatch --auto` has little to take. A read-only workflow, as `todo-audit` is, could propose tags; or a per-project default could mark items that have a description. (REVIEW.md U4)

- [ ] Per-project session locks One agent command and one job run at a time across all projects (`docs/dev/async_dispatch.md`, open question 1), so a detached job on one project blocks a dispatch on another. Needs a shared `batch_budget` ledger. (REVIEW.md U8)

- [ ] `pma merge` takes several ids, and `--delete-branch` Left from the item that made merge refuse failing or unfinished checks and a moved head (built 2026-11-15).

- [ ] The process-group kill does not reach a child that calls `setsid` (`src/agent.rs:105-106`, `119`). `docs/dev/design.md:377` says no agent outlives the session. A survivor's writes to the worktree no longer reach an approval or a publish: an approval must match the tree last shown, and publishing starts from the approved tree. It still runs, reads what the user can, and writes outside the worktree. A cgroup or PID namespace would bound it; `sanduk` does. (REVIEW.md M10)

- [ ] Record each run's agent session id, so `resumes` does something `Worker::resumes` is stored, settable and listed by `pma agent`, but no dispatch path reads it (`crates/pma-core/src/worker.rs:210`). `opencode()` sets it `true`, so the listing claims a feature pma lacks. A `{session}` placeholder in worker args (`claude --session-id <uuid>`, as wallfacer does) plus a session column on the run would let a rework continue the earlier session instead of re-prompting, and let `pma review N --open` hand the terminal to `claude --resume <id>` in the worktree. Takeover must run under the `agent::restrict` environment, or it gains push credentials. Open: does a `-p` session resume interactively; does a `sanduk` transcript survive its container; what is opencode's flag. If neither use is wanted, delete the field.

- [ ] Calibrate bundles after 10 bundled runs #manual A bundle runs under one task's `agent_budget` ($1.00) and `timeout` (30 min), holds at most 8 items (`dispatch::BUNDLE_MAX`), and a failure uses an attempt of the bundle, not of each item. All four are defaults no run has tested (`docs/dev/bundled-dispatch.md`, "Defaulted, open"). For each bundled run record cost, time, items, items dropped at approval, and whether one item's failure failed the run. Then decide whether budget and timeout scale with item count. If most bundles end with items dropped, reconsider one commit per item, which the one-diff limit rules out today.

## Low

- [ ] Clone reject reverts before its state compare-and-swap A stage from another front end in between leaves the index holding a change the tree lacks (`crates/pma-core/src/dispatch/review.rs`). Inferred. (review 2026-12-13 L1)

- [ ] A clone run on a detached `HEAD` pushes to `refs/heads/HEAD` `default_branch` is `rev-parse --abbrev-ref HEAD` (`crates/pma-core/src/dispatch/prepare.rs:50`). Refuse the dispatch. (review 2026-12-13 L2)

- [ ] Closing marked runs ignores state changes since marking `CloseRuns` passes `seen: None` (`crates/pma-core/src/api.rs:1818`). (review 2026-12-13 L3)

- [ ] `run_in` leaks the pane on a late failure A failed `guard` or `type_line` returns without `stop` or `close` (`crates/pma-core/src/herdr.rs:594`). (review 2026-12-13 L4)

- [ ] Timeout cleanup misses `setsid` descendants Only the process group is killed (`crates/pma-core/src/agent.rs:142`). Inferred. (review 2026-12-13 L5)

- [ ] `pma job stop` may signal a reused pid After a reboot the stored pid is not checked to be pma (`crates/pma-core/src/jobs.rs:378`). (review 2026-12-13 L6)

- [ ] Name `/proc/<pid>/environ` in README's credential caveats On Linux an agent can read pma's own environment (`crates/pma-core/src/agent.rs:15`). Inferred. (review 2026-12-13 L7)

- [ ] Herdr.app and Rex headless runs start under `$SHELL -lic` An rc that `exec`s tmux or reads stdin hangs the run (`crates/pma-core/src/herdr_app.rs:141`). Inferred. (review 2026-12-13 L8)

- [ ] A Rex window title starting with `-` is read as an option `crates/pma-core/src/rex.rs:153`. Inferred. (review 2026-12-13 L9)

- [ ] `todo::insert` writes `\n` into CRLF files `crates/pma-core/src/todo.rs:893`. Copy the neighbouring line's ending. (review 2026-12-13 L10)

- [ ] Scan's stamp ignores a `.git` file Linked worktrees and submodules never trigger a refresh (`crates/pma-core/src/scan.rs:125`). Resolve the git dir first. (review 2026-12-13 L11)

- [ ] `scripts/*.py` run a bare `git push` Under `push.default=matching` other branches are published too. Push `HEAD:<branch>`. (review 2026-12-13 L12)

- [ ] `pma web` has no whole-request deadline or connection cap A local client can hold threads; the header scan is quadratic (`crates/pma-web/src/http.rs`). (review 2026-12-13 L13)

- [ ] The web page drops its token when `/session` fails `crates/pma-web/assets/app.js:1422` strips the hash without checking the response. (review 2026-12-13 L14)

- [ ] Wrong comment on ratatui's panic hook `crates/pma-tui/src/tui.rs:2843`: 0.30.2's `try_init` installs one; hooks stack after each pager return. (review 2026-12-13 L15)

- [ ] The web launch token is reusable and in browser argv `crates/pma-web/src/lib.rs:96,174,821`. Low for a single-user tool; README's "one-time" is inaccurate. Invalidate it on first `/session`. (review 2026-12-13 L16)

- [ ] The web session cookie is the token Cookies are not port-isolated (RFC 6265 section 8.5), so any 127.0.0.1 server receives it (`crates/pma-web/src/lib.rs:182`). Low for a single-user tool. (review 2026-12-13 L17)

- [ ] Agent logs are re-read whole on every 2 s refresh `watch::agents` reads and parses each running agent's `stream-json` log in the TUI, the web server and its event thread (`crates/pma-core/src/watch.rs`). Read the tail for the last tool and text, and cache the tool count by file offset. (REVIEW.md U7, 2026-11-01)

- [ ] A run detail in the `margo` clone takes 0.65 s where one elsewhere takes 0.10 s `pma review 9` against `pma review 10`, release build, 2026-11-01. `Query::Run` runs `dispatch::tree` twice and `dispatch::diff` on the clone; the TUI's one thread waits on it when the detail opens. Measure which call, then cache the tree by the clone's index mtime or compute it once.

- [ ] Mark commands without a recorded pilot as experimental in `--help` and the README 34 top-level commands; routes and campaigns have no recorded runs. (REVIEW.md U11)

- [ ] Date or range the README's scan time It says 95 repositories in about 15 s; 80 took 24.6 s on 2026-10-25. (REVIEW.md U12)

- [ ] Record a hand estimate of each task's time, so a time-saved figure exists `--minutes` records review time only. (REVIEW.md, Questions)

- [ ] Citations of the earlier REVIEW.md (`M10`, `L5`, `D4`, ...) in TODO.md and `docs/dev/workflows.md` point at a file that now holds another review Rewrite them, or keep earlier reviews under `docs/dev/`.

- [ ] Dispatched runs likely leave untracked transcripts in `~/.claude/projects/<encoded-worktree>/` Each worktree is a new cwd, so each run probably adds a session pma neither records nor removes, and it shows in `claude --resume`. Unverified: check after a real run. Then choose: keep them as an audit trail of what the agent did, which the diff does not show, or remove them with the worktree. wallfacer's `CompanionFiler` handles the same cleanup problem.

- [ ] Accept an item id, or a unique prefix of one, as a dispatch target: `myproject:^k3f` Targets are `project:line` (`crates/pma/src/main.rs:230`), and a line number goes stale when TODO.md is edited after the scan; an id does not. An ambiguous prefix lists the candidates rather than guessing, as wallfacer resolves its refs.

- [ ] `retry` on `edit`, then lap edges, then recursion (`docs/dev/workflows.md` section 19, parts 6c-6e). Gated: 6c needs 10 runs published through batch approval.

- [ ] **Identity by slug rather than by directory name**: `discover` skips a repository whose basename another root already supplied, so two roots cannot both hold a `py`. Worth doing when a second root exists, not before.

- [ ] `user_version` is read before the migration transaction opens (`migrate` in `crates/pma-core/src/store/migrations.rs`). Two processes starting after an upgrade both replay the steps; the second fails with "already exists". (REVIEW.md L5)

- [ ] `project import --apply` and `project tier` apply many rows without a transaction (`src/main.rs:1196-1227`). (REVIEW.md L8)

- [ ] `pma pr` pushes `run.branch`; if the agent switched branches, the commit is elsewhere (`src/publish.rs:195`). (REVIEW.md L11)

- [ ] `prune` and `lint --ids` do not re-read TODO.md before saving, so an edit made between the read and the save is lost (`crates/pma/src/main.rs`). The shared temp name is fixed. (REVIEW.md L13)

- [ ] Errors in `lint`, `prune`, `sync` and publish go to stdout (`crates/pma/src/main.rs`). The `prune --apply` exit code is a pilot cohort item in Medium. (REVIEW.md L14)

- [ ] Open: does `cargo update --dry-run` ever print lines `parse_cargo` (`crates/pma-core/src/deps.rs`) misses? The counting bug beside it is a pilot cohort item in Medium. (REVIEW.md L15)

- [ ] Smaller review items, unverified: run scope stored comma-joined (`insert_run`, `write_run` in `crates/pma-core/src/store/runs.rs`); the CI prompt has no byte cap and can exceed the argument limit (`src/dispatch.rs:726`); cost over budget is judged on cumulative cost across reworks (`src/accept.rs:91`); table widths count characters, not display columns. (REVIEW.md)

- [ ] Windows support pma-core assumes Unix, so a Windows build stops at a `compile_error!`; `release.yml` builds Linux and macOS only. Sites: the `sh` watchdog and `kill -KILL -<pgid>` (`crates/pma-core/src/agent.rs:121`, `:134`; `scan.rs:357`; `jobs.rs:186`), `process_group(0)` (`agent.rs:147`, `scan.rs:314`, `jobs.rs:63`), `Command::new("sh")` in `agent.rs`, `jobs.rs:152`, `scan.rs:1081` and `dispatch.rs:1401`, and mode bits in `agent.rs:70` and the hook snapshot (`dispatch.rs:375`). Needs a job object to kill a process tree (`windows-sys`), `CREATE_NEW_PROCESS_GROUP` for the runner, a Windows rule for which hooks git runs, and a Windows CI job. sanduk-sandbox has no Windows backend, so confined verify fails closed there. Open: is WSL, which runs the Linux binary unchanged, enough? Until then, a `compile_error!` in `pma-core/src/lib.rs` names the limit; remove it with the port.

- [ ] `pma task <project:line>` does not list a bundle among the runs holding the item. The busy check sees it through `run_items` (`api::has_run`); the task detail's `held_by` (`api::task_view`) matches `runs.task_key` alone, which a bundle sets to `bundle`. #agent

- [ ] Approving a bundle from its run detail in the TUI returns to the list, not the detail. The checklist replaces `Mode::Detail` (`App::checking`), so Enter or Esc leaves both.

- [ ] `make web-check` on Linux: the default `CHROME` in `scripts/web-check.sh` is a macOS path, and headless Chromium aborts with "No usable sandbox" where unprivileged user namespaces are blocked (Ubuntu's AppArmor rule). It ran on 2026-10-28 through a wrapper adding `--no-sandbox`. Options: a `CHROME_FLAGS` variable, or detect the Linux path in Playwright's cache.
