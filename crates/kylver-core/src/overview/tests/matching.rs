// SPDX-License-Identifier: MIT

use super::*;

fn assert_substring_scores(substr_title: i32, substr_app: i32) {
    assert!(
        (500..=690).contains(&substr_title),
        "substr_title={substr_title}"
    );
    assert!((500..=690).contains(&substr_app), "substr_app={substr_app}");
    assert!(substr_title > substr_app);
}

fn assert_fuzzy_thresholds(fuzzy_ffox: i32, fuzzy_vsc: i32, weak_gimp: i32) {
    assert!((100..=450).contains(&fuzzy_ffox), "ffox={fuzzy_ffox}");
    assert!((100..=450).contains(&fuzzy_vsc), "vsc={fuzzy_vsc}");
    assert!((100..=450).contains(&weak_gimp), "weak_gimp={weak_gimp}");
    assert_strong_matches(fuzzy_ffox, fuzzy_vsc);
    assert!(
        weak_gimp < GOOD_WINDOW_MATCH_THRESHOLD,
        "scattered 'gimp' in 'GitHub - issue merge pr' must score < {GOOD_WINDOW_MATCH_THRESHOLD}, got {weak_gimp}"
    );
}

fn assert_strong_matches(fuzzy_ffox: i32, fuzzy_vsc: i32) {
    assert!(fuzzy_ffox >= GOOD_WINDOW_MATCH_THRESHOLD);
    assert!(fuzzy_vsc >= GOOD_WINDOW_MATCH_THRESHOLD);
}

#[test]
fn fuzzy_matcher_tiers_and_weak_match_threshold() {
    // Exact (1000) > Prefix (850..=950) > Word-Prefix (700..=840) > Substring (500..=690) > Fuzzy (100..=450)
    let exact =
        score_overview_window_fuzzy("firefox", "Docs", "org.mozilla.firefox").expect("exact leaf");
    let prefix = score_overview_window_fuzzy("alac", "Alacritty", "Alacritty").expect("prefix");
    let word_prefix =
        score_overview_window_fuzzy("nightly", "Firefox Nightly", "browser").expect("word");
    let substr_title =
        score_overview_window_fuzzy("firefox", "Superfirefox Notes", "notes").expect("sub t");
    let substr_app = score_overview_window_fuzzy("firefox", "Unrelated", "com.example.myfirefox")
        .expect("sub a");
    let fuzzy_ffox = score_overview_window_fuzzy("ffox", "Firefox", "browser").expect("ffox");
    let fuzzy_vsc = score_overview_window_fuzzy("vsc", "Visual Studio Code", "code").expect("vsc");
    let weak_gimp = score_overview_window_fuzzy("gimp", "GitHub - issue merge pr", "firefox")
        .expect("weak gimp");

    assert_eq!(exact, 1000);
    assert!((850..=950).contains(&prefix), "prefix={prefix}");
    assert!(
        (700..=840).contains(&word_prefix),
        "word_prefix={word_prefix}"
    );
    assert_substring_scores(substr_title, substr_app);
    assert_fuzzy_thresholds(fuzzy_ffox, fuzzy_vsc, weak_gimp);
    // Single-character query never triggers fuzzy subsequence noise.
    assert_eq!(fuzzy_subsequence_score("z", "zoom"), None);
    assert_eq!(score_overview_window_fuzzy("z", "Firefox", "browser"), None);
}

#[test]
fn match_overview_window_handles_case_tokens_and_delimiters() {
    for (query, title, app_id) in [
        ("", "Any Title", "any.app"),
        ("   \t ", "Any Title", "any.app"),
        ("firefox", "GitHub - Pull Requests", "org.mozilla.firefox"),
        ("code oss", "overview.rs", "code-oss"),
        ("my tool", "Scratchpad", "dev/my_tool"),
        (
            "firefox github",
            "GitHub - Pull Requests",
            "org.mozilla.firefox",
        ),
    ] {
        assert!(
            match_overview_window(query, title, app_id),
            "{query:?} in {title} / {app_id}"
        );
    }
    assert!(!match_overview_window(
        "firefox gitlab",
        "GitHub - Pull Requests",
        "org.mozilla.firefox"
    ));
    assert!(match_overview_window("übung", "ÜBUNG 1", "foot"));
    assert!(match_overview_window("ffox", "Firefox", "browser"));
}

#[test]
fn filter_overview_items_preserves_order_and_ranks_fallback_selection() {
    let w1 = WindowId(1);
    let w2 = WindowId(2);
    let w3 = WindowId(3);
    let w4 = WindowId(4);
    let all = vec![w1, w2, w3, w4];

    let meta = |id: WindowId| -> Option<(&'static str, &'static str)> {
        match id {
            WindowId(1) => Some(("Unrelated", "com.example.myfirefox")),
            WindowId(2) => Some(("Superfirefox Notes", "notes")),
            WindowId(3) => Some(("Firefox Nightly", "browser")),
            WindowId(4) => Some(("Docs", "org.mozilla.firefox")),
            _ => None,
        }
    };

    let res = filter_overview_items(&all, "firefox", None, Some(w2), meta);
    assert_eq!(res.items, vec![w1, w2, w3, w4]);
    assert_eq!(res.selected, Some(w4));
    assert_eq!(res.hovered, Some(w2));

    let res_stable = filter_overview_items(&all, "firefox", Some(w2), Some(w2), meta);
    assert_eq!(res_stable.selected, Some(w2));

    let res_prefix = filter_overview_items(&[w1, w2, w3], "firefox", None, None, meta);
    assert_eq!(res_prefix.selected, Some(w3));

    let res_title_sub = filter_overview_items(&[w1, w2], "firefox", None, None, meta);
    assert_eq!(res_title_sub.selected, Some(w2));

    let res_tie = filter_overview_items(&[w1, w2], "o", None, None, |id| match id {
        WindowId(1) => Some(("foo", "app1")),
        WindowId(2) => Some(("boo", "app2")),
        _ => None,
    });
    assert_eq!(res_tie.items, vec![w1, w2]);
    assert_eq!(res_tie.selected, Some(w1));

    let res_empty = filter_overview_items(&all, "zzzz-no-match", Some(w2), Some(w2), meta);
    assert!(res_empty.items.is_empty());
    assert_eq!(res_empty.selected, None);
    assert_eq!(res_empty.hovered, None);
}
