//! Pure view-model / reducer for GraceVault (Batch 1).
//!
//! This module owns the headless, deterministic rules behind the three primary
//! views (`All` / `Starred` / `Recycle`): type filtering, search, sorting,
//! pagination, selection fallback and count scopes (US-09..17, US-37..43,
//! US-53). It performs **no I/O**, reads **no clock** (`now`) and has no UI
//! dependencies. The service layer maps its storage rows into [`ViewSnapshot`]
//! and calls the reducer; a future GPUI shell only renders [`ViewOutput`].
//!
//! # Rules fixed by this module
//!
//! * Views: `All` and `Starred` contain only active, non-deleted, non-`pre_restore`
//!   rows (`Starred` additionally requires `starred`). `Recycle` contains the
//!   single active restore point (if any, pinned first) followed by all deleted
//!   rows. Deleted rows that used to be restore points (`category ==
//!   "pre_restore"`, `deleted == true`) are ordinary deleted rows: they keep
//!   their title (`还原前自动保护`) but sort by `deleted_at`.
//! * Ordering: `All` / `Starred` use `created_at DESC, id DESC`. `Recycle` pins
//!   the active restore point first and sorts deleted rows by effective
//!   `deleted_at DESC, id DESC`, where `deleted_at <= 0` falls back to
//!   `created_at` (legacy/odd rows).
//! * Pagination: 6 rows per page in `All` / `Starred`. `Recycle` has no type
//!   filter and no pagination (all matching rows are returned on one page).
//! * Search (`query`, trimmed, case-insensitive; empty = everything): matches
//!   `title`, `note`, `char_name`, `location_name`, `location_aliases`,
//!   category labels (手动/定时/启动/退出/还原点/已删除 ...), `#seq` and
//!   local-time date/time fields of `created_at` (for deleted rows also
//!   `deleted_at`). It never reads the system clock.
//!   - `#<digits>` is a prefix match on `#seq_num` (e.g. `#1` matches `#1`,
//!     `#12`, `#120`); bare digits are an exact `seq_num` match (`12` only
//!     matches #12). A row with `seq_num == 0` never matches `#`/sequence
//!     queries ("historical restore points are not numbered").
//!   - Date/time queries are parsed into local calendar/time fields and
//!     compared field by field, so short forms cannot bleed into neighbouring
//!     rows: `1月5日` matches Jan 5 only (never Nov 5 or Jan 15), `12-1`
//!     matches Dec 1 only (never Dec 10..19), and `2026-1` matches January
//!     2026 only (never Oct/Nov/Dec 2026). Supported forms include
//!     `2026年12月18日`, `2026-12-18`, `2026/12/18`, `2026.12.18`,
//!     `20261218`, `2026-1-5` / `2026/1/5` / `2026.1.5`, `2026年1月`,
//!     `2026-12` / `202612`, `2026年` / `2026`, `12月18日`, `12-18`,
//!     `12月`, `12:34`, `9:05`, `23:59:00`, weekday labels (`周五`,
//!     `星期五`, `星期六`, `周日`, `星期日`, ...), and date+time
//!     combinations such as `2026-12-18 12:34`, `2026年12月18日 12:34`,
//!     `2026-12-18T12:34` or `2026年12月18日12:34`. A query that also parses
//!     as a sequence number (e.g. `2026`) matches both interpretations; bare
//!     short numbers (`12`, `18`) are sequence queries only. Forms outside
//!     this set (`2026年12月18号`, `12点34分`, `周天`, ...) only participate
//!     in plain text matching.
//! * Counts: [`ViewCounts::sidebar`] (three views) is computed over the
//!   **complete** dataset and never changes with the search query, type filter,
//!   page or current view. [`ViewCounts::types`] holds the four type-tab
//!   counts for the **current view's** complete dataset: `All` = full active
//!   set, `Starred` = starred active set, `Recycle` = all zeros (no tabs
//!   there). It never changes with the search query, selected tab or page.
//!   [`ViewCounts::starred_types`] is kept as a compatibility alias for the
//!   starred-active breakdown (it equals `types` in the Starred view).
//!   `title_count` ("N 个时刻" / "N 项"), page info and the item list follow
//!   search + filter. For the unfiltered recycle bin the title count equals
//!   `(active RP ? 1 : 0) + deleted.len()`; a query narrows the title count
//!   and list while [`SidebarCounts::recycle`] stays full. Empty outputs expose
//!   [`ViewOutput::empty_reason`] (plus [`ViewOutput::is_empty_due_to_search`]
//!   and [`ViewOutput::is_empty_due_to_filter`]) to distinguish "no data",
//!   "nothing starred", "empty recycle bin", "filter matched nothing" and
//!   "search matched nothing".
//! * Selection: with no explicit selection the newest row of the current page
//!   is selected (recycle: the pinned RP first, else newest deleted). After a
//!   view / filter / search / page change, a selection that is still on the
//!   visible page is kept; otherwise the first row of the visible page becomes
//!   selected; an empty page selects nothing (`None`). Out-of-range pages are
//!   clamped. Deletion / save / restore helpers implement the post-operation
//!   selection rules (delete -> next row, else last row of the previous page,
//!   else empty; save -> All/All/""/new row; restore -> recycle with the new RP;
//!   "查看" -> reveal any row across views/pages).
//!
//! Only `#[cfg(test)]`-free pure code lives here; integration tests are in
//! `tests/view_model_b1.rs`.

use std::collections::HashSet;

use chrono::{Datelike, Local, TimeZone, Timelike, Weekday};
use serde::{Deserialize, Serialize};

/// Rows per page in the two main views (`All`, `Starred`).
pub const PAGE_SIZE: usize = 6;

/// The three primary views (US-09).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ViewKind {
    /// Active snapshots (not deleted, not a restore point).
    #[default]
    All,
    /// Starred subset of `All`.
    Starred,
    /// Pinned active restore point + deleted rows.
    Recycle,
}

impl ViewKind {
    /// `true` for the recycle bin (no type filter, no pagination, no grouping).
    pub fn is_recycle(self) -> bool {
        matches!(self, ViewKind::Recycle)
    }
}

/// Type tabs of the main views (US-10). Ignored in the recycle bin.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TypeFilter {
    #[default]
    All,
    Manual,
    Auto,
    LaunchOrExit,
}

impl TypeFilter {
    /// Whether `category` belongs to this tab. `launch` and `exit` share the
    /// `LaunchOrExit` ("启动或退出") tab; `pre_restore` never matches a tab
    /// other than `All`, and is excluded from main views anyway.
    pub fn matches(self, category: &str) -> bool {
        match self {
            TypeFilter::All => true,
            TypeFilter::Manual => category == "manual",
            TypeFilter::Auto => category == "auto",
            TypeFilter::LaunchOrExit => category == "launch" || category == "exit",
        }
    }
}

/// Input row for the pure view-model.
///
/// Mirrors the public fields of `storage::SnapshotRecord` (plus `note`,
/// `deleted`, `deleted_at`) without depending on the storage module, so the
/// two can be developed in parallel. The service layer owns the mapping
/// `SnapshotRecord -> ViewSnapshot`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ViewSnapshot {
    pub id: i64,
    pub seq_num: i64,
    pub steam_id: String,
    pub filename: String,
    pub title: String,
    pub note: String,
    pub category: String,
    pub starred: bool,
    pub created_at: i64,
    pub raw_size: u64,
    pub stored_size: u64,
    pub raw_hash: String,
    pub char_name: Option<String>,
    pub char_level: Option<u32>,
    pub playtime_secs: Option<u32>,
    pub location_name: Option<String>,
    pub location_aliases: Option<String>,
    pub has_thumb: bool,
    pub deleted: bool,
    pub deleted_at: i64,
}

impl ViewSnapshot {
    /// Display name: non-empty trimmed `note` wins, otherwise `title`
    /// (contract: "显示名 = `note` 非空 ? `note` : `title`").
    pub fn display_title(&self) -> &str {
        let note = self.note.trim();
        if note.is_empty() {
            self.title.as_str()
        } else {
            note
        }
    }

    /// Effective "deleted at" used for recycle ordering/search: legacy rows
    /// with `deleted_at == 0` (or another non-positive value) fall back to
    /// `created_at`.
    pub fn effective_deleted_at(&self) -> i64 {
        if self.deleted_at > 0 {
            self.deleted_at
        } else {
            self.created_at
        }
    }
}

/// Full input snapshot for the current profile. Everything the reducer needs
/// is passed in explicitly; there is no ambient state.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ViewInputs {
    /// Active, non-deleted rows. Any `pre_restore` row found here is ignored by
    /// the main views and may act as a restore-point candidate (see below);
    /// any `deleted` row is ignored.
    pub active: Vec<ViewSnapshot>,
    /// The active restore point, if any. When omitted, an active `pre_restore`
    /// row present in `active` is used as a fallback candidate. When several
    /// candidates exist, the newest by `created_at DESC, id DESC` wins (the
    /// storage layer's uniqueness rule), so the recycle bin always has at most
    /// one pinned restore point.
    pub restore_point: Option<ViewSnapshot>,
    /// Deleted rows, including old restore points that were demoted. Rows with
    /// `deleted == false` are ignored defensively. A row with the same id as
    /// the pinned restore point is not shown twice.
    pub deleted: Vec<ViewSnapshot>,
}

impl ViewInputs {
    pub fn new(
        active: Vec<ViewSnapshot>,
        restore_point: Option<ViewSnapshot>,
        deleted: Vec<ViewSnapshot>,
    ) -> Self {
        Self {
            active,
            restore_point,
            deleted,
        }
    }

    /// Build inputs with only active rows (no restore point, no deleted rows).
    pub fn from_active(active: Vec<ViewSnapshot>) -> Self {
        Self {
            active,
            restore_point: None,
            deleted: Vec::new(),
        }
    }

    /// `true` when there is no row at all (e.g. no profile selected). The
    /// render of empty inputs is the generic empty state.
    pub fn is_empty(&self) -> bool {
        self.active.is_empty() && self.restore_point.is_none() && self.deleted.is_empty()
    }
}

/// Reducer state. `selected_id` may be `None` or stale; [`render`] derives the
/// effective selection and [`ViewState::reconcile`] writes the repaired values
/// back into the state.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ViewState {
    pub kind: ViewKind,
    pub filter: TypeFilter,
    pub query: String,
    /// 0-based requested page for the main views. Clamped by `render`;
    /// ignored by the recycle bin.
    pub page: usize,
    pub selected_id: Option<i64>,
}

impl Default for ViewState {
    fn default() -> Self {
        Self {
            kind: ViewKind::All,
            filter: TypeFilter::All,
            query: String::new(),
            page: 0,
            selected_id: None,
        }
    }
}

/// Intent processed by [`ViewState::apply_action`]. Pure data; the service or
/// UI emits it and the reducer produces a fresh [`ViewOutput`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ViewAction {
    /// Switch primary view. A real switch resets the page to 0; the filter and
    /// query are kept (the recycle bin ignores the type filter).
    SetKind(ViewKind),
    /// Switch type tab. Resets the page to 0.
    SetFilter(TypeFilter),
    /// Replace the search query. Resets the page to 0.
    SetQuery(String),
    /// Clear the search query (resets the page when the query was non-empty).
    ClearSearch,
    /// Jump to a 0-based page (clamped by `reconcile`).
    SetPage(usize),
    NextPage,
    PrevPage,
    /// Select a row on the currently visible page. Rows outside the visible
    /// page are rejected and the selection is left untouched.
    Select(i64),
    /// Move selection by `delta` (`-1` previous, `+1` next) across the current
    /// filtered list, crossing page boundaries in paginated views and clamping
    /// cleanly at the first/last row (extreme deltas saturate without overflow).
    SelectAdjacent(isize),
    /// Jump selection to the first (`first == true`, Home) or last
    /// (`first == false`, End) row of the currently visible page.
    SelectPageEdge {
        first: bool,
    },
    /// Drop selection and return to `All / All / "" / page 0`; the first row of
    /// the new dataset (the newest snapshot) is then selected. Used for profile
    /// switches. With empty inputs the selection becomes `None`.
    Reset,
    /// Save succeeded: back to `All`, tab `All`, empty query, page of the
    /// saved row, select it. If the id is missing from the data the fallback
    /// selection (first row of page 0) applies instead of leaving a ghost.
    ShowSaved {
        id: i64,
    },
    /// Restore succeeded: enter the recycle bin, clear the query/filter, and
    /// select `id` (the newly created restore point) when present; otherwise
    /// the pinned RP / first row is selected.
    ShowInRecycle {
        id: Option<i64>,
    },
    /// "查看" / reveal a row even if it is on another page, under another
    /// filter, or in another view. Active rows open in `All` (or remain in
    /// `Starred` when they are starred and that view is current); recycle rows
    /// (active RP or deleted) open in `Recycle`. Query and filter are cleared;
    /// unknown ids leave the state unchanged (except selection reconciliation).
    Reveal {
        id: i64,
    },
}

/// Which section a rendered row belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ItemSection {
    /// Active snapshot in `All` / `Starred`.
    Snapshot,
    /// Pinned active restore point at the top of the recycle bin.
    RestorePoint,
    /// Deleted row (including demoted old restore points) in the recycle bin.
    Deleted,
}

/// A rendered row: the input snapshot plus derived display helpers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ViewItem {
    pub snapshot: ViewSnapshot,
    pub section: ItemSection,
    /// `note` when non-empty (trimmed), else `title`.
    pub display_title: String,
    /// Local calendar date of `created_at` (`YYYY-MM-DD`); empty for invalid
    /// timestamps (`created_at <= 0`).
    pub date_key: String,
    /// Local calendar date of `created_at` (`YYYY年M月D日`); empty for invalid
    /// timestamps.
    pub date_label: String,
    /// For `Deleted` rows only: local calendar date of the effective deletion
    /// time (`deleted_at`, falling back to `created_at` when `deleted_at <= 0`).
    pub deleted_date_key: Option<String>,
    pub deleted_date_label: Option<String>,
}

impl ViewItem {
    fn new(snapshot: &ViewSnapshot, section: ItemSection) -> Self {
        let (date_key, date_label) = date_key_label(snapshot.created_at);
        let (deleted_date_key, deleted_date_label) = if section == ItemSection::Deleted {
            let (k, l) = date_key_label(snapshot.effective_deleted_at());
            (Some(k), Some(l))
        } else {
            (None, None)
        };
        Self {
            snapshot: snapshot.clone(),
            section,
            display_title: snapshot.display_title().to_string(),
            date_key,
            date_label,
            deleted_date_key,
            deleted_date_label,
        }
    }

    pub fn id(&self) -> i64 {
        self.snapshot.id
    }

    pub fn is_restore_point(&self) -> bool {
        self.section == ItemSection::RestorePoint
    }

    pub fn is_deleted(&self) -> bool {
        self.section == ItemSection::Deleted
    }
}

/// A contiguous local-date group inside the current page of a main view.
/// `start_index` is inclusive and `end_index` exclusive, both indices into
/// [`ViewOutput::items`]. The recycle bin has no date groups (`groups` is
/// empty there; its two sections are expressed by [`ViewItem::section`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DateGroup {
    /// `YYYY-MM-DD` in local time.
    pub key: String,
    /// `YYYY年M月D日` in local time.
    pub label: String,
    pub start_index: usize,
    pub end_index: usize,
}

/// Sidebar counts: the three primary views over the **complete** dataset.
/// They never change with search/filter/page/view.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SidebarCounts {
    /// `All` view: active snapshots (non-deleted, non-`pre_restore`).
    pub all: usize,
    /// `Starred` view: starred rows of the active set.
    pub starred: usize,
    /// `Recycle` view: active restore point (0/1) + all deleted rows
    /// (including demoted old restore points).
    pub recycle: usize,
}

/// Type-tab counts over the **complete** active snapshot set (not filtered by
/// search, not filtered by the selected type tab and not narrowed to starred
/// rows). `all == manual + auto + launch_or_exit + (unknown categories)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TypeCounts {
    pub all: usize,
    pub manual: usize,
    pub auto: usize,
    pub launch_or_exit: usize,
}

impl TypeCounts {
    fn from_snapshots<'a, I: IntoIterator<Item = &'a ViewSnapshot>>(items: I) -> Self {
        let mut counts = TypeCounts::default();
        for snapshot in items {
            counts.all += 1;
            match snapshot.category.as_str() {
                "manual" => counts.manual += 1,
                "auto" => counts.auto += 1,
                "launch" | "exit" => counts.launch_or_exit += 1,
                _ => {}
            }
        }
        counts
    }
}

/// All counts exposed separately so the UI never has to guess their scope.
///
/// * [`ViewCounts::sidebar`] is dataset-wide: it does not depend on the view,
///   search, filter or page.
/// * [`ViewCounts::types`] is the type-tab source for the **current view's**
///   complete dataset (All = all active; Starred = starred active; Recycle =
///   zeros). Render the four type tabs from this field.
/// * [`ViewCounts::starred_types`] is a compatibility alias for the
///   starred-active breakdown; it is view-independent and equals `types` while
///   the Starred view is current.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ViewCounts {
    /// Sidebar three-view counts over the complete dataset.
    pub sidebar: SidebarCounts,
    /// Type-tab counts for the **current view's** complete dataset: `All` =
    /// full active set, `Starred` = starred active set, `Recycle` = zeros.
    /// Independent of search, selected tab and page.
    pub types: TypeCounts,
    /// Compatibility alias: type breakdown of the starred active set. Always
    /// view/search/tab independent; in the Starred view it equals `types`.
    pub starred_types: TypeCounts,
}

/// Pagination / range information. For `All` and `Starred`:
/// `page_size = 6`, `page_count = max(1, ceil(total / 6))`, `page` is clamped.
/// For `Recycle`: `paginated = false`, `page = 0`, `page_count = 1`,
/// `page_size = 0`, `start = 0`, `end = total`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PageInfo {
    /// Effective 0-based page after clamping.
    pub page: usize,
    /// Always >= 1 (an empty main view still reports one empty page).
    pub page_count: usize,
    /// 6 for main views, 0 for the recycle bin (not paginated).
    pub page_size: usize,
    /// Total rows after search + filter (same as `title_count`).
    pub total: usize,
    /// 0-based inclusive start index into the filtered list.
    pub start: usize,
    /// 0-based exclusive end index into the filtered list.
    pub end: usize,
    pub paginated: bool,
}

impl PageInfo {
    /// 1-based inclusive range (`start + 1 ..= end`) for "第 X–Y 条" style
    /// labels; `None` when there are no rows.
    pub fn range_1based(&self) -> Option<(usize, usize)> {
        if self.total == 0 {
            None
        } else {
            Some((self.start + 1, self.end))
        }
    }

    pub fn has_prev(&self) -> bool {
        self.paginated && self.page > 0
    }

    pub fn has_next(&self) -> bool {
        self.paginated && self.page + 1 < self.page_count
    }
}

/// Why the visible list is empty. Derived from the complete-dataset counts and
/// the active query/filter/view, so the UI can choose the right empty state
/// (US-72) without guessing from a single boolean.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EmptyReason {
    /// `All` view with no active snapshots at all (empty profile / only
    /// recycle-bin rows). A non-empty query does not change this.
    NoData,
    /// `Starred` view with active snapshots but none starred.
    EmptyStarred,
    /// `Recycle` view with no active restore point and no deleted rows.
    EmptyRecycle,
    /// The current view has rows, but the selected type tab matches none of
    /// them (no query involved, or the query is irrelevant because the filter
    /// already yields nothing).
    NoFilterMatches,
    /// The current view + type filter has rows, but the active search query
    /// matches none of them.
    NoSearchResults,
}

/// Result of rendering a [`ViewState`] against [`ViewInputs`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ViewOutput {
    pub kind: ViewKind,
    /// Effective type filter for the main views; `None` in the recycle bin
    /// (which has no type tabs).
    pub filter: Option<TypeFilter>,
    /// Effective (trimmed) search query that produced this output.
    pub query: String,
    /// Current page rows (main views: at most 6; recycle: all filtered rows).
    pub items: Vec<ViewItem>,
    /// Effective selected id (kept if still on the visible page, else the
    /// first visible row; `None` when the visible page is empty).
    pub selected_id: Option<i64>,
    /// Index of the selection inside [`ViewOutput::items`].
    pub selected_index: Option<usize>,
    /// Index of the selection inside the full filtered list (title count
    /// scope). Useful for tests and for post-removal position logic.
    pub selected_filtered_index: Option<usize>,
    /// "N 个时刻" (main views) / "N 项" (recycle) after search + filter.
    pub title_count: usize,
    pub page_info: PageInfo,
    /// Date groups of the current page (main views only; empty in recycle).
    pub groups: Vec<DateGroup>,
    /// Sidebar counts (dataset-wide) + type-tab counts (current view) +
    /// compatibility starred breakdown. See [`ViewCounts`].
    pub counts: ViewCounts,
    /// Whether the complete dataset has an active restore point (independent of
    /// the current query/view). Used for the "暂无还原点" hint.
    pub has_restore_point: bool,
    /// Id of the active restore point in the complete dataset, if any.
    pub restore_point_id: Option<i64>,
}

impl ViewOutput {
    /// `true` when the visible page has no rows (empty state).
    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    /// Visible rows of the current page.
    pub fn visible(&self) -> &[ViewItem] {
        &self.items
    }

    /// The selected row of the current page, if any.
    pub fn selected_item(&self) -> Option<&ViewItem> {
        self.selected_index.and_then(|ix| self.items.get(ix))
    }

    /// `true` when a search query (non-empty after trim) is active.
    pub fn has_query(&self) -> bool {
        !self.query.is_empty()
    }

    /// Why the visible list is empty, or `None` when it has rows.
    ///
    /// The classification is derived from the complete-dataset counts plus the
    /// active view/filter/query:
    /// * the current view's dataset is empty -> [`EmptyReason::NoData`] (All),
    ///   [`EmptyReason::EmptyStarred`] (Starred), [`EmptyReason::EmptyRecycle`]
    ///   (Recycle); an active query does not turn these into "no search
    ///   results";
    /// * the selected type tab already yields no rows without the query ->
    ///   [`EmptyReason::NoFilterMatches`] (filter takes precedence over query);
    /// * otherwise a non-empty query -> [`EmptyReason::NoSearchResults`].
    pub fn empty_reason(&self) -> Option<EmptyReason> {
        if !self.items.is_empty() {
            return None;
        }
        let (view_total, filtered_without_query) = match self.kind {
            ViewKind::All | ViewKind::Starred => {
                // `types` is the current view's complete type breakdown: full
                // active set for All, starred active set for Starred.
                let counts = self.counts.types;
                let without_query = match self.filter.unwrap_or(TypeFilter::All) {
                    TypeFilter::All => counts.all,
                    TypeFilter::Manual => counts.manual,
                    TypeFilter::Auto => counts.auto,
                    TypeFilter::LaunchOrExit => counts.launch_or_exit,
                };
                (counts.all, without_query)
            }
            // Recycle has no type filter: every filtered row is "unfiltered".
            ViewKind::Recycle => (self.counts.sidebar.recycle, self.counts.sidebar.recycle),
        };
        if view_total == 0 {
            return Some(match self.kind {
                ViewKind::All => EmptyReason::NoData,
                ViewKind::Starred => {
                    if self.counts.sidebar.all == 0 {
                        EmptyReason::NoData
                    } else {
                        EmptyReason::EmptyStarred
                    }
                }
                ViewKind::Recycle => EmptyReason::EmptyRecycle,
            });
        }
        if filtered_without_query == 0 {
            return Some(EmptyReason::NoFilterMatches);
        }
        if self.has_query() {
            return Some(EmptyReason::NoSearchResults);
        }
        None
    }

    /// `true` only for "rows exist for this view + selected tab, but the
    /// search query matches none of them". Empty data, an empty Starred view,
    /// an empty recycle bin and a filter with no matching rows are **not**
    /// search-empty states (see [`ViewOutput::empty_reason`]).
    pub fn is_empty_due_to_search(&self) -> bool {
        matches!(self.empty_reason(), Some(EmptyReason::NoSearchResults))
    }

    /// `true` when the view has rows but the selected type tab matches none of
    /// them (the filter, not the query, is why nothing is visible).
    pub fn is_empty_due_to_filter(&self) -> bool {
        matches!(self.empty_reason(), Some(EmptyReason::NoFilterMatches))
    }
}

// ---------------------------------------------------------------------------
// Search helpers
// ---------------------------------------------------------------------------

/// A parsed query: trimmed, lowercased, plus the precomputed date/time field
/// specification (if the query parses as a date/time expression). A query that
/// does not parse has no date/time interpretation; bare short numbers (`12`,
/// `18`) fail to parse and stay sequence-only.
struct Query<'a> {
    trimmed: &'a str,
    lower: String,
    date_spec: Option<DateSpec>,
}

impl<'a> Query<'a> {
    fn new(raw: &'a str) -> Self {
        let trimmed = raw.trim();
        let lower = trimmed.to_lowercase();
        let date_spec = parse_date_query(&lower);
        Self {
            trimmed,
            lower,
            date_spec,
        }
    }

    fn matches(&self, snapshot: &ViewSnapshot, section: ItemSection) -> bool {
        if self.lower.is_empty() {
            return true;
        }
        // 1. Text fields + category/state labels.
        if text_haystack(snapshot, section).contains(&self.lower) {
            return true;
        }
        // 2. `#seq` / bare sequence number.
        if seq_matches(snapshot.seq_num, &self.lower) {
            return true;
        }
        // 3. Local date/time fields (when the query parses as a date/time).
        if let Some(spec) = self.date_spec.as_ref() {
            if date_matches(snapshot, section, spec) {
                return true;
            }
        }
        false
    }
}

/// All searchable text for a row, lowercased. `title` and `note` are both
/// present even when the note wins the display name, so old titles stay
/// searchable after adding a note (US-24).
fn text_haystack(snapshot: &ViewSnapshot, section: ItemSection) -> String {
    let mut haystack = String::with_capacity(96);
    haystack.push_str(&snapshot.title);
    haystack.push(' ');
    haystack.push_str(&snapshot.note);
    haystack.push(' ');
    haystack.push_str(snapshot.display_title());
    haystack.push(' ');
    if let Some(value) = &snapshot.char_name {
        haystack.push_str(value);
        haystack.push(' ');
    }
    if let Some(value) = &snapshot.location_name {
        haystack.push_str(value);
        haystack.push(' ');
    }
    if let Some(value) = &snapshot.location_aliases {
        haystack.push_str(value);
        haystack.push(' ');
    }
    for term in category_terms(&snapshot.category) {
        haystack.push_str(term);
        haystack.push(' ');
    }
    match section {
        ItemSection::Snapshot => {}
        ItemSection::RestorePoint => haystack.push_str("还原点 "),
        ItemSection::Deleted => haystack.push_str("已删除 已删除的快照 "),
    }
    haystack.to_lowercase()
}

/// Searchable category/state labels for a category. Covers the visible labels
/// (`手动保存`, `定时备份`, `进游戏时`, `退游戏时`, `还原前保护`) and the
/// shorter/alias forms users type (`手动`, `定时`, `启动`, `退出`, `还原点`).
fn category_terms(category: &str) -> &'static [&'static str] {
    match category {
        "manual" => &["manual", "手动", "手动保存", "手动快照"],
        "auto" => &["auto", "自动", "自动备份", "定时", "定时备份"],
        "launch" => &["launch", "启动", "启动时", "进游戏", "进游戏时"],
        "exit" => &["exit", "退出", "退出时", "退游戏", "退游戏时"],
        "pre_restore" => &[
            "pre_restore",
            "还原点",
            "还原前保护",
            "还原前自动保护",
            "保护",
        ],
        _ => &[],
    }
}

/// `#<digits>` prefix match on `#seq_num`; bare digits exact-match `seq_num`.
/// `seq_num == 0` never matches (historical restore points are unnumbered).
fn seq_matches(seq_num: i64, query_lower: &str) -> bool {
    if seq_num <= 0 || query_lower.is_empty() {
        return false;
    }
    if let Some(rest) = query_lower.strip_prefix('#') {
        if rest.is_empty() || !rest.chars().all(|c| c.is_ascii_digit()) {
            return false;
        }
        return format!("#{seq_num}").starts_with(query_lower);
    }
    if query_lower.chars().all(|c| c.is_ascii_digit()) {
        return seq_num.to_string() == query_lower;
    }
    false
}

/// Parsed local date/time query. Every `Some` field must equal the row's local
/// timestamp field; `None` means "not specified". Field-by-field comparison is
/// what makes short forms boundary-safe: `12-1` is (month 12, day 1), so it
/// can never match day 10..19; `1月5日` is (month 1, day 5), so it can never
/// match November or the 15th; `2026-1` is (year 2026, month 1), so it can
/// never match October-December.
#[derive(Debug, Clone, Copy, Default)]
struct DateSpec {
    year: Option<i32>,
    month: Option<u32>,
    day: Option<u32>,
    hour: Option<u32>,
    minute: Option<u32>,
    second: Option<u32>,
    weekday: Option<Weekday>,
}

impl DateSpec {
    fn is_empty(&self) -> bool {
        self.year.is_none()
            && self.month.is_none()
            && self.day.is_none()
            && self.hour.is_none()
            && self.minute.is_none()
            && self.second.is_none()
            && self.weekday.is_none()
    }
}

#[derive(Debug, Clone, Copy)]
struct TimeParts {
    hour: u32,
    minute: u32,
    second: Option<u32>,
}

fn all_ascii_digits(text: &str) -> bool {
    !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit())
}

fn parse_digits(text: &str) -> Option<u32> {
    if all_ascii_digits(text) {
        text.parse::<u32>().ok()
    } else {
        None
    }
}

fn in_range(value: Option<u32>, min: u32, max: u32) -> Option<u32> {
    value.filter(|v| (min..=max).contains(v))
}

fn parse_weekday(text: &str) -> Option<Weekday> {
    match text {
        "周一" | "星期一" => Some(Weekday::Mon),
        "周二" | "星期二" => Some(Weekday::Tue),
        "周三" | "星期三" => Some(Weekday::Wed),
        "周四" | "星期四" => Some(Weekday::Thu),
        "周五" | "星期五" => Some(Weekday::Fri),
        "周六" | "星期六" => Some(Weekday::Sat),
        "周日" | "星期日" => Some(Weekday::Sun),
        _ => None,
    }
}

/// Parse a Chinese date form: `Y年M月D日`, `Y年M月`, `Y年`, `M月D日`, `M月`.
fn parse_chinese_date(text: &str) -> Option<DateSpec> {
    let mut spec = DateSpec::default();
    if let Some(rest) = text.strip_suffix('日') {
        // `Y年M月D日` or `M月D日`.
        let (year_part, month_day) = match rest.split_once('年') {
            Some((year, month_day)) => (Some(year), month_day),
            None => (None, rest),
        };
        let (month_part, day_part) = month_day.split_once('月')?;
        if let Some(year_part) = year_part {
            if year_part.len() != 4 {
                return None;
            }
            let year = parse_digits(year_part)? as i32;
            if !(1..=9999).contains(&year) {
                return None;
            }
            spec.year = Some(year);
        }
        spec.month = Some(in_range(parse_digits(month_part), 1, 12)?);
        spec.day = Some(in_range(parse_digits(day_part), 1, 31)?);
        return Some(spec);
    }
    if let Some(rest) = text.strip_suffix('月') {
        // `Y年M月` or `M月`.
        let (year_part, month_part) = match rest.split_once('年') {
            Some((year, month)) => (Some(year), month),
            None => (None, rest),
        };
        if let Some(year_part) = year_part {
            if year_part.len() != 4 {
                return None;
            }
            let year = parse_digits(year_part)? as i32;
            if !(1..=9999).contains(&year) {
                return None;
            }
            spec.year = Some(year);
        }
        spec.month = Some(in_range(parse_digits(month_part), 1, 12)?);
        return Some(spec);
    }
    if let Some(year_part) = text.strip_suffix('年') {
        if year_part.len() != 4 {
            return None;
        }
        let year = parse_digits(year_part)? as i32;
        if !(1..=9999).contains(&year) {
            return None;
        }
        spec.year = Some(year);
        return Some(spec);
    }
    None
}

/// Parse separator-based numeric date forms with one consistent separator:
/// `Y-M-D`, `Y/M/D`, `Y.M.D`, `Y-M`, `M-D` (zero-padded or unpadded parts).
fn parse_separated_date(text: &str) -> Option<DateSpec> {
    let separator = ['-', '/', '.']
        .into_iter()
        .find(|sep| text.contains(*sep))?;
    // Mixed separators (`2026-12/18`) are not a supported form.
    if text
        .chars()
        .any(|c| matches!(c, '-' | '/' | '.') && c != separator)
    {
        return None;
    }
    let parts: Vec<&str> = text.split(separator).collect();
    if parts
        .iter()
        .any(|part| part.is_empty() || !all_ascii_digits(part))
    {
        return None;
    }
    let mut spec = DateSpec::default();
    match parts.as_slice() {
        [year_part, month_part, day_part] => {
            // Only `Y-M-D` (4-digit year first) is supported.
            if year_part.len() != 4 {
                return None;
            }
            let year = parse_digits(year_part)? as i32;
            if !(1..=9999).contains(&year) {
                return None;
            }
            spec.year = Some(year);
            spec.month = Some(in_range(parse_digits(month_part), 1, 12)?);
            spec.day = Some(in_range(parse_digits(day_part), 1, 31)?);
        }
        [first, second] => {
            if first.len() == 4 {
                // `Y-M`: year-month.
                let year = parse_digits(first)? as i32;
                if !(1..=9999).contains(&year) {
                    return None;
                }
                spec.year = Some(year);
                spec.month = Some(in_range(parse_digits(second), 1, 12)?);
            } else {
                // `M-D`: month-day.
                spec.month = Some(in_range(parse_digits(first), 1, 12)?);
                spec.day = Some(in_range(parse_digits(second), 1, 31)?);
            }
        }
        _ => return None,
    }
    Some(spec)
}

/// Compact numeric forms: `YYYY` (year), `YYYYMM` (year-month), `YYYYMMDD`.
/// Other lengths (e.g. `12`, `18`, `123`) are not dates -> sequence-only.
fn parse_compact_date(text: &str) -> Option<DateSpec> {
    if !all_ascii_digits(text) {
        return None;
    }
    let (year_part, month_part, day_part) = match text.len() {
        4 => (&text[..4], None, None),
        6 => (&text[..4], Some(&text[4..6]), None),
        8 => (&text[..4], Some(&text[4..6]), Some(&text[6..8])),
        _ => return None,
    };
    let year = parse_digits(year_part)? as i32;
    if !(1..=9999).contains(&year) {
        return None;
    }
    let mut spec = DateSpec {
        year: Some(year),
        ..DateSpec::default()
    };
    if let Some(month_part) = month_part {
        spec.month = Some(in_range(parse_digits(month_part), 1, 12)?);
    }
    if let Some(day_part) = day_part {
        spec.day = Some(in_range(parse_digits(day_part), 1, 31)?);
    }
    Some(spec)
}

/// Parse the date part of a query (anything before the time). An empty part
/// means "time only"; a weekday label is also accepted here (`周五 12:34`).
fn parse_date_part(part: &str) -> Option<DateSpec> {
    let part = part.trim();
    if part.is_empty() {
        return Some(DateSpec::default());
    }
    if let Some(weekday) = parse_weekday(part) {
        return Some(DateSpec {
            weekday: Some(weekday),
            ..DateSpec::default()
        });
    }
    if part.contains('年') || part.contains('月') || part.contains('日') {
        return parse_chinese_date(part);
    }
    if part.contains('-') || part.contains('/') || part.contains('.') {
        return parse_separated_date(part);
    }
    parse_compact_date(part)
}

/// Extract the trailing `H:MM[:SS]` time from a normalized query (the first
/// `:` starts it). Returns the date prefix (trimmed of trailing spaces / ISO
/// `t`) and the time fields. Only whitespace may follow the time.
fn extract_time(query: &str) -> Option<(&str, TimeParts)> {
    let colon = query.find(':')?;
    let bytes = query.as_bytes();
    let mut start = colon;
    while start > 0 && bytes[start - 1].is_ascii_digit() {
        start -= 1;
    }
    let hour_digits = colon - start;
    if hour_digits == 0 || hour_digits > 2 {
        return None;
    }
    let hour = parse_digits(&query[start..colon])?;
    if hour > 23 {
        return None;
    }
    let mut pos = colon + 1;
    let minute_start = pos;
    while pos < bytes.len() && bytes[pos].is_ascii_digit() {
        pos += 1;
    }
    let minute_digits = pos - minute_start;
    if minute_digits == 0 || minute_digits > 2 {
        return None;
    }
    let minute = parse_digits(&query[minute_start..pos])?;
    if minute > 59 {
        return None;
    }
    // Optional `:SS` seconds.
    let mut second = None;
    if pos < bytes.len() && bytes[pos] == b':' {
        let second_start = pos + 1;
        let mut end = second_start;
        while end < bytes.len() && bytes[end].is_ascii_digit() {
            end += 1;
        }
        let second_digits = end - second_start;
        if second_digits == 0 || second_digits > 2 {
            return None;
        }
        let value = parse_digits(&query[second_start..end])?;
        if value > 59 {
            return None;
        }
        second = Some(value);
        pos = end;
    }
    if !query[pos..].trim().is_empty() {
        return None;
    }
    let date_part = query[..start].trim_end_matches([' ', 't']);
    Some((
        date_part,
        TimeParts {
            hour,
            minute,
            second,
        },
    ))
}

/// Parse a lowercased query into a [`DateSpec`], or `None` when it is not a
/// supported date/time expression (then text/sequence matching still applies).
/// Full-width colons are folded into `:`. Nothing here reads the clock.
fn parse_date_query(query: &str) -> Option<DateSpec> {
    let normalized = query.trim().replace('：', ":");
    let normalized = normalized.as_str();
    if normalized.is_empty() {
        return None;
    }
    if let Some(weekday) = parse_weekday(normalized) {
        return Some(DateSpec {
            weekday: Some(weekday),
            ..DateSpec::default()
        });
    }
    if let Some((date_part, time)) = extract_time(normalized) {
        let mut spec = parse_date_part(date_part)?;
        spec.hour = Some(time.hour);
        spec.minute = Some(time.minute);
        spec.second = time.second;
        if spec.is_empty() {
            None
        } else {
            Some(spec)
        }
    } else {
        let spec = parse_date_part(normalized)?;
        if spec.is_empty() {
            None
        } else {
            Some(spec)
        }
    }
}

fn local_datetime(ts: i64) -> Option<chrono::DateTime<Local>> {
    if ts <= 0 {
        return None;
    }
    Local.timestamp_opt(ts, 0).single()
}

/// Compare a parsed date/time spec field-by-field with the row's local
/// timestamp. Every specified field must match; unspecified fields are free.
fn spec_matches_ts(spec: &DateSpec, ts: i64) -> bool {
    let Some(dt) = local_datetime(ts) else {
        return false;
    };
    if let Some(year) = spec.year {
        if dt.year() != year {
            return false;
        }
    }
    if let Some(month) = spec.month {
        if dt.month() != month {
            return false;
        }
    }
    if let Some(day) = spec.day {
        if dt.day() != day {
            return false;
        }
    }
    if let Some(hour) = spec.hour {
        if dt.hour() != hour {
            return false;
        }
    }
    if let Some(minute) = spec.minute {
        if dt.minute() != minute {
            return false;
        }
    }
    if let Some(second) = spec.second {
        if dt.second() != second {
            return false;
        }
    }
    if let Some(weekday) = spec.weekday {
        if dt.weekday() != weekday {
            return false;
        }
    }
    true
}

/// Match a parsed date/time spec against a row's local timestamp(s). Deleted
/// rows are matched against both `created_at` and `deleted_at` (the latter only
/// in the recycle bin's deleted section); invalid/non-positive timestamps never
/// match a date query.
fn date_matches(snapshot: &ViewSnapshot, section: ItemSection, spec: &DateSpec) -> bool {
    if spec_matches_ts(spec, snapshot.created_at) {
        return true;
    }
    if section == ItemSection::Deleted
        && snapshot.deleted_at > 0
        && spec_matches_ts(spec, snapshot.deleted_at)
    {
        return true;
    }
    false
}

/// Local calendar `(YYYY-MM-DD, YYYY年M月D日)` for a timestamp; empty strings
/// for non-positive/invalid timestamps. Never reads the clock.
fn date_key_label(ts: i64) -> (String, String) {
    if ts <= 0 {
        return (String::new(), String::new());
    }
    match Local.timestamp_opt(ts, 0).single() {
        Some(dt) => (
            format!("{:04}-{:02}-{:02}", dt.year(), dt.month(), dt.day()),
            format!("{}年{}月{}日", dt.year(), dt.month(), dt.day()),
        ),
        None => (String::new(), String::new()),
    }
}

// ---------------------------------------------------------------------------
// Dataset resolution
// ---------------------------------------------------------------------------

/// Sorted, filtered-independent dataset derived from [`ViewInputs`].
struct Resolved<'a> {
    /// Active, non-deleted, non-`pre_restore`, newest first.
    active_all: Vec<&'a ViewSnapshot>,
    /// Starred subset of `active_all`, same order.
    active_starred: Vec<&'a ViewSnapshot>,
    /// The single active restore point (newest candidate if several were fed).
    restore_point: Option<&'a ViewSnapshot>,
    /// Deleted rows sorted by effective `deleted_at DESC, id DESC`.
    deleted: Vec<&'a ViewSnapshot>,
    /// Dataset-wide sidebar counts (view/search/filter/page independent).
    sidebar: SidebarCounts,
    /// Type breakdown of the full active set (used when `All` is current).
    types_all: TypeCounts,
    /// Type breakdown of the starred active set (used when `Starred` is
    /// current, and for the compatibility `starred_types` field).
    types_starred: TypeCounts,
}

impl<'a> Resolved<'a> {
    fn new(inputs: &'a ViewInputs) -> Self {
        let mut active_all: Vec<&'a ViewSnapshot> = inputs
            .active
            .iter()
            .filter(|s| !s.deleted && s.category != "pre_restore")
            .collect();
        active_all.sort_by(|a, b| {
            b.created_at
                .cmp(&a.created_at)
                .then_with(|| b.id.cmp(&a.id))
        });
        let active_starred: Vec<&'a ViewSnapshot> =
            active_all.iter().copied().filter(|s| s.starred).collect();

        // Active restore point candidates: the explicit `restore_point` input
        // first, then any active `pre_restore` row that ended up in `active`.
        let mut rp_candidates: Vec<&'a ViewSnapshot> = Vec::new();
        if let Some(rp) = inputs.restore_point.as_ref() {
            if rp.category == "pre_restore" && !rp.deleted {
                rp_candidates.push(rp);
            }
        }
        for s in &inputs.active {
            if s.category == "pre_restore" && !s.deleted {
                rp_candidates.push(s);
            }
        }
        rp_candidates.sort_by(|a, b| {
            b.created_at
                .cmp(&a.created_at)
                .then_with(|| b.id.cmp(&a.id))
        });
        let restore_point = rp_candidates.first().copied();
        let rp_id = restore_point.map(|s| s.id);

        let mut deleted: Vec<&'a ViewSnapshot> = inputs
            .deleted
            .iter()
            .filter(|s| s.deleted && Some(s.id) != rp_id)
            .collect();
        deleted.sort_by(|a, b| {
            b.effective_deleted_at()
                .cmp(&a.effective_deleted_at())
                .then_with(|| b.id.cmp(&a.id))
        });
        // Defensive: never render the same id twice if the caller passed
        // duplicate rows; keep the first (best-ranked) occurrence.
        let mut seen: HashSet<i64> = HashSet::new();
        deleted.retain(|s| seen.insert(s.id));

        let sidebar = SidebarCounts {
            all: active_all.len(),
            starred: active_starred.len(),
            recycle: usize::from(restore_point.is_some()) + deleted.len(),
        };
        let types_all = TypeCounts::from_snapshots(active_all.iter().copied());
        let types_starred = TypeCounts::from_snapshots(active_starred.iter().copied());
        Self {
            active_all,
            active_starred,
            restore_point,
            deleted,
            sidebar,
            types_all,
            types_starred,
        }
    }
}

/// Filtered rows in display order, tagged with their section. This is the
/// single source of truth for ordering/filtering/search used by `render`, the
/// post-removal helper and the reveal helper.
fn filtered_entries<'a>(
    resolved: &Resolved<'a>,
    kind: ViewKind,
    filter: TypeFilter,
    query: &Query<'_>,
) -> Vec<(&'a ViewSnapshot, ItemSection)> {
    match kind {
        ViewKind::All => resolved
            .active_all
            .iter()
            .filter(|s| filter.matches(&s.category))
            .filter(|s| query.matches(s, ItemSection::Snapshot))
            .map(|s| (*s, ItemSection::Snapshot))
            .collect(),
        ViewKind::Starred => resolved
            .active_starred
            .iter()
            .filter(|s| filter.matches(&s.category))
            .filter(|s| query.matches(s, ItemSection::Snapshot))
            .map(|s| (*s, ItemSection::Snapshot))
            .collect(),
        ViewKind::Recycle => {
            let mut entries: Vec<(&'a ViewSnapshot, ItemSection)> = Vec::new();
            if let Some(rp) = resolved.restore_point {
                if query.matches(rp, ItemSection::RestorePoint) {
                    entries.push((rp, ItemSection::RestorePoint));
                }
            }
            for snapshot in &resolved.deleted {
                if query.matches(snapshot, ItemSection::Deleted) {
                    entries.push((*snapshot, ItemSection::Deleted));
                }
            }
            entries
        }
    }
}

fn build_date_groups(items: &[ViewItem]) -> Vec<DateGroup> {
    let mut groups: Vec<DateGroup> = Vec::new();
    for (index, item) in items.iter().enumerate() {
        match groups.last_mut() {
            Some(group) if group.key == item.date_key => {
                group.end_index = index + 1;
            }
            _ => groups.push(DateGroup {
                key: item.date_key.clone(),
                label: item.date_label.clone(),
                start_index: index,
                end_index: index + 1,
            }),
        }
    }
    groups
}

// ---------------------------------------------------------------------------
// Rendering
// ---------------------------------------------------------------------------

fn render_resolved<'a>(
    resolved: &Resolved<'a>,
    state: &ViewState,
    query: &Query<'_>,
    entries: &[(&'a ViewSnapshot, ItemSection)],
) -> ViewOutput {
    let total = entries.len();
    let paginated = state.kind != ViewKind::Recycle;

    let (page, page_count, page_size, start, end) = if paginated {
        let page_count = ((total + PAGE_SIZE - 1) / PAGE_SIZE).max(1);
        let page = state.page.min(page_count - 1);
        let start = page * PAGE_SIZE;
        let end = (start + PAGE_SIZE).min(total);
        (page, page_count, PAGE_SIZE, start, end)
    } else {
        // Recycle: no pagination, every filtered row is on the single "page".
        (0, 1, 0, 0, total)
    };

    let items: Vec<ViewItem> = entries[start..end]
        .iter()
        .map(|(snapshot, section)| ViewItem::new(snapshot, *section))
        .collect();

    // Selection: keep `selected_id` only when it is on the visible page;
    // otherwise fall back to the first visible row (recycle: pinned RP first,
    // because it is item 0). Empty page => no selection.
    let mut selected_index = state
        .selected_id
        .and_then(|selected| items.iter().position(|item| item.snapshot.id == selected));
    if selected_index.is_none() && !items.is_empty() {
        selected_index = Some(0);
    }
    let selected_id = selected_index.map(|index| items[index].snapshot.id);
    let selected_filtered_index = selected_index.map(|index| start + index);

    let groups = if paginated {
        build_date_groups(&items)
    } else {
        Vec::new()
    };

    // Type tabs follow the CURRENT view's complete dataset: All -> full active
    // set, Starred -> starred active set, Recycle -> zeros (no tabs there).
    // `sidebar` and the compatibility `starred_types` stay view-independent.
    let types = match state.kind {
        ViewKind::All => resolved.types_all,
        ViewKind::Starred => resolved.types_starred,
        ViewKind::Recycle => TypeCounts::default(),
    };
    let counts = ViewCounts {
        sidebar: resolved.sidebar,
        types,
        starred_types: resolved.types_starred,
    };

    ViewOutput {
        kind: state.kind,
        filter: if state.kind == ViewKind::Recycle {
            None
        } else {
            Some(state.filter)
        },
        query: query.trimmed.to_string(),
        items,
        selected_id,
        selected_index,
        selected_filtered_index,
        title_count: total,
        page_info: PageInfo {
            page,
            page_count,
            page_size,
            total,
            start,
            end,
            paginated,
        },
        groups,
        counts,
        has_restore_point: resolved.restore_point.is_some(),
        restore_point_id: resolved.restore_point.map(|s| s.id),
    }
}

/// Pure render: computes the visible page, counts and effective selection from
/// `inputs` and `state` **without mutating** `state`. The state's `page` and
/// `selected_id` may be out of date; the output already contains the clamped
/// page and repaired selection. Call [`ViewState::reconcile`] to write those
/// back.
pub fn render(inputs: &ViewInputs, state: &ViewState) -> ViewOutput {
    let resolved = Resolved::new(inputs);
    let query = Query::new(&state.query);
    let entries = filtered_entries(&resolved, state.kind, state.filter, &query);
    render_resolved(&resolved, state, &query, &entries)
}

/// Pure reducer: runs `action` against a cloned state and returns the new
/// state plus its rendered output. Equivalent to
/// `{ let mut s = state.clone(); let out = s.apply_action(inputs, action); (s, out) }`.
pub fn reduce(
    inputs: &ViewInputs,
    state: &ViewState,
    action: ViewAction,
) -> (ViewState, ViewOutput) {
    let mut next = state.clone();
    let output = next.apply_action(inputs, action);
    (next, output)
}

// ---------------------------------------------------------------------------
// State transitions
// ---------------------------------------------------------------------------

impl ViewState {
    pub fn new() -> Self {
        Self::default()
    }

    /// A fresh state for `kind` (filter `All`, empty query, page 0, no
    /// explicit selection yet: rendering selects the newest row).
    pub fn for_view(kind: ViewKind) -> Self {
        Self {
            kind,
            ..Self::default()
        }
    }

    /// Render `inputs` and write back the effective (clamped) page and the
    /// repaired selection. Use after any user intent or data change where
    /// US-15 applies: a selection that is no longer on the visible page falls
    /// back to that page's first row; an empty page clears it.
    pub fn reconcile(&mut self, inputs: &ViewInputs) -> ViewOutput {
        let output = render(inputs, self);
        self.page = output.page_info.page;
        self.selected_id = output.selected_id;
        output
    }

    /// Alias of [`ViewState::reconcile`] (name used in the Batch 1 contract).
    pub fn reconcile_selection(&mut self, inputs: &ViewInputs) -> ViewOutput {
        self.reconcile(inputs)
    }

    /// Reconcile after a *background* data refresh (new snapshot inserted,
    /// unrelated rows changed) without stealing the user's selection: if the
    /// selected id still exists in the current filtered list, follow it to its
    /// page and keep it selected. If it disappeared, clamp the page and fall
    /// back to the first row of that page (or `None` when empty).
    pub fn reconcile_keep_selection(&mut self, inputs: &ViewInputs) -> ViewOutput {
        let resolved = Resolved::new(inputs);
        let query = Query::new(&self.query);
        let entries = filtered_entries(&resolved, self.kind, self.filter, &query);
        if let Some(selected) = self.selected_id {
            if let Some(index) = entries.iter().position(|(s, _)| s.id == selected) {
                self.page = if self.kind == ViewKind::Recycle {
                    0
                } else {
                    index / PAGE_SIZE
                };
            }
            // Missing selection: keep the requested page (clamped below) and
            // let `reconcile` pick that page's first row.
        }
        self.reconcile(inputs)
    }

    /// Select `id` if it is on the currently visible page. Returns `true` when
    /// the selection changed; rows on another page, under another filter/view
    /// or matching no row are rejected and leave the state untouched. Use
    /// [`ViewState::reveal`] to navigate to a row that is not visible.
    pub fn select(&mut self, inputs: &ViewInputs, id: i64) -> bool {
        let output = render(inputs, self);
        if output.items.iter().any(|item| item.snapshot.id == id) {
            self.page = output.page_info.page;
            self.selected_id = Some(id);
            true
        } else {
            false
        }
    }

    /// Move selection by `delta` (`-1` previous, `+1` next) across the current
    /// filtered list in a single pass. In paginated views (`All` / `Starred`),
    /// crossing a page boundary updates `self.page` to the destination page.
    /// Extreme deltas saturate cleanly without overflow. Returns `(changed,
    /// output)` where `changed` is `false` when empty, `delta == 0`, or already
    /// clamped at the boundary.
    pub fn select_adjacent(&mut self, inputs: &ViewInputs, delta: isize) -> (bool, ViewOutput) {
        let resolved = Resolved::new(inputs);
        let query = Query::new(&self.query);
        let entries = filtered_entries(&resolved, self.kind, self.filter, &query);
        let total = entries.len();
        let paginated = self.kind != ViewKind::Recycle;
        let (cur_page, start, end) = if paginated {
            let page_count = ((total + PAGE_SIZE - 1) / PAGE_SIZE).max(1);
            let page = self.page.min(page_count - 1);
            let start = page * PAGE_SIZE;
            let end = (start + PAGE_SIZE).min(total);
            (page, start, end)
        } else {
            (0, 0, total)
        };

        if total == 0 {
            self.page = 0;
            self.selected_id = None;
            let out = render_resolved(&resolved, self, &query, &entries);
            return (false, out);
        }

        let cur_in_page = self
            .selected_id
            .and_then(|sel| entries[start..end].iter().position(|(s, _)| s.id == sel))
            .unwrap_or(0);
        let cur_filtered = start + cur_in_page;

        let next_filtered = if delta < 0 {
            cur_filtered.saturating_sub(delta.unsigned_abs())
        } else {
            cur_filtered
                .saturating_add(delta as usize)
                .min(total - 1)
        };

        if delta == 0 || next_filtered == cur_filtered {
            self.page = cur_page;
            self.selected_id = Some(entries[cur_filtered].0.id);
            let out = render_resolved(&resolved, self, &query, &entries);
            return (false, out);
        }

        self.page = if paginated {
            next_filtered / PAGE_SIZE
        } else {
            0
        };
        self.selected_id = Some(entries[next_filtered].0.id);
        let out = render_resolved(&resolved, self, &query, &entries);
        (true, out)
    }

    /// Jump selection to the first (`first == true`) or last (`first == false`)
    /// row of the currently visible page in a single pass. Returns `(changed,
    /// output)` where `changed` is `false` when the page is empty or that row
    /// is already selected.
    pub fn select_page_edge(&mut self, inputs: &ViewInputs, first: bool) -> (bool, ViewOutput) {
        let resolved = Resolved::new(inputs);
        let query = Query::new(&self.query);
        let entries = filtered_entries(&resolved, self.kind, self.filter, &query);
        let total = entries.len();
        let paginated = self.kind != ViewKind::Recycle;
        let (cur_page, start, end) = if paginated {
            let page_count = ((total + PAGE_SIZE - 1) / PAGE_SIZE).max(1);
            let page = self.page.min(page_count - 1);
            let start = page * PAGE_SIZE;
            let end = (start + PAGE_SIZE).min(total);
            (page, start, end)
        } else {
            (0, 0, total)
        };

        if start == end {
            self.page = 0;
            self.selected_id = None;
            let out = render_resolved(&resolved, self, &query, &entries);
            return (false, out);
        }

        let cur_in_page = self
            .selected_id
            .and_then(|sel| entries[start..end].iter().position(|(s, _)| s.id == sel))
            .unwrap_or(0);
        let cur_id = entries[start + cur_in_page].0.id;
        let target_id = if first {
            entries[start].0.id
        } else {
            entries[end - 1].0.id
        };

        self.page = cur_page;
        self.selected_id = Some(target_id);
        let changed = cur_id != target_id;
        let out = render_resolved(&resolved, self, &query, &entries);
        (changed, out)
    }

    /// Apply one [`ViewAction`] and return the reconciled output.
    ///
    /// Page resets: switching kind, filter or query resets to page 0 (a
    /// no-op change keeps the page); pagination keeps the page; selection is
    /// preserved when it is still on the new visible page and otherwise falls
    /// back to that page's first row.
    pub fn apply_action(&mut self, inputs: &ViewInputs, action: ViewAction) -> ViewOutput {
        match action {
            ViewAction::SetKind(kind) => {
                if self.kind != kind {
                    self.kind = kind;
                    self.page = 0;
                }
                self.reconcile(inputs)
            }
            ViewAction::SetFilter(filter) => {
                if self.filter != filter {
                    self.filter = filter;
                    self.page = 0;
                }
                self.reconcile(inputs)
            }
            ViewAction::SetQuery(query) => {
                if self.query != query {
                    self.query = query;
                    self.page = 0;
                }
                self.reconcile(inputs)
            }
            ViewAction::ClearSearch => {
                if !self.query.is_empty() {
                    self.query.clear();
                    self.page = 0;
                }
                self.reconcile(inputs)
            }
            ViewAction::SetPage(page) => {
                self.page = page;
                self.reconcile(inputs)
            }
            ViewAction::NextPage => {
                self.page = self.page.saturating_add(1);
                self.reconcile(inputs)
            }
            ViewAction::PrevPage => {
                self.page = self.page.saturating_sub(1);
                self.reconcile(inputs)
            }
            ViewAction::Select(id) => {
                let _ = self.select(inputs, id);
                self.reconcile(inputs)
            }
            ViewAction::SelectAdjacent(delta) => self.select_adjacent(inputs, delta).1,
            ViewAction::SelectPageEdge { first } => self.select_page_edge(inputs, first).1,
            ViewAction::Reset => {
                *self = ViewState::default();
                self.reconcile(inputs)
            }
            ViewAction::ShowSaved { id } => self.show_saved(inputs, id),
            ViewAction::ShowInRecycle { id } => self.show_in_recycle(inputs, id),
            ViewAction::Reveal { id } => self.reveal(inputs, id),
        }
    }

    /// Save succeeded (US-18): go back to `All`, tab `All`, clear the search,
    /// select the saved snapshot (on its page; normally page 0 because it is
    /// the newest row). If the id is not in the active data (e.g. the caller
    /// passed data before the refresh), fall back to the newest snapshot
    /// instead of keeping an invisible selection.
    pub fn show_saved(&mut self, inputs: &ViewInputs, id: i64) -> ViewOutput {
        self.kind = ViewKind::All;
        self.filter = TypeFilter::All;
        self.query.clear();
        self.page = 0;
        let resolved = Resolved::new(inputs);
        if let Some(index) = resolved.active_all.iter().position(|s| s.id == id) {
            self.page = index / PAGE_SIZE;
            self.selected_id = Some(id);
        } else {
            self.selected_id = None;
        }
        self.reconcile(inputs)
    }

    /// Restore succeeded: enter the recycle bin and select the new restore
    /// point (`id`). Returns to the unpaginated recycle view regardless of the
    /// previous query/filter. If `id` is `None` or not in the recycle data,
    /// the pinned RP (or first row) is selected instead.
    pub fn show_in_recycle(&mut self, inputs: &ViewInputs, id: Option<i64>) -> ViewOutput {
        self.kind = ViewKind::Recycle;
        self.filter = TypeFilter::All;
        self.query.clear();
        self.page = 0;
        self.selected_id = id;
        self.reconcile(inputs)
    }

    /// "查看" / reveal: make `id` visible and selected wherever it lives.
    ///
    /// * Active snapshot: `All` (or keep `Starred` when it is current and the
    ///   row is starred), tab `All`, query cleared, page of the row.
    /// * Active restore point or deleted row: `Recycle`, query cleared.
    /// * Unknown id: state left untouched (rendered/reconciled as-is).
    pub fn reveal(&mut self, inputs: &ViewInputs, id: i64) -> ViewOutput {
        let resolved = Resolved::new(inputs);
        if let Some(index) = resolved.active_all.iter().position(|s| s.id == id) {
            let starred = resolved.active_all[index].starred;
            if self.kind == ViewKind::Starred && starred {
                // Stay in Starred; the index must come from the starred list.
                if let Some(index) = resolved.active_starred.iter().position(|s| s.id == id) {
                    self.page = index / PAGE_SIZE;
                } else {
                    self.page = 0;
                }
            } else {
                self.kind = ViewKind::All;
                self.page = index / PAGE_SIZE;
            }
            self.filter = TypeFilter::All;
            self.query.clear();
            self.selected_id = Some(id);
            return self.reconcile(inputs);
        }
        let in_recycle = resolved.restore_point.map(|s| s.id == id).unwrap_or(false)
            || resolved.deleted.iter().any(|s| s.id == id);
        if in_recycle {
            self.kind = ViewKind::Recycle;
            self.filter = TypeFilter::All;
            self.query.clear();
            self.page = 0;
            self.selected_id = Some(id);
            return self.reconcile(inputs);
        }
        self.reconcile(inputs)
    }

    /// Post-removal selection helper for delete / purge / restore-from-recycle
    /// (US-39, US-41, US-42): the removed row disappears from the current
    /// filtered list. Keep the current view, filter and query, and select the
    /// row that took its place (the "next" row); if the removed row was the
    /// last row, select the previous row (which may be the last row of the
    /// previous page); if the list is now empty, clear the selection and clamp
    /// the page.
    ///
    /// `before` is the dataset the removed row was rendered from, `after` is
    /// the refreshed dataset, and `removed_id` identifies the row that was
    /// removed. The row's position is looked up in the old filtered list, so
    /// the caller does not have to track indices. If the id was not in the
    /// current filtered list (e.g. it was removed elsewhere), this falls back
    /// to [`ViewState::reconcile`]: keep a still-visible selection, otherwise
    /// select the first row of the current page.
    pub fn after_removal(
        &mut self,
        before: &ViewInputs,
        after: &ViewInputs,
        removed_id: i64,
    ) -> ViewOutput {
        let query = Query::new(&self.query);
        let before_resolved = Resolved::new(before);
        let old_entries = filtered_entries(&before_resolved, self.kind, self.filter, &query);
        let Some(position) = old_entries.iter().position(|(s, _)| s.id == removed_id) else {
            return self.reconcile(after);
        };
        self.select_after_removal_position(after, position)
    }

    /// Variant of [`ViewState::after_removal`] for callers that already know
    /// the removed row's 0-based position in the pre-removal **full filtered**
    /// list (for the selected row that is exactly
    /// [`ViewOutput::selected_filtered_index`] taken before the write). Keeps
    /// the current view/filter/query and selects the row now occupying that
    /// position, else the new last row, else `None` when the filtered list is
    /// empty. Out-of-range positions clamp to the new last row.
    pub fn after_removal_at(
        &mut self,
        after: &ViewInputs,
        removed_filtered_index: usize,
    ) -> ViewOutput {
        self.select_after_removal_position(after, removed_filtered_index)
    }

    fn select_after_removal_position(&mut self, after: &ViewInputs, position: usize) -> ViewOutput {
        let query = Query::new(&self.query);
        let after_resolved = Resolved::new(after);
        let new_entries = filtered_entries(&after_resolved, self.kind, self.filter, &query);
        if new_entries.is_empty() {
            self.page = 0;
            self.selected_id = None;
            return self.reconcile(after);
        }
        // The "next" row shrank into `position`; if the removed row was last,
        // clamp to the new last row (previous page's last when a page emptied).
        let index = position.min(new_entries.len() - 1);
        if self.kind == ViewKind::Recycle {
            self.page = 0;
        } else {
            self.page = index / PAGE_SIZE;
        }
        self.selected_id = Some(new_entries[index].0.id);
        self.reconcile(after)
    }
}

// ---------------------------------------------------------------------------
// Unit tests (pure, no I/O). Integration coverage lives in
// `tests/view_model_b1.rs`; these keep the module honest on its own.
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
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
}
