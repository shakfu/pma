# MCP server

Design note, 2026-12-16. Built the same day: `crates/pma/src/mcp.rs`.

## Shape

`pma mcp` is a stdio MCP server over `pma_core::api`, with three tools:

| Tool | Arguments | Calls | Returns |
|-|-|-|-|
| `read` | a view's name, and an id, target, name or selection | `api::query` | `json::screen_json` |
| `act` | an act's name, a pick from `read`, an input | `screen::action_scoped`, then `api::act` | `json::outcome_json` |
| `job` | a job id, and how long to wait | `api::query(Query::JobLog)` | `json::screen_json`, with the job's state |

`read` takes `Query` names (`next`, `run`, `task`) rather than the web's tab and pick, because a model starts with no pick. `act` takes the web's act name and pick, which every row of `read` carries. Three generic tools rather than one per `Action` variant (about 47): a tool per variant would add 47 schemas to keep in step with `keys::BINDINGS`.

## Gates

`act` allows five acts: dispatch, rework, scan, scan one project, verify. Each leaves its result for a person to read. Every other act is refused, with its CLI form when it has one. The allowlist is checked on the act, so it holds whatever the client's settings say; `skills/pma/permissions.json` matches command text only.

An allowlist rather than a denylist: a new act is refused until someone decides it is safe.

## `pma ask` and `pma chat`

Both run `claude` with `--strict-mcp-config`, `--tools ""` and this server, so pma's three tools are its only tools. Only claude, because the flags are claude's: another agent would get the tools without the means to switch its own off. `ask` reads `total_cost_usd` and prints it; `chat` hands over the terminal, and its cost stays with claude.

## Open

- MCP elicitation for a gated act, so a person can confirm in the client instead of running a command.
- The cost of `ask` is printed, not stored, so `pma report` does not count it.
- The protocol version is echoed from the client; the server uses only `initialize`, `tools/list`, `tools/call` and `ping`.
