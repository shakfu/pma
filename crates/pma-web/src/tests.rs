use super::*;

/// The page learns every tab and every act from the table, by the names the
/// server parses back.
#[test]
fn the_key_table_reaches_the_page_whole() {
    let k = keys_json(Integration::Herdr);
    let tabs: Vec<&str> = k["tabs"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t.as_str().unwrap())
        .collect();
    for t in Tab::ALL {
        assert!(tabs.contains(&t.title()));
        assert_eq!(tab_named(t.title()), Some(t));
    }
    for a in Act::ALL {
        assert!(
            k["bindings"]
                .as_array()
                .unwrap()
                .iter()
                .any(|b| b["command"]["act"] == a.name()),
            "{a:?}"
        );
        assert_eq!(act_named(&json!(a.name())), Some(a));
    }
}

#[test]
fn only_loopback_names_are_hosts() {
    for ok in ["127.0.0.1:8080", "localhost:9000"] {
        assert!(loopback(ok), "{ok}");
    }
    for bad in [
        "evil.example:8080",
        "127.0.0.1",
        "127.0.0.1:port",
        "127.0.0.1.evil.example:80",
        "localhost.evil.example:80",
        "0.0.0.0:8080",
    ] {
        assert!(!loopback(bad), "{bad}");
    }
}

#[test]
fn tokens_are_compared_whole() {
    assert!(same("abc", "abc"));
    assert!(!same("abc", "abd"));
    assert!(!same("abc", "ab"));
    let t = token().unwrap();
    assert_eq!(t.len(), 64);
    assert_ne!(t, token().unwrap());
}

/// The page handles every kind of command the table holds, so no key works
/// in the TUI and does nothing in the browser.
#[test]
fn the_page_handles_every_command() {
    let mut kinds: Vec<String> = keys_json(Integration::Herdr)["bindings"]
        .as_array()
        .unwrap()
        .iter()
        .map(|b| b["command"]["kind"].as_str().unwrap().to_string())
        .collect();
    kinds.sort();
    kinds.dedup();
    for kind in &kinds {
        assert!(
            SCRIPT.contains(&format!("case \"{kind}\"")),
            "app.js has no case for `{kind}`"
        );
    }
    assert!(kinds.len() >= 12, "{kinds:?}");
}

/// Every tab the page names on its own is one the server parses. A stale
/// name (`next`, `status`, after the tabs were merged) left the page blank.
#[test]
fn the_page_names_only_real_tabs() {
    let named = |after: &str| -> Vec<String> {
        SCRIPT
            .match_indices(after)
            .map(|(i, _)| {
                SCRIPT[i + after.len()..]
                    .chars()
                    .take_while(|c| c.is_ascii_lowercase())
                    .collect()
            })
            .collect()
    };
    let names: Vec<String> = ["tab: \"", "previous: \"", "/api/screen?tab="]
        .into_iter()
        .flat_map(named)
        .filter(|n| !n.is_empty())
        .collect();
    assert!(names.len() >= 3, "{names:?}");
    for n in &names {
        assert!(tab_named(n).is_some(), "app.js names no tab `{n}`");
    }
}

/// The page's usage events are checked at the boundary: a known kind, a
/// real tab, a short plain name. Acts come from `/api/act`, not the page.
#[test]
fn usage_events_from_the_page_are_checked() {
    let ok = |v: Value| usage_event(&v).is_some();
    assert!(ok(json!({ "ev": "tab", "tab": "setup", "name": "click" })));
    assert!(ok(
        json!({ "ev": "pane", "tab": "inbox", "pane": "Working now" })
    ));
    assert!(ok(json!({ "ev": "find", "name": "#" })));
    assert!(ok(json!({ "ev": "project", "name": "sidebar" })));
    assert!(
        !ok(json!({ "ev": "act", "tab": "inbox", "name": "Push" })),
        "acts are the server's"
    );
    assert!(!ok(json!({ "ev": "rm", "name": "x" })), "unknown kind");
    assert!(
        !ok(json!({ "ev": "tab", "tab": "settings", "name": "key" })),
        "a retired tab"
    );
    assert!(
        !ok(json!({ "ev": "tab", "name": "key" })),
        "a tab event names its tab"
    );
    assert!(
        !ok(json!({ "ev": "open", "name": "run; rm -rf" })),
        "a name is one plain word"
    );
    assert!(!ok(json!({ "ev": "open", "name": "x".repeat(33) })));
    let long =
        usage_event(&json!({ "ev": "pane", "tab": "inbox", "pane": "p".repeat(500) })).unwrap();
    assert_eq!(long.pane.unwrap().len(), 500, "cut when written, not here");
}

/// `H` names the configured backend on the page as in the TUI.
#[test]
fn the_key_table_names_the_backend() {
    let h = |i| {
        keys_json(i)["bindings"]
            .as_array()
            .unwrap()
            .iter()
            .find(|b| b["command"]["act"] == "OpenPane")
            .unwrap()["label"]
            .clone()
    };
    assert_eq!(h(Integration::Herdr), "open in herdr");
    assert_eq!(h(Integration::Rex), "open in rex");
    assert_eq!(h(Integration::Minos), "open in minos");
}
