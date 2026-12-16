//! What an agent says it left undone or needs decided, read from the file it
//! is asked to write. The file is the agent's own word: `accept` reads it as
//! reasons to hold a run, never as evidence that one is clean.
//! docs/dev/raven-inspired.md, proposal 2.

use std::io::Read;
use std::path::{Path, PathBuf};

use serde_json::{Value, json};

/// Where the agent writes its report, relative to its worktree.
pub const PATH: &str = ".pma/report.json";

/// Larger files are refused unread.
const MAX_BYTES: u64 = 64 * 1024;
/// Entries kept per list, and characters per entry.
const MAX_ENTRIES: usize = 20;
const MAX_CHARS: usize = 1000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Done,
    Partial,
    Blocked,
}

impl Status {
    pub fn name(self) -> &'static str {
        match self {
            Status::Done => "done",
            Status::Partial => "partial",
            Status::Blocked => "blocked",
        }
    }

    fn parse(s: &str) -> Option<Status> {
        [Status::Done, Status::Partial, Status::Blocked]
            .into_iter()
            .find(|v| v.name() == s)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum AgentReport {
    Given {
        status: Status,
        remaining: Vec<String>,
        questions: Vec<String>,
    },
    /// The file exists but is not a report. Held for review: the agent meant
    /// to say something.
    Unreadable(String),
}

impl AgentReport {
    /// Reads a report's text. Fields other than the three are ignored.
    pub fn parse(text: &str) -> AgentReport {
        let value: Value = match serde_json::from_str(text) {
            Ok(v) => v,
            Err(e) => return AgentReport::Unreadable(format!("not JSON: {e}")),
        };
        let Some(obj) = value.as_object() else {
            return AgentReport::Unreadable("not a JSON object".into());
        };
        let status = match obj.get("status").and_then(Value::as_str) {
            Some(s) => match Status::parse(s) {
                Some(status) => status,
                None => {
                    return AgentReport::Unreadable(format!(
                        "status `{}` is not done, partial or blocked",
                        clean(s)
                    ));
                }
            },
            None => return AgentReport::Unreadable("no `status` string".into()),
        };
        let list = |key: &str| -> Result<Vec<String>, String> {
            match obj.get(key) {
                None | Some(Value::Null) => Ok(Vec::new()),
                Some(Value::Array(items)) => items
                    .iter()
                    .map(|i| i.as_str().map(clean))
                    .collect::<Option<Vec<String>>>()
                    .map(|v| {
                        v.into_iter()
                            .filter(|s| !s.is_empty())
                            .take(MAX_ENTRIES)
                            .collect()
                    })
                    .ok_or_else(|| format!("`{key}` holds a value that is not a string")),
                Some(_) => Err(format!("`{key}` is not a list")),
            }
        };
        match (list("remaining"), list("questions")) {
            (Ok(remaining), Ok(questions)) => AgentReport::Given {
                status,
                remaining,
                questions,
            },
            (Err(e), _) | (_, Err(e)) => AgentReport::Unreadable(e),
        }
    }

    pub fn to_json(&self) -> String {
        match self {
            AgentReport::Given {
                status,
                remaining,
                questions,
            } => json!({
                "status": status.name(),
                "remaining": remaining,
                "questions": questions,
            }),
            AgentReport::Unreadable(why) => json!({ "unreadable": why }),
        }
        .to_string()
    }

    /// Reads back `to_json`. `None` for anything else.
    pub fn from_json(text: &str) -> Option<AgentReport> {
        let value: Value = serde_json::from_str(text).ok()?;
        if let Some(why) = value.get("unreadable").and_then(Value::as_str) {
            return Some(AgentReport::Unreadable(why.to_string()));
        }
        match AgentReport::parse(text) {
            AgentReport::Unreadable(_) => None,
            given => Some(given),
        }
    }
}

/// One line, control characters replaced, at most `MAX_CHARS`: the text is
/// printed to a terminal.
fn clean(s: &str) -> String {
    let line: String = s
        .trim()
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    match line.chars().count() > MAX_CHARS {
        true => format!("{}...", line.chars().take(MAX_CHARS).collect::<String>()),
        false => line,
    }
}

/// `name` under the worktree's `.pma`, if `.pma` is a real directory. The
/// agent wrote the tree: a `.pma` that is a link would point a read or a
/// removal anywhere pma can reach.
pub fn pma_file(worktree: &Path, name: &str) -> Option<PathBuf> {
    let dir = worktree.join(".pma");
    std::fs::symlink_metadata(&dir)
        .is_ok_and(|m| m.is_dir())
        .then(|| dir.join(name))
}

/// Removes a report left from an earlier attempt, so it cannot be read as
/// this one's.
pub fn clear(worktree: &Path) {
    if let Some(path) = pma_file(worktree, "report.json") {
        let _ = std::fs::remove_file(path);
    }
}

/// Reads the report the agent left, keeps a copy in `logs`, and removes it
/// from the tree. `None` when there is none.
pub fn take(worktree: &Path, logs: &Path) -> Option<AgentReport> {
    let dir = worktree.join(".pma");
    let meta = std::fs::symlink_metadata(&dir).ok()?;
    if !meta.is_dir() {
        return Some(AgentReport::Unreadable("`.pma` is not a directory".into()));
    }
    let path = dir.join("report.json");
    let meta = std::fs::symlink_metadata(&path).ok()?;
    let report = match () {
        _ if !meta.is_file() => AgentReport::Unreadable("not a regular file".into()),
        _ if meta.len() > MAX_BYTES => {
            AgentReport::Unreadable(format!("larger than {MAX_BYTES} bytes"))
        }
        _ => {
            let mut text = String::new();
            match std::fs::File::open(&path)
                .and_then(|f| f.take(MAX_BYTES).read_to_string(&mut text))
            {
                Ok(_) => {
                    let _ = std::fs::write(logs.join("report.json"), &text);
                    AgentReport::parse(&text)
                }
                Err(e) => AgentReport::Unreadable(format!("cannot be read: {e}")),
            }
        }
    };
    let _ = std::fs::remove_file(&path);
    Some(report)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn given(status: Status, remaining: &[&str], questions: &[&str]) -> AgentReport {
        AgentReport::Given {
            status,
            remaining: remaining.iter().map(|s| s.to_string()).collect(),
            questions: questions.iter().map(|s| s.to_string()).collect(),
        }
    }

    #[test]
    fn a_report_reads_its_three_fields_and_ignores_others() {
        let r = AgentReport::parse(
            r#"{"status":"partial","remaining":["Max templates"],"questions":["Restore args?"],"checks":[]}"#,
        );
        assert_eq!(
            r,
            given(Status::Partial, &["Max templates"], &["Restore args?"])
        );
        assert_eq!(
            AgentReport::parse(r#"{"status":"done"}"#),
            given(Status::Done, &[], &[]),
            "absent lists are empty"
        );
    }

    #[test]
    fn a_malformed_report_says_why() {
        for (text, why) in [
            ("not json", "not JSON"),
            ("[]", "not a JSON object"),
            (r#"{"remaining":[]}"#, "no `status`"),
            (r#"{"status":"finished"}"#, "`finished` is not"),
            (
                r#"{"status":"done","remaining":"all"}"#,
                "`remaining` is not a list",
            ),
            (
                r#"{"status":"done","questions":[1]}"#,
                "`questions` holds a value",
            ),
        ] {
            match AgentReport::parse(text) {
                AgentReport::Unreadable(w) => assert!(w.contains(why), "{text}: {w}"),
                other => panic!("{text}: {other:?}"),
            }
        }
    }

    /// Agent text reaches a terminal: no control characters, one line, bounded.
    #[test]
    fn entries_are_cleaned_and_bounded() {
        let long = "x".repeat(MAX_CHARS + 100);
        let many: Vec<String> = (0..30).map(|i| format!("\"{i}\"")).collect();
        let text = format!(
            r#"{{"status":"done","remaining":["  a\u001b[31mb\nc ", "", "{long}"],"questions":[{}]}}"#,
            many.join(",")
        );
        let AgentReport::Given {
            remaining,
            questions,
            ..
        } = AgentReport::parse(&text)
        else {
            panic!()
        };
        assert_eq!(remaining[0], "a [31mb c");
        assert_eq!(remaining.len(), 2, "the empty entry is dropped");
        assert_eq!(remaining[1].chars().count(), MAX_CHARS + 3);
        assert_eq!(questions.len(), MAX_ENTRIES);
    }

    #[test]
    fn a_stored_report_reads_back() {
        for r in [
            given(Status::Blocked, &["a"], &["b?"]),
            AgentReport::Unreadable("not JSON".into()),
        ] {
            assert_eq!(AgentReport::from_json(&r.to_json()), Some(r));
        }
        assert_eq!(AgentReport::from_json("{}"), None);
    }

    fn scratch(name: &str) -> (PathBuf, PathBuf) {
        let dir = std::env::temp_dir().join(format!("pma-report-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let (tree, logs) = (dir.join("tree"), dir.join("logs"));
        std::fs::create_dir_all(tree.join(".pma")).unwrap();
        std::fs::create_dir_all(&logs).unwrap();
        (tree, logs)
    }

    #[test]
    fn take_reads_keeps_and_removes_the_report() {
        let (tree, logs) = scratch("take");
        assert_eq!(take(&tree, &logs), None, "no report");
        let text = r#"{"status":"blocked","questions":["Which API?"]}"#;
        std::fs::write(tree.join(PATH), text).unwrap();
        assert_eq!(
            take(&tree, &logs),
            Some(given(Status::Blocked, &[], &["Which API?"]))
        );
        assert!(!tree.join(PATH).exists(), "removed from the tree");
        assert_eq!(
            std::fs::read_to_string(logs.join("report.json")).unwrap(),
            text
        );
        assert_eq!(take(&tree, &logs), None, "read once");

        std::fs::write(tree.join(PATH), "x".repeat(MAX_BYTES as usize + 1)).unwrap();
        assert!(
            matches!(take(&tree, &logs), Some(AgentReport::Unreadable(w)) if w.contains("larger"))
        );
        let _ = std::fs::remove_dir_all(tree.parent().unwrap());
    }

    /// A link the agent planted is neither followed nor removed through.
    #[test]
    fn take_and_clear_follow_no_link() {
        use std::os::unix::fs::symlink;
        let (tree, logs) = scratch("links");
        let outside = tree.parent().unwrap().join("outside");
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("report.json"), r#"{"status":"done"}"#).unwrap();

        symlink(outside.join("report.json"), tree.join(PATH)).unwrap();
        assert!(
            matches!(take(&tree, &logs), Some(AgentReport::Unreadable(w)) if w.contains("regular"))
        );
        assert!(outside.join("report.json").exists());

        std::fs::remove_dir_all(tree.join(".pma")).unwrap();
        symlink(&outside, tree.join(".pma")).unwrap();
        assert!(
            matches!(take(&tree, &logs), Some(AgentReport::Unreadable(w)) if w.contains("`.pma`"))
        );
        clear(&tree);
        assert!(
            outside.join("report.json").exists(),
            "nothing removed through the link"
        );
        let _ = std::fs::remove_dir_all(tree.parent().unwrap());
    }
}
