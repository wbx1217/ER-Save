//! Deferred desktop initialization, theme polling, cleanup timer, and auto-backup worker.

use super::GraceApp;
use gracevault_app::desktop;
use gracevault_app::model::ProfileKey;
use gracevault_app::platform;
use gracevault_core::auto_backup::{
    detect_game_running, AutoAction, AutoAttemptResult, AutoBackupEngine, AutoBackupKind,
    AutoTickInputs,
};
use gpui_kit::*;
use std::time::Duration;

impl GraceApp {
    /// Initialize Win32 global hotkeys and system tray once on the GPUI
    /// foreground thread. Called right after the first frame paints (and
    /// lazily if settings/events need them earlier).
    pub(super) fn ensure_desktop_initialized_sync(&mut self) -> bool {
        let already = self
            .desktop
            .as_ref()
            .map(|d| d.initialized)
            .unwrap_or(true);
        if already {
            return false;
        }
        let (tx, tray_autosave) = {
            let Some(desk) = self.desktop.as_mut() else {
                return false;
            };
            desk.initialized = true;
            (desk.tx.clone(), desk.tray_autosave.clone())
        };

        let mut init_warnings: Vec<String> = Vec::new();
        let hotkey_specs = match desktop::hotkeys::specs_from_strings(
            &self.model.state.settings.hotkey_save,
            &self.model.state.settings.hotkey_star_save,
            &self.model.state.settings.hotkey_restore,
            &self.model.state.settings.hotkey_toggle_window,
        ) {
            Ok(specs) => specs,
            Err(errs) => {
                init_warnings.push(format!(
                    "已保存的快捷键无效，已临时使用默认快捷键：{}",
                    errs.join("；")
                ));
                desktop::hotkeys::default_specs()
            }
        };

        let hotkeys = match desktop::hotkeys::HotkeyManager::new(tx.clone()) {
            Ok(mut manager) => {
                match manager.apply(&[], &hotkey_specs) {
                    Ok(()) => desktop::logging::log(
                        "hotkey.register",
                        &format!("count={}", hotkey_specs.len()),
                    ),
                    Err(errs) => {
                        init_warnings.push(format!(
                            "全局热键注册失败：{}；应用仍可使用（窗口聚焦时 F8/Shift+F8 与界面按钮可用），可在设置中重新绑定后保存重试。",
                            errs.join("；")
                        ));
                        desktop::logging::log("hotkey.register.err", &errs.join("；"));
                    }
                }
                Some(manager)
            }
            Err(err) => {
                init_warnings.push(format!(
                    "全局热键不可用：{err}；应用仍可使用，可在设置中重新绑定后保存重试。"
                ));
                desktop::logging::log("hotkey.manager.err", &err);
                None
            }
        };

        let tray = match desktop::tray::TrayController::new_with_autosave(
            tx,
            desktop::tray::TRAY_TOOLTIP,
            tray_autosave.as_str(),
        ) {
            Ok(controller) => {
                desktop::logging::log(
                    "tray.create",
                    &format!("autosave_name={}", tray_autosave),
                );
                Some(controller)
            }
            Err(err) => {
                init_warnings.push(format!(
                    "系统托盘创建失败：{err}；主窗口与全局热键仍可使用。"
                ));
                desktop::logging::log("tray.create.err", &err);
                None
            }
        };

        let current_specs = hotkeys
            .as_ref()
            .map(|h| h.current().to_vec())
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| hotkey_specs.clone());

        if let Some(desk) = self.desktop.as_mut() {
            desk.hotkeys = hotkeys;
            desk.current_specs = current_specs;
            desk.tray = tray;
        }
        for w in init_warnings {
            self.model.add_integration_warning(w);
        }
        desktop::logging::log(
            "startup.perf",
            &format!("desktop_ready_ms={}", self.started_at.elapsed().as_millis()),
        );
        true
    }

    pub(super) fn ensure_desktop_initialized(&mut self, cx: &mut Context<Self>) {
        if self.ensure_desktop_initialized_sync() {
            self.sync_tray(cx);
            self.resume_hotkeys_if_idle();
            cx.notify();
        }
    }

    pub(super) fn start_system_theme_poll(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(1200))
                    .await;
                let dark = cx
                    .background_executor()
                    .spawn(async { platform::system_dark() })
                    .await;
                let updated = this.update(cx, |this, cx| {
                    if dark != this.system_dark {
                        this.system_dark = dark;
                        this.sync_dwm_titlebar();
                        cx.notify();
                        true
                    } else {
                        false
                    }
                });
                if updated.is_err() {
                    break;
                }
            }
        })
        .detach();
    }

    /// B1-L10: the service only exposes cleanup on open/write/explicit calls;
    /// B2's runtime owns the hourly tick until the B3 worker unifies it.
    pub(super) fn start_cleanup_timer(&mut self, cx: &mut Context<Self>) {
        let service = self.model.service().clone();
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_secs(3600))
                    .await;
                let can_run = this
                    .update(cx, |this, _| {
                        if this.write_in_flight() || this.pending_exit {
                            return false;
                        }
                        this.cleanup_in_flight = true;
                        true
                    })
                    .unwrap_or(false);
                if !can_run {
                    continue;
                }
                let svc = service.clone();
                let result = cx
                    .background_executor()
                    .spawn(async move { svc.cleanup_expired() })
                    .await;
                let keep = this.update_in(cx, |this, window, cx| {
                    this.cleanup_in_flight = false;
                    match result {
                        Ok(purged) => {
                            if purged > 0 {
                                let _ = this.model.reload();
                            }
                            this.after_change(window, cx);
                            cx.notify();
                        }
                        Err(err) => {
                            eprintln!(
                                "[er-save] periodic cleanup failed: {}",
                                err.message
                            );
                            if this.pending_exit {
                                this.maybe_finish_pending_exit(window, cx);
                            }
                        }
                    }
                    true
                });
                if keep.is_err() {
                    break;
                }
            }
        })
        .detach();
    }

    /// Batch 3 automatic-backup worker: 3 s game probe ticks, pure engine
    /// decisions, service snapshot + hard trim, 30 s retry and one notice per
    /// continuous failure. Runs while the window is hidden/minimized because it
    /// lives on the GPUI executor, not the render loop.
    pub(super) fn start_auto_worker(&mut self, cx: &mut Context<Self>) {
        let service = self.model.service().clone();
        cx.spawn(async move |this, cx| {
            let mut engine = AutoBackupEngine::new();
            let mut tick_no: u64 = 0;
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(3_000))
                    .await;
                tick_no = tick_no.wrapping_add(1);
                let do_refresh = tick_no % 2 == 0;
                let (key_hint, auto_enabled, start_ver) = match this.read_with(cx, |this, _| {
                    (
                        this.model.state.active_key(),
                        this.model.state.settings.auto_backup_enabled,
                        this.model.service().state_version(),
                    )
                }) {
                    Ok(v) => v,
                    Err(_) => break,
                };
                let svc_probe = service.clone();
                // Run process enumeration, disk profile scan and SQLite lookup
                // off the UI foreground thread so idle polling never stalls
                // painting or user input.
                let (running, bg_profiles, last_auto) = cx
                    .background_executor()
                    .spawn(async move {
                        let running = detect_game_running();
                        let refreshed = if do_refresh {
                            let profiles = svc_probe.refresh_profiles();
                            let active = svc_probe.active_profile();
                            Some((profiles, active))
                        } else {
                            None
                        };
                        let active_key = refreshed
                            .as_ref()
                            .and_then(|(_, a)| {
                                a.as_ref().map(|p| {
                                    ProfileKey::new(p.steam_id.clone(), p.filename.clone())
                                })
                            })
                            .or(key_hint);
                        let last_auto = if running && auto_enabled {
                            active_key.as_ref().and_then(|k| svc_probe.last_auto_at(k))
                        } else {
                            None
                        };
                        (running, refreshed, last_auto)
                    })
                    .await;
                let tick = this.update(cx, |this, cx| {
                    let profiles_changed = match bg_profiles {
                        Some((profiles, active))
                            if this.model.service().state_version() == start_ver =>
                        {
                            this.model.apply_background_profiles(profiles, active)
                        }
                        _ => false,
                    };
                    let game_changed = this.model.set_game_running(running);
                    let key = this.model.state.active_key();
                    // A user write / existing auto / tray quick-save owns the
                    // service: do not tick the engine at all, so the trigger
                    // stays pending and is redelivered after busy clears.
                    if this.write_in_flight() {
                        if profiles_changed || game_changed {
                            if profiles_changed {
                                this.sync_tray(cx);
                            }
                            cx.notify();
                        }
                        return (AutoAction::None, key);
                    }
                    let st = &this.model.state;
                    let inputs = AutoTickInputs {
                        enabled: st.settings.auto_backup_enabled,
                        interval_minutes: st.settings.interval_minutes,
                        game_running: running,
                        now_ms: chrono::Utc::now().timestamp_millis(),
                        has_active_profile: st.active_profile.is_some(),
                        save_exists: st
                            .active_profile
                            .as_ref()
                            .map(|p| p.on_disk)
                            .unwrap_or(false),
                        last_auto_at: if this.model.service().state_version() == start_ver {
                            last_auto
                        } else {
                            None
                        },
                    };
                    let out = engine.tick(&inputs);
                    let retrying = out.status.is_retrying();
                    let retrying_changed = this.model.set_auto_retrying(retrying);
                    if profiles_changed || game_changed || retrying_changed {
                        if profiles_changed {
                            this.sync_tray(cx);
                        }
                        cx.notify();
                    }
                    (out.action, key)
                });
                let Ok((action, key)) = tick else { break };
                let Some(kind) = action.kind() else { continue };
                let Some(key) = key else { continue };
                let begun = this.update(cx, |this, cx| {
                    let ok = this.model.begin_auto_attempt(kind.category());
                    if ok { cx.notify(); }
                    ok
                }).unwrap_or(false);
                if !begun {
                    // Another user write slipped in between the tick and the
                    // dispatch check: hand the trigger back for the next tick
                    // rather than treating it as a quiet (successful) skip.
                    engine.defer_dispatched();
                    continue;
                }
                let svc = service.clone();
                let key_for = key.clone();
                let result = cx
                    .background_executor()
                    .spawn(async move {
                        let thumb = if kind == AutoBackupKind::Auto {
                            platform::capture_game_thumbnail()
                        } else {
                            None
                        };
                        svc.auto_snapshot(&key_for, kind, thumb.as_deref())
                    })
                    .await;
                let now_ms = chrono::Utc::now().timestamp_millis();
                let report = engine.report_result(kind, AutoAttemptResult::from_service_result(&result), now_ms);
                let saved = matches!(&result, Ok(gracevault_core::service::AutoSnapshotOutcome::Saved { .. }));
                let _ = this.update_in(cx, |this, window, cx| {
                    this.model.end_auto_attempt();
                    this.model.set_auto_retrying(report.retry_scheduled);
                    if saved {
                        let _ = this.model.refresh_after_auto();
                    }
                    if report.notify_failure {
                        let cause = report.failure_message.clone().unwrap_or_else(|| "自动备份失败".to_string());
                        let first = this.model.mark_auto_failure_notified();
                        if first {
                            if this.should_use_hud(window, cx) {
                                crate::hud::show(
                                    cx,
                                    "自动备份失败",
                                    gracevault_app::model::auto_failure_message(&cause),
                                    crate::hud::HudTone::Error,
                                );
                                this.announce(format!("自动备份失败：{cause}"));
                            } else {
                                let msg = this.model.show_auto_failure_toast(&cause);
                                this.announce(msg);
                            }
                        }
                    }
                    this.after_change(window, cx);
                    cx.notify();
                });
            }
        })
        .detach();
    }

}
