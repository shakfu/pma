//! JSON for what a front end reads and sends: a `Screen`, a `Pick`, an
//! `Outcome`. The web page and `pma --json` print the same encoding; an MCP
//! server is meant to reuse it.

use serde_json::{Value, json};

use crate::api::Outcome;
use crate::keys::Act;
use crate::screen::{self, Body, Pick, Screen};

/// What an action said, as `/api/act` and `pma --json` return it.
pub fn outcome_json(out: &Outcome) -> Value {
    json!({ "said": out.said, "warnings": out.warnings })
}

pub fn cell_json(c: &screen::Cell) -> Value {
    json!({ "text": c.text, "tone": c.tone.name(), "link": c.link })
}

pub fn screen_json(s: &Screen) -> Value {
    let body = match &s.body {
        Body::Detail(d) => json!({ "detail": {
            "title": d.title,
            "pick": pick_json(&d.pick),
            "acts": acts_json(&d.pick),
            "next": screen::next_act(&d.pick).map(Act::name),
            "badge": d.badge.as_ref().map(cell_json),
            "notice": d.notice,
            "step": d.step.as_ref().map(|st| json!({
                "label": st.label,
                "pick": pick_json(&st.pick),
                "act": st.act.map(Act::name),
                "command": st.command,
            })),
            "cancel": d.cancel().map(|st| json!({
                "label": st.label,
                "pick": pick_json(&st.pick),
                "act": st.act.map(Act::name),
                "command": st.command,
            })),
            "fields": d.fields,
            "sections": d.sections.iter().map(|(title, kind, text)| json!({
                "title": title,
                "kind": match kind {
                    screen::Section::Prose => "prose",
                    screen::Section::Diff => "diff",
                    screen::Section::Log => "log",
                },
                "text": text,
            })).collect::<Vec<_>>(),
        }}),
        Body::Panes(panes) => json!({
            "panes": panes.iter().map(|p| json!({
                "title": p.title,
                "empty": p.empty,
                "columns": p.columns.iter().map(|c| json!({
                    "title": c.title,
                    "kind": match c.kind {
                        screen::Kind::Text => "text",
                        screen::Kind::Wide => "wide",
                        screen::Kind::Number => "number",
                        screen::Kind::Badge => "badge",
                    },
                })).collect::<Vec<_>>(),
                "items": p.items.iter().map(|i| json!({
                    "cells": i.cells.iter().map(cell_json).collect::<Vec<_>>(),
                    "pick": pick_json(&i.pick),
                    "acts": acts_json(&i.pick),
                    "next": screen::next_act(&i.pick).map(Act::name),
                })).collect::<Vec<_>>(),
            })).collect::<Vec<_>>(),
        }),
    };
    json!({
        "tab": s.tab.map(|t| t.title()),
        "header": s.header,
        "summary": s.summary.iter().map(|(l, c)| json!([l, cell_json(c)])).collect::<Vec<_>>(),
        "body": body,
    })
}

/// The acts on a row that fit `pick`, by name.
pub fn acts_json(pick: &Pick) -> Value {
    Act::ALL
        .iter()
        .filter(|a| a.on_row() && screen::fits(**a, pick))
        .map(|a| a.name())
        .collect()
}

pub fn pick_json(p: &Pick) -> Value {
    match p {
        Pick::Nothing => json!({ "kind": "nothing" }),
        Pick::Task {
            project,
            target,
            retry,
        } => json!({ "kind": "task", "project": project, "target": target, "retry": retry }),
        Pick::Tasks { targets, retry } => {
            json!({ "kind": "tasks", "targets": targets, "retry": retry })
        }
        Pick::Projects { names, targets } => {
            json!({ "kind": "projects", "names": names, "targets": targets })
        }
        Pick::Project {
            project,
            target,
            gone,
        } => {
            json!({ "kind": "project", "project": project, "target": target, "gone": gone })
        }
        Pick::Runs { ids } => json!({ "kind": "runs", "ids": ids }),
        Pick::Manual { project } => json!({ "kind": "manual", "project": project }),
        Pick::Run {
            id,
            clean,
            fixing,
            clone,
            empty,
            state,
            project,
        } => {
            json!({ "kind": "run", "id": id, "clean": clean, "fixing": fixing, "clone": clone, "empty": empty, "state": state, "project": project })
        }
        Pick::Job { id, awaiting } => json!({ "kind": "job", "id": id, "awaiting": awaiting }),
        Pick::Instance { id, workflow, open } => {
            json!({ "kind": "instance", "id": id, "workflow": workflow, "open": open })
        }
        Pick::Note { id, text } => json!({ "kind": "note", "id": id, "text": text }),
        Pick::Campaign { name } => json!({ "kind": "campaign", "name": name }),
        Pick::Setting { key, value } => json!({ "kind": "setting", "key": key, "value": value }),
        Pick::Root { path } => json!({ "kind": "root", "path": path }),
        Pick::Agent { name } => json!({ "kind": "agent", "name": name }),
        Pick::Preset {
            name,
            agent,
            model,
            args,
        } => {
            json!({ "kind": "preset", "name": name, "agent": agent, "model": model, "args": args })
        }
        Pick::Route { revision, active } => {
            json!({ "kind": "route", "revision": revision, "active": active })
        }
        Pick::Scan { id } => json!({ "kind": "scan", "id": id }),
    }
}

/// A pick the page sent back. Anything malformed is `None`, so a request
/// that names no real subject is refused rather than guessed at.
pub fn pick_from(v: &Value) -> Option<Pick> {
    let s = |k: &str| v[k].as_str().map(String::from);
    let n = |k: &str| v[k].as_i64();
    let b = |k: &str| v[k].as_bool();
    Some(match v["kind"].as_str()? {
        "nothing" => Pick::Nothing,
        "task" => Pick::Task {
            project: s("project")?,
            target: s("target")?,
            retry: b("retry")?,
        },
        "tasks" => Pick::Tasks {
            targets: v["targets"]
                .as_array()?
                .iter()
                .map(|t| t.as_str().map(String::from))
                .collect::<Option<Vec<_>>>()
                .filter(|t| !t.is_empty())?,
            retry: b("retry")?,
        },
        "runs" => Pick::Runs {
            ids: v["ids"]
                .as_array()
                .map(|a| a.iter().filter_map(Value::as_i64).collect())
                .unwrap_or_default(),
        },
        "projects" => Pick::Projects {
            names: v["names"]
                .as_array()?
                .iter()
                .map(|t| t.as_str().map(String::from))
                .collect::<Option<Vec<_>>>()
                .filter(|t| !t.is_empty())?,
            targets: v["targets"]
                .as_array()
                .map(|a| {
                    a.iter()
                        .filter_map(|t| t.as_str().map(String::from))
                        .collect()
                })
                .unwrap_or_default(),
        },
        "project" => Pick::Project {
            project: s("project")?,
            target: s("target"),
            gone: b("gone").unwrap_or(false),
        },
        "manual" => Pick::Manual {
            project: s("project")?,
        },
        "run" => Pick::Run {
            id: n("id")?,
            clean: b("clean")?,
            fixing: b("fixing")?,
            clone: b("clone").unwrap_or(false),
            empty: b("empty").unwrap_or(false),
            state: s("state")?,
            project: s("project")?,
        },
        "job" => Pick::Job {
            id: n("id")?,
            awaiting: b("awaiting")?,
        },
        "instance" => Pick::Instance {
            id: n("id")?,
            workflow: s("workflow")?,
            open: b("open")?,
        },
        "note" => Pick::Note {
            id: n("id")?,
            text: s("text")?,
        },
        "campaign" => Pick::Campaign { name: s("name")? },
        "setting" => Pick::Setting {
            key: s("key")?,
            value: s("value")?,
        },
        "root" => Pick::Root { path: s("path")? },
        "agent" => Pick::Agent { name: s("name")? },
        "preset" => Pick::Preset {
            name: s("name")?,
            agent: s("agent")?,
            model: match &v["model"] {
                Value::Null => None,
                m => Some(m.as_str()?.to_string()),
            },
            args: v["args"]
                .as_array()?
                .iter()
                .map(|a| a.as_str().map(String::from))
                .collect::<Option<Vec<_>>>()?,
        },
        "route" => Pick::Route {
            revision: n("revision")?,
            active: b("active")?,
        },
        "scan" => Pick::Scan { id: n("id")? },
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every pick the server sends comes back as the same pick.
    #[test]
    fn picks_round_trip_through_json() {
        for p in [
            Pick::Nothing,
            Pick::Task {
                project: "a".into(),
                target: "a:5".into(),
                retry: true,
            },
            Pick::Tasks {
                targets: vec!["a:5".into(), "b:2".into()],
                retry: false,
            },
            Pick::Manual {
                project: "a".into(),
            },
            Pick::Run {
                id: 3,
                clean: true,
                fixing: false,
                clone: false,
                empty: false,
                state: "ready".into(),
                project: "socket.io".into(),
            },
            Pick::Job {
                id: 4,
                awaiting: false,
            },
            Pick::Instance {
                id: 5,
                workflow: "w".into(),
                open: true,
            },
            Pick::Note {
                id: 6,
                text: "t".into(),
            },
            Pick::Campaign { name: "c".into() },
            Pick::Setting {
                key: "agent".into(),
                value: "claude".into(),
            },
            Pick::Root { path: "/r".into() },
            Pick::Agent { name: "a".into() },
            Pick::Preset {
                name: "p".into(),
                agent: "a".into(),
                model: Some("m".into()),
                args: vec!["--x".into()],
            },
            Pick::Preset {
                name: "q".into(),
                agent: "a".into(),
                model: None,
                args: vec![],
            },
            Pick::Route {
                revision: 2,
                active: false,
            },
            Pick::Scan { id: 9 },
        ] {
            assert_eq!(pick_from(&pick_json(&p)), Some(p));
        }
        assert_eq!(pick_from(&json!({ "kind": "run", "id": "3" })), None);
        assert_eq!(pick_from(&json!({ "kind": "shell" })), None);
        let none = json!({ "kind": "tasks", "targets": [], "retry": false });
        assert_eq!(pick_from(&none), None, "no target is no pick");
    }
}
