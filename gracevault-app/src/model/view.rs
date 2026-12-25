//! View navigation, search/filter/pagination reducer commands, and row context menu.

use super::*;

impl AppModel {
    // -----------------------------------------------------------------------
    // View / search / selection (pure reducer; read-only)
    // -----------------------------------------------------------------------

    /// Switch primary view. Entering the recycle bin clears the query + type
    /// filter and resets the page to 0 (the reducer would otherwise keep them);
    /// entering `All` / `Starred` resets the page to 0. Closes the inspector
    /// page (Detail), cancels note editing and closes the lightbox. Returns
    /// `true` when the view kind actually changed.
    pub fn set_view(&mut self, kind: ViewKind) -> bool {
        if self.state.busy.is_restore() {
            return false;
        }
        let changed = self.state.view.kind != kind;
        if changed {
            if kind == ViewKind::Recycle {
                self.state.view.kind = kind;
                self.state.view.filter = TypeFilter::All;
                self.state.view.query.clear();
                self.state.view.page = 0;
            } else {
                self.state.view.kind = kind;
                self.state.view.page = 0;
            }
        }
        let out = self.state.view.reconcile(&self.state.view_inputs);
        self.state.output = out;
        self.clear_transient();
        self.touch();
        changed
    }

    /// Switch the type tab (`All` / `Starred` only; ignored in the recycle bin).
    pub fn set_type_filter(&mut self, filter: TypeFilter) -> bool {
        if self.state.busy.is_restore() || self.state.view.kind == ViewKind::Recycle {
            return false;
        }
        let changed = self.state.view.filter != filter;
        let out = self
            .state
            .view
            .apply_action(&self.state.view_inputs, ViewAction::SetFilter(filter));
        self.state.output = out;
        self.clear_transient();
        self.touch();
        changed
    }

    /// Replace the search query (resets to page 0 when it changes; the reducer
    /// matches title/note/character/location/aliases/#seq/date/time/category).
    pub fn set_query(&mut self, query: impl Into<String>) -> bool {
        if self.state.busy.is_restore() {
            return false;
        }
        let query = query.into();
        let changed = self.state.view.query != query;
        let out = self
            .state
            .view
            .apply_action(&self.state.view_inputs, ViewAction::SetQuery(query));
        self.state.output = out;
        self.clear_transient();
        self.touch();
        changed
    }

    /// Clear the search query (resets to page 0 when it was non-empty).
    pub fn clear_search(&mut self) -> bool {
        if self.state.busy.is_restore() {
            return false;
        }
        let changed = !self.state.view.query.is_empty();
        let out = self
            .state
            .view
            .apply_action(&self.state.view_inputs, ViewAction::ClearSearch);
        self.state.output = out;
        self.clear_transient();
        self.touch();
        changed
    }

    /// Jump to a 0-based page (clamped by the reducer).
    pub fn set_page(&mut self, page: usize) -> bool {
        if self.state.busy.is_restore() {
            return false;
        }
        let before = self.state.output.page_info.page;
        let out = self
            .state
            .view
            .apply_action(&self.state.view_inputs, ViewAction::SetPage(page));
        self.state.output = out;
        self.clear_transient();
        self.touch();
        self.state.output.page_info.page != before
    }

    pub fn next_page(&mut self) -> bool {
        if self.state.busy.is_restore() {
            return false;
        }
        let before = self.state.output.page_info.page;
        let out = self
            .state
            .view
            .apply_action(&self.state.view_inputs, ViewAction::NextPage);
        self.state.output = out;
        self.clear_transient();
        self.touch();
        self.state.output.page_info.page != before
    }

    pub fn prev_page(&mut self) -> bool {
        if self.state.busy.is_restore() {
            return false;
        }
        let before = self.state.output.page_info.page;
        let out = self
            .state
            .view
            .apply_action(&self.state.view_inputs, ViewAction::PrevPage);
        self.state.output = out;
        self.clear_transient();
        self.touch();
        self.state.output.page_info.page != before
    }

    /// Select a row on the currently visible page (rows on other pages / views
    /// are rejected, mirroring the reducer). Closes note editing, the lightbox
    /// and any inspector page. Returns `true` when `id` is on the current page.
    pub fn select(&mut self, id: i64) -> bool {
        if self.state.busy.is_restore() {
            return false;
        }
        let ok = self.state.view.select(&self.state.view_inputs, id);
        if ok {
            let out = self.state.view.reconcile(&self.state.view_inputs);
            self.state.output = out;
            self.clear_transient();
            self.touch();
        }
        ok
    }

    /// Move selection by `delta` (`-1` up/previous, `+1` down/next) across the
    /// visible filtered snapshot list.
    ///
    /// In paginated views (`All` / `Starred`, 6 items per page), moving past
    /// the last item of page `p` advances to page `p + 1` and selects its first
    /// item; moving before the first item of page `p` goes to page `p - 1` and
    /// selects its last item; clamped cleanly at the very first/last item of
    /// the view. In `Recycle`, moves linearly through `output.items`. Returns
    /// `false` without mutating state when empty, `delta == 0`, or already at
    /// the boundary.
    pub fn select_adjacent(&mut self, delta: isize) -> bool {
        if self.state.busy.is_restore() || delta == 0 || self.state.output.items.is_empty() {
            return false;
        }
        let (changed, out) = self
            .state
            .view
            .select_adjacent(&self.state.view_inputs, delta);
        if !changed {
            return false;
        }
        self.state.output = out;
        self.clear_transient();
        self.touch();
        true
    }

    /// Jump selection to the first (`first == true`, `Home`) or last
    /// (`first == false`, `End`) item on the current visible page. Returns
    /// `false` when the page is empty or that item is already selected.
    pub fn select_page_edge(&mut self, first: bool) -> bool {
        if self.state.busy.is_restore() || self.state.output.items.is_empty() {
            return false;
        }
        let (changed, out) = self
            .state
            .view
            .select_page_edge(&self.state.view_inputs, first);
        if !changed {
            return false;
        }
        self.state.output = out;
        self.clear_transient();
        self.touch();
        true
    }

    // -----------------------------------------------------------------------
    // B7: Context menu
    // -----------------------------------------------------------------------

    /// Open the row context menu for `snapshot_id` at `(x_px, y_px)`.
    ///
    /// Rejects (without mutating state or bumping revision) when `snapshot_id`
    /// is not on the currently visible page or when any modal/overlay is open.
    /// Selects `snapshot_id` first if it is not already selected, closes any
    /// active inline note editor, sets `state.context_menu`, and bumps revision.
    pub fn open_context_menu(&mut self, snapshot_id: i64, x_px: i32, y_px: i32) -> bool {
        if self.state.has_blocking_overlay() {
            return false;
        }
        if self.state.view_item(snapshot_id).is_none() {
            return false;
        }
        if self.selected_id() != Some(snapshot_id) {
            let ok = self.state.view.select(&self.state.view_inputs, snapshot_id);
            if !ok {
                return false;
            }
            let out = self.state.view.reconcile(&self.state.view_inputs);
            self.state.output = out;
        }
        self.state.note_editing = None;
        self.state.note_error = None;
        self.state.context_menu = Some(ContextMenuState {
            snapshot_id,
            x_px,
            y_px,
        });
        self.touch();
        true
    }

    /// Close the active row context menu. Returns `true` when one was open.
    pub fn close_context_menu(&mut self) -> bool {
        let had = self.state.context_menu.take().is_some();
        if had {
            self.touch();
        }
        had
    }

    /// Exact context menu items and enabled flags for `snapshot_id`.
    pub fn context_menu_items(&self, snapshot_id: i64) -> Vec<ContextMenuItem> {
        self.state.context_menu_items(snapshot_id)
    }

    /// Reveal a row wherever it lives (active -> `All` / current `Starred`;
    /// recycle rows -> `Recycle`), clearing query/filter and jumping to its
    /// page. Returns `false` for an unknown id (state untouched).
    pub fn reveal(&mut self, id: i64) -> bool {
        if self.state.busy.is_restore() || self.record(id).is_none() {
            return false;
        }
        let out = self.state.view.reveal(&self.state.view_inputs, id);
        self.state.output = out;
        self.clear_transient();
        self.touch();
        true
    }

    /// Drop the current selection and go back to `All / All / "" / page 0`;
    /// the reducer then selects the newest row (first item). Used for reset /
    /// profile-switch semantics.
    pub fn reset_empty(&mut self) -> bool {
        if self.state.busy.is_restore() {
            return false;
        }
        self.state.view = ViewState::default();
        let out = self.state.view.reconcile(&self.state.view_inputs);
        self.state.output = out;
        self.clear_transient();
        self.touch();
        true
    }

    /// Alias of [`AppModel::reset_empty`].
    pub fn reset_to_all(&mut self) -> bool {
        self.reset_empty()
    }

    /// Save/restore/"查看" navigation: `All / All / "" / page of id`, select
    /// `id` (or the newest row when the id is missing). Closes transient UI.
    /// Returns `true` when `id` is the effective selection.
    pub fn show_saved(&mut self, id: i64) -> bool {
        if self.state.busy.is_restore() {
            return false;
        }
        let out = self.state.view.show_saved(&self.state.view_inputs, id);
        self.state.output = out;
        self.clear_transient();
        self.touch();
        self.state.output.selected_id == Some(id)
    }

    /// Enter the recycle bin and select `id` (pinned RP or a deleted row);
    /// clears query/filter, page 0, closes transient UI. Returns `true` when
    /// `id` is the effective selection.
    pub fn show_in_recycle(&mut self, id: i64) -> bool {
        if self.state.busy.is_restore() {
            return false;
        }
        let out = self
            .state
            .view
            .show_in_recycle(&self.state.view_inputs, Some(id));
        self.state.output = out;
        self.clear_transient();
        self.touch();
        self.state.output.selected_id == Some(id)
    }

}
