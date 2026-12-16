# Raven-inspired changes

Proposed 2026-12-16. Proposal 2 is built without its `checks` field (schema 58); the rest is not.

[Raven](https://github.com/EverMind-AI/Raven) (read at `0da2720`, 2026-12-15) is a host agent. It runs the model loop itself and delegates to Claude Code, Codex and other agents over ACP (the Agent Client Protocol). pma instead supervises agents it cannot see inside. Most of Raven's runtime does not transfer. Its records of how delegated runs end, its on-call plugin, and its evaluation method do.

Each proposal below names a failure pattern, the Raven source, the change, and why that shape over the obvious alternative. Links are to Raven at `main`; `R:` abbreviates `https://github.com/EverMind-AI/Raven/blob/main/`.

## Evidence

From this machine's store (`~/.config/pma/projects.db`, schema 43, last written 2026-10-30): 33 runs, 31 by `claude`, 31 attempts, 6 rejected. The store on the macOS machine is larger and was not read.

- 5 of the 6 rejected runs end their summary with an unresolved limit: "not run, because Pd and pdlibbuilder are not set up here" (#8), "I didn't look at whether the Max templates have the same bug" (#9), "**Open question:** do you want `int`/`sample` constructor args back?" (#11). pma read each as `ok`.
- Summaries report their own checks: "`make check` passes (205 unit tests, 41 CLI tests ...)" (#2), "`make test` passes: 54 tests, 8 of them new" (#12). pma's verify records only an exit code.
- Run #1's summary says "`make check` fails, but only because of this session's environment".

These are prose. No field holds them, so no rule can act on them.

## Summary

| # | Proposal | Pattern it solves | Raven source | Depends on | When |
|-|-|-|-|-|-|
| 1 | Run ending record | every failed attempt is `failed` plus free text | Run Ending | - | before the cohort resumes |
| 2 | Agent report, checked against facts | "done" in prose while work or a question remains | handoff, state claims, node verdict | - | before the cohort resumes |
| 3 | Requested against effective | pma asked for one model or mode and got another | `effective.py`, adapter pin watch | - | before the cohort resumes |
| 4 | Answer a question; continue the session | a question costs a rejection or a fresh agent | Turn Continuation, Task Board `needs_you` | 2 | after the cohort |
| 5 | Infrastructure re-dispatch | a transient fault consumes an attempt | SOP Gate0 ladder | 1 | after the cohort |
| 6 | Verify readings | a passing exit code hides deleted tests or unverified paths | `readings.py`, SOP Gate-b | - | after the cohort |
| 7 | Review attention budget | async dispatch fills the review queue faster than it drains | `interruption.py` | - | with async-by-default |
| 8 | Cause tags and honest denominators | `pma report` rates cannot say why runs fail | evolver SOP, failure map | 1 | after the cohort |
| 9 | Scope at edit time | an out-of-scope edit is found only at review | `watched.py` | - | only if the cohort shows scope flags |

Items 1 to 3 change what each cohort run records. Build them first, so the remaining 19 cohort runs produce the evidence that items 4 to 9 are gated on.

## 1. Run ending record

**Pattern.** An attempt ends in one of many ways. pma keeps `ok`, a summary and an `error` string (`agent::Report`, `Attempt::error`). These all read `failed`: the binary is missing, the agent hit `--max-budget-usd`, the API was overloaded, pma killed it at the timeout, pma exited mid-run (`fail_interrupted_runs` writes `interrupted: pma exited during the run`). Each reader (rework, retry, `pma report`, the TUI's `what` cell) re-derives the cause from text, or cannot.

**Source.** `R:docs/specs/2026-12-01-run-ending-design.md`. One typed record per run, written once where the run ends, by one pure classifier.

**Change.** A pure function `classify(finished, report, stream) -> Ending`, stored as one JSON column on `attempts`. Kinds, each kept only because a reader acts differently on it:

| Kind | When | What a reader does |
|-|-|-|
| `answered` | the agent returned a result record with success | verify and review it |
| `limited` | a result record says a limit stopped it: turns or budget | rework with a larger limit, or split the task |
| `agent_error` | a result record with an error, or a positive exit with no result | read the error; often sign-in or config |
| `no_answer` | exited 0 with no result record | read the log |
| `not_started` | the process did not start, or the agent never received the prompt | fix the agent; the task was not tried |
| `timed_out` | pma killed it at `timeout_minutes` | retry with more time, or split |
| `killed` | a signal pma did not send | treat as infrastructure |
| `interrupted` | pma exited while it ran; written at the next session start | retry |
| `closed` | a person stopped it (`pma close`, `X`) | nothing |
| `failed` | anything the rules do not name | a nonzero count is a gap in the classifier |

The record also holds facts, each absent when the agent cannot report it: `delivered`, `exit_code`, `subtype` (claude's result `subtype`, verbatim), `turns`, `tool_calls`.

**Why this shape.** A new `RunState` value would change every reader at once. A record beside the existing states changes none, and readers move to it one at a time. Raven rejected the same alternative for the same reason.

**Invariants**, from Raven's design:

- Total: every input gives one kind. An unknown input gives `failed`, never `answered`.
- Only a result record can give `answered` or `limited`.
- A fact the agent did not report is absent, never `false` or `0`. pma already follows this rule for cost.
- Written once, by the code that finishes the attempt.

**Tests.** One case per kind against recorded `claude -p --output-format stream-json` logs. A text-tail worker's exit codes. An unknown shape gives `failed`. A rework attempt keeps the first attempt's record. Capture real logs for the budget and turn limits first: the exact `subtype` strings are an assumption until a log shows them.

## 2. Agent report, checked against facts

**Pattern.** A run that ends cleanly is not one that did its task. The evidence above shows agents writing down, in prose, that work remains or that they need an answer. pma treats `ok` plus passing verify as clean, so `b` and `--push` would take such a run.

**Source.** Three Raven modules:

- `R:docs/specs/2026-08-26-dag-node-verdict-design.md`: "Finishing is not the same as succeeding."
- `R:agents/raven-oncall/plugins/oncall-flow/oncall_flow/handoff.py`: a report to a program is a schema, so "enough to act on" becomes an invariant rather than a judgement. A report that names an action is accepted. One that claims to have taken it is rejected.
- `R:agents/raven-oncall/plugins/oncall-flow/oncall_flow/state_claims.py`: check a claim only against facts the harness already holds; "refuse on contradiction, never on uncertainty"; count what could not be checked.

**Change.** The prompt asks the agent to write `.pma/report.json` (pma already asks for `.pma/changelog.md`):

```json
{
  "status": "done | partial | blocked",
  "remaining": ["Max templates not checked for the same bug"],
  "questions": ["Restore int/sample constructor args?"],
  "checks": [{"command": "make test", "passed": true}]
}
```

pma reads it after the attempt, and these rules apply:

| Report says | Fact | Result |
|-|-|-|
| `status` other than `done`, or `remaining` non-empty | - | run is not clean; review shows `remaining` first |
| `questions` non-empty | - | run waits for an answer (proposal 4) |
| a check `passed: true` | pma ran the same command and it failed | contradiction, shown in review; run not clean |
| `status: done` | the diff is empty | contradiction |
| no report, or it does not parse | - | `report: absent`; clean is decided as today |

A missing report changes nothing, so `opencode`, `omp` and text-tail workers lose nothing. The report is excluded from the diff, the scope check and the commit, as `.pma/changelog.md` is.

**Why a schema over a model judge.** Raven judges with an LLM call that fails open. pma's rule is that guards are rules, not models (`workflows.md`). A schema gives that: each row above is deterministic and replayable. What the schema cannot catch is an agent that omits a limit it knows about. The summary still shows that prose to the reviewer.

**Tests.** Each table row. A report that claims a pass pma did not see. A malformed report. A worker with no report.

## 3. Requested against effective

**Pattern.** pma asks for a model and a permission mode, and the agent may run with something else. The README already documents one case: "A model or organization without auto mode starts in Manual". Today that is visible only through the denials it causes. pma also does not record which agent version ran, so a change in first-pass rate after a CLI upgrade cannot be attributed to it.

**Source.** `R:agents/raven-oncall/plugins/oncall-flow/oncall_flow/effective.py`: "A config key can be written, echoed back, and still do nothing." Compare the two dictionaries and name the differences; interpret nothing. Also `R:docs/specs/2026-11-18-acp-adapter-watch-design.md`, which pins and watches agent versions because "the pin decides what the agent offers".

**Change.** For `claude`, read the stream's first `system`/`init` record. Store the fields pma requested beside what it reports: `model`, `permissionMode`, and the CLI version. A difference in `permissionMode` makes the run not clean. A difference in `model` is shown in review and in `pma report`. Workers without such a record store nothing.

**Why.** It is one dictionary comparison on a record pma already receives. The alternative, inferring the mode from denials, gives no signal on runs that were never denied anything.

**Check first.** Confirm on the installed CLI which fields the `init` record carries. The version field in particular is an assumption.

## 4. Answer a question; continue the session

**Pattern.** An agent with a question ends its run. The reviewer can reject (run #11) or rework. Rework starts a new agent that re-reads the task and the code. `Worker::resumes` exists for this and is unused ("Unused until a worker that does arrives").

**Source.** `R:docs/specs/2026-10-15-turn-continuation-design.md` resumes a failed turn from its recorded state rather than restarting it. The Task Board's `needs_you` status (`R:CONTEXT.md`, "Task Group") lists each open question on its own, and answering one names the matter it belongs to.

**Change.**

- A run whose report has `questions` shows under "For you" as `answer`, with the questions listed.
- `pma answer <id> "<text>"` is a rework whose feedback is the question and the answer.
- For a worker with `resumes = true`, every rework continues the earlier session. For `claude` this is `-p --resume <session_id>`, the id taken from the `init` record (proposal 3). `--fresh` keeps today's behaviour.
- Each attempt still counts against `ATTEMPT_LIMIT`.

**Why continue over restart.** The agent keeps what it read and tried. A restart pays for those reads again. Whether resuming costs less depends on prompt-cache reuse, and is unmeasured. The risk is that the resumed session keeps a wrong assumption the reviewer is correcting. `--fresh` covers that case.

**Tests.** A report with questions lists the run under `answer`. `pma answer` sends the question with the answer. A resumed attempt passes the stored session id. A worker with `resumes = false` re-prompts.

## 5. Infrastructure re-dispatch

**Pattern.** A transient fault (overloaded API, killed process) fails the attempt and consumes it. Plan step 4.3's escalation retries only when the check refused the work.

**Source.** `R:docs/specs/self-evolution-loop-sop.md`, Gate0: detect an infrastructure failure, re-run at most 2 times, fix the environment for a fault that repeats, then record it as a failure that stays counted.

**Change.** An attempt whose ending (proposal 1) is `not_started`, `killed` or `interrupted` is re-dispatched once, then once more after a delay. Neither re-dispatch consumes an attempt. A fault that repeats with the same `error` stops the ladder early: re-running a deterministic fault (a missing binary) only spends time. Each re-dispatch is a row in `attempts`, so the cost stays visible.

**Why only these kinds.** `agent_error` and `limited` are the agent's result, and retrying them hides it. An overloaded API currently arrives as a claude error result; it joins this list only once a captured log shows a field that separates it from other agent errors. Matching on message text is the fragile path this proposal avoids.

## 6. Verify readings

**Pattern.** Verify reports an exit code. Two failures pass it:

- The agent deletes or skips tests until the suite passes.
- The change touches code the verify command does not exercise. `pilot.md` records this for `margo`: its verify omits the root package, so "a change there is not verified", and the cohort avoids such items by hand.

**Source.** `R:agents/raven-oncall/plugins/oncall-flow/oncall_flow/readings.py` declares what to read and when, including a reading at the start, because "down 10% from where it started" needs a record of the start. The SOP's Gate-b refuses a candidate whose code never ran.

**Change.**

- Parse the test counts from verify's output at base and head, for the runners whose summary line is fixed: pytest, `cargo test`, `go test`. A drop in passed tests, or a rise in skipped tests, flags the run. Output pma cannot parse stores no count, never zero.
- A per-project `verify_covers` glob list, declared like `verify`. A changed path outside it is flagged as `unverified`. With no list declared, nothing is flagged.

**Why a declared list over coverage tools.** Coverage tooling differs per language and adds a slow pass. A declared glob list is one config value, checked in microseconds, and it states the limit `pilot.md` currently states in prose.

## 7. Review attention budget

**Pattern.** Async dispatch, wanted as the default (`progress.md`), can start runs faster than one person reviews them. Each extra ready run ages, and its base drifts.

**Source.** `R:agents/raven-oncall/plugins/oncall-flow/oncall_flow/interruption.py`: "Making it a contract the user writes down turns it into an invariant instead." The guard enforces the limit and records how often it was reached. Enforcement keeps the promise; the record shows how often the loop pushed against it.

**Change.** `pma config review.max_waiting <n>`. When `n` runs wait on a person, `dispatch --auto` and the TUI's `d` admit nothing more and say why. Each refusal is counted, and `pma report` prints the count. Unset by default.

**Why a count over a time window.** A count is what a reviewer can see and set. A queue limit by age needs a review speed pma does not measure yet.

## 8. Cause tags and honest denominators

**Pattern.** `pma report` gives first-attempt passes and reworks, but not why runs fail. Infrastructure rejections are "in no share" (`report_runs.rs`). The SOP argues that dropping them from the denominator overstates the pass rate, because infrastructure faults cluster on harder tasks.

**Source.** `R:docs/specs/self-evolution-loop-sop.md`: the failure map (a cause class per failure, the "WHY") and the rule that the denominator is every task.

**Change.**

- A rejection takes an optional cause from a fixed list, replacing the `infra` flag: `infra`, `out_of_scope`, `incomplete`, `wrong`, `spec_unclear`, `flaky_verify`. Old `infra = 1` rows migrate to `infra`.
- `pma report` prints the pass rate twice, each line labelled: over every run, and with infrastructure excluded.
- `pma report --causes` counts rejections by cause, and by run ending (proposal 1).

**Why a fixed list.** A free-text cause cannot be counted. Six classes is few enough to choose from in one key press. Adding a class is a migration, which keeps old counts comparable.

## 9. Scope at edit time

**Pattern.** pma flags an out-of-scope path after the attempt ends. The agent has by then built on the edit, and a rework undoes more work.

**Source.** `R:agents/raven-oncall/plugins/oncall-flow/oncall_flow/watched.py` measured that a fact placed at the top of a turn "changed nothing", while the same fact returned in a tool result at the moment of acting changed what the model did next.

**Change.** For `claude`, pass `--settings` with a PreToolUse hook on `Edit` and `Write` that runs `pma hook scope <run>`. It denies a path outside the run's scope and gives the reason, which Claude Code returns to the model as the tool result. The post-run scope check stays the gate: Bash writes do not go through this hook.

**Gate.** This machine's store has no run with a scope flag. Build this only if the cohort shows scope flags. Check first that hooks passed through `--settings` add to the user's own hooks rather than replace them.

## Not adopted

- **Curator, the harness that rewrites its own decision code** (`R:experimental/curator/`). This conflicts with rules over models, and with a person approving every publication.
- **An LLM verdict per run.** Proposal 2's schema covers the same failure deterministically. A model judge that fails open adds cost to every run and changes no gate.
- **Background Settle** (`R:docs/specs/2026-11-24-claude-code-background-settle-design.md`). Raven waits for Claude Code's background tasks to end. pma kills the process group when the agent exits (`agent::run_limited`), so a background task cannot change the tree after verify. The symptom that remains, a summary saying work is still running, is proposal 2's `remaining`.
- **The No-Progress Ladder** (`R:CONTEXT.md`). It needs control of each tool call. pma could only observe repeats in the stream. Record `tool_calls` (proposal 1) first, and revisit if long runs turn out to repeat themselves.
- **Resource admission** (`R:docs/specs/2026-09-03-resource-admission-design.md`). `max_parallel` is enough until parallel verifies are measured to contend for CPU.
- **K=3 confirmation, paired significance tests, sealed test sets.** These need hundreds of runs per configuration. The cohort is 20.
- **Run liveness after a crash** (`R:agents/raven-oncall/plugins/oncall-flow/oncall_flow/ledger.py`). Already proposed in `261101-review.md` as the prerequisite for per-clone locks. Raven adds one detail worth keeping: a ledger that cannot be read refuses to start rather than starting empty.
