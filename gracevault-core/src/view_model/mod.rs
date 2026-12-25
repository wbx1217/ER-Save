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

mod query;
mod reducer;
#[cfg(test)]
mod tests;

pub use reducer::{reduce, render};

use query::date_key_label;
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

