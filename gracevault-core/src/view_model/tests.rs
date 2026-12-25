//! Unit tests for `view_model` (pure, no I/O).

use chrono::{Local, TimeZone};
    use super::*;

    fn snapshot(id: i64, created_at: i64, category: &str) -> ViewSnapshot {
        ViewSnapshot {
            id,
            seq_num: id,
            title: format!("快照{id}"),
            category: category.to_string(),
            created_at,
            ..ViewSnapshot::default()
        }
    }

    #[test]
    fn module_smoke_default_selection_and_counts() {
        let inputs = ViewInputs::from_active(vec![
            snapshot(1, 100, "manual"),
            snapshot(2, 200, "auto"),
            snapshot(3, 300, "manual"),
        ]);
        let output = render(&inputs, &ViewState::default());
        assert_eq!(output.selected_id, Some(3));
        assert_eq!(output.title_count, 3);
        assert_eq!(output.counts.sidebar.all, 3);
        assert_eq!(output.counts.types.manual, 2);
        assert_eq!(output.counts.types.auto, 1);
        assert_eq!(output.counts.types.launch_or_exit, 0);
    }

    #[test]
    fn module_smoke_note_wins_display_title_and_is_searchable() {
        let mut row = snapshot(1, 100, "manual");
        row.title = "定时备份".into();
        row.note = "Boss 门口".into();
        let inputs = ViewInputs::from_active(vec![row]);
        let output = render(&inputs, &ViewState::default());
        assert_eq!(output.items[0].display_title, "Boss 门口");
        let mut state = ViewState::default();
        let output = state.apply_action(&inputs, ViewAction::SetQuery("定时备份".into()));
        assert_eq!(output.title_count, 1);
        let output = state.apply_action(&inputs, ViewAction::SetQuery("boss".into()));
        assert_eq!(output.title_count, 1);
    }

    #[test]
    fn module_smoke_sequence_and_bare_numbers() {
        let mut zero = snapshot(9, 50, "pre_restore");
        zero.seq_num = 0;
        let mut a = snapshot(12, 100, "manual");
        a.title = "甲".into();
        let mut b = snapshot(120, 90, "auto");
        b.title = "乙".into();
        let mut rp = snapshot(5, 80, "pre_restore");
        rp.title = "还原前自动保护".into();
        let inputs = ViewInputs::new(vec![a, b], Some(rp), vec![zero]);
        let mut state = ViewState::for_view(ViewKind::Recycle);
        let output = state.apply_action(&inputs, ViewAction::SetQuery("#0".into()));
        assert_eq!(output.title_count, 0, "#0 must not match seq_num=0");
        let output = state.apply_action(&inputs, ViewAction::SetQuery("#5".into()));
        assert_eq!(output.title_count, 1);
        assert_eq!(output.selected_id, Some(5));
        // Active rows live in All, not in the recycle bin.
        let _ = state.apply_action(&inputs, ViewAction::SetKind(ViewKind::All));
        let output = state.apply_action(&inputs, ViewAction::SetQuery("#12".into()));
        assert_eq!(output.title_count, 2, "#12 prefix-matches #12 and #120");
        let output = state.apply_action(&inputs, ViewAction::SetQuery("12".into()));
        assert_eq!(output.title_count, 1, "bare 12 is an exact seq match");
        assert_eq!(output.selected_id, Some(12));
    }

    #[test]
    fn module_smoke_recycle_ordering_and_fallback_deleted_at() {
        let mut legacy = snapshot(3, 900, "manual");
        legacy.deleted = true;
        legacy.deleted_at = 0;
        let mut d1 = snapshot(2, 100, "auto");
        d1.deleted = true;
        d1.deleted_at = 500;
        let mut d2 = snapshot(1, 50, "manual");
        d2.deleted = true;
        d2.deleted_at = 500;
        let rp = snapshot(10, 10, "pre_restore");
        let inputs = ViewInputs::new(vec![], Some(rp), vec![d1, d2, legacy]);
        let output = render(&inputs, &ViewState::for_view(ViewKind::Recycle));
        let ids: Vec<i64> = output.items.iter().map(|i| i.id()).collect();
        assert_eq!(ids, vec![10, 3, 2, 1]);
        assert!(output.items[0].is_restore_point());
        assert!(output.items[1].is_deleted());
        assert_eq!(output.counts.sidebar.recycle, 4);
    }

    #[test]
    fn module_smoke_reconcile_keep_selection_follows_page() {
        let rows: Vec<ViewSnapshot> = (1..=7).map(|id| snapshot(id, id * 100, "manual")).collect();
        let before = ViewInputs::from_active(rows.clone());
        let mut state = ViewState::default();
        let output = state.reconcile(&before);
        assert_eq!(output.selected_id, Some(7));
        let _ = state.apply_action(&before, ViewAction::Select(1));
        // Put selection on the last row of page 0, then prepend a newer row.
        let mut state = ViewState::default();
        let _ = state.apply_action(&before, ViewAction::Select(2));
        assert_eq!(state.selected_id, Some(2));
        let mut after_rows = rows;
        after_rows.push(snapshot(8, 800, "manual"));
        let after = ViewInputs::from_active(after_rows);
        let output = state.reconcile_keep_selection(&after);
        assert_eq!(output.selected_id, Some(2));
        assert_eq!(output.page_info.page, 1);
        // Plain reconcile would instead fall back to page 0's first row.
        let mut page_zero = ViewState {
            selected_id: Some(2),
            ..ViewState::default()
        };
        let output = page_zero.reconcile(&after);
        assert_eq!(output.page_info.page, 0);
        assert_eq!(output.selected_id, Some(8));
    }

    #[test]
    fn module_smoke_view_scoped_types_and_empty_reasons() {
        let mut manual_starred = snapshot(1, 100, "manual");
        manual_starred.starred = true;
        let inputs = ViewInputs::from_active(vec![manual_starred, snapshot(2, 50, "auto")]);

        let all = render(&inputs, &ViewState::default());
        assert_eq!(
            all.counts.types,
            TypeCounts {
                all: 2,
                manual: 1,
                auto: 1,
                launch_or_exit: 0
            }
        );
        let starred = render(&inputs, &ViewState::for_view(ViewKind::Starred));
        assert_eq!(
            starred.counts.types,
            TypeCounts {
                all: 1,
                manual: 1,
                auto: 0,
                launch_or_exit: 0
            }
        );
        assert_eq!(starred.counts.types, starred.counts.starred_types);
        let recycle = render(&inputs, &ViewState::for_view(ViewKind::Recycle));
        assert_eq!(recycle.counts.types, TypeCounts::default());
        assert_eq!(recycle.empty_reason(), Some(EmptyReason::EmptyRecycle));

        // No data + query is "no data", never "no search results".
        let no_data = render(
            &ViewInputs::default(),
            &ViewState {
                query: "x".into(),
                ..ViewState::default()
            },
        );
        assert_eq!(no_data.empty_reason(), Some(EmptyReason::NoData));
        assert!(!no_data.is_empty_due_to_search());
        assert!(!no_data.is_empty_due_to_filter());

        let no_match = render(
            &inputs,
            &ViewState {
                query: "zzz".into(),
                ..ViewState::default()
            },
        );
        assert_eq!(no_match.empty_reason(), Some(EmptyReason::NoSearchResults));
        assert!(no_match.is_empty_due_to_search());
        assert!(!no_match.is_empty_due_to_filter());

        let no_filter = render(
            &inputs,
            &ViewState {
                filter: TypeFilter::LaunchOrExit,
                ..ViewState::default()
            },
        );
        assert_eq!(no_filter.empty_reason(), Some(EmptyReason::NoFilterMatches));
        assert!(no_filter.is_empty_due_to_filter());
        assert!(!no_filter.is_empty_due_to_search());
    }

    #[test]
    fn module_smoke_date_short_forms_do_not_bleed() {
        let ts = |year: i32, month: u32, day: u32| {
            Local
                .with_ymd_and_hms(year, month, day, 12, 0, 0)
                .single()
                .expect("valid local noon")
                .timestamp()
        };
        let inputs = ViewInputs::from_active(vec![
            snapshot(1, ts(2026, 1, 5), "manual"),
            snapshot(2, ts(2026, 11, 5), "manual"),
            snapshot(3, ts(2026, 1, 15), "manual"),
            snapshot(4, ts(2026, 12, 1), "manual"),
            snapshot(5, ts(2026, 12, 10), "manual"),
            snapshot(6, ts(2026, 10, 8), "manual"),
        ]);
        let ids = |query: &str| -> Vec<i64> {
            let mut state = ViewState {
                query: query.to_string(),
                ..ViewState::default()
            };
            let first = render(&inputs, &state);
            let mut all: Vec<i64> = first.items.iter().map(|item| item.id()).collect();
            for page in 1..first.page_info.page_count {
                state.page = page;
                all.extend(render(&inputs, &state).items.iter().map(|item| item.id()));
            }
            all
        };
        assert_eq!(ids("1月5日"), vec![1]);
        assert_eq!(ids("11月5日"), vec![2]);
        assert_eq!(ids("1月15日"), vec![3]);
        assert_eq!(ids("12-1"), vec![4]);
        assert_eq!(ids("2026-1"), vec![3, 1]);
        assert_eq!(ids("2026-10"), vec![6]);
    }
