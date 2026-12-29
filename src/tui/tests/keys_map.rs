//! Key-map parity: the four copies of the dashboard's key list — `HELP_ROWS`,
//! `handle_browse_key`, the footer bar and `help.rs::DASHBOARD_HELP` — are
//! written by hand and have no shared source of truth. These tests hold them
//! together at the level a reader sees: every key the table names is bound,
//! the bar advertises nothing the table does not, and the destructive key `x`
//! is described with one and the same verb everywhere.

use super::*;
use crate::vocabulary::help::DASHBOARD_HELP;

/// The keys one help-table column names, split the way a reader parses it:
/// a comma or a slash separates alternatives. `/` is itself a key, so it
/// must not be run through the splitter.
fn key_tokens(keys: &str) -> Vec<String> {
    if keys.trim() == "/" {
        return vec!["/".to_string()];
    }
    keys.split([',', '/'])
        .map(str::trim)
        .filter(|token| !token.is_empty())
        .map(str::to_string)
        .collect()
}

/// Turn a key token as the help table spells it into the key the parser
/// delivers. Single characters need no entry: the last arm covers `g`, `G`,
/// `i`, `/`, `?`, `L`, `n`, `r`, `d`, `P`, `x`, `X`, `o` and `q`.
fn key_for(token: &str) -> Key {
    match token {
        "up" => Key::Up,
        "down" => Key::Down,
        "enter" => Key::Enter,
        "delete" => Key::Delete,
        other => {
            let mut chars = other.chars();
            let ch = chars.next().expect("empty key token");
            assert!(chars.next().is_none(), "{token:?} is not a single key");
            Key::Char(ch)
        }
    }
}

/// A Browse screen with enough workers that every navigation key has room to
/// move in both directions: `g`, `k` and `up` go up from the middle row,
/// `j`, `G` and `down` go down.
fn browse_app() -> App {
    let mut app = app_with(Screen::Browse);
    app.workers = vec![
        worker_named("a", "running"),
        worker_named("b", "running"),
        worker_named("c", "done"),
    ];
    app.selected = 1;
    app
}

/// One footer segment: the keys it advertises and the words after them.
fn footer_entries(bar: &str) -> Vec<(Vec<String>, String)> {
    bar.split("  ")
        .filter(|part| !part.trim().is_empty())
        .map(|part| {
            let mut words = part.split_whitespace();
            let keys = key_tokens(words.next().expect("empty footer segment"));
            (keys, words.collect::<Vec<_>>().join(" "))
        })
        .collect()
}

/// First word of a phrase, lowercased: the verb the copy leads with.
fn first_word(text: &str) -> String {
    text.split_whitespace()
        .next()
        .unwrap_or_default()
        .trim_matches(|c: char| !c.is_alphabetic())
        .to_lowercase()
}

/// Which of the two competing verbs a piece of copy uses, by stem, so
/// `close`, `closes`, `closed`, `kill` and `killed` all count.
fn verbs_in(text: &str) -> Vec<&'static str> {
    let mut found = Vec::new();
    for word in text.split(|c: char| !c.is_alphabetic()) {
        let word = word.to_lowercase();
        let family = if word.starts_with("clos") {
            "close"
        } else if word.starts_with("kill") {
            "kill"
        } else {
            continue;
        };
        if !found.contains(&family) {
            found.push(family);
        }
    }
    found
}

/// Every key `HELP_ROWS` names is live on Browse: pressing it returns an
/// action or changes the screen or the state the table promises. A table row
/// that outlives its arm in `handle_browse_key` is what this catches.
#[test]
fn every_key_in_the_help_table_is_bound_in_browse() {
    for (keys, meaning) in HELP_ROWS {
        for token in key_tokens(keys) {
            let mut app = browse_app();
            let before = (
                app.selected,
                app.filtering,
                app.input.is_some(),
                screen_id(&app),
            );
            let action = handle_key(&mut app, key_for(&token));
            let after = (
                app.selected,
                app.filtering,
                app.input.is_some(),
                screen_id(&app),
            );
            assert!(
                action.is_some_and(|action| action != Action::None) || before != after,
                "HELP_ROWS promises {token:?} ({meaning:?}), but Browse ignores it"
            );
        }
    }
}

/// The footer bar may be shorter than the table, but every key it does
/// advertise has to be one the table explains.
#[test]
fn footer_keys_are_a_subset_of_the_help_table() {
    let app = app_with(Screen::Browse);
    let mut known: Vec<String> = Vec::new();
    for (keys, _) in HELP_ROWS {
        known.extend(key_tokens(keys));
    }
    for (keys, label) in footer_entries(footer_keys(&app, 200)) {
        for key in keys {
            assert!(
                known.contains(&key),
                "the footer advertises {key:?} ({label:?}), which HELP_ROWS does not list"
            );
        }
    }
}

/// `x` is described in four hand-written places. They used to disagree —
/// the bar said `kill`, the table, the manual and the confirm box said
/// `close` — so a reader was told two names for one action. This pins one
/// verb: the family the table leads with, and no other verb family in any
/// of the four copies, including the confirm box's body line.
#[test]
fn x_is_described_with_one_verb_in_every_copy() {
    let (x_keys, x_meaning) = HELP_ROWS
        .iter()
        .find(|(keys, _)| key_tokens(keys).iter().any(|key| key == "x"))
        .expect("HELP_ROWS no longer binds x");
    assert!(
        key_tokens(x_keys).iter().any(|key| key == "x"),
        "the row found for x does not name x"
    );
    let canonical = first_word(x_meaning);
    assert!(
        canonical == "close" || canonical == "kill",
        "cannot tell which verb HELP_ROWS uses for x: {x_meaning:?}"
    );

    // The footer segment that owns x, verb first: `x close ...`.
    let app = app_with(Screen::Browse);
    let footer = footer_entries(footer_keys(&app, 200))
        .into_iter()
        .find(|(keys, _)| keys.iter().any(|key| key == "x"))
        .map(|(_, label)| label)
        .expect("the footer no longer advertises x");

    // The manual's `mx tui` page: the line that starts with the x key.
    let manual_line = DASHBOARD_HELP
        .lines()
        .map(str::trim)
        .find(|line| line.starts_with("x "))
        .expect("DASHBOARD_HELP no longer documents x");

    // The confirm box as a reader sees it: title, body and action row.
    let frame = compose(&app_with(Screen::ConfirmKill("w".into())), 100, 30);
    let dialog = frame
        .rows()
        .iter()
        .map(|row| strip_escapes(row))
        .collect::<Vec<_>>()
        .join("\n");

    for (copy, text) in [
        ("HELP_ROWS", *x_meaning),
        ("footer bar", footer.as_str()),
        ("DASHBOARD_HELP", manual_line),
        ("confirm box", dialog.as_str()),
    ] {
        let verbs = verbs_in(text);
        assert_eq!(
            verbs,
            vec![canonical.as_str()],
            "{copy} describes x with {verbs:?}, HELP_ROWS with {canonical:?}: {text:?}"
        );
        assert!(!text.trim().is_empty(), "{copy} has no text for x");
    }
    assert_eq!(
        first_word(&footer),
        canonical,
        "the footer bar's verb for x is not the table's"
    );
    assert_eq!(
        first_word(manual_line.trim_start_matches("x ")),
        canonical,
        "DASHBOARD_HELP's verb for x is not the table's"
    );
}

/// At 80 columns the bar must still show the way to the help, and never the
/// key that destroys a record without naming what it does.
#[test]
fn the_80_column_footer_keeps_help_and_names_delete() {
    let app = app_with(Screen::Browse);
    for width in [80, 54, 48] {
        let bar = footer_keys(&app, width);
        assert!(display_width(bar) + 2 <= width, "{bar:?} is cut at {width}");
        assert!(bar.contains('?'), "{bar:?}");
        assert!(bar.contains("X delete"), "{bar:?}");
    }
}

/// Enter is a new line in the task field, so the hints there name ctrl-s.
#[test]
fn the_task_field_says_how_to_create() {
    let mut form = NewAgentForm::new(&Config::default());
    form.focus = 3;
    let app = app_with(Screen::New(form));
    let text = strip_escapes(&frame_text(&app, 100, 30, false));
    assert_eq!(text.matches("ctrl-s create").count(), 2, "{text}");
    assert!(!text.contains("enter create"), "{text}");
}
