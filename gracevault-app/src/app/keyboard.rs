//! Keyboard shortcut routing and snapshot row context menu handlers.

use super::GraceApp;
use gracevault_app::desktop;
use gracevault_app::model::{ContextMenuAction, Inspector};
use gpui_kit::*;

impl GraceApp {
    // ------------------------------------------------------------------
    // Keyboard routing
    // ------------------------------------------------------------------

    pub fn handle_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let key = event.keystroke.key.to_lowercase();
        let mods = event.keystroke.modifiers;
        let search_focused = self.search_input.read(cx).focus_handle(cx).is_focused(window);
        let note_focused = self.note_input.read(cx).focus_handle(cx).is_focused(window);
        let game_path_focused = self
            .game_path_input
            .read(cx)
            .focus_handle(cx)
            .is_focused(window);
        let interval_focused = self
            .interval_input
            .read(cx)
            .focus_handle(cx)
            .is_focused(window);
        let max_keep_focused = self
            .max_keep_input
            .read(cx)
            .focus_handle(cx)
            .is_focused(window);
        let any_input_focused =
            search_focused || note_focused || game_path_focused || interval_focused || max_keep_focused;

        // B4 hotkey capture owns the keyboard: Esc cancels, any other
        // non-modifier combination is validated as a binding for the row.
        if self.model.is_settings_capturing() {
            if key == "escape" {
                self.act_hotkey_cancel_capture(window, cx);
                window.prevent_default();
                cx.stop_propagation();
                return;
            }
            if let Some(text) = keystroke_to_binding(event) {
                if let Some(field) = self.model.state.hotkey_capture {
                    match self.model.apply_hotkey_capture(field, &text) {
                        Ok(()) => {
                            desktop::logging::log(
                                "hotkey.capture.ok",
                                &format!("{} = {}", field.label(), text),
                            );
                            self.resume_hotkeys_if_idle();
                            self.after_change(window, cx);
                        }
                        Err(msg) => {
                            desktop::logging::log(
                                "hotkey.capture.reject",
                                &format!("{} = {}: {}", field.label(), text, msg),
                            );
                            self.announce(format!("快捷键不可用：{msg}"));
                            self.after_change(window, cx);
                        }
                    }
                    cx.notify();
                }
            }
            window.prevent_default();
            cx.stop_propagation();
            return;
        }

        if key == "escape" {
            if self.model.state.shortcut_help_open {
                self.act_shortcut_help_close(window, cx);
            } else if self.model.state.close_confirm.is_some() {
                self.act_close_cancel(window, cx);
            } else if self.model.state.lightbox.is_some() {
                self.act_lightbox_close(window, cx);
            } else if self.model.state.purge_confirm.is_some() {
                self.act_purge_cancel(window, cx);
            } else if self.model.state.settings_modal.is_some() {
                self.act_settings_escape(window, cx);
            } else if self.model.state.profile_menu.open {
                self.act_close_profile_menu(window, cx);
            } else if self.model.state.journal.is_some() {
                self.act_close_journal(window, cx);
            } else if self.model.state.export_confirm.is_some() {
                self.act_export_confirm_cancel(window, cx);
            } else if self.model.state.context_menu.is_some() {
                self.act_close_context_menu(cx);
            } else if self.model.state.note_editing.is_some() {
                self.act_note_cancel(window, cx);
            } else if matches!(self.model.state.inspector, Inspector::Confirm(_)) {
                self.act_cancel_confirm(window, cx);
            } else if matches!(self.model.state.inspector, Inspector::Success(_)) {
                // Esc on Success follows the same landing as 完成 (design
                // §3.5.8): rebuild -> All/target, undo -> Recycle/new RP.
                self.act_success_done(window, cx);
            } else if !self.model.state.inspector.is_detail() {
                self.act_back_to_detail(window, cx);
            } else if search_focused {
                if !self.model.state.view.query.is_empty() {
                    self.model.clear_search();
                    self.sync_search_input(window, cx);
                    self.after_change(window, cx);
                } else {
                    window.focus(&self.focus.root, cx);
                }
                cx.notify();
            }
            window.prevent_default();
            cx.stop_propagation();
            return;
        }

        if (mods.control || mods.platform) && key == "p" {
            if !self.model.state.profiles.is_empty()
                && self.model.state.settings_modal.is_none()
                && (!self.modal_open() || self.model.state.profile_menu.open)
            {
                self.act_toggle_profile_menu(window, cx);
            }
            window.prevent_default();
            cx.stop_propagation();
            return;
        }

        if (mods.control || mods.platform) && key == "k" {
            if !self.modal_open() && self.model.state.settings_modal.is_none() {
                self.model.close_context_menu();
                // Ctrl+K leaves an in-progress note edit (discard like Esc)
                // and selects the existing query so typing replaces it.
                if self.model.state.note_editing.is_some() {
                    self.model.cancel_note_edit();
                    self.after_change(window, cx);
                }
                self.search_input.update(cx, |state, cx| {
                    state.focus(window, cx);
                    state.select_all(window, cx);
                });
                cx.notify();
            }
            window.prevent_default();
            cx.stop_propagation();
            return;
        }

        // B4 shortcut help (`?`, i.e. Shift+/ on a US layout). Only outside
        // inputs/modals; the settings button opens the same dialog.
        if key == "?"
            || (key == "/" && mods.shift && !mods.control && !mods.alt && !mods.platform)
        {
            if self.model.state.shortcut_help_open {
                self.act_shortcut_help_close(window, cx);
                window.prevent_default();
                cx.stop_propagation();
                return;
            }
            if !self.modal_open()
                && !any_input_focused
                && self.model.state.note_editing.is_none()
            {
                self.act_shortcut_help_open(window, cx);
                window.prevent_default();
                cx.stop_propagation();
                return;
            }
            if !any_input_focused {
                window.prevent_default();
                cx.stop_propagation();
                return;
            }
        }

        if key == "f8" && !mods.control && !mods.alt && !mods.platform {
            if !self.modal_open()
                && !any_input_focused
                && self.model.state.note_editing.is_none()
                && self.model.state.context_menu.is_none()
            {
                self.act_save(mods.shift, window, cx);
            }
            window.prevent_default();
            cx.stop_propagation();
            return;
        }

        if key == "/" && !mods.control && !mods.alt && !mods.platform {
            if !self.modal_open()
                && !any_input_focused
                && self.model.state.note_editing.is_none()
            {
                if self.model.close_context_menu() {
                    cx.notify();
                }
                self.search_input.update(cx, |state, cx| {
                    state.focus(window, cx);
                });
                window.prevent_default();
                cx.stop_propagation();
                return;
            }
            if !any_input_focused {
                window.prevent_default();
                cx.stop_propagation();
                return;
            }
        }

        if any_input_focused {
            return;
        }
        if self.modal_open()
            || self.model.state.note_editing.is_some()
            || self.model.state.context_menu.is_some()
        {
            return;
        }

        let no_mods = !mods.control && !mods.alt && !mods.platform && !mods.shift;
        match key.as_str() {
            "up" if !mods.control && !mods.alt && !mods.platform => {
                if self.model.select_adjacent(-1) {
                    window.focus(&self.focus.root, cx);
                    self.after_change(window, cx);
                    cx.notify();
                }
                window.prevent_default();
                cx.stop_propagation();
            }
            "down" if !mods.control && !mods.alt && !mods.platform => {
                if self.model.select_adjacent(1) {
                    window.focus(&self.focus.root, cx);
                    self.after_change(window, cx);
                    cx.notify();
                }
                window.prevent_default();
                cx.stop_propagation();
            }
            "home" if no_mods => {
                if self.model.select_page_edge(true) {
                    window.focus(&self.focus.root, cx);
                    self.after_change(window, cx);
                    cx.notify();
                }
                window.prevent_default();
                cx.stop_propagation();
            }
            "end" if no_mods => {
                if self.model.select_page_edge(false) {
                    window.focus(&self.focus.root, cx);
                    self.after_change(window, cx);
                    cx.notify();
                }
                window.prevent_default();
                cx.stop_propagation();
            }
            "f2" if no_mods => {
                if !self.model.is_busy() && !self.model.export_in_flight() {
                    if let Some(record) = self.model.selected_record() {
                        if !record.deleted && self.model.can_edit_note(record.id) {
                            let id = record.id;
                            self.act_rename(id, window, cx);
                        }
                    }
                }
                window.prevent_default();
                cx.stop_propagation();
            }
            "delete" if no_mods => {
                if !self.model.is_busy() && !self.model.export_in_flight() {
                    if let Some(record) = self.model.selected_record().cloned() {
                        if !record.deleted {
                            if self.model.can_delete(record.id) {
                                self.act_delete(record.id, window, cx);
                            }
                        } else if self.model.can_purge(record.id) {
                            self.act_purge_open(record.id, window, cx);
                        }
                    }
                }
                window.prevent_default();
                cx.stop_propagation();
            }
            "enter" | "return" if no_mods => {
                if !self.model.is_busy() && !self.model.export_in_flight() {
                    if let Some(record) = self.model.selected_record().cloned() {
                        if !record.deleted && self.model.can_restore(record.id) {
                            self.act_restore_open(record.id, window, cx);
                            window.prevent_default();
                            cx.stop_propagation();
                        } else if record.deleted {
                            self.act_open_journal_for(record.id, window, cx);
                            window.prevent_default();
                            cx.stop_propagation();
                        }
                    }
                }
            }
            _ => {}
        }
    }

    // ------------------------------------------------------------------
    // Batch 7: Snapshot row context menu
    // ------------------------------------------------------------------

    pub fn act_open_context_menu(
        &mut self,
        snapshot_id: i64,
        pos: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let x = f32::from(pos.x).round() as i32;
        let y = f32::from(pos.y).round() as i32;
        if self.model.open_context_menu(snapshot_id, x, y) {
            self.after_change(window, cx);
            cx.notify();
        }
    }

    pub fn act_close_context_menu(&mut self, cx: &mut Context<Self>) {
        if self.model.close_context_menu() {
            cx.notify();
        }
    }

    pub fn act_context_menu_action(
        &mut self,
        snapshot_id: i64,
        action: ContextMenuAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let closed = self.model.close_context_menu();
        match action {
            ContextMenuAction::Restore => self.act_restore_open(snapshot_id, window, cx),
            ContextMenuAction::ToggleStar => self.act_star(snapshot_id, window, cx),
            ContextMenuAction::EditNote => self.act_rename(snapshot_id, window, cx),
            ContextMenuAction::InspectJournal => {
                self.act_open_journal_for(snapshot_id, window, cx);
            }
            ContextMenuAction::Export => {
                if self.model.selected_id() != Some(snapshot_id) {
                    let _ = self.model.select(snapshot_id);
                }
                self.act_export_selected(window, cx);
            }
            ContextMenuAction::Delete => self.act_delete(snapshot_id, window, cx),
            ContextMenuAction::Rescue => self.act_rescue(snapshot_id, window, cx),
            ContextMenuAction::Purge => self.act_purge_open(snapshot_id, window, cx),
        }
        if closed {
            cx.notify();
        }
    }

}

/// Convert a GPUI key-down event into the canonical hotkey text understood by
/// `gracevault_core::desktop::HotkeyBinding::parse` (e.g. `Ctrl+Shift+F8`).
/// Pure modifier presses return `None` (the capture row keeps waiting).
fn keystroke_to_binding(event: &KeyDownEvent) -> Option<String> {
    let k = event.keystroke.key.to_lowercase();
    if matches!(
        k.as_str(),
        "control"
            | "ctrl"
            | "alt"
            | "shift"
            | "platform"
            | "win"
            | "windows"
            | "super"
            | "meta"
            | "command"
            | "function"
            | "fn"
    ) {
        return None;
    }
    let key = match k.as_str() {
        "escape" => "Escape".to_string(),
        "tab" => "Tab".to_string(),
        "enter" | "return" => "Enter".to_string(),
        "space" => "Space".to_string(),
        "backspace" => "Backspace".to_string(),
        "delete" => "Delete".to_string(),
        "up" => "Up".to_string(),
        "down" => "Down".to_string(),
        "left" => "Left".to_string(),
        "right" => "Right".to_string(),
        _ => {
            let upper = k.to_uppercase();
            let is_fn = upper.starts_with('F')
                && upper.len() >= 2
                && upper[1..].chars().all(|c| c.is_ascii_digit());
            if upper.chars().count() == 1 || is_fn {
                upper
            } else {
                k
            }
        }
    };
    let mods = event.keystroke.modifiers;
    let mut parts: Vec<String> = Vec::new();
    if mods.control {
        parts.push("Ctrl".into());
    }
    if mods.alt {
        parts.push("Alt".into());
    }
    if mods.shift {
        parts.push("Shift".into());
    }
    if mods.platform {
        parts.push("Win".into());
    }
    parts.push(key);
    Some(parts.join("+"))
}

