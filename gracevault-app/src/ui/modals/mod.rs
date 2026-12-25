//! Full-window overlay modals: lightbox, irreversible purge confirmation, the
//! settings v2 dialog (with its nested prune / discard confirmations), the
//! close-behaviour confirmation (US-59) and the shortcut-help dialog (US-60).
//!
//! `render_overlays` is rendered as the last child of the window root (before
//! the toast), so the returned `absolute().inset_0()` layer covers the whole
//! window. Each dialog registers a GPUI focus trap keyed on its primary focus
//! handle; Esc handling stays in `GraceApp::handle_key`.

mod close_confirm;
mod export_confirm;
mod journal;
mod lightbox;
mod profile_menu;
mod purge;
mod settings;
mod settings_storage;
mod settings_subdialogs;
mod shortcuts;

use crate::app::GraceApp;
use gracevault_app::theme::Palette;
use gpui_kit::*;

fn dialog_shadow(p: &Palette) -> Vec<BoxShadow> {
    vec![
        BoxShadow::new(px(0.), px(12.), p.shadow_dialog.into()).blur_radius(px(32.)),
        BoxShadow::new(px(0.), px(2.), p.shadow_panel.into()).blur_radius(px(6.)),
    ]
}

fn scrim_layer(id: &'static str, p: &Palette, pad: f32) -> Stateful<Div> {
    div()
        .id(id)
        .absolute()
        .inset_0()
        .flex()
        .items_center()
        .justify_center()
        .bg(p.scrim)
        .occlude()
        .p(px(pad))
}

/// Lighter veil used for secondary dialogs stacked directly inside an existing
/// modal layer (e.g. discard / prune / shortcut-help over Settings), so the
/// underlying Settings modal remains clearly visible rather than blacked out.
fn nested_scrim_layer(id: &'static str, p: &Palette, pad: f32) -> Stateful<Div> {
    div()
        .id(id)
        .absolute()
        .inset_0()
        .flex()
        .items_center()
        .justify_center()
        .bg(p.scrim_nested)
        .occlude()
        .p(px(pad))
}

// ---------------------------------------------------------------------------
// Entry point
// ---------------------------------------------------------------------------

pub fn render_overlays(
    app: &mut GraceApp,
    window: &mut Window,
    cx: &mut Context<GraceApp>,
    p: &Palette,
    _compact_w: bool,
    compact_h: bool,
) -> Option<AnyElement> {
    // Stack shortcut-help cleanly ON TOP of the settings modal when opened
    // from settings, attaching it directly inside `settings-layer` so the
    // underlying settings dialog never unmounts or loses scroll position.
    if app.model.state.shortcut_help_open {
        if let Some(modal) = app.model.state.settings_modal.clone() {
            let help = shortcuts::render_shortcut_help(app, window, cx, p, compact_h, true);
            return Some(
                settings::render_settings_dialog(app, window, cx, p, compact_h, &modal, true)
                    .child(help)
                    .into_any_element(),
            );
        }
        return Some(shortcuts::render_shortcut_help(app, window, cx, p, compact_h, false));
    }
    if let Some(lb) = app.model.state.lightbox.clone() {
        return Some(lightbox::render_lightbox(app, window, cx, p, compact_h, &lb));
    }
    if let Some(pc) = app.model.state.purge_confirm.clone() {
        return Some(purge::render_purge(app, window, cx, p, compact_h, &pc));
    }
    if let Some(modal) = app.model.state.settings_modal.clone() {
        return Some(settings::render_settings(app, window, cx, p, compact_h, &modal));
    }
    if app.model.state.profile_menu.open {
        return Some(profile_menu::render_profile_menu(app, window, cx, p, compact_h));
    }
    // US-59 close confirmation. The model only opens it when no other overlay
    // is showing, so it never has to be stacked above settings/lightbox.
    if let Some(confirm) = app.model.state.close_confirm {
        return Some(close_confirm::render_close_confirm(app, window, cx, p, compact_h, confirm));
    }
    // B5 (US-55): journal. Never stacked on other overlays by the model.
    if let Some(journal) = app.model.state.journal.clone() {
        return Some(journal::render_journal(app, window, cx, p, compact_h, &journal));
    }
    // B5 (US-56): same-name export overwrite confirmation (topmost of the B5
    // dialogs; only opened from the export flow when no other overlay is up).
    if let Some(confirm) = app.model.state.export_confirm.clone() {
        return Some(export_confirm::render_export_confirm(app, window, cx, p, compact_h, &confirm));
    }
    None
}

