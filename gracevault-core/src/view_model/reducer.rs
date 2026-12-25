//! Pure dataset resolution, rendering, and state transitions for `view_model`.

use super::query::Query;
use super::{
    DateGroup, ItemSection, PageInfo, SidebarCounts, TypeCounts, TypeFilter, ViewAction,
    ViewCounts, ViewInputs, ViewItem, ViewKind, ViewOutput, ViewSnapshot, ViewState, PAGE_SIZE,
};
use std::collections::HashSet;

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

