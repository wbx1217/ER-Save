//! Batch 1 integration tests for the pure view-model / reducer.
//!
//! Covers US-09..17, US-37..43, US-53 (selection on profile switch) and the
//! count/selection/search rules fixed in `issues/batch1-contract.md`.
//! No I/O, no real clock, no storage dependency: all timestamps are built in
//! local time so date/time assertions hold in any time zone.

use chrono::{Local, TimeZone};
use gracevault_core::view_model::*;

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn local_ts(y: i32, mo: u32, d: u32, h: u32, mi: u32, s: u32) -> i64 {
    Local
        .with_ymd_and_hms(y, mo, d, h, mi, s)
        .single()
        .unwrap_or_else(|| panic!("local time {y}-{mo}-{d} {h}:{mi}:{s} is invalid or ambiguous"))
        .timestamp()
}

fn snap(id: i64, created_at: i64, category: &str) -> ViewSnapshot {
    ViewSnapshot {
        id,
        seq_num: id,
        steam_id: "76561198000000000".to_string(),
        filename: "ER0000.sl2".to_string(),
        title: format!("快照{id}"),
        category: category.to_string(),
        created_at,
        ..ViewSnapshot::default()
    }
}

fn rp_snapshot(id: i64, created_at: i64) -> ViewSnapshot {
    let mut s = snap(id, created_at, "pre_restore");
    s.seq_num = 0;
    s.title = "还原前自动保护".to_string();
    s
}

fn deleted(mut s: ViewSnapshot, deleted_at: i64) -> ViewSnapshot {
    s.deleted = true;
    s.deleted_at = deleted_at;
    s
}

fn starred(mut s: ViewSnapshot, value: bool) -> ViewSnapshot {
    s.starred = value;
    s
}

fn values(out: &ViewOutput) -> Vec<i64> {
    out.items.iter().map(|item| item.id()).collect()
}

/// All matching ids across every page, for the given view/filter/query.
fn matching(inputs: &ViewInputs, kind: ViewKind, filter: TypeFilter, query: &str) -> Vec<i64> {
    let mut state = ViewState {
        kind,
        filter,
        query: query.to_string(),
        ..ViewState::default()
    };
    let first = render(inputs, &state);
    let mut all = values(&first);
    for page in 1..first.page_info.page_count {
        state.page = page;
        all.extend(values(&render(inputs, &state)));
    }
    all
}

fn query_ids(inputs: &ViewInputs, kind: ViewKind, query: &str) -> Vec<i64> {
    matching(inputs, kind, TypeFilter::All, query)
}

// ---------------------------------------------------------------------------
// 1. Default selection + ordering
// ---------------------------------------------------------------------------

#[test]
fn default_selects_newest_and_orders_created_then_id_desc() {
    let inputs = ViewInputs::from_active(vec![
        snap(1, 100, "manual"),
        snap(2, 300, "manual"),
        snap(3, 300, "auto"),
        snap(4, 200, "auto"),
    ]);
    let out = render(&inputs, &ViewState::default());

    // created_at DESC, tie -> id DESC.
    assert_eq!(values(&out), vec![3, 2, 4, 1]);
    assert_eq!(out.kind, ViewKind::All);
    assert_eq!(out.filter, Some(TypeFilter::All));
    assert_eq!(out.query, "");
    // Default selection = newest row.
    assert_eq!(out.selected_id, Some(3));
    assert_eq!(out.selected_index, Some(0));
    assert_eq!(out.selected_filtered_index, Some(0));
    assert_eq!(out.selected_item().map(|i| i.id()), Some(3));

    assert_eq!(out.title_count, 4);
    assert_eq!(out.page_info.page, 0);
    assert_eq!(out.page_info.page_count, 1);
    assert_eq!(out.page_info.page_size, 6);
    assert_eq!(out.page_info.total, 4);
    assert_eq!(out.page_info.start, 0);
    assert_eq!(out.page_info.end, 4);
    assert!(out.page_info.paginated);
    assert_eq!(out.page_info.range_1based(), Some((1, 4)));
    assert!(!out.page_info.has_prev());
    assert!(!out.page_info.has_next());

    assert_eq!(
        out.counts.sidebar,
        SidebarCounts {
            all: 4,
            starred: 0,
            recycle: 0
        }
    );
    assert_eq!(
        out.counts.types,
        TypeCounts {
            all: 4,
            manual: 2,
            auto: 2,
            launch_or_exit: 0
        }
    );
    assert!(!out.has_restore_point);
    assert_eq!(out.restore_point_id, None);
    assert_eq!(out.groups.len(), 1);
    assert_eq!(out.groups[0].start_index, 0);
    assert_eq!(out.groups[0].end_index, 4);
}

// ---------------------------------------------------------------------------
// 2. Pagination: 6 per page, clamps, range
// ---------------------------------------------------------------------------

#[test]
fn pagination_is_six_per_page_and_clamps_out_of_range_pages() {
    let rows: Vec<ViewSnapshot> = (1..=13).map(|id| snap(id, id * 100, "manual")).collect();
    let inputs = ViewInputs::from_active(rows);

    let mut state = ViewState::default();
    let out = render(&inputs, &state);
    assert_eq!(values(&out), vec![13, 12, 11, 10, 9, 8]);
    assert_eq!(out.title_count, 13);
    assert_eq!(out.page_info.page, 0);
    assert_eq!(out.page_info.page_count, 3);
    assert_eq!(out.page_info.page_size, 6);
    assert_eq!(out.page_info.range_1based(), Some((1, 6)));
    assert!(!out.page_info.has_prev());
    assert!(out.page_info.has_next());
    assert_eq!(out.selected_id, Some(13));

    let out = state.apply_action(&inputs, ViewAction::SetPage(1));
    assert_eq!(values(&out), vec![7, 6, 5, 4, 3, 2]);
    assert_eq!(out.page_info.page, 1);
    assert_eq!(out.page_info.range_1based(), Some((7, 12)));
    assert!(out.page_info.has_prev());
    assert!(out.page_info.has_next());
    // Selection moved to the first row of the new page.
    assert_eq!(out.selected_id, Some(7));
    assert_eq!(out.selected_index, Some(0));
    assert_eq!(out.selected_filtered_index, Some(6));

    let out = state.apply_action(&inputs, ViewAction::SetPage(2));
    assert_eq!(values(&out), vec![1]);
    assert_eq!(out.page_info.page, 2);
    assert_eq!(out.page_info.range_1based(), Some((13, 13)));
    assert!(out.page_info.has_prev());
    assert!(!out.page_info.has_next());
    assert_eq!(out.selected_id, Some(1));

    // Out-of-range requests clamp to the last page and are written back.
    let out = state.apply_action(&inputs, ViewAction::SetPage(99));
    assert_eq!(out.page_info.page, 2);
    assert_eq!(state.page, 2);
    assert_eq!(values(&out), vec![1]);
    assert_eq!(out.selected_id, Some(1));

    let out = state.apply_action(&inputs, ViewAction::SetPage(usize::MAX));
    assert_eq!(out.page_info.page, 2);
    assert_eq!(state.page, 2);
    assert_eq!(values(&out), vec![1]);

    // Next on the last page stays on the last page.
    let out = state.apply_action(&inputs, ViewAction::NextPage);
    assert_eq!(out.page_info.page, 2);
    assert_eq!(values(&out), vec![1]);
    assert_eq!(out.selected_id, Some(1));

    // Prev from the last page: selection is no longer visible -> first row.
    let out = state.apply_action(&inputs, ViewAction::PrevPage);
    assert_eq!(out.page_info.page, 1);
    assert_eq!(values(&out), vec![7, 6, 5, 4, 3, 2]);
    assert_eq!(out.selected_id, Some(7));

    // `render` never mutates the state even when the requested page is stale.
    let stale = ViewState {
        page: 99,
        ..ViewState::default()
    };
    let out = render(&inputs, &stale);
    assert_eq!(out.page_info.page, 2);
    assert_eq!(stale.page, 99);

    // Boundary page counts.
    for (count, expected_pages) in [(0usize, 1usize), (1, 1), (6, 1), (7, 2), (12, 2), (13, 3)] {
        let rows: Vec<ViewSnapshot> = (1..=count as i64)
            .map(|id| snap(id, id * 100, "manual"))
            .collect();
        let inputs = ViewInputs::from_active(rows);
        let out = render(&inputs, &ViewState::default());
        assert_eq!(out.page_info.page_count, expected_pages, "count={count}");
        assert_eq!(out.page_info.page, 0, "count={count}");
    }
}

#[test]
fn page_change_keeps_selection_only_when_still_visible() {
    let rows: Vec<ViewSnapshot> = (1..=8).map(|id| snap(id, id * 100, "manual")).collect();
    let inputs = ViewInputs::from_active(rows);

    let mut state = ViewState::default();
    let out = state.reconcile(&inputs);
    assert_eq!(out.selected_id, Some(8));

    // Moving to page 1 drops the page-0 selection and selects the first row there.
    let out = state.apply_action(&inputs, ViewAction::SetPage(1));
    assert_eq!(values(&out), vec![2, 1]);
    assert_eq!(out.selected_id, Some(2));

    // Select the last row on page 1, then go back to page 0.
    assert!(state.select(&inputs, 1));
    assert_eq!(state.selected_id, Some(1));
    let out = state.apply_action(&inputs, ViewAction::SetPage(0));
    assert_eq!(out.selected_id, Some(8), "old selection is not on page 0");
    assert_eq!(out.selected_index, Some(0));

    // A same-page SetPage keeps the selection; NextPage moves to its first row.
    assert!(state.select(&inputs, 6));
    let out = state.apply_action(&inputs, ViewAction::SetPage(0));
    assert_eq!(out.selected_id, Some(6));
    let out = state.apply_action(&inputs, ViewAction::NextPage);
    assert_eq!(out.selected_id, Some(2));
    let out = state.apply_action(&inputs, ViewAction::PrevPage);
    assert_eq!(out.selected_id, Some(8));
}

// ---------------------------------------------------------------------------
// 3. View / filter switching and selection fallback
// ---------------------------------------------------------------------------

#[test]
fn switching_view_and_filter_keeps_visible_selection_else_falls_back_to_first() {
    let active = vec![
        starred(snap(10, 1000, "manual"), true),
        snap(9, 900, "manual"),
        starred(snap(8, 800, "auto"), true),
        snap(7, 700, "launch"),
        starred(snap(6, 600, "exit"), true),
        snap(5, 500, "auto"),
        starred(snap(4, 400, "manual"), true),
        snap(3, 300, "launch"),
        snap(2, 200, "auto"),
    ];
    let rp = rp_snapshot(100, 50);
    let d1 = deleted(snap(20, 40, "auto"), 300);
    let d2 = deleted(snap(21, 30, "manual"), 400);
    let inputs = ViewInputs::new(active, Some(rp), vec![d1, d2]);

    let mut state = ViewState::default();
    let out = state.reconcile(&inputs);
    assert_eq!(values(&out), vec![10, 9, 8, 7, 6, 5]);
    assert_eq!(out.selected_id, Some(10));

    // Select a non-starred row, then switch to Starred: it is not present.
    assert!(state.select(&inputs, 9));
    let out = state.apply_action(&inputs, ViewAction::SetKind(ViewKind::Starred));
    assert_eq!(out.kind, ViewKind::Starred);
    assert_eq!(values(&out), vec![10, 8, 6, 4]);
    assert_eq!(out.selected_id, Some(10));
    assert_eq!(out.filter, Some(TypeFilter::All));
    assert_eq!(out.counts.sidebar.all, 9);
    assert_eq!(out.counts.sidebar.starred, 4);
    assert_eq!(out.counts.sidebar.recycle, 3);
    // Type tabs follow the CURRENT view's complete dataset: in Starred they
    // count the starred active rows (not the full active set).
    assert_eq!(
        out.counts.types,
        TypeCounts {
            all: 4,
            manual: 2,
            auto: 1,
            launch_or_exit: 1
        }
    );
    // `starred_types` is kept as a compatibility alias for the starred-active
    // breakdown; it equals `types` in the Starred view.
    assert_eq!(
        out.counts.starred_types,
        TypeCounts {
            all: 4,
            manual: 2,
            auto: 1,
            launch_or_exit: 1
        }
    );
    assert_eq!(out.counts.types, out.counts.starred_types);

    // Selection that *is* still on the visible page is kept across filter change.
    assert!(state.select(&inputs, 8));
    let out = state.apply_action(&inputs, ViewAction::SetFilter(TypeFilter::All));
    assert_eq!(out.selected_id, Some(8));

    // Starred + Manual: 8 (auto) is filtered out -> first result (10) selected.
    let out = state.apply_action(&inputs, ViewAction::SetFilter(TypeFilter::Manual));
    assert_eq!(values(&out), vec![10, 4]);
    assert_eq!(out.selected_id, Some(10));
    assert_eq!(out.filter, Some(TypeFilter::Manual));
    assert_eq!(out.title_count, 2);
    assert_eq!(
        out.counts.sidebar.starred, 4,
        "sidebar count ignores filter"
    );

    // Back to tab All in Starred: selection 10 is visible -> kept.
    let out = state.apply_action(&inputs, ViewAction::SetFilter(TypeFilter::All));
    assert_eq!(values(&out), vec![10, 8, 6, 4]);
    assert_eq!(out.selected_id, Some(10));

    // Back to All view: 10 is still visible -> kept.
    let out = state.apply_action(&inputs, ViewAction::SetKind(ViewKind::All));
    assert_eq!(out.selected_id, Some(10));
    assert_eq!(out.kind, ViewKind::All);

    // All + Manual: [10, 9, 4]; selecting 9 then switching to Auto forces fallback.
    let out = state.apply_action(&inputs, ViewAction::SetFilter(TypeFilter::Manual));
    assert_eq!(values(&out), vec![10, 9, 4]);
    assert_eq!(out.selected_id, Some(10));
    assert!(state.select(&inputs, 9));
    let out = state.apply_action(&inputs, ViewAction::SetFilter(TypeFilter::Auto));
    assert_eq!(values(&out), vec![8, 5, 2]);
    assert_eq!(out.selected_id, Some(8));

    // Entering Recycle ignores the type filter and selects the pinned RP first.
    let out = state.apply_action(&inputs, ViewAction::SetKind(ViewKind::Recycle));
    assert_eq!(out.kind, ViewKind::Recycle);
    assert_eq!(out.filter, None);
    assert_eq!(values(&out), vec![100, 21, 20]);
    assert_eq!(out.selected_id, Some(100));
    assert_eq!(out.selected_index, Some(0));
    assert_eq!(out.title_count, 3);
    assert!(out.groups.is_empty());
    assert!(out.has_restore_point);
    assert_eq!(out.restore_point_id, Some(100));

    // Type filter is ignored in Recycle (no tabs there) but is remembered.
    let out = state.apply_action(&inputs, ViewAction::SetFilter(TypeFilter::Manual));
    assert_eq!(out.filter, None);
    assert_eq!(values(&out), vec![100, 21, 20]);
    assert_eq!(out.selected_id, Some(100));
    // Recycle has no type tabs: `types` is the empty/zero breakdown there.
    assert_eq!(out.counts.types, TypeCounts::default());
    // Sidebar counts and the compatibility starred breakdown stay full-dataset.
    assert_eq!(out.counts.sidebar.all, 9);
    assert_eq!(out.counts.sidebar.starred, 4);
    assert_eq!(out.counts.sidebar.recycle, 3);
    assert_eq!(
        out.counts.starred_types,
        TypeCounts {
            all: 4,
            manual: 2,
            auto: 1,
            launch_or_exit: 1
        }
    );

    // Returning to All restores the remembered Manual tab; RP selection is
    // no longer visible -> first manual row (10) is selected. Page reset to 0.
    let out = state.apply_action(&inputs, ViewAction::SetKind(ViewKind::All));
    assert_eq!(out.filter, Some(TypeFilter::Manual));
    assert_eq!(values(&out), vec![10, 9, 4]);
    assert_eq!(out.selected_id, Some(10));
    assert_eq!(out.page_info.page, 0);
    // Back in All, `types` again covers the full active set.
    assert_eq!(
        out.counts.types,
        TypeCounts {
            all: 9,
            manual: 3,
            auto: 3,
            launch_or_exit: 3
        }
    );
}

// ---------------------------------------------------------------------------
// 4. Search: note / title / case
// ---------------------------------------------------------------------------

#[test]
fn search_matches_note_and_title_case_insensitively() {
    let mut row1 = snap(1, 100, "manual");
    row1.title = "定时备份".into();
    row1.note = "Boss 战前准备".into();
    // Category `launch` (not `auto`): the category label `定时备份` must not
    // accidentally match this row; only its title should.
    let mut row2 = snap(2, 200, "launch");
    row2.title = "Alice's Quest".into();
    let mut row3 = snap(3, 300, "auto");
    row3.title = "定时备份".into();
    row3.note = "   ".into(); // whitespace-only note -> falls back to title
    let inputs = ViewInputs::from_active(vec![row1, row2, row3]);

    let out = render(&inputs, &ViewState::default());
    assert_eq!(values(&out), vec![3, 2, 1]);
    // Note wins the display title; whitespace-only note falls back to title.
    assert_eq!(out.items[0].display_title, "定时备份");
    assert_eq!(out.items[1].display_title, "Alice's Quest");
    assert_eq!(out.items[2].display_title, "Boss 战前准备");

    // Note match, case-insensitive.
    assert_eq!(query_ids(&inputs, ViewKind::All, "boss"), vec![1]);
    assert_eq!(query_ids(&inputs, ViewKind::All, "BOSS 战前"), vec![1]);
    assert_eq!(query_ids(&inputs, ViewKind::All, "准备"), vec![1]);
    // Title match, case-insensitive.
    assert_eq!(query_ids(&inputs, ViewKind::All, "alice"), vec![2]);
    assert_eq!(query_ids(&inputs, ViewKind::All, "ALICE'S QUEST"), vec![2]);
    // Both rows whose title is 定时备份 match, even the one with a note.
    assert_eq!(query_ids(&inputs, ViewKind::All, "定时备份"), vec![3, 1]);

    // Query is trimmed; whitespace-only query = everything.
    assert_eq!(query_ids(&inputs, ViewKind::All, "  boss  "), vec![1]);
    assert_eq!(query_ids(&inputs, ViewKind::All, "   "), vec![3, 2, 1]);
    assert_eq!(query_ids(&inputs, ViewKind::All, ""), vec![3, 2, 1]);

    // Selection: the query keeps the selected row when it is still visible.
    let mut state = ViewState::default();
    state.reconcile(&inputs);
    assert!(state.select(&inputs, 1));
    let out = state.apply_action(&inputs, ViewAction::SetQuery("boss".into()));
    assert_eq!(values(&out), vec![1]);
    assert_eq!(out.selected_id, Some(1));
    assert_eq!(out.title_count, 1);
    // No result -> empty state, no ghost selection, counts stay full.
    let out = state.apply_action(&inputs, ViewAction::SetQuery("不存在的内容".into()));
    assert!(out.is_empty());
    assert_eq!(out.selected_id, None);
    assert_eq!(out.selected_index, None);
    assert_eq!(out.selected_filtered_index, None);
    assert_eq!(out.title_count, 0);
    assert_eq!(out.counts.sidebar.all, 3);
    assert!(out.is_empty_due_to_search());
    // ClearSearch restores every row; page resets if it was not 0.
    let out = state.apply_action(&inputs, ViewAction::ClearSearch);
    assert_eq!(values(&out), vec![3, 2, 1]);
    assert_eq!(out.title_count, 3);
}

// ---------------------------------------------------------------------------
// 5. Search: character, location, aliases
// ---------------------------------------------------------------------------

#[test]
fn search_matches_character_location_and_aliases_case_insensitively() {
    let mut row1 = snap(1, 100, "manual");
    row1.char_name = Some("梅琳娜".into());
    row1.location_name = Some("史东薇尔城".into());
    row1.location_aliases = Some("风暴城, Stormveil Castle".into());
    let mut row2 = snap(2, 200, "auto");
    row2.char_name = Some("菈妮".into());
    row2.location_name = Some("利耶尼亚".into());
    let mut row3 = snap(3, 300, "auto");
    row3.char_name = Some("梅琳娜".into());
    row3.location_name = Some("圆桌厅堂".into());
    row3.location_aliases = Some("Roundtable Hold".into());
    let inputs = ViewInputs::from_active(vec![row1, row2, row3]);

    assert_eq!(query_ids(&inputs, ViewKind::All, "梅琳娜"), vec![3, 1]);
    assert_eq!(query_ids(&inputs, ViewKind::All, "菈妮"), vec![2]);
    assert_eq!(query_ids(&inputs, ViewKind::All, "史东薇尔"), vec![1]);
    // Location alias, including a Boss alias.
    assert_eq!(query_ids(&inputs, ViewKind::All, "风暴城"), vec![1]);
    assert_eq!(query_ids(&inputs, ViewKind::All, "stormveil"), vec![1]);
    assert_eq!(
        query_ids(&inputs, ViewKind::All, "STORMVEIL CASTLE"),
        vec![1]
    );
    assert_eq!(query_ids(&inputs, ViewKind::All, "roundtable"), vec![3]);
    assert_eq!(query_ids(&inputs, ViewKind::All, "利耶尼亚"), vec![2]);
    assert_eq!(query_ids(&inputs, ViewKind::All, "圆桌"), vec![3]);
    assert_eq!(
        query_ids(&inputs, ViewKind::All, "不存在的角色"),
        Vec::<i64>::new()
    );
    assert_eq!(
        query_ids(&inputs, ViewKind::All, "风暴城, stormveil castle"),
        vec![1]
    );
}

// ---------------------------------------------------------------------------
// 6. Search: #seq / bare numbers / seq_num == 0
// ---------------------------------------------------------------------------

#[test]
fn search_sequence_hash_prefix_bare_exact_and_zero_excluded() {
    let mut a = snap(1, 100, "manual");
    a.title = "甲".into();
    a.seq_num = 12;
    let mut b = snap(2, 200, "auto");
    b.title = "乙".into();
    b.seq_num = 120;
    let mut c = snap(3, 300, "launch");
    c.title = "丙".into();
    c.seq_num = 5;
    let mut d = snap(4, 400, "manual");
    d.title = "未编号".into();
    d.seq_num = 0;
    let mut e = snap(5, 500, "manual");
    e.title = "丁".into();
    e.seq_num = 1;
    let inputs = ViewInputs::from_active(vec![a, b, c, d, e]);

    // `#<digits>` is a prefix match on `#seq`.
    assert_eq!(
        query_ids(&inputs, ViewKind::All, "#12"),
        vec![2, 1],
        "#12 matches #12 and #120"
    );
    assert_eq!(query_ids(&inputs, ViewKind::All, "#120"), vec![2]);
    assert_eq!(
        query_ids(&inputs, ViewKind::All, "#1"),
        vec![5, 2, 1],
        "#1 matches #1, #12, #120"
    );
    assert_eq!(query_ids(&inputs, ViewKind::All, "#5"), vec![3]);

    // Bare digits are an exact `seq_num` match (old `String(seq) == q` rule).
    assert_eq!(
        query_ids(&inputs, ViewKind::All, "12"),
        vec![1],
        "bare 12 must not match #120"
    );
    assert_eq!(query_ids(&inputs, ViewKind::All, "5"), vec![3]);
    assert_eq!(
        query_ids(&inputs, ViewKind::All, "1"),
        vec![5],
        "bare 1 must not match #12/#120"
    );
    assert_eq!(query_ids(&inputs, ViewKind::All, "120"), vec![2]);
    assert_eq!(query_ids(&inputs, ViewKind::All, "999"), Vec::<i64>::new());

    // seq_num == 0 never matches a sequence query.
    assert_eq!(query_ids(&inputs, ViewKind::All, "#0"), Vec::<i64>::new());
    assert_eq!(query_ids(&inputs, ViewKind::All, "0"), Vec::<i64>::new());
    assert_eq!(query_ids(&inputs, ViewKind::All, "#000"), Vec::<i64>::new());
    // Malformed sequence queries fall through to text search only.
    assert_eq!(query_ids(&inputs, ViewKind::All, "#"), Vec::<i64>::new());
    assert_eq!(query_ids(&inputs, ViewKind::All, "#12x"), Vec::<i64>::new());
    assert_eq!(query_ids(&inputs, ViewKind::All, "##12"), Vec::<i64>::new());

    // A sequence query finds the row even when it sorts beyond page 0.
    assert_eq!(query_ids(&inputs, ViewKind::All, "#5"), vec![3]);
}

// ---------------------------------------------------------------------------
// 7. Search: local date/time (loose, no `now`)
// ---------------------------------------------------------------------------

#[test]
fn search_matches_local_dates_and_times_loosely_across_day_boundaries() {
    let mut morning = snap(2, local_ts(2026, 12, 18, 9, 5, 0), "manual");
    morning.title = "早晨".into();
    let mut noon = snap(1, local_ts(2026, 12, 18, 12, 34, 0), "manual");
    noon.title = "午间".into();
    let mut next_day = snap(3, local_ts(2026, 12, 19, 0, 1, 0), "auto");
    next_day.title = "跨天".into();
    let mut old_year = snap(4, local_ts(2025, 1, 5, 23, 59, 0), "auto");
    old_year.title = "旧年".into();
    let inputs = ViewInputs::from_active(vec![morning, noon, next_day, old_year]);
    // created_at DESC: 12-19 00:01, 12-18 12:34, 12-18 09:05, 2025-01-05 23:59.
    assert_eq!(
        values(&render(&inputs, &ViewState::default())),
        vec![3, 1, 2, 4]
    );

    // Chinese / dashed / slashed / dotted full dates.
    for query in [
        "2026年12月18日",
        "2026年12月18号",
        "2026-12-18",
        "2026/12/18",
        "2026.12.18",
        "20261218",
    ] {
        let expected = if query.contains('号') {
            Vec::<i64>::new()
        } else {
            vec![1, 2]
        };
        assert_eq!(
            query_ids(&inputs, ViewKind::All, query),
            expected,
            "query={query}"
        );
    }
    // Month-day and month-only (loose) forms.
    assert_eq!(query_ids(&inputs, ViewKind::All, "12月18日"), vec![1, 2]);
    assert_eq!(query_ids(&inputs, ViewKind::All, "12-18"), vec![1, 2]);
    assert_eq!(query_ids(&inputs, ViewKind::All, "2026-12"), vec![3, 1, 2]);
    assert_eq!(
        query_ids(&inputs, ViewKind::All, "2026年12月"),
        vec![3, 1, 2]
    );
    // Year-only and unpadded month/day.
    assert_eq!(query_ids(&inputs, ViewKind::All, "2026"), vec![3, 1, 2]);
    assert_eq!(query_ids(&inputs, ViewKind::All, "2025"), vec![4]);
    assert_eq!(query_ids(&inputs, ViewKind::All, "2025年1月5日"), vec![4]);
    assert_eq!(query_ids(&inputs, ViewKind::All, "2025-1-5"), vec![4]);
    assert_eq!(query_ids(&inputs, ViewKind::All, "1月5日"), vec![4]);
    assert_eq!(query_ids(&inputs, ViewKind::All, "20250105"), vec![4]);

    // Calendar day boundary: 00:01 on 12-19 is NOT on 12-18 in local time.
    assert_eq!(query_ids(&inputs, ViewKind::All, "2026-12-19"), vec![3]);
    assert_eq!(query_ids(&inputs, ViewKind::All, "2026-12-18"), vec![1, 2]);

    // Time-only (zero padded, unpadded hour, seconds, full-width colon).
    assert_eq!(query_ids(&inputs, ViewKind::All, "12:34"), vec![1]);
    assert_eq!(query_ids(&inputs, ViewKind::All, "09:05"), vec![2]);
    assert_eq!(query_ids(&inputs, ViewKind::All, "9:05"), vec![2]);
    assert_eq!(query_ids(&inputs, ViewKind::All, "00:01"), vec![3]);
    assert_eq!(query_ids(&inputs, ViewKind::All, "12：34"), vec![1]);
    assert_eq!(query_ids(&inputs, ViewKind::All, "23:59:00"), vec![4]);

    // Combined date + time.
    assert_eq!(
        query_ids(&inputs, ViewKind::All, "2026-12-18 12:34"),
        vec![1]
    );
    assert_eq!(
        query_ids(&inputs, ViewKind::All, "2026年12月18日 12:34"),
        vec![1]
    );
    assert_eq!(
        query_ids(&inputs, ViewKind::All, "2026-12-18 09:05"),
        vec![2]
    );
    assert_eq!(
        query_ids(&inputs, ViewKind::All, "2026-12-18T12:34"),
        vec![1]
    );

    // Weekday labels (2026-12-18 is a Friday, 12-19 Saturday, 2025-01-05 Sunday).
    assert_eq!(query_ids(&inputs, ViewKind::All, "周五"), vec![1, 2]);
    assert_eq!(query_ids(&inputs, ViewKind::All, "星期六"), vec![3]);
    assert_eq!(query_ids(&inputs, ViewKind::All, "周日"), vec![4]);

    // Bare short numbers are sequence queries, not dates: 12/34/18/19/05 must
    // not match the calendar/time tokens (no row has these seq numbers).
    for query in ["12", "34", "18", "19", "05"] {
        assert_eq!(
            query_ids(&inputs, ViewKind::All, query),
            Vec::<i64>::new(),
            "bare short number {query} must not match dates/times"
        );
    }

    // Searching by date never changes the full-dataset counts.
    let out = render(
        &inputs,
        &ViewState {
            query: "2026-12-18".into(),
            ..ViewState::default()
        },
    );
    assert_eq!(out.title_count, 2);
    assert_eq!(out.counts.sidebar.all, 4);
    assert_eq!(out.counts.types.all, 4);
    assert_eq!(out.selected_id, Some(1));
}

// ---------------------------------------------------------------------------
// 7b. Search: date/time short forms are boundary-aware (collision regression)
// ---------------------------------------------------------------------------

#[test]
fn search_date_short_forms_are_boundary_aware_and_collision_safe() {
    // Deliberately colliding month/day/hour neighbours: Jan 5 vs Nov 5 vs
    // Jan 15, Dec 1 vs Dec 10/11/20, Oct/Nov/Dec vs Jan, 01:02 vs 01:20 vs
    // 11:20. All timestamps are local, so the assertions are TZ independent.
    let rows = vec![
        snap(1, local_ts(2026, 1, 5, 10, 0, 0), "manual"), // Jan 5
        snap(2, local_ts(2026, 11, 5, 10, 0, 0), "manual"), // Nov 5
        snap(3, local_ts(2026, 1, 15, 10, 0, 0), "manual"), // Jan 15
        snap(4, local_ts(2026, 12, 1, 10, 0, 0), "manual"), // Dec 1
        snap(5, local_ts(2026, 12, 10, 10, 0, 0), "manual"), // Dec 10
        snap(6, local_ts(2026, 10, 8, 10, 0, 0), "manual"), // Oct 8
        snap(7, local_ts(2026, 2, 5, 14, 20, 0), "manual"), // Feb 5, 14:20
        snap(8, local_ts(2026, 12, 20, 1, 20, 0), "manual"), // Dec 20, 01:20
        snap(9, local_ts(2026, 11, 20, 11, 20, 0), "manual"), // Nov 20, 11:20
        snap(10, local_ts(2026, 1, 1, 8, 0, 0), "manual"), // Jan 1
        snap(11, local_ts(2026, 11, 1, 10, 0, 0), "manual"), // Nov 1
        snap(12, local_ts(2026, 1, 10, 10, 0, 0), "manual"), // Jan 10
        snap(13, local_ts(2026, 6, 6, 1, 2, 0), "manual"), // Jun 6, 01:02
        snap(14, local_ts(2026, 12, 11, 10, 0, 0), "manual"), // Dec 11
    ];
    let inputs = ViewInputs::from_active(rows);

    // created_at DESC full ordering (sanity for the expected lists below).
    assert_eq!(
        query_ids(&inputs, ViewKind::All, ""),
        vec![8, 14, 5, 4, 9, 2, 11, 6, 13, 7, 3, 12, 1, 10]
    );

    // --- `1月5日` must not hit 11月5日 or 1月15日. ---
    assert_eq!(query_ids(&inputs, ViewKind::All, "1月5日"), vec![1]);
    assert_eq!(query_ids(&inputs, ViewKind::All, "11月5日"), vec![2]);
    assert_eq!(query_ids(&inputs, ViewKind::All, "1月15日"), vec![3]);
    assert_eq!(query_ids(&inputs, ViewKind::All, "2026年1月5日"), vec![1]);
    assert_eq!(query_ids(&inputs, ViewKind::All, "2026年1月15日"), vec![3]);

    // Month-only queries: January is not November/December; February is not December.
    assert_eq!(
        query_ids(&inputs, ViewKind::All, "1月"),
        vec![3, 12, 1, 10],
        "1月 must only be January rows"
    );
    assert_eq!(query_ids(&inputs, ViewKind::All, "2月"), vec![7]);
    assert_eq!(query_ids(&inputs, ViewKind::All, "11月"), vec![9, 2, 11]);
    assert_eq!(query_ids(&inputs, ViewKind::All, "12月"), vec![8, 14, 5, 4]);
    assert_eq!(
        query_ids(&inputs, ViewKind::All, "2026年1月"),
        vec![3, 12, 1, 10]
    );
    assert_eq!(
        query_ids(&inputs, ViewKind::All, "2026年12月"),
        vec![8, 14, 5, 4]
    );

    // --- `12-1` must hit Dec 1 only, not Dec 10/11/20. ---
    assert_eq!(query_ids(&inputs, ViewKind::All, "12-1"), vec![4]);
    assert_eq!(query_ids(&inputs, ViewKind::All, "12-10"), vec![5]);
    assert_eq!(query_ids(&inputs, ViewKind::All, "12-11"), vec![14]);
    assert_eq!(query_ids(&inputs, ViewKind::All, "12-20"), vec![8]);
    assert_eq!(query_ids(&inputs, ViewKind::All, "12/1"), vec![4]);
    assert_eq!(query_ids(&inputs, ViewKind::All, "12.1"), vec![4]);
    // Unpadded full dates keep working and do not prefix-match their neighbours.
    assert_eq!(query_ids(&inputs, ViewKind::All, "2026-12-1"), vec![4]);
    assert_eq!(query_ids(&inputs, ViewKind::All, "2026-12-10"), vec![5]);
    assert_eq!(query_ids(&inputs, ViewKind::All, "2026-12-11"), vec![14]);

    // `1-1` hits Jan 1 only: not Jan 10/15, not Nov 1.
    assert_eq!(query_ids(&inputs, ViewKind::All, "1-1"), vec![10]);
    assert_eq!(query_ids(&inputs, ViewKind::All, "1/1"), vec![10]);
    assert_eq!(query_ids(&inputs, ViewKind::All, "1.1"), vec![10]);
    assert_eq!(query_ids(&inputs, ViewKind::All, "1-10"), vec![12]);
    assert_eq!(query_ids(&inputs, ViewKind::All, "1-15"), vec![3]);
    assert_eq!(query_ids(&inputs, ViewKind::All, "1-5"), vec![1]);
    assert_eq!(query_ids(&inputs, ViewKind::All, "1/5"), vec![1]);
    assert_eq!(query_ids(&inputs, ViewKind::All, "1.5"), vec![1]);

    // --- `2026-1` must hit January 2026 only, not Oct/Nov/Dec 2026. ---
    assert_eq!(
        query_ids(&inputs, ViewKind::All, "2026-1"),
        vec![3, 12, 1, 10]
    );
    assert_eq!(query_ids(&inputs, ViewKind::All, "2026-10"), vec![6]);
    assert_eq!(query_ids(&inputs, ViewKind::All, "2026-11"), vec![9, 2, 11]);
    assert_eq!(
        query_ids(&inputs, ViewKind::All, "2026-12"),
        vec![8, 14, 5, 4]
    );
    assert_eq!(query_ids(&inputs, ViewKind::All, "2026-1-5"), vec![1]);
    assert_eq!(query_ids(&inputs, ViewKind::All, "2026-1-15"), vec![3]);
    assert_eq!(query_ids(&inputs, ViewKind::All, "2026-1-10"), vec![12]);
    assert_eq!(query_ids(&inputs, ViewKind::All, "2026-1-1"), vec![10]);
    assert_eq!(query_ids(&inputs, ViewKind::All, "2026-1-05"), vec![1]);
    // The same unpadded / padded full dates work with `/` and `.` separators.
    assert_eq!(query_ids(&inputs, ViewKind::All, "2026/1/5"), vec![1]);
    assert_eq!(query_ids(&inputs, ViewKind::All, "2026.1.5"), vec![1]);
    assert_eq!(query_ids(&inputs, ViewKind::All, "2026/01/15"), vec![3]);
    assert_eq!(query_ids(&inputs, ViewKind::All, "2026.01.15"), vec![3]);
    assert_eq!(
        query_ids(&inputs, ViewKind::All, "2026/1"),
        vec![3, 12, 1, 10]
    );
    assert_eq!(
        query_ids(&inputs, ViewKind::All, "2026.1"),
        vec![3, 12, 1, 10]
    );
    // Year-only forms still match every 2026 row.
    assert_eq!(
        query_ids(&inputs, ViewKind::All, "2026年"),
        query_ids(&inputs, ViewKind::All, "")
    );
    assert_eq!(
        query_ids(&inputs, ViewKind::All, "2026"),
        query_ids(&inputs, ViewKind::All, "")
    );

    // --- Short time forms: `1:2` is 01:02, never 01:20/11:20. ---
    assert_eq!(query_ids(&inputs, ViewKind::All, "1:2"), vec![13]);
    assert_eq!(query_ids(&inputs, ViewKind::All, "01:02"), vec![13]);
    assert_eq!(query_ids(&inputs, ViewKind::All, "1:20"), vec![8]);
    assert_eq!(query_ids(&inputs, ViewKind::All, "01:20"), vec![8]);
    assert_eq!(query_ids(&inputs, ViewKind::All, "11:20"), vec![9]);
    assert_eq!(query_ids(&inputs, ViewKind::All, "14:20"), vec![7]);

    // Date + time combinations use all fields (no boundary bleed).
    assert_eq!(
        query_ids(&inputs, ViewKind::All, "2026-12-1 10:00"),
        vec![4]
    );
    assert_eq!(
        query_ids(&inputs, ViewKind::All, "2026-12-10 10:00"),
        vec![5]
    );
    assert_eq!(
        query_ids(&inputs, ViewKind::All, "12-1 10:00"),
        vec![4],
        "month-day + time must not bleed into 12-10"
    );
    assert_eq!(query_ids(&inputs, ViewKind::All, "12-10 10:00"), vec![5]);
    assert_eq!(
        query_ids(&inputs, ViewKind::All, "2026-12-20 01:20:00"),
        vec![8]
    );
    assert_eq!(query_ids(&inputs, ViewKind::All, "2026-1-5 10:00"), vec![1]);
    assert_eq!(
        query_ids(&inputs, ViewKind::All, "2026-1-15 10:00"),
        vec![3]
    );
    // Combined Chinese date + time without a space also resolves exactly.
    assert_eq!(
        query_ids(&inputs, ViewKind::All, "2026年12月1日10:00"),
        vec![4]
    );
    // Wrong time on a matching date yields nothing.
    assert_eq!(
        query_ids(&inputs, ViewKind::All, "2026-12-1 11:00"),
        Vec::<i64>::new()
    );

    // The full list is 14 rows, so the `query_ids` helper really walked pages.
    let out = render(
        &inputs,
        &ViewState {
            query: "2026-1".into(),
            ..ViewState::default()
        },
    );
    assert_eq!(out.title_count, 4);
    assert_eq!(out.page_info.page_count, 1);
    assert_eq!(out.counts.sidebar.all, 14);
    assert_eq!(out.counts.types.all, 14);
    assert_eq!(out.selected_id, Some(3));
}

// ---------------------------------------------------------------------------
// 8. Search: category labels + 已删除
// ---------------------------------------------------------------------------

#[test]
fn search_matches_category_labels_and_deleted_state() {
    let active = vec![
        snap(1, 600, "manual"),
        snap(2, 500, "auto"),
        snap(3, 400, "launch"),
        snap(4, 300, "exit"),
        snap(5, 200, "manual"),
    ];
    let rp = rp_snapshot(20, 100);
    let d_auto = deleted(snap(30, 90, "auto"), 900);
    let d_old_rp = deleted(rp_snapshot(31, 80), 800);
    let deleted_rows = vec![d_auto, d_old_rp];
    let inputs = ViewInputs::new(active, Some(rp), deleted_rows);

    // Main view: category labels of active rows.
    assert_eq!(query_ids(&inputs, ViewKind::All, "手动"), vec![1, 5]);
    assert_eq!(query_ids(&inputs, ViewKind::All, "手动保存"), vec![1, 5]);
    assert_eq!(query_ids(&inputs, ViewKind::All, "定时"), vec![2]);
    assert_eq!(query_ids(&inputs, ViewKind::All, "定时备份"), vec![2]);
    assert_eq!(query_ids(&inputs, ViewKind::All, "启动"), vec![3]);
    assert_eq!(query_ids(&inputs, ViewKind::All, "进游戏"), vec![3]);
    assert_eq!(query_ids(&inputs, ViewKind::All, "退出"), vec![4]);
    assert_eq!(query_ids(&inputs, ViewKind::All, "退游戏"), vec![4]);
    // English category names, case-insensitive.
    assert_eq!(query_ids(&inputs, ViewKind::All, "MANUAL"), vec![1, 5]);
    assert_eq!(query_ids(&inputs, ViewKind::All, "Auto"), vec![2]);
    assert_eq!(query_ids(&inputs, ViewKind::All, "launch"), vec![3]);
    assert_eq!(query_ids(&inputs, ViewKind::All, "EXIT"), vec![4]);
    // Restore points and deleted rows are not in the main view.
    assert_eq!(
        query_ids(&inputs, ViewKind::All, "还原点"),
        Vec::<i64>::new()
    );
    assert_eq!(
        query_ids(&inputs, ViewKind::All, "已删除"),
        Vec::<i64>::new()
    );
    // Launch tab labels do not leak into exit rows and vice versa.
    assert!(!query_ids(&inputs, ViewKind::All, "启动").contains(&4));
    assert!(!query_ids(&inputs, ViewKind::All, "退出").contains(&3));

    // Recycle view: 还原点 label matches the pinned RP and the demoted old RP.
    assert_eq!(
        query_ids(&inputs, ViewKind::Recycle, "还原点"),
        vec![20, 31]
    );
    assert_eq!(
        query_ids(&inputs, ViewKind::Recycle, "还原前保护"),
        vec![20, 31]
    );
    assert_eq!(query_ids(&inputs, ViewKind::Recycle, "保护"), vec![20, 31]);
    // 已删除 label matches only deleted rows (not the pinned active RP).
    assert_eq!(
        query_ids(&inputs, ViewKind::Recycle, "已删除"),
        vec![30, 31]
    );
    assert_eq!(
        query_ids(&inputs, ViewKind::Recycle, "已删除的快照"),
        vec![30, 31]
    );
    assert_eq!(query_ids(&inputs, ViewKind::Recycle, "定时"), vec![30]);
    assert_eq!(
        query_ids(&inputs, ViewKind::Recycle, "手动"),
        Vec::<i64>::new()
    );
    assert_eq!(
        query_ids(&inputs, ViewKind::Recycle, "已删除 手动"),
        Vec::<i64>::new()
    );

    // Recycle search + counts: title follows query, sidebar stays full.
    let mut state = ViewState::for_view(ViewKind::Recycle);
    let out = state.apply_action(&inputs, ViewAction::SetQuery("已删除".into()));
    assert_eq!(values(&out), vec![30, 31]);
    assert_eq!(out.title_count, 2);
    assert_eq!(out.counts.sidebar.recycle, 3);
    assert!(out.has_restore_point);
    assert_eq!(out.selected_id, Some(30));

    let out = state.apply_action(&inputs, ViewAction::SetQuery("还原点".into()));
    assert_eq!(values(&out), vec![20, 31]);
    assert_eq!(out.selected_id, Some(20));
    assert_eq!(out.selected_index, Some(0));
    assert_eq!(out.title_count, 2);
    assert_eq!(out.counts.sidebar.recycle, 3);
}

// ---------------------------------------------------------------------------
// 9. Starred view scope + exclusion of deleted / pre_restore rows
// ---------------------------------------------------------------------------

#[test]
fn starred_view_contains_only_starred_active_non_restore_point_rows() {
    let active = vec![
        starred(snap(1, 700, "manual"), true),
        starred(snap(2, 600, "auto"), true),
        snap(3, 500, "launch"),
        starred(snap(4, 400, "exit"), true),
        // Defensive inputs: an active restore point and a deleted row smuggled
        // into `active` must never appear in All / Starred.
        starred(rp_snapshot(7, 800), true),
        {
            let mut ghost = snap(8, 750, "manual");
            ghost.starred = true;
            ghost.deleted = true;
            ghost.deleted_at = 100;
            ghost
        },
    ];
    let deleted_rows = vec![
        deleted(starred(snap(6, 300, "manual"), true), 100),
        deleted(starred(rp_snapshot(9, 250), true), 200),
    ];
    // No explicit restore_point: the active pre_restore row in `active` is the
    // fallback restore-point candidate.
    let inputs = ViewInputs::new(active, None, deleted_rows);

    let all = render(&inputs, &ViewState::default());
    assert_eq!(values(&all), vec![1, 2, 3, 4]);
    assert!(all.items.iter().all(|i| i.section == ItemSection::Snapshot));
    assert_eq!(all.counts.sidebar.all, 4);
    assert_eq!(all.counts.sidebar.starred, 3);
    // Restore point fallback (id 7) + two deleted rows.
    assert_eq!(all.counts.sidebar.recycle, 3);
    assert!(all.has_restore_point);
    assert_eq!(all.restore_point_id, Some(7));
    // All view: `types` covers the full active set (id 1 manual, 2 auto,
    // 3 launch, 4 exit); `starred_types` covers the starred active subset.
    assert_eq!(
        all.counts.types,
        TypeCounts {
            all: 4,
            manual: 1,
            auto: 1,
            launch_or_exit: 2
        }
    );
    assert_eq!(
        all.counts.starred_types,
        TypeCounts {
            all: 3,
            manual: 1,
            auto: 1,
            launch_or_exit: 1
        }
    );

    let mut state = ViewState::for_view(ViewKind::Starred);
    let out = state.reconcile(&inputs);
    assert_eq!(values(&out), vec![1, 2, 4]);
    assert_eq!(out.selected_id, Some(1));
    assert_eq!(out.title_count, 3);
    assert!(out.items.iter().all(|i| i.section == ItemSection::Snapshot));
    assert_eq!(out.filter, Some(TypeFilter::All));
    // Starred view: `types` now equals the starred-active breakdown.
    let starred_breakdown = TypeCounts {
        all: 3,
        manual: 1,
        auto: 1,
        launch_or_exit: 1,
    };
    assert_eq!(out.counts.types, starred_breakdown);
    assert_eq!(out.counts.starred_types, starred_breakdown);

    // Type tabs apply to Starred; the fallback selection is the first result.
    let out = state.apply_action(&inputs, ViewAction::SetFilter(TypeFilter::Manual));
    assert_eq!(values(&out), vec![1]);
    assert_eq!(
        out.counts.types, starred_breakdown,
        "tab counts ignore the active filter"
    );
    let out = state.apply_action(&inputs, ViewAction::SetFilter(TypeFilter::LaunchOrExit));
    assert_eq!(values(&out), vec![4]);
    assert_eq!(out.counts.types, starred_breakdown);
    let out = state.apply_action(&inputs, ViewAction::SetFilter(TypeFilter::Auto));
    assert_eq!(values(&out), vec![2]);
    assert_eq!(out.counts.types, starred_breakdown);
    assert_eq!(out.counts.sidebar.starred, 3);
    assert_eq!(out.counts.sidebar.all, 4);

    // Recycle: pinned fallback RP first, then deleted by deleted_at DESC.
    let recycle = render(&inputs, &ViewState::for_view(ViewKind::Recycle));
    assert_eq!(values(&recycle), vec![7, 9, 6]);
    assert!(recycle.items[0].is_restore_point());
    assert!(recycle.items[1].is_deleted());
    assert!(recycle.items[2].is_deleted());
    assert_eq!(recycle.counts.sidebar.recycle, 3);
    // Recycle has no type tabs: `types` is zero there; sidebar and the legacy
    // `starred_types` breakdown remain full-dataset.
    assert_eq!(recycle.counts.types, TypeCounts::default());
    assert_eq!(recycle.counts.starred_types, starred_breakdown);

    // Deleted rows are excluded from All/Starred even when starred.
    assert!(!query_ids(&inputs, ViewKind::Starred, "已删除").contains(&6));
    assert!(!query_ids(&inputs, ViewKind::Starred, "已删除").contains(&9));
}

// ---------------------------------------------------------------------------
// 10. Recycle ordering: RP pinned, deleted_at DESC, id DESC, deleted_at=0 fallback
// ---------------------------------------------------------------------------

#[test]
fn recycle_pins_active_rp_then_sorts_deleted_by_deleted_at_and_id_desc() {
    let rp = rp_snapshot(100, 1000);
    let deleted_rows = vec![
        deleted(snap(1, 900, "manual"), 500),
        deleted(snap(2, 100, "manual"), 500),
        deleted(snap(3, 800, "auto"), 0), // deleted_at=0 -> fall back to created_at 800
        deleted(snap(4, 1000, "manual"), 400),
        deleted(snap(5, 100, "auto"), 700),
        deleted(snap(6, 200, "launch"), 500), // tie with ids 2 and 1 -> id 6 first
    ];
    let inputs = ViewInputs::new(vec![], Some(rp), deleted_rows);
    let out = render(&inputs, &ViewState::for_view(ViewKind::Recycle));

    // RP always first; then effective deleted_at DESC, tie -> id DESC.
    // 800 (id3) > 700 (id5) > 500 (id6, id2, id1) > 400 (id4).
    assert_eq!(values(&out), vec![100, 3, 5, 6, 2, 1, 4]);
    assert_eq!(out.selected_id, Some(100));
    assert!(out.items[0].is_restore_point());
    assert_eq!(out.items[0].section, ItemSection::RestorePoint);
    assert!(out.items[1..].iter().all(|i| i.is_deleted()));
    assert_eq!(out.counts.sidebar.recycle, 7);
    assert_eq!(out.title_count, 7);

    // Even when the RP is older than every deleted row it stays pinned first.
    let old_rp = rp_snapshot(50, 1);
    let inputs_old = ViewInputs::new(
        vec![],
        Some(old_rp),
        vec![
            deleted(snap(1, 900, "manual"), 900),
            deleted(snap(2, 800, "auto"), 800),
        ],
    );
    let out = render(&inputs_old, &ViewState::for_view(ViewKind::Recycle));
    assert_eq!(values(&out), vec![50, 1, 2]);
}

#[test]
fn recycle_chooses_newest_rp_candidate_when_several_are_fed() {
    // Explicit restore_point is older than an active pre_restore row -> newest wins.
    let explicit = rp_snapshot(90, 900);
    let newest = rp_snapshot(92, 950);
    let older = rp_snapshot(91, 900);
    let inputs = ViewInputs::new(
        vec![older.clone(), newest.clone()],
        Some(explicit.clone()),
        vec![],
    );
    let out = render(&inputs, &ViewState::for_view(ViewKind::Recycle));
    assert_eq!(out.restore_point_id, Some(92));
    assert_eq!(values(&out), vec![92]);
    assert_eq!(out.counts.sidebar.recycle, 1);

    // Same created_at -> higher id wins (created_at DESC, id DESC).
    let tie_inputs = ViewInputs::new(
        vec![rp_snapshot(91, 950)],
        Some(rp_snapshot(90, 950)),
        vec![],
    );
    let out = render(&tie_inputs, &ViewState::for_view(ViewKind::Recycle));
    assert_eq!(out.restore_point_id, Some(91));
    assert_eq!(values(&out), vec![91]);

    // A deleted pre_restore row from `deleted` is never promoted to the pinned RP.
    let deleted_only = ViewInputs::new(vec![], None, vec![deleted(rp_snapshot(41, 500), 600)]);
    let out = render(&deleted_only, &ViewState::for_view(ViewKind::Recycle));
    assert!(!out.has_restore_point);
    assert_eq!(out.restore_point_id, None);
    assert_eq!(values(&out), vec![41]);
    assert!(out.items[0].is_deleted());
    assert!(!out.items[0].is_restore_point());
    assert_eq!(out.counts.sidebar.recycle, 1);
}

// ---------------------------------------------------------------------------
// 11. Recycle: no filter, no pagination, search still applies
// ---------------------------------------------------------------------------

#[test]
fn recycle_has_no_type_filter_and_no_pagination() {
    let active: Vec<ViewSnapshot> = (1..=8).map(|id| snap(id, 1000 + id, "manual")).collect();
    let rp = rp_snapshot(200, 50);
    let deleted_rows: Vec<ViewSnapshot> = (0..8)
        .map(|i| deleted(snap(100 + i, 100 + i, "auto"), 100 + i))
        .collect();
    let inputs = ViewInputs::new(active, Some(rp), deleted_rows);

    let mut state = ViewState::for_view(ViewKind::Recycle);
    let out = state.reconcile(&inputs);
    // 1 RP + 8 deleted, all on the single page, RP first then deleted_at DESC.
    assert_eq!(
        values(&out),
        vec![200, 107, 106, 105, 104, 103, 102, 101, 100]
    );
    assert_eq!(out.items.len(), 9);
    assert_eq!(out.page_info.page, 0);
    assert_eq!(out.page_info.page_count, 1);
    assert_eq!(out.page_info.page_size, 0);
    assert_eq!(out.page_info.total, 9);
    assert_eq!(out.page_info.start, 0);
    assert_eq!(out.page_info.end, 9);
    assert!(!out.page_info.paginated);
    assert_eq!(out.page_info.range_1based(), Some((1, 9)));
    assert!(!out.page_info.has_prev());
    assert!(!out.page_info.has_next());
    assert_eq!(out.filter, None);
    assert!(out.groups.is_empty());
    assert_eq!(out.title_count, 9);
    assert_eq!(out.counts.sidebar.recycle, 9);
    assert_eq!(out.counts.sidebar.all, 8);
    assert_eq!(out.selected_id, Some(200));

    // Type filter is completely ignored in Recycle.
    let out = state.apply_action(&inputs, ViewAction::SetFilter(TypeFilter::Auto));
    assert_eq!(
        values(&out),
        vec![200, 107, 106, 105, 104, 103, 102, 101, 100]
    );
    assert_eq!(out.filter, None);
    assert_eq!(out.title_count, 9);
    assert_eq!(out.counts.sidebar.recycle, 9);

    // Page requests are ignored / clamped to the single page.
    let out = state.apply_action(&inputs, ViewAction::SetPage(3));
    assert_eq!(out.page_info.page, 0);
    assert_eq!(
        values(&out),
        vec![200, 107, 106, 105, 104, 103, 102, 101, 100]
    );
    let out = state.apply_action(&inputs, ViewAction::NextPage);
    assert_eq!(out.page_info.page, 0);
    assert_eq!(values(&out).len(), 9);
    let out = state.apply_action(&inputs, ViewAction::PrevPage);
    assert_eq!(out.page_info.page, 0);
    assert_eq!(values(&out).len(), 9);

    // Search narrows the list + title count, but never the sidebar count.
    let out = state.apply_action(&inputs, ViewAction::SetQuery("已删除".into()));
    assert_eq!(values(&out), vec![107, 106, 105, 104, 103, 102, 101, 100]);
    assert_eq!(out.title_count, 8);
    assert_eq!(out.counts.sidebar.recycle, 9);
    assert!(out.has_restore_point);
    assert_eq!(out.selected_id, Some(107));

    // Clearing the query keeps the selection because it is still visible.
    let out = state.apply_action(&inputs, ViewAction::ClearSearch);
    assert_eq!(values(&out).len(), 9);
    assert_eq!(out.selected_id, Some(107));
    assert_eq!(out.selected_index, Some(1));

    // Query matching only the RP.
    let out = state.apply_action(&inputs, ViewAction::SetQuery("还原点".into()));
    assert_eq!(values(&out), vec![200]);
    assert_eq!(out.title_count, 1);
    assert_eq!(out.counts.sidebar.recycle, 9);
    assert_eq!(out.selected_id, Some(200));
    let out = state.apply_action(&inputs, ViewAction::ClearSearch);
    assert_eq!(out.selected_id, Some(200));

    // Empty recycle bin: no selection, still one empty page.
    let empty = ViewInputs::default();
    let out = render(&empty, &ViewState::for_view(ViewKind::Recycle));
    assert!(out.is_empty());
    assert_eq!(out.selected_id, None);
    assert_eq!(out.page_info.page_count, 1);
    assert_eq!(out.page_info.page_size, 0);
    assert!(!out.page_info.paginated);
    assert_eq!(out.page_info.range_1based(), None);
    assert!(!out.has_restore_point);
    assert_eq!(out.counts.sidebar.recycle, 0);
}

// ---------------------------------------------------------------------------
// 12. Old (demoted) restore points in the deleted section
// ---------------------------------------------------------------------------

#[test]
fn old_restore_point_in_deleted_is_a_deleted_row_sorted_by_deleted_at() {
    let rp = rp_snapshot(50, local_ts(2026, 12, 18, 10, 0, 0));
    let mut d_normal = snap(30, local_ts(2026, 12, 12, 10, 0, 0), "manual");
    d_normal.deleted = true;
    d_normal.deleted_at = local_ts(2026, 12, 13, 12, 0, 0);
    let mut d_old_rp_41 = rp_snapshot(41, local_ts(2026, 12, 9, 10, 0, 0));
    d_old_rp_41.deleted = true;
    d_old_rp_41.deleted_at = local_ts(2026, 12, 11, 12, 0, 0);
    let mut d_old_rp_40 = rp_snapshot(40, local_ts(2026, 12, 8, 10, 0, 0));
    d_old_rp_40.deleted = true;
    d_old_rp_40.deleted_at = local_ts(2026, 12, 10, 12, 0, 0);
    let inputs = ViewInputs::new(
        vec![],
        Some(rp),
        vec![d_old_rp_40, d_normal, d_old_rp_41.clone()],
    );

    let out = render(&inputs, &ViewState::for_view(ViewKind::Recycle));
    // RP 50 pinned; deleted sorted by deleted_at DESC: 30 (12-13), 41 (12-11), 40 (12-10).
    assert_eq!(values(&out), vec![50, 30, 41, 40]);
    assert_eq!(out.title_count, 4);
    assert_eq!(out.counts.sidebar.recycle, 4);
    assert_eq!(out.selected_id, Some(50));

    // The demoted old RP is rendered as an ordinary deleted row.
    let old_rp_item = &out.items[2];
    assert_eq!(old_rp_item.id(), 41);
    assert_eq!(old_rp_item.section, ItemSection::Deleted);
    assert!(old_rp_item.is_deleted());
    assert!(!old_rp_item.is_restore_point());
    assert_eq!(old_rp_item.snapshot.category, "pre_restore");
    assert_eq!(old_rp_item.display_title, "还原前自动保护");
    // Deleted rows expose their effective deletion date (used by the detail
    // "已删除的快照" label); the pinned RP does not.
    assert_eq!(old_rp_item.deleted_date_key.as_deref(), Some("2026-12-11"));
    assert_eq!(
        old_rp_item.deleted_date_label.as_deref(),
        Some("2026年12月11日")
    );
    assert_eq!(
        out.items[1].deleted_date_label.as_deref(),
        Some("2026年12月13日")
    );
    assert_eq!(out.items[0].deleted_date_label, None);

    // Old RP sequence is 0: `#0`/`#40`/`40` never match it as a sequence.
    assert_eq!(
        query_ids(&inputs, ViewKind::Recycle, "#0"),
        Vec::<i64>::new()
    );
    assert_eq!(
        query_ids(&inputs, ViewKind::Recycle, "#40"),
        Vec::<i64>::new()
    );
    assert_eq!(
        query_ids(&inputs, ViewKind::Recycle, "40"),
        Vec::<i64>::new()
    );
    // ... but it is still findable by its title / label / dates.
    assert_eq!(
        query_ids(&inputs, ViewKind::Recycle, "还原点"),
        vec![50, 41, 40]
    );
    assert_eq!(
        query_ids(&inputs, ViewKind::Recycle, "已删除"),
        vec![30, 41, 40]
    );
    assert_eq!(
        query_ids(&inputs, ViewKind::Recycle, "2026-12-11"),
        vec![41]
    );
    assert_eq!(
        query_ids(&inputs, ViewKind::Recycle, "2026-12-09"),
        vec![41]
    );
    assert_eq!(
        query_ids(&inputs, ViewKind::Recycle, "2026-12-13"),
        vec![30]
    );
    // Search can use the deleted_at date even though created_at differs.
    assert_eq!(
        query_ids(&inputs, ViewKind::Recycle, "2026-12-12"),
        vec![30]
    );
    assert_eq!(
        query_ids(&inputs, ViewKind::Recycle, "2026-12-18"),
        vec![50]
    );

    // The old RP never leaks into the main views even if someone marks it starred.
    let mut starred_old_rp = d_old_rp_41.clone();
    starred_old_rp.starred = true;
    let inputs2 = ViewInputs::new(
        vec![],
        Some(rp_snapshot(50, 100)),
        vec![starred_old_rp, deleted(snap(30, 90, "manual"), 200)],
    );
    assert_eq!(query_ids(&inputs2, ViewKind::All, ""), Vec::<i64>::new());
    assert_eq!(
        query_ids(&inputs2, ViewKind::Starred, ""),
        Vec::<i64>::new()
    );
    // id 41's deleted_at (2026-12-11) is newer than id 30's (200), so it sorts
    // first among the deleted rows.
    assert_eq!(
        values(&render(&inputs2, &ViewState::for_view(ViewKind::Recycle))),
        vec![50, 41, 30]
    );
}

// ---------------------------------------------------------------------------
// 13. Empty states (no profile / no data / no results)
// ---------------------------------------------------------------------------

#[test]
fn empty_states_are_queryable_and_distinguish_no_data_from_no_results() {
    // No profile / no data = empty inputs.
    let empty = ViewInputs::default();
    assert!(empty.is_empty());

    let out = render(&empty, &ViewState::default());
    assert!(out.items.is_empty());
    assert!(out.visible().is_empty());
    assert!(out.is_empty());
    assert_eq!(out.selected_id, None);
    assert_eq!(out.selected_index, None);
    assert_eq!(out.selected_filtered_index, None);
    assert_eq!(out.selected_item(), None);
    assert_eq!(out.title_count, 0);
    assert_eq!(out.page_info.page, 0);
    assert_eq!(out.page_info.page_count, 1);
    assert_eq!(out.page_info.page_size, 6);
    assert_eq!(out.page_info.total, 0);
    assert_eq!(out.page_info.start, 0);
    assert_eq!(out.page_info.end, 0);
    assert!(out.page_info.paginated);
    assert_eq!(out.page_info.range_1based(), None);
    assert!(!out.page_info.has_prev());
    assert!(!out.page_info.has_next());
    assert!(out.groups.is_empty());
    assert_eq!(out.counts, ViewCounts::default());
    assert_eq!(out.filter, Some(TypeFilter::All));
    assert_eq!(out.query, "");
    assert!(!out.has_query());
    assert!(!out.has_restore_point);
    assert_eq!(out.restore_point_id, None);
    // Empty because there is no data at all -- not a "no search results" state.
    assert_eq!(out.empty_reason(), Some(EmptyReason::NoData));
    assert!(!out.is_empty_due_to_search());
    assert!(!out.is_empty_due_to_filter());

    // A query on empty data does not turn "no data" into "no search results".
    let mut state = ViewState::default();
    let out = state.apply_action(&empty, ViewAction::SetQuery("有搜索词".into()));
    assert!(out.is_empty());
    assert_eq!(out.empty_reason(), Some(EmptyReason::NoData));
    assert!(!out.is_empty_due_to_search());
    assert!(!out.is_empty_due_to_filter());
    // Starred on a profile without any snapshots is still "no data".
    let out = state.apply_action(&empty, ViewAction::SetKind(ViewKind::Starred));
    assert_eq!(out.empty_reason(), Some(EmptyReason::NoData));
    // Recycle on empty data is the empty-recycle state.
    let out = state.apply_action(&empty, ViewAction::SetKind(ViewKind::Recycle));
    assert_eq!(out.empty_reason(), Some(EmptyReason::EmptyRecycle));
    let out = state.apply_action(&empty, ViewAction::SetQuery("有搜索词".into()));
    assert_eq!(
        out.empty_reason(),
        Some(EmptyReason::EmptyRecycle),
        "an empty recycle bin stays 'empty recycle', even with a query"
    );
    assert!(!out.is_empty_due_to_search());

    // Out-of-range page on empty data is clamped, never panics.
    let mut state = ViewState::default();
    let out = state.apply_action(&empty, ViewAction::SetPage(5));
    assert_eq!(out.page_info.page, 0);
    assert_eq!(state.page, 0);
    assert_eq!(out.selected_id, None);
    let out = state.apply_action(&empty, ViewAction::NextPage);
    assert_eq!(out.page_info.page, 0);
    assert_eq!(out.selected_id, None);
    let out = state.apply_action(&empty, ViewAction::PrevPage);
    assert_eq!(out.page_info.page, 0);
    let out = state.apply_action(&empty, ViewAction::SetKind(ViewKind::Recycle));
    assert!(out.is_empty());
    assert_eq!(out.selected_id, None);
    assert_eq!(out.filter, None);
    let out = state.apply_action(&empty, ViewAction::Reset);
    assert!(out.is_empty());
    assert_eq!(out.selected_id, None);
    assert_eq!(out.kind, ViewKind::All);

    // Non-empty data, no search results: still empty, but counts stay full and
    // the view/filter/query that produced the empty result remain visible.
    let inputs = ViewInputs::from_active(vec![
        starred(snap(1, 300, "manual"), true),
        snap(2, 200, "auto"),
        snap(3, 100, "manual"),
    ]);
    let mut state = ViewState::for_view(ViewKind::Starred);
    state.filter = TypeFilter::Manual;
    let out = state.apply_action(&inputs, ViewAction::SetQuery("没有匹配".into()));
    assert!(out.is_empty());
    assert_eq!(out.selected_id, None);
    assert_eq!(out.selected_index, None);
    assert_eq!(out.title_count, 0);
    assert_eq!(out.kind, ViewKind::Starred);
    assert_eq!(out.filter, Some(TypeFilter::Manual));
    assert_eq!(out.query, "没有匹配");
    assert!(out.has_query());
    assert_eq!(out.empty_reason(), Some(EmptyReason::NoSearchResults));
    assert!(out.is_empty_due_to_search());
    assert!(!out.is_empty_due_to_filter());
    assert_eq!(out.counts.sidebar.all, 3);
    assert_eq!(out.counts.sidebar.starred, 1);
    // Starred view: `types` is the starred-active breakdown (id 1 only).
    assert_eq!(out.counts.types.all, 1);
    assert_eq!(out.counts.types.manual, 1);
    assert_eq!(out.counts.types.auto, 0);
    assert_eq!(out.counts.types.launch_or_exit, 0);
    assert_eq!(out.page_info.total, 0);
    assert_eq!(out.page_info.page_count, 1);
    assert_eq!(out.page_info.range_1based(), None);
    assert!(out.groups.is_empty());

    // A filter with no rows inside a non-empty view: empty due to the FILTER,
    // never reported as a search-empty state.
    let mut state = ViewState::for_view(ViewKind::Starred);
    let out = state.apply_action(&inputs, ViewAction::SetFilter(TypeFilter::LaunchOrExit));
    assert!(out.is_empty());
    assert_eq!(out.selected_id, None);
    assert_eq!(out.filter, Some(TypeFilter::LaunchOrExit));
    assert_eq!(out.counts.sidebar.starred, 1);
    assert_eq!(
        out.counts.types.all, 1,
        "tab counts still cover the complete Starred set"
    );
    assert_eq!(out.empty_reason(), Some(EmptyReason::NoFilterMatches));
    assert!(out.is_empty_due_to_filter());
    assert!(!out.is_empty_due_to_search());

    // All view: a filter that matches no row (no query) -> NoFilterMatches.
    let mut state = ViewState::default();
    let out = state.apply_action(&inputs, ViewAction::SetFilter(TypeFilter::LaunchOrExit));
    assert!(out.is_empty());
    assert_eq!(out.empty_reason(), Some(EmptyReason::NoFilterMatches));
    assert!(out.is_empty_due_to_filter());
    assert!(!out.is_empty_due_to_search());
    assert_eq!(out.counts.types.all, 3);

    // Filter excludes everything AND a query is present: the filter layer is
    // already empty, so this is NoFilterMatches rather than NoSearchResults.
    let out = state.apply_action(&inputs, ViewAction::SetQuery("没有匹配".into()));
    assert!(out.is_empty());
    assert_eq!(out.empty_reason(), Some(EmptyReason::NoFilterMatches));
    assert!(out.is_empty_due_to_filter());
    assert!(!out.is_empty_due_to_search());

    // Starred with snapshots but no starred rows: empty because nothing is
    // starred; a query does not turn it into "no search results".
    let no_star = ViewInputs::from_active(vec![snap(1, 100, "manual"), snap(2, 50, "auto")]);
    let mut state = ViewState::for_view(ViewKind::Starred);
    let out = state.apply_action(&no_star, ViewAction::SetQuery("没有匹配".into()));
    assert!(out.is_empty());
    assert_eq!(out.empty_reason(), Some(EmptyReason::EmptyStarred));
    assert!(!out.is_empty_due_to_search());
    assert!(!out.is_empty_due_to_filter());
    assert_eq!(out.counts.sidebar.all, 2);
    assert_eq!(out.counts.sidebar.starred, 0);
    assert_eq!(out.counts.types, TypeCounts::default());
    // Without a query it is still the empty-starred state.
    let out = state.apply_action(&no_star, ViewAction::ClearSearch);
    assert_eq!(out.empty_reason(), Some(EmptyReason::EmptyStarred));

    // Recycle with rows but a query that matches nothing -> NoSearchResults.
    let recycle_inputs = ViewInputs::new(
        vec![],
        Some(rp_snapshot(50, 100)),
        vec![deleted(snap(60, 90, "manual"), 200)],
    );
    let mut state = ViewState::for_view(ViewKind::Recycle);
    let out = state.apply_action(&recycle_inputs, ViewAction::SetQuery("不存在".into()));
    assert!(out.is_empty());
    assert_eq!(out.title_count, 0);
    assert_eq!(out.empty_reason(), Some(EmptyReason::NoSearchResults));
    assert!(out.is_empty_due_to_search());
    assert!(!out.is_empty_due_to_filter());
    assert_eq!(out.counts.sidebar.recycle, 2);
    assert_eq!(out.counts.types, TypeCounts::default());
    // Without the query the recycle bin is non-empty -> no empty reason.
    let out = state.apply_action(&recycle_inputs, ViewAction::ClearSearch);
    assert_eq!(out.empty_reason(), None);
    assert!(!out.is_empty_due_to_search());
    assert!(!out.is_empty_due_to_filter());

    // A profile whose only rows are in the recycle bin: All is "no data".
    let out = render(&recycle_inputs, &ViewState::default());
    assert!(out.is_empty());
    assert_eq!(out.empty_reason(), Some(EmptyReason::NoData));
    assert_eq!(out.counts.sidebar.all, 0);
    assert_eq!(out.counts.sidebar.recycle, 2);
}

// ---------------------------------------------------------------------------
// 14. Count scopes: sidebar is dataset-wide; `types` follows the current view
// ---------------------------------------------------------------------------

#[test]
fn sidebar_counts_stay_full_dataset_while_types_follow_the_current_view() {
    let active = vec![
        starred(snap(1, 1000, "manual"), true),
        snap(2, 900, "manual"),
        starred(snap(3, 800, "auto"), true),
        snap(4, 700, "auto"),
        starred(snap(5, 600, "launch"), true),
        snap(6, 500, "launch"),
        snap(7, 400, "exit"),
        starred(snap(8, 300, "exit"), true),
        snap(9, 200, "manual"),
        snap(10, 100, "auto"),
    ];
    let rp = rp_snapshot(100, 50);
    let deleted_rows = vec![
        deleted(snap(101, 40, "manual"), 60),
        deleted(snap(102, 30, "auto"), 50),
    ];
    let inputs = ViewInputs::new(active, Some(rp), deleted_rows);

    // View-independent counts: sidebar + compatibility `starred_types`.
    let sidebar = SidebarCounts {
        all: 10,
        starred: 4,
        recycle: 3,
    };
    let all_types = TypeCounts {
        all: 10,
        manual: 3,
        auto: 3,
        launch_or_exit: 4,
    };
    let starred_breakdown = TypeCounts {
        all: 4,
        manual: 1,
        auto: 1,
        launch_or_exit: 2,
    };
    // `ViewCounts.types` follows the CURRENT view's complete dataset:
    // All -> full active set; Starred -> starred active set; Recycle -> zeros.
    let all_counts = ViewCounts {
        sidebar,
        types: all_types,
        starred_types: starred_breakdown,
    };
    let starred_counts = ViewCounts {
        sidebar,
        types: starred_breakdown,
        starred_types: starred_breakdown,
    };
    let recycle_counts = ViewCounts {
        sidebar,
        types: TypeCounts::default(),
        starred_types: starred_breakdown,
    };

    let mut state = ViewState::default();
    let out = state.reconcile(&inputs);
    assert_eq!(out.counts, all_counts);
    assert_eq!(out.counts.sidebar, sidebar);
    assert_eq!(out.counts.types, all_types);
    assert_eq!(out.title_count, 10);

    // Search with no results in All: counts untouched, title count changes.
    let out = state.apply_action(&inputs, ViewAction::SetQuery("zzz-no-match".into()));
    assert_eq!(out.counts, all_counts);
    assert_eq!(out.counts.sidebar, sidebar);
    assert_eq!(out.counts.types, all_types);
    assert_eq!(out.title_count, 0);
    assert!(out.is_empty());
    assert_eq!(out.empty_reason(), Some(EmptyReason::NoSearchResults));

    // Search with results in All: counts untouched (not narrowed by query).
    let out = state.apply_action(&inputs, ViewAction::SetQuery("手动".into()));
    assert_eq!(out.counts, all_counts);
    assert_eq!(out.title_count, 3);
    assert_eq!(values(&out), vec![1, 2, 9]);

    // Type filter: counts untouched (still complete active types); title/list change.
    let out = state.apply_action(&inputs, ViewAction::SetFilter(TypeFilter::Manual));
    assert_eq!(out.counts, all_counts);
    assert_eq!(out.counts.types, all_types);
    assert_eq!(out.title_count, 3);

    // Page: counts untouched (page request clamps where needed).
    let out = state.apply_action(&inputs, ViewAction::SetPage(99));
    assert_eq!(out.counts, all_counts);
    assert_eq!(out.page_info.page, 0);
    assert_eq!(out.title_count, 3);

    // Clear search/filter -> full All view.
    let out = state.apply_action(&inputs, ViewAction::ClearSearch);
    assert_eq!(out.counts, all_counts);
    let out = state.apply_action(&inputs, ViewAction::SetFilter(TypeFilter::All));
    assert_eq!(out.counts, all_counts);
    assert_eq!(out.title_count, 10);

    // Starred view: sidebar stays full-dataset; `types` switches to the
    // starred-active breakdown (the Starred view's complete dataset).
    let out = state.apply_action(&inputs, ViewAction::SetKind(ViewKind::Starred));
    assert_eq!(out.counts, starred_counts);
    assert_eq!(out.counts.sidebar, sidebar);
    assert_eq!(out.counts.types, starred_breakdown);
    assert_eq!(out.counts.starred_types, starred_breakdown);
    assert_eq!(out.title_count, 4);
    assert_eq!(values(&out), vec![1, 3, 5, 8]);

    // Starred + search: counts still the starred complete set, not query-narrowed.
    let out = state.apply_action(&inputs, ViewAction::SetQuery("手动".into()));
    assert_eq!(out.counts, starred_counts);
    assert_eq!(out.title_count, 1);
    assert_eq!(values(&out), vec![1]);

    // Starred + filter: counts still the starred complete set, not filter-narrowed.
    let out = state.apply_action(&inputs, ViewAction::ClearSearch);
    assert_eq!(out.title_count, 4);
    assert_eq!(out.counts, starred_counts);
    let out = state.apply_action(&inputs, ViewAction::SetFilter(TypeFilter::LaunchOrExit));
    assert_eq!(out.filter, Some(TypeFilter::LaunchOrExit));
    assert_eq!(values(&out), vec![5, 8]);
    assert_eq!(out.title_count, 2);
    assert_eq!(out.counts, starred_counts);

    // Back to tab All (still Starred): counts unchanged.
    let out = state.apply_action(&inputs, ViewAction::SetFilter(TypeFilter::All));
    assert_eq!(out.counts, starred_counts);
    assert_eq!(out.title_count, 4);

    // Recycle view: sidebar and `starred_types` unchanged; `types` has no tabs
    // there and is the empty/zero breakdown; title = RP + deleted.
    let out = state.apply_action(&inputs, ViewAction::SetKind(ViewKind::Recycle));
    assert_eq!(out.counts, recycle_counts);
    assert_eq!(out.counts.sidebar, sidebar);
    assert_eq!(out.counts.types, TypeCounts::default());
    assert_eq!(out.counts.starred_types, starred_breakdown);
    assert_eq!(out.title_count, 3);
    assert_eq!(values(&out), vec![100, 101, 102]);

    // Recycle + search: sidebar unchanged, types stays zero, title/list narrow.
    let out = state.apply_action(&inputs, ViewAction::SetQuery("已删除".into()));
    assert_eq!(out.counts, recycle_counts);
    assert_eq!(out.title_count, 2);
    assert_eq!(values(&out), vec![101, 102]);

    // Recycle + filter change: ignored, types stays zero.
    let out = state.apply_action(&inputs, ViewAction::SetFilter(TypeFilter::Auto));
    assert_eq!(out.counts, recycle_counts);
    assert_eq!(out.filter, None);
    assert_eq!(out.title_count, 2);

    // Back to All: types return to the full active-set breakdown.
    let _ = state.apply_action(&inputs, ViewAction::SetFilter(TypeFilter::All));
    let out = state.apply_action(&inputs, ViewAction::ClearSearch);
    assert_eq!(out.title_count, 3);
    assert_eq!(out.counts, recycle_counts);
    let out = state.apply_action(&inputs, ViewAction::SetKind(ViewKind::All));
    assert_eq!(out.counts, all_counts);
    assert_eq!(out.counts.types, all_types);
    assert_eq!(out.title_count, 10);
}

// ---------------------------------------------------------------------------
// 15. Save success: reset view/filter/query, select the saved row
// ---------------------------------------------------------------------------

#[test]
fn after_save_returns_to_all_clears_search_and_selects_new_snapshot() {
    let before_active: Vec<ViewSnapshot> = (1..=8)
        .map(|id| {
            let mut s = snap(id, id * 100, if id % 2 == 0 { "manual" } else { "auto" });
            s.starred = id % 2 == 0;
            s
        })
        .collect();
    let rp = rp_snapshot(90, 50);
    let d = deleted(snap(91, 40, "auto"), 60);
    // Stale, non-default state: Starred view, Manual tab, query, page 3.
    let mut state = ViewState {
        kind: ViewKind::Starred,
        filter: TypeFilter::Manual,
        query: "快照".into(),
        page: 3,
        selected_id: Some(1),
    };

    // Saved snapshot: newest, not starred (so it only shows in All).
    let saved = snap(100, 900, "manual");
    let mut active_after = before_active.clone();
    active_after.push(saved.clone());
    let after = ViewInputs::new(active_after.clone(), Some(rp.clone()), vec![d.clone()]);

    let out = state.apply_action(&after, ViewAction::ShowSaved { id: 100 });
    assert_eq!(out.kind, ViewKind::All);
    assert_eq!(out.filter, Some(TypeFilter::All));
    assert_eq!(out.query, "");
    assert_eq!(out.page_info.page, 0);
    assert_eq!(out.selected_id, Some(100));
    assert_eq!(out.selected_index, Some(0));
    assert_eq!(out.selected_filtered_index, Some(0));
    assert_eq!(values(&out)[0], 100);
    assert_eq!(out.title_count, 9);
    assert_eq!(out.counts.sidebar.all, 9);
    assert_eq!(out.counts.sidebar.starred, 4);
    assert_eq!(out.counts.sidebar.recycle, 2);
    // State is reconciled too.
    assert_eq!(state.kind, ViewKind::All);
    assert_eq!(state.filter, TypeFilter::All);
    assert!(state.query.is_empty());
    assert_eq!(state.page, 0);
    assert_eq!(state.selected_id, Some(100));

    // A saved row that is not on page 0 is still selected on its own page.
    let mut active_after2 = active_after.clone();
    active_after2.push(snap(101, 50, "manual"));
    let after2 = ViewInputs::new(active_after2, Some(rp.clone()), vec![d.clone()]);
    let out = state.apply_action(&after2, ViewAction::ShowSaved { id: 101 });
    assert_eq!(out.kind, ViewKind::All);
    assert_eq!(out.filter, Some(TypeFilter::All));
    assert_eq!(out.query, "");
    assert_eq!(out.title_count, 10);
    assert_eq!(out.page_info.page, 1);
    assert_eq!(out.selected_id, Some(101));
    assert_eq!(out.selected_index, Some(3));
    assert_eq!(out.selected_filtered_index, Some(9));
    assert_eq!(state.page, 1);
    assert_eq!(state.selected_id, Some(101));

    // Missing id: no ghost selection; fall back to the newest row.
    let out = state.apply_action(&after, ViewAction::ShowSaved { id: 9999 });
    assert_eq!(out.selected_id, Some(100));
    assert_eq!(out.page_info.page, 0);
    assert_eq!(state.selected_id, Some(100));
}

// ---------------------------------------------------------------------------
// 16. Delete / purge / restore-from-recycle selection (after_removal)
// ---------------------------------------------------------------------------

#[test]
fn after_removal_selects_next_row_then_previous_page_last_then_empty() {
    // --- Removing the selected first row -> next row takes its place. ---
    let rows7: Vec<ViewSnapshot> = (1..=7).map(|id| snap(id, id * 100, "manual")).collect();
    let before = ViewInputs::from_active(rows7.clone());
    let mut state = ViewState::default();
    let out = state.reconcile(&before);
    assert_eq!(out.selected_id, Some(7));

    let after_rows: Vec<ViewSnapshot> = rows7.iter().filter(|s| s.id != 7).cloned().collect();
    let after = ViewInputs::from_active(after_rows);
    let out = state.after_removal(&before, &after, 7);
    assert_eq!(values(&out), vec![6, 5, 4, 3, 2, 1]);
    assert_eq!(out.selected_id, Some(6));
    assert_eq!(out.selected_index, Some(0));
    assert_eq!(state.selected_id, Some(6));
    assert_eq!(state.page, 0);

    // Removing the current selection again -> the next row (5).
    let before2 = after;
    let after2_rows: Vec<ViewSnapshot> = rows7
        .iter()
        .filter(|s| s.id != 7 && s.id != 6)
        .cloned()
        .collect();
    let after2 = ViewInputs::from_active(after2_rows);
    let out = state.after_removal(&before2, &after2, 6);
    assert_eq!(values(&out), vec![5, 4, 3, 2, 1]);
    assert_eq!(out.selected_id, Some(5));

    // --- Removing the only row on the last page -> previous page's last row. ---
    let mut state = ViewState::default();
    let out = state.apply_action(&before, ViewAction::SetPage(1));
    assert_eq!(values(&out), vec![1]);
    assert_eq!(out.selected_id, Some(1));
    assert_eq!(out.page_info.page, 1);

    let after_p1: Vec<ViewSnapshot> = rows7.iter().filter(|s| s.id != 1).cloned().collect();
    let after_p1 = ViewInputs::from_active(after_p1);
    let out = state.after_removal(&before, &after_p1, 1);
    // Remaining: 7..2 (6 rows) -> single page 0; the previous page's last row
    // (id 2) is selected.
    assert_eq!(values(&out), vec![7, 6, 5, 4, 3, 2]);
    assert_eq!(out.page_info.page, 0);
    assert_eq!(out.page_info.page_count, 1);
    assert_eq!(out.selected_id, Some(2));
    assert_eq!(out.selected_index, Some(5));
    assert_eq!(state.page, 0);
    assert_eq!(state.selected_id, Some(2));

    // --- Removing the last remaining row -> empty state, no selection. ---
    let single = ViewInputs::from_active(vec![snap(20, 100, "manual")]);
    let mut state = ViewState::default();
    let out = state.reconcile(&single);
    assert_eq!(out.selected_id, Some(20));
    let out = state.after_removal(&single, &ViewInputs::default(), 20);
    assert!(out.is_empty());
    assert_eq!(out.selected_id, None);
    assert_eq!(out.selected_index, None);
    assert_eq!(out.selected_filtered_index, None);
    assert_eq!(out.title_count, 0);
    assert_eq!(out.page_info.page, 0);
    assert_eq!(out.page_info.range_1based(), None);
    assert_eq!(state.selected_id, None);
    assert_eq!(state.page, 0);

    // --- Unknown removed id: fall back to plain reconcile (keep visible selection). ---
    let before_u = ViewInputs::from_active(vec![
        snap(3, 300, "manual"),
        snap(2, 200, "manual"),
        snap(1, 100, "manual"),
    ]);
    let mut state = ViewState::default();
    state.reconcile(&before_u);
    assert!(state.select(&before_u, 2));
    let after_u = ViewInputs::from_active(vec![snap(2, 200, "manual"), snap(1, 100, "manual")]);
    let out = state.after_removal(&before_u, &after_u, 999);
    assert_eq!(out.selected_id, Some(2));
    assert_eq!(values(&out), vec![2, 1]);
}

#[test]
fn after_removal_at_uses_the_known_filtered_index() {
    let rows7: Vec<ViewSnapshot> = (1..=7).map(|id| snap(id, id * 100, "manual")).collect();
    let before = ViewInputs::from_active(rows7.clone());
    let after = ViewInputs::from_active(rows7.iter().filter(|s| s.id != 7).cloned().collect());

    // The service can capture the removed row's index from the pre-write output.
    let mut state = ViewState::default();
    let before_out = state.reconcile(&before);
    assert_eq!(before_out.selected_id, Some(7));
    let removed_index = before_out.selected_filtered_index.unwrap();
    assert_eq!(removed_index, 0);
    let out = state.after_removal_at(&after, removed_index);
    assert_eq!(out.selected_id, Some(6));
    assert_eq!(out.selected_index, Some(0));
    assert_eq!(state.selected_id, Some(6));

    // Out-of-range index clamps to the new last row.
    let mut state = ViewState::default();
    let out = state.after_removal_at(&after, 99);
    assert_eq!(values(&out), vec![6, 5, 4, 3, 2, 1]);
    assert_eq!(out.selected_id, Some(1));
    assert_eq!(out.selected_index, Some(5));
    assert_eq!(out.page_info.page, 0);

    // Empty filtered list -> empty state / no selection.
    let mut state = ViewState::default();
    let out = state.after_removal_at(&ViewInputs::default(), 0);
    assert!(out.is_empty());
    assert_eq!(out.selected_id, None);
    assert_eq!(out.title_count, 0);
}

#[test]
fn after_removal_in_recycle_selects_next_then_previous_then_none() {
    let rp = rp_snapshot(50, 1000);
    let d3 = deleted(snap(3, 300, "manual"), 300);
    let d2 = deleted(snap(2, 200, "auto"), 200);
    let d1 = deleted(snap(1, 100, "manual"), 100);
    let before = ViewInputs::new(
        vec![],
        Some(rp.clone()),
        vec![d3.clone(), d2.clone(), d1.clone()],
    );

    let mut state = ViewState::for_view(ViewKind::Recycle);
    let out = state.reconcile(&before);
    assert_eq!(values(&out), vec![50, 3, 2, 1]);
    assert_eq!(out.selected_id, Some(50));

    // Delete the first deleted row (3): next row (2) is selected.
    assert!(state.select(&before, 3));
    let after = ViewInputs::new(vec![], Some(rp.clone()), vec![d2.clone(), d1.clone()]);
    let out = state.after_removal(&before, &after, 3);
    assert_eq!(values(&out), vec![50, 2, 1]);
    assert_eq!(out.selected_id, Some(2));
    assert_eq!(out.selected_index, Some(1));
    assert_eq!(state.selected_id, Some(2));
    assert_eq!(state.page, 0);

    // Delete the last deleted row (1): previous row (2) is selected.
    let before_last = ViewInputs::new(
        vec![],
        Some(rp.clone()),
        vec![d3.clone(), d2.clone(), d1.clone()],
    );
    let mut state = ViewState::for_view(ViewKind::Recycle);
    state.reconcile(&before_last);
    assert!(state.select(&before_last, 1));
    let after_last = ViewInputs::new(vec![], Some(rp.clone()), vec![d3.clone(), d2.clone()]);
    let out = state.after_removal(&before_last, &after_last, 1);
    assert_eq!(values(&out), vec![50, 3, 2]);
    assert_eq!(out.selected_id, Some(2));
    assert_eq!(out.selected_index, Some(2));

    // Delete the pinned RP (50): the next row (first deleted, 3) is selected
    // and the "no restore point" hint becomes visible.
    let mut state = ViewState::for_view(ViewKind::Recycle);
    state.reconcile(&before);
    assert_eq!(state.selected_id, Some(50));
    let after_rp = ViewInputs::new(vec![], None, vec![d3.clone(), d2.clone(), d1.clone()]);
    let out = state.after_removal(&before, &after_rp, 50);
    assert_eq!(values(&out), vec![3, 2, 1]);
    assert_eq!(out.selected_id, Some(3));
    assert_eq!(out.selected_index, Some(0));
    assert!(!out.has_restore_point);
    assert_eq!(out.restore_point_id, None);
    assert_eq!(out.counts.sidebar.recycle, 3);
    assert!(out.items.iter().all(|i| i.is_deleted()));

    // Delete the last remaining row of the recycle bin -> empty, no selection.
    let before_two = ViewInputs::new(vec![], Some(rp.clone()), vec![d3.clone()]);
    let mut state = ViewState::for_view(ViewKind::Recycle);
    state.reconcile(&before_two);
    assert!(state.select(&before_two, 3));
    let after_one = ViewInputs::new(vec![], Some(rp.clone()), vec![]);
    let out = state.after_removal(&before_two, &after_one, 3);
    assert_eq!(
        values(&out),
        vec![50],
        "RP remains, so the previous row is the RP"
    );
    assert_eq!(out.selected_id, Some(50));
    assert!(out.has_restore_point);

    // Removing the RP when it was the only row -> empty recycle bin.
    let before_only_rp = ViewInputs::new(vec![], Some(rp), vec![]);
    let mut state = ViewState::for_view(ViewKind::Recycle);
    state.reconcile(&before_only_rp);
    let out = state.after_removal(&before_only_rp, &ViewInputs::default(), 50);
    assert!(out.is_empty());
    assert_eq!(out.selected_id, None);
    assert_eq!(out.title_count, 0);
    assert!(!out.has_restore_point);
    assert_eq!(out.page_info.page_count, 1);
}

// ---------------------------------------------------------------------------
// 17. Restore success: enter recycle with the new RP selected
// ---------------------------------------------------------------------------

#[test]
fn after_restore_enters_recycle_and_selects_the_new_restore_point() {
    let active = vec![
        snap(1, 300, "manual"),
        snap(2, 200, "auto"),
        snap(3, 100, "manual"),
    ];
    let old_rp = rp_snapshot(50, 400);
    let before = ViewInputs::new(active.clone(), Some(old_rp.clone()), vec![]);

    // Before restore: query "快照1", Manual tab, row 1 selected in All.
    let mut state = ViewState {
        kind: ViewKind::All,
        filter: TypeFilter::Manual,
        query: "快照1".into(),
        page: 0,
        selected_id: Some(1),
    };
    let before_out = render(&before, &state);
    assert_eq!(values(&before_out), vec![1]);
    assert_eq!(before_out.selected_id, Some(1));

    // After a successful restore: a new RP (60) is active, the old RP (50) was
    // demoted into deleted, and an unrelated deleted row (40) remains.
    let new_rp = rp_snapshot(60, 5000);
    let mut demoted_old_rp = old_rp.clone();
    demoted_old_rp.deleted = true;
    demoted_old_rp.deleted_at = 5000;
    let d = deleted(snap(40, 50, "manual"), 600);
    let after = ViewInputs::new(active, Some(new_rp), vec![demoted_old_rp, d]);

    let out = state.apply_action(&after, ViewAction::ShowInRecycle { id: Some(60) });
    assert_eq!(out.kind, ViewKind::Recycle);
    assert_eq!(out.filter, None);
    assert_eq!(out.query, "");
    assert_eq!(out.page_info.page, 0);
    assert_eq!(values(&out), vec![60, 50, 40]);
    assert_eq!(out.selected_id, Some(60));
    assert_eq!(out.selected_index, Some(0));
    assert_eq!(out.selected_filtered_index, Some(0));
    assert_eq!(out.title_count, 3);
    assert_eq!(out.counts.sidebar.recycle, 3);
    assert_eq!(out.counts.sidebar.all, 3);
    assert!(out.has_restore_point);
    assert_eq!(out.restore_point_id, Some(60));
    assert!(out.items[0].is_restore_point());
    assert_eq!(out.items[1].section, ItemSection::Deleted);
    assert!(out.groups.is_empty());

    // State was updated too.
    assert_eq!(state.kind, ViewKind::Recycle);
    assert_eq!(state.filter, TypeFilter::All);
    assert!(state.query.is_empty());
    assert_eq!(state.page, 0);
    assert_eq!(state.selected_id, Some(60));

    // None / missing id -> pinned RP is selected.
    let out = state.apply_action(&after, ViewAction::ShowInRecycle { id: None });
    assert_eq!(out.selected_id, Some(60));
    let out = state.apply_action(&after, ViewAction::ShowInRecycle { id: Some(1) });
    assert_eq!(
        out.selected_id,
        Some(60),
        "active rows are not in the recycle bin"
    );
    assert_eq!(values(&out), vec![60, 50, 40]);

    // Explicitly selecting a deleted row in the recycle bin works (no pagination).
    let out = state.apply_action(&after, ViewAction::ShowInRecycle { id: Some(50) });
    assert_eq!(out.selected_id, Some(50));
    assert_eq!(out.selected_index, Some(1));
    assert_eq!(out.selected_item().map(|i| i.id()), Some(50));
}

// ---------------------------------------------------------------------------
// 18. Reveal ("查看") across pages / filters / views
// ---------------------------------------------------------------------------

#[test]
fn reveal_navigates_across_pages_filters_and_views() {
    // Active id = 1..14, created ascending; evens are starred auto rows, odds
    // are unstarred manual rows. Sorted DESC: 14..1. Starred: 14,12,...,2.
    let active: Vec<ViewSnapshot> = (1..=14)
        .map(|id| {
            let mut s = snap(id, id * 100, if id % 2 == 0 { "auto" } else { "manual" });
            s.starred = id % 2 == 0;
            s
        })
        .collect();
    let rp = rp_snapshot(100, 50);
    let d = deleted(snap(200, 60, "manual"), 70);
    let inputs = ViewInputs::new(active, Some(rp), vec![d]);

    // From Starred/Manual + query, reveal an unstarred row: switch to All,
    // clear filter and query, jump to its page (index 13 -> page 2).
    let mut state = ViewState {
        kind: ViewKind::Starred,
        filter: TypeFilter::Manual,
        query: "快照2".into(),
        page: 0,
        selected_id: None,
    };
    let out = state.apply_action(&inputs, ViewAction::Reveal { id: 1 });
    assert_eq!(out.kind, ViewKind::All);
    assert_eq!(out.filter, Some(TypeFilter::All));
    assert_eq!(out.query, "");
    assert_eq!(out.page_info.page, 2);
    assert_eq!(values(&out), vec![2, 1]);
    assert_eq!(out.selected_id, Some(1));
    assert_eq!(out.selected_index, Some(1));
    assert_eq!(out.selected_filtered_index, Some(13));
    assert_eq!(out.title_count, 14);
    assert_eq!(out.items[1].section, ItemSection::Snapshot);
    assert_eq!(state.kind, ViewKind::All);
    assert_eq!(state.filter, TypeFilter::All);
    assert!(state.query.is_empty());
    assert_eq!(state.page, 2);
    assert_eq!(state.selected_id, Some(1));

    // Reveal a starred row while in All: stays in All, jumps to page 0.
    let out = state.apply_action(&inputs, ViewAction::Reveal { id: 10 });
    assert_eq!(out.kind, ViewKind::All);
    assert_eq!(out.page_info.page, 0);
    assert_eq!(values(&out), vec![14, 13, 12, 11, 10, 9]);
    assert_eq!(out.selected_id, Some(10));
    assert_eq!(out.selected_index, Some(4));
    assert_eq!(out.selected_filtered_index, Some(4));
    assert_eq!(state.page, 0);

    // From Starred/Auto + query, revealing a starred row stays in Starred.
    let mut state = ViewState {
        kind: ViewKind::Starred,
        filter: TypeFilter::Auto,
        query: "14".into(),
        page: 0,
        selected_id: None,
    };
    let out = state.apply_action(&inputs, ViewAction::Reveal { id: 14 });
    assert_eq!(out.kind, ViewKind::Starred);
    assert_eq!(out.filter, Some(TypeFilter::All));
    assert_eq!(out.query, "");
    assert_eq!(out.page_info.page, 0);
    assert_eq!(values(&out), vec![14, 12, 10, 8, 6, 4]);
    assert_eq!(out.title_count, 7);
    assert_eq!(out.selected_id, Some(14));
    assert_eq!(out.selected_index, Some(0));
    assert_eq!(state.page, 0);

    // Reveal a starred row on the second Starred page (index 6 -> page 1).
    let out = state.apply_action(&inputs, ViewAction::Reveal { id: 2 });
    assert_eq!(out.kind, ViewKind::Starred);
    assert_eq!(out.page_info.page, 1);
    assert_eq!(values(&out), vec![2]);
    assert_eq!(out.selected_id, Some(2));
    assert_eq!(out.selected_index, Some(0));
    assert_eq!(out.selected_filtered_index, Some(6));
    assert_eq!(state.page, 1);

    // Reveal an unstarred row from Starred: fall back to All (index 9 -> page 1).
    let out = state.apply_action(&inputs, ViewAction::Reveal { id: 5 });
    assert_eq!(out.kind, ViewKind::All);
    assert_eq!(out.filter, Some(TypeFilter::All));
    assert_eq!(out.query, "");
    assert_eq!(out.page_info.page, 1);
    assert_eq!(values(&out), vec![8, 7, 6, 5, 4, 3]);
    assert_eq!(out.selected_id, Some(5));
    assert_eq!(out.selected_index, Some(3));
    assert_eq!(out.selected_filtered_index, Some(9));
    assert_eq!(state.page, 1);

    // Reveal a deleted row: enter Recycle with it selected.
    let out = state.apply_action(&inputs, ViewAction::Reveal { id: 200 });
    assert_eq!(out.kind, ViewKind::Recycle);
    assert_eq!(out.filter, None);
    assert_eq!(out.query, "");
    assert_eq!(out.page_info.page, 0);
    assert_eq!(values(&out), vec![100, 200]);
    assert_eq!(out.selected_id, Some(200));
    assert_eq!(out.selected_index, Some(1));
    assert_eq!(out.selected_filtered_index, Some(1));
    assert_eq!(out.title_count, 2);
    assert!(out.groups.is_empty());
    assert!(out.has_restore_point);
    assert_eq!(state.kind, ViewKind::Recycle);
    assert_eq!(state.selected_id, Some(200));

    // Reveal the active restore point itself.
    let out = state.apply_action(&inputs, ViewAction::Reveal { id: 100 });
    assert_eq!(values(&out), vec![100, 200]);
    assert_eq!(out.selected_id, Some(100));
    assert_eq!(out.selected_index, Some(0));

    // Unknown id: nothing changes (no ghost selection, no crash).
    let out = state.apply_action(&inputs, ViewAction::Reveal { id: 9999 });
    assert_eq!(out.kind, ViewKind::Recycle);
    assert_eq!(values(&out), vec![100, 200]);
    assert_eq!(out.selected_id, Some(100));
    assert_eq!(state.selected_id, Some(100));

    // Reveal an active row from Recycle: switch to All, jump to its page.
    let out = state.apply_action(&inputs, ViewAction::Reveal { id: 3 });
    assert_eq!(out.kind, ViewKind::All);
    assert_eq!(out.filter, Some(TypeFilter::All));
    assert_eq!(out.query, "");
    assert_eq!(out.page_info.page, 1);
    assert_eq!(values(&out), vec![8, 7, 6, 5, 4, 3]);
    assert_eq!(out.selected_id, Some(3));
    assert_eq!(out.selected_index, Some(5));
    assert_eq!(out.selected_filtered_index, Some(11));
    assert_eq!(state.page, 1);
    assert_eq!(state.selected_id, Some(3));

    // "查看" on a restored snapshot: from Recycle, reveal the active row.
    let mut state = ViewState::for_view(ViewKind::Recycle);
    state.reconcile(&inputs);
    assert_eq!(state.selected_id, Some(100));
    let out = state.apply_action(&inputs, ViewAction::Reveal { id: 1 });
    assert_eq!(out.kind, ViewKind::All);
    assert_eq!(out.page_info.page, 2);
    assert_eq!(values(&out), vec![2, 1]);
    assert_eq!(out.selected_id, Some(1));
}

// ---------------------------------------------------------------------------
// 19. Select: only rows on the currently visible page
// ---------------------------------------------------------------------------

#[test]
fn select_accepts_only_rows_on_the_visible_page() {
    let mut inputs: ViewInputs =
        ViewInputs::from_active((1..=8).map(|id| snap(id, id * 100, "manual")).collect());
    let mut state = ViewState::default();

    // Default: newest (8) on page 0.
    assert!(state.select(&inputs, 8));
    assert_eq!(state.selected_id, Some(8));
    // Row 1 lives on page 1 -> rejected, state untouched.
    assert!(!state.select(&inputs, 1));
    assert_eq!(state.selected_id, Some(8));

    // `render` derives the fallback without mutating a stale state.
    let mut stale = ViewState::default();
    stale.selected_id = Some(1);
    let out = render(&inputs, &stale);
    assert_eq!(out.selected_id, Some(8));
    assert_eq!(out.selected_index, Some(0));
    assert_eq!(out.selected_filtered_index, Some(0));
    assert_eq!(stale.selected_id, Some(1), "render must not mutate state");
    stale.reconcile(&inputs);
    assert_eq!(stale.selected_id, Some(8));
    assert_eq!(stale.page, 0);

    // Go to page 1 (rows 2, 1): selection moves to the first row there (2).
    let out = state.apply_action(&inputs, ViewAction::SetPage(1));
    assert_eq!(values(&out), vec![2, 1]);
    assert_eq!(out.selected_id, Some(2));
    assert!(state.select(&inputs, 1));
    assert_eq!(state.selected_id, Some(1));
    // Rows on page 0 are rejected while page 1 is visible.
    assert!(!state.select(&inputs, 8));
    assert_eq!(state.selected_id, Some(1));

    // Select action behaves the same.
    let out = state.apply_action(&inputs, ViewAction::Select(2));
    assert_eq!(out.selected_id, Some(2));
    assert_eq!(state.selected_id, Some(2));
    // Selecting a page-0 row via the action is rejected; current selection stays.
    let out = state.apply_action(&inputs, ViewAction::Select(7));
    assert_eq!(out.selected_id, Some(2));
    assert_eq!(state.selected_id, Some(2));

    // Starred view: only starred rows are selectable.
    inputs
        .active
        .iter_mut()
        .for_each(|s| s.starred = s.id % 2 == 0);
    let out = state.apply_action(&inputs, ViewAction::SetKind(ViewKind::Starred));
    assert_eq!(values(&out), vec![8, 6, 4, 2]);
    // Selection 2 was visible in the old page and remains visible in Starred page 0.
    assert_eq!(out.selected_id, Some(2));
    assert!(
        !state.select(&inputs, 1),
        "unstarred rows are not in Starred"
    );
    assert!(
        !state.select(&inputs, 3),
        "launch/manual rows are filtered out of Starred"
    );
    assert!(state.select(&inputs, 4));
    assert_eq!(state.selected_id, Some(4));

    // Recycle: every filtered row is visible (no pagination); active rows are not.
    let rp = rp_snapshot(50, 10);
    let d = deleted(snap(60, 5, "manual"), 20);
    let recycle_inputs = ViewInputs::new(vec![], Some(rp), vec![d]);
    let out = state.apply_action(&recycle_inputs, ViewAction::SetKind(ViewKind::Recycle));
    assert_eq!(out.selected_id, Some(50));
    assert!(
        !state.select(&recycle_inputs, 4),
        "active ids are not in Recycle"
    );
    assert!(state.select(&recycle_inputs, 60));
    assert_eq!(state.selected_id, Some(60));
}

// ---------------------------------------------------------------------------
// 20. Reconcile after data refresh: keep / repair selection, clamp page
// ---------------------------------------------------------------------------

#[test]
fn reconcile_after_refresh_keeps_visible_selection_repairs_ghost_and_clamps_page() {
    let rows: Vec<ViewSnapshot> = (1..=8).map(|id| snap(id, id * 100, "manual")).collect();
    let before = ViewInputs::from_active(rows.clone());
    let mut state = ViewState::default();
    state.reconcile(&before);
    assert!(state.select(&before, 6)); // index 2 on page 0

    // Background refresh: a new newest row (9) arrives, unrelated id 1 is gone.
    // 6 shifts to index 3 but stays on page 0 -> selection is kept.
    let mut after_rows: Vec<ViewSnapshot> = rows.iter().filter(|s| s.id != 1).cloned().collect();
    after_rows.push(snap(9, 900, "manual"));
    let after = ViewInputs::from_active(after_rows);
    let out = state.reconcile_keep_selection(&after);
    assert_eq!(values(&out), vec![9, 8, 7, 6, 5, 4]);
    assert_eq!(out.selected_id, Some(6));
    assert_eq!(out.selected_index, Some(3));
    assert_eq!(out.selected_filtered_index, Some(3));
    assert_eq!(state.selected_id, Some(6));
    assert_eq!(state.page, 0);

    // The selected row disappears (e.g. pruned/cleaned elsewhere): fall back
    // to the first row of the current page.
    let after2_rows: Vec<ViewSnapshot> =
        after.active.iter().filter(|s| s.id != 6).cloned().collect();
    let after2 = ViewInputs::from_active(after2_rows);
    let out = state.reconcile(&after2);
    assert_eq!(values(&out), vec![9, 8, 7, 5, 4, 3]);
    assert_eq!(out.selected_id, Some(9));
    assert_eq!(out.selected_index, Some(0));
    assert_eq!(state.selected_id, Some(9));

    // Page clamp when the data shrinks below the current page.
    let rows13: Vec<ViewSnapshot> = (1..=13).map(|id| snap(id, id * 100, "manual")).collect();
    let before13 = ViewInputs::from_active(rows13.clone());
    let mut state = ViewState::default();
    let out = state.apply_action(&before13, ViewAction::SetPage(2));
    assert_eq!(out.page_info.page, 2);
    assert_eq!(out.selected_id, Some(1));
    // Remaining rows: ids 9..13 (5 rows) -> one page.
    let after13 = ViewInputs::from_active(rows13.iter().filter(|s| s.id > 8).cloned().collect());
    let out = state.reconcile(&after13);
    assert_eq!(out.page_info.page_count, 1);
    assert_eq!(out.page_info.page, 0);
    assert_eq!(values(&out), vec![13, 12, 11, 10, 9]);
    assert_eq!(out.selected_id, Some(13));
    assert_eq!(state.page, 0);
    assert_eq!(state.selected_id, Some(13));

    // Background refresh that pushes the selected row across a page boundary:
    // `reconcile_keep_selection` follows it to page 1 instead of stealing it.
    let rows8: Vec<ViewSnapshot> = (1..=8).map(|id| snap(id, id * 100, "manual")).collect();
    let before8 = ViewInputs::from_active(rows8.clone());
    let mut keep = ViewState::default();
    keep.reconcile(&before8);
    assert!(keep.select(&before8, 5)); // index 3 on page 0
    let mut more = rows8.clone();
    more.push(snap(9, 900, "manual"));
    more.push(snap(10, 1000, "manual"));
    more.push(snap(11, 1100, "manual"));
    let after_more = ViewInputs::from_active(more);
    let out = keep.reconcile_keep_selection(&after_more);
    assert_eq!(out.page_info.page, 1);
    assert_eq!(values(&out), vec![5, 4, 3, 2, 1]);
    assert_eq!(out.selected_id, Some(5));
    assert_eq!(out.selected_index, Some(0));
    assert_eq!(out.selected_filtered_index, Some(6));
    assert_eq!(keep.page, 1);
    assert_eq!(keep.selected_id, Some(5));

    // Plain `reconcile` is page-preserving: it would stay on page 0 and pick
    // the first row there instead (US-15 fallback semantics).
    let mut plain = ViewState::default();
    plain.reconcile(&before8);
    assert!(plain.select(&before8, 5));
    let out = plain.reconcile(&after_more);
    assert_eq!(out.page_info.page, 0);
    assert_eq!(out.selected_id, Some(11));
    assert_eq!(out.selected_index, Some(0));
    assert_eq!(plain.page, 0);
}

// ---------------------------------------------------------------------------
// 21. Date groups within the current page (local calendar days)
// ---------------------------------------------------------------------------

#[test]
fn groups_follow_local_calendar_dates_within_the_current_page() {
    let rows = vec![
        snap(1, local_ts(2026, 12, 18, 23, 50, 0), "manual"),
        snap(2, local_ts(2026, 12, 18, 0, 5, 0), "manual"),
        snap(3, local_ts(2026, 12, 17, 12, 0, 0), "manual"),
        snap(4, local_ts(2026, 12, 17, 8, 0, 0), "manual"),
        snap(5, local_ts(2026, 12, 16, 23, 59, 0), "manual"),
        snap(6, local_ts(2026, 12, 16, 0, 1, 0), "manual"),
        snap(7, local_ts(2026, 12, 15, 12, 0, 0), "manual"),
    ];
    let inputs = ViewInputs::from_active(rows);

    let mut state = ViewState::default();
    let out = state.reconcile(&inputs);
    assert_eq!(values(&out), vec![1, 2, 3, 4, 5, 6]);
    assert_eq!(out.groups.len(), 3);

    assert_eq!(out.groups[0].key, "2026-12-18");
    assert_eq!(out.groups[0].label, "2026年12月18日");
    assert_eq!((out.groups[0].start_index, out.groups[0].end_index), (0, 2));
    assert_eq!(out.groups[1].key, "2026-12-17");
    assert_eq!(out.groups[1].label, "2026年12月17日");
    assert_eq!((out.groups[1].start_index, out.groups[1].end_index), (2, 4));
    assert_eq!(out.groups[2].key, "2026-12-16");
    assert_eq!(out.groups[2].label, "2026年12月16日");
    assert_eq!((out.groups[2].start_index, out.groups[2].end_index), (4, 6));

    // Items expose the same local date key/label.
    for item in &out.items {
        assert_eq!(item.date_key, item.date_label_to_key_for_test());
    }
    assert_eq!(out.items[0].date_key, "2026-12-18");
    assert_eq!(out.items[0].date_label, "2026年12月18日");
    assert_eq!(out.items[5].date_key, "2026-12-16");
    assert_eq!(out.items[5].date_label, "2026年12月16日");
    // Group slices line up with the items.
    for group in &out.groups {
        let slice = &out.items[group.start_index..group.end_index];
        assert!(slice.iter().all(|i| i.date_key == group.key));
    }

    // Page 2 has a single group for 2026-12-15.
    let out = state.apply_action(&inputs, ViewAction::NextPage);
    assert_eq!(values(&out), vec![7]);
    assert_eq!(out.groups.len(), 1);
    assert_eq!(out.groups[0].key, "2026-12-15");
    assert_eq!(out.groups[0].label, "2026年12月15日");
    assert_eq!((out.groups[0].start_index, out.groups[0].end_index), (0, 1));

    // Cross-day search: a date only matches snapshots created on that local day.
    assert_eq!(query_ids(&inputs, ViewKind::All, "2026-12-18"), vec![1, 2]);
    assert_eq!(query_ids(&inputs, ViewKind::All, "2026-12-17"), vec![3, 4]);
    assert_eq!(query_ids(&inputs, ViewKind::All, "2026-12-16"), vec![5, 6]);
    assert_eq!(query_ids(&inputs, ViewKind::All, "2026-12-15"), vec![7]);
    // 23:50 on 12-18 and 00:05 on 12-18 share a day but are distinct nights.
    assert_eq!(
        query_ids(&inputs, ViewKind::All, "2026-12-18 23:50"),
        vec![1]
    );
    assert_eq!(
        query_ids(&inputs, ViewKind::All, "2026-12-18 00:05"),
        vec![2]
    );

    // Recycle has no date groups (two sections instead).
    let with_recycle = ViewInputs::new(
        vec![],
        Some(rp_snapshot(50, local_ts(2026, 12, 18, 10, 0, 0))),
        vec![deleted(
            snap(60, local_ts(2026, 12, 17, 10, 0, 0), "manual"),
            local_ts(2026, 12, 18, 11, 0, 0),
        )],
    );
    let out = render(&with_recycle, &ViewState::for_view(ViewKind::Recycle));
    assert!(out.groups.is_empty());
    assert_eq!(values(&out), vec![50, 60]);
}

/// Test-side re-derivation of the local date key from a `ViewItem`'s label, to
/// assert that `date_key` and `date_label` describe the same calendar day.
trait DateKeyLabelCheck {
    fn date_label_to_key_for_test(&self) -> String;
}

impl DateKeyLabelCheck for ViewItem {
    fn date_label_to_key_for_test(&self) -> String {
        let mut parts = self.date_label.split(['年', '月', '日']);
        let year: i32 = parts.next().unwrap().parse().unwrap();
        let month: u32 = parts.next().unwrap().parse().unwrap();
        let day: u32 = parts.next().unwrap().parse().unwrap();
        format!("{year:04}-{month:02}-{day:02}")
    }
}

// ---------------------------------------------------------------------------
// 22. Type filter: All / Manual / Auto / LaunchOrExit
// ---------------------------------------------------------------------------

#[test]
fn type_filter_launch_or_exit_covers_only_launch_and_exit() {
    let active = vec![
        snap(1, 100, "manual"),
        snap(2, 200, "auto"),
        snap(3, 300, "launch"),
        snap(4, 400, "exit"),
        snap(5, 500, "manual"),
        snap(6, 600, "legacy"), // unknown category: only counted in "all"
    ];
    let rp = rp_snapshot(50, 50);
    let d = deleted(snap(60, 40, "manual"), 70);
    let inputs = ViewInputs::new(active, Some(rp), vec![d]);

    let mut state = ViewState::default();
    let out = state.reconcile(&inputs);
    assert_eq!(values(&out), vec![6, 5, 4, 3, 2, 1]);
    assert_eq!(out.counts.types.all, 6);
    assert_eq!(out.counts.types.manual, 2);
    assert_eq!(out.counts.types.auto, 1);
    assert_eq!(out.counts.types.launch_or_exit, 2);
    assert_eq!(
        out.counts.types.all,
        out.counts.types.manual + out.counts.types.auto + out.counts.types.launch_or_exit + 1
    );

    let out = state.apply_action(&inputs, ViewAction::SetFilter(TypeFilter::Manual));
    assert_eq!(values(&out), vec![5, 1]);
    assert_eq!(out.selected_id, Some(5));
    assert_eq!(out.title_count, 2);
    assert_eq!(
        out.counts.types,
        TypeCounts {
            all: 6,
            manual: 2,
            auto: 1,
            launch_or_exit: 2
        }
    );

    let out = state.apply_action(&inputs, ViewAction::SetFilter(TypeFilter::Auto));
    assert_eq!(values(&out), vec![2]);
    assert_eq!(out.selected_id, Some(2));

    let out = state.apply_action(&inputs, ViewAction::SetFilter(TypeFilter::LaunchOrExit));
    assert_eq!(values(&out), vec![4, 3]);
    assert_eq!(out.selected_id, Some(4));
    assert_eq!(out.title_count, 2);

    let out = state.apply_action(&inputs, ViewAction::SetFilter(TypeFilter::All));
    assert_eq!(values(&out), vec![6, 5, 4, 3, 2, 1]);
    assert_eq!(out.title_count, 6);

    // Recycle ignores type filters (and has no tabs): `types` is zero there,
    // while the sidebar still reflects the complete dataset.
    let out = state.apply_action(&inputs, ViewAction::SetKind(ViewKind::Recycle));
    assert_eq!(values(&out), vec![50, 60]);
    assert_eq!(out.filter, None);
    assert_eq!(out.counts.types, TypeCounts::default());
    assert_eq!(out.counts.sidebar.all, 6);
    assert_eq!(out.counts.sidebar.recycle, 2);
    let out = state.apply_action(&inputs, ViewAction::SetFilter(TypeFilter::Manual));
    assert_eq!(values(&out), vec![50, 60]);
    assert_eq!(out.filter, None);
    assert_eq!(out.counts.types, TypeCounts::default());
}

// ---------------------------------------------------------------------------
// 23. Note edit: display title + search
// ---------------------------------------------------------------------------

#[test]
fn note_edit_changes_display_title_and_search_without_losing_title_search() {
    let mut row = snap(1, 100, "auto");
    row.title = "定时备份".into();
    row.note = "  Boss 门口  ".into();
    let inputs = ViewInputs::from_active(vec![row]);

    let out = render(&inputs, &ViewState::default());
    // Display title is the trimmed note (raw note itself stays untouched).
    assert_eq!(out.items[0].display_title, "Boss 门口");
    assert_eq!(out.items[0].snapshot.note, "  Boss 门口  ");
    assert_eq!(query_ids(&inputs, ViewKind::All, "boss"), vec![1]);
    assert_eq!(query_ids(&inputs, ViewKind::All, "门口"), vec![1]);
    // The old title stays searchable while a note is present (US-24).
    assert_eq!(query_ids(&inputs, ViewKind::All, "定时备份"), vec![1]);
    // Display title also matches (redundant with note/title, harmless).
    assert_eq!(query_ids(&inputs, ViewKind::All, "boss 门口"), vec![1]);

    // Clear the note: display title falls back to title and the old note text
    // no longer matches; the title still does.
    let mut edited = inputs.clone();
    edited.active[0].note = "   ".into();
    let out = render(&edited, &ViewState::default());
    assert_eq!(out.items[0].display_title, "定时备份");
    assert!(query_ids(&edited, ViewKind::All, "boss").is_empty());
    assert_eq!(query_ids(&edited, ViewKind::All, "定时"), vec![1]);

    // Selection survives a note edit (same id, still visible).
    let mut state = ViewState::default();
    state.reconcile(&inputs);
    assert_eq!(state.selected_id, Some(1));
    let out = state.reconcile(&edited);
    assert_eq!(out.selected_id, Some(1));
}

// ---------------------------------------------------------------------------
// 24. Profile switch: Reset selects the new profile's first row
// ---------------------------------------------------------------------------

#[test]
fn profile_switch_reset_selects_new_first_row_or_none_when_empty() {
    let old_inputs = ViewInputs::new(
        vec![
            starred(snap(1, 300, "manual"), true),
            starred(snap(2, 200, "auto"), true),
        ],
        Some(rp_snapshot(9, 10)),
        vec![deleted(snap(8, 5, "manual"), 20)],
    );
    let mut state = ViewState {
        kind: ViewKind::Starred,
        filter: TypeFilter::Manual,
        query: "快照".into(),
        page: 1,
        selected_id: Some(1),
    };
    let _ = render(&old_inputs, &state);

    // New profile with different identity data; the old selection is not present.
    let new_inputs = ViewInputs::new(
        vec![
            snap(201, 5000, "manual"),
            snap(202, 4000, "auto"),
            snap(203, 3000, "manual"),
        ],
        None,
        vec![],
    );
    let out = state.apply_action(&new_inputs, ViewAction::Reset);
    assert_eq!(out.kind, ViewKind::All);
    assert_eq!(out.filter, Some(TypeFilter::All));
    assert_eq!(out.query, "");
    assert_eq!(out.page_info.page, 0);
    assert_eq!(values(&out), vec![201, 202, 203]);
    assert_eq!(out.selected_id, Some(201));
    assert_eq!(out.selected_index, Some(0));
    assert_eq!(out.selected_filtered_index, Some(0));
    assert_eq!(out.title_count, 3);
    assert_eq!(
        out.counts.sidebar,
        SidebarCounts {
            all: 3,
            starred: 0,
            recycle: 0
        }
    );
    assert_eq!(
        out.counts.types,
        TypeCounts {
            all: 3,
            manual: 2,
            auto: 1,
            launch_or_exit: 0
        }
    );
    assert!(!out.has_restore_point);
    // State reset too.
    assert_eq!(state.kind, ViewKind::All);
    assert_eq!(state.filter, TypeFilter::All);
    assert!(state.query.is_empty());
    assert_eq!(state.page, 0);
    assert_eq!(state.selected_id, Some(201));

    // Switching to an empty profile: empty state with no selection.
    let out = state.apply_action(&ViewInputs::default(), ViewAction::Reset);
    assert!(out.is_empty());
    assert_eq!(out.selected_id, None);
    assert_eq!(out.selected_index, None);
    assert_eq!(out.title_count, 0);
    assert_eq!(out.counts, ViewCounts::default());
    assert_eq!(state.selected_id, None);
    assert_eq!(state.page, 0);
    assert_eq!(state.kind, ViewKind::All);
    assert_eq!(state.filter, TypeFilter::All);
}

// ---------------------------------------------------------------------------
// 25. Rescued old restore point (service turns it into a manual active row)
// ---------------------------------------------------------------------------

#[test]
fn rescued_old_restore_point_as_manual_is_active_and_not_numbered() {
    // The service performs the data transition; the reducer only sees the
    // resulting active manual row with seq_num=0 and displayed title preserved.
    let mut rescued = rp_snapshot(41, 500);
    rescued.deleted = false;
    rescued.deleted_at = 0;
    rescued.category = "manual".into();
    let inputs = ViewInputs::new(vec![rescued, snap(42, 600, "manual")], None, vec![]);

    let out = render(&inputs, &ViewState::default());
    assert_eq!(values(&out), vec![42, 41]);
    assert_eq!(out.items[1].display_title, "还原前自动保护");
    assert!(out.items.iter().all(|i| i.section == ItemSection::Snapshot));
    assert_eq!(out.counts.sidebar.all, 2);
    assert_eq!(out.counts.sidebar.recycle, 0);
    assert_eq!(out.counts.types.manual, 2);
    assert!(!out.has_restore_point);
    assert_eq!(out.restore_point_id, None);

    // seq_num=0 is never matchable as a sequence, even after rescue.
    assert_eq!(query_ids(&inputs, ViewKind::All, "#0"), Vec::<i64>::new());
    assert_eq!(query_ids(&inputs, ViewKind::All, "#41"), Vec::<i64>::new());
    assert_eq!(query_ids(&inputs, ViewKind::All, "41"), Vec::<i64>::new());
    // It is a normal searchable snapshot now.
    assert_eq!(query_ids(&inputs, ViewKind::All, "还原前"), vec![41]);
    assert_eq!(query_ids(&inputs, ViewKind::All, "手动"), vec![42, 41]);
}

// ---------------------------------------------------------------------------
// 26. Keyboard list selection: SelectAdjacent & SelectPageEdge (B7)
// ---------------------------------------------------------------------------

#[test]
fn select_adjacent_crosses_pages_saturates_extreme_deltas_and_handles_recycle() {
    // 8 active rows => newest first: 8, 7, 6, 5, 4, 3 (page 0), 2, 1 (page 1).
    let active: Vec<ViewSnapshot> = (1..=8).map(|id| snap(id, id * 100, "manual")).collect();
    let rp = rp_snapshot(90, 50);
    let deleted_rows = vec![
        deleted(snap(101, 100, "manual"), 200),
        deleted(snap(102, 100, "manual"), 300),
    ];
    let inputs = ViewInputs::new(active, Some(rp), deleted_rows);

    let mut state = ViewState::default();
    let out = state.reconcile(&inputs);
    assert_eq!(out.page_info.page, 0);
    assert_eq!(out.selected_id, Some(8));

    // Clamped at top -> no change.
    let (changed, out) = state.select_adjacent(&inputs, -1);
    assert!(!changed);
    assert_eq!(out.selected_id, Some(8));
    assert_eq!(out.page_info.page, 0);

    // Zero delta -> no change.
    let (changed, out) = state.select_adjacent(&inputs, 0);
    assert!(!changed);
    assert_eq!(out.selected_id, Some(8));

    // Jump to end of page 0 via SelectPageEdge { first: false }.
    let out = state.apply_action(&inputs, ViewAction::SelectPageEdge { first: false });
    assert_eq!(out.page_info.page, 0);
    assert_eq!(out.selected_id, Some(3));
    let (changed, _) = state.select_page_edge(&inputs, false);
    assert!(!changed);

    // Cross page 0 -> page 1 with +1.
    let out = state.apply_action(&inputs, ViewAction::SelectAdjacent(1));
    assert_eq!(out.page_info.page, 1);
    assert_eq!(out.selected_id, Some(2));
    assert_eq!(out.selected_filtered_index, Some(6));

    // Extreme positive delta saturates cleanly to the last item without overflow.
    let (changed, out) = state.select_adjacent(&inputs, isize::MAX);
    assert!(changed);
    assert_eq!(out.page_info.page, 1);
    assert_eq!(out.selected_id, Some(1));
    let (changed, _) = state.select_adjacent(&inputs, isize::MAX);
    assert!(!changed);

    // Cross page 1 -> page 0 back via -2.
    let out = state.apply_action(&inputs, ViewAction::SelectAdjacent(-2));
    assert_eq!(out.page_info.page, 0);
    assert_eq!(out.selected_id, Some(3));

    // Extreme negative delta saturates cleanly to the first item without overflow.
    let (changed, out) = state.select_adjacent(&inputs, isize::MIN);
    assert!(changed);
    assert_eq!(out.page_info.page, 0);
    assert_eq!(out.selected_id, Some(8));

    // SelectPageEdge { first: true } when already first is a no-op; moving +1 then first=true jumps back.
    let (changed, _) = state.select_page_edge(&inputs, true);
    assert!(!changed);
    let _ = state.apply_action(&inputs, ViewAction::SelectAdjacent(2));
    assert_eq!(state.selected_id, Some(6));
    let (changed, out) = state.select_page_edge(&inputs, true);
    assert!(changed);
    assert_eq!(out.selected_id, Some(8));

    // Recycle view (unpaginated): [90 (RP), 102, 101].
    let mut rstate = ViewState::for_view(ViewKind::Recycle);
    let out = rstate.reconcile(&inputs);
    assert_eq!(out.selected_id, Some(90));
    let out = rstate.apply_action(&inputs, ViewAction::SelectAdjacent(1));
    assert_eq!(out.page_info.page, 0);
    assert_eq!(out.selected_id, Some(102));
    let out = rstate.apply_action(&inputs, ViewAction::SelectPageEdge { first: false });
    assert_eq!(out.selected_id, Some(101));
    let out = rstate.apply_action(&inputs, ViewAction::SelectPageEdge { first: true });
    assert_eq!(out.selected_id, Some(90));

    // Empty inputs: both actions safely return changed=false and selected_id=None.
    let mut empty_state = ViewState::default();
    let (changed, out) = empty_state.select_adjacent(&ViewInputs::default(), 1);
    assert!(!changed);
    assert_eq!(out.selected_id, None);
    let (changed, out) = empty_state.select_page_edge(&ViewInputs::default(), true);
    assert!(!changed);
    assert_eq!(out.selected_id, None);
}
