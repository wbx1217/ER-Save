#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod hud;
mod ui;

use app::{DesktopRuntime, GraceApp};
use gpui_kit::*;
use gracevault_app::assets::AppAssets;
use gracevault_app::desktop;
use gracevault_app::model::{AppModel, ServiceConfig};
use gracevault_app::platform;
use gracevault_app::theme::ThemeChoice;
use gracevault_core::clock::SystemClock;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

fn arg_value(args: &[String], key: &str) -> Option<String> {
    args.iter()
        .position(|a| a == key)
        .and_then(|i| args.get(i + 1).cloned())
}

fn parse_size(raw: &str) -> Option<(f32, f32)> {
    let (w, h) = raw.split_once('x').or_else(|| raw.split_once('X'))?;
    let w: f32 = w.trim().parse().ok()?;
    let h: f32 = h.trim().parse().ok()?;
    if w >= 880. && h >= 580. {
        Some((w, h))
    } else {
        None
    }
}

/// Install a production panic hook so unhandled panics in `windows_subsystem =
/// "windows"` builds always leave a redacted crash entry in the local log and
/// show a user-readable error dialog instead of disappearing silently.
fn install_panic_hook(log_dir: &Path) {
    let log_hint = desktop::logging::log_path()
        .unwrap_or_else(|| desktop::logging::log_file_path(log_dir));
    std::panic::set_hook(Box::new(move |info| {
        if platform::is_panic_hook_suppressed() {
            return;
        }
        let payload = if let Some(s) = info.payload().downcast_ref::<&str>() {
            (*s).to_string()
        } else if let Some(s) = info.payload().downcast_ref::<String>() {
            s.clone()
        } else {
            "non-string panic payload".to_string()
        };
        let location = info
            .location()
            .map(|l| format!("{}:{}:{}", l.file(), l.line(), l.column()))
            .unwrap_or_else(|| "unknown".to_string());
        let sanitized = desktop::logging::sanitize_text(&payload, 512);
        let summary = format!("location={location} message={sanitized}");
        eprintln!("[gracevault] panic: {summary}");
        desktop::logging::log("panic", &summary);
        desktop::logging::shutdown();

        let body = format!(
            "法环存档助手遇到意外错误并即将退出：\n{sanitized}\n\n位置：{location}\n日志：{}\n\n你的存档与保险库数据已受事务保护；可查看日志文件排查原因。",
            log_hint.display()
        );
        platform::fatal_message("法环存档助手 · 意外错误", &body);
    }));
}

fn main() {
    let started_at = Instant::now();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let (default_vault, default_saves) = platform::default_paths();
    let vault_dir = arg_value(&args, "--vault-dir")
        .or_else(|| std::env::var("GRACEVAULT_VAULT_DIR").ok())
        .map(PathBuf::from)
        .unwrap_or(default_vault);
    let save_root = arg_value(&args, "--save-root")
        .or_else(|| std::env::var("GRACEVAULT_SAVE_ROOT").ok())
        .map(PathBuf::from)
        .unwrap_or(default_saves);
    let log_dir = arg_value(&args, "--log-dir")
        .or_else(|| std::env::var("GRACEVAULT_LOG_DIR").ok())
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            dirs::data_local_dir()
                .unwrap_or_else(std::env::temp_dir)
                .join("GraceVault")
                .join("logs")
        });
    // US-68: production value name is `GraceVault`; CLI `--autostart-value`
    // stays available in release for safe isolated sandbox runs, while the
    // `GV_AUTOSTART_VALUE` / `GV_TRAY_AUTOSAVE` env hooks are gated behind
    // debug or `--features test-hooks`.
    let autostart_value = arg_value(&args, "--autostart-value")
        .or_else(|| platform::test_hook_env("GV_AUTOSTART_VALUE"))
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| desktop::autostart::DEFAULT_VALUE_NAME.to_string());
    let tray_autosave = platform::test_hook_env("GV_TRAY_AUTOSAVE").unwrap_or_else(|| {
        if autostart_value == desktop::autostart::DEFAULT_VALUE_NAME {
            desktop::tray::TRAY_AUTOSAVE_NAME.to_string()
        } else {
            desktop::tray::TRAY_TEST_AUTOSAVE_NAME.to_string()
        }
    });

    // B4 single instance FIRST: before opening the vault, any window, tray or
    // hotkey. A second process only signals the wake event and exits 0.
    let (desktop_tx, desktop_rx) = desktop::desktop_channel();
    let instance_guard = match desktop::instance::acquire_or_wake(&desktop_tx) {
        desktop::instance::InstanceAcquire::Owner(guard) => guard,
        desktop::instance::InstanceAcquire::Duplicate => {
            eprintln!("[gracevault] another instance is already running; wake event signalled; exiting duplicate");
            return;
        }
    };
    let single_instance_ms = started_at.elapsed().as_millis();

    let mut startup_warnings: Vec<String> = Vec::new();
    match desktop::logging::init(&log_dir, env!("CARGO_PKG_VERSION")) {
        Ok(()) => desktop::logging::log(
            "startup",
            &format!(
                "version={} exe={} vault={} saves={} log_dir={} autostart_value={}",
                env!("CARGO_PKG_VERSION"),
                std::env::current_exe()
                    .map(|p| p.display().to_string())
                    .unwrap_or_else(|_| "?".into()),
                vault_dir.display(),
                save_root.display(),
                log_dir.display(),
                autostart_value
            ),
        ),
        Err(err) => {
            eprintln!("[gracevault] logging unavailable: {err}");
            startup_warnings.push(format!(
                "本地日志文件不可用：{err}（应用仍可使用；错误不会写入日志）"
            ));
        }
    }
    install_panic_hook(&log_dir);

    let theme_override = arg_value(&args, "--theme")
        .or_else(|| std::env::var("GV_THEME").ok())
        .and_then(|s| match s.trim().to_ascii_lowercase().as_str() {
            "light" => Some(ThemeChoice::Light),
            "dark" => Some(ThemeChoice::Dark),
            "system" => Some(ThemeChoice::System),
            _ => None,
        });

    let (outer_w, outer_h) = arg_value(&args, "--size")
        .and_then(|s| parse_size(&s))
        .unwrap_or((1060., 700.));
    // GPUI's window bounds are the client area; the native Windows 11 title
    // bar adds 32 px. Review 5's 1060x700 / 880x580 are outer sizes.
    let client_w = outer_w;
    let client_h = outer_h - 32.;
    let min_client_w = 880.;
    let min_client_h = 580. - 32.;

    let system_dark = platform::system_dark();
    let reduce_motion = platform::system_reduce_motion()
        || std::env::var("GV_REDUCE_MOTION").as_deref() == Ok("1");

    let config = ServiceConfig::new(vault_dir.clone(), save_root.clone());
    let mut model = match AppModel::open(config, Arc::new(SystemClock)) {
        Ok(model) => model,
        Err(err) => {
            let log_hint = desktop::logging::log_path()
                .unwrap_or_else(|| desktop::logging::log_file_path(&log_dir));
            let body = format!(
                "无法打开 GraceVault 保险库：\n{}\n\n保险库：{}\n存档目录：{}\n日志：{}\n\n未修改任何数据。请检查目录权限或磁盘空间后重试。",
                err.message,
                vault_dir.display(),
                save_root.display(),
                log_hint.display()
            );
            eprintln!("[gracevault] fatal: {body}");
            desktop::logging::log("startup.fatal", &err.message);
            desktop::logging::shutdown();
            platform::fatal_message("法环存档助手 · 启动失败", &body);
            std::process::exit(1);
        }
    };
    let model_open_ms = started_at.elapsed().as_millis();

    // US-68: at startup the real HKCU Run value is the source of truth; sync
    // the persisted auto_start echo when it differs, and keep a persistent
    // warning for both the sync and an unreadable registry.
    match desktop::autostart::read_autostart(&autostart_value) {
        Ok(actual) => {
            let configured = model.state.settings.auto_start;
            if configured != actual {
                match model.service().set_auto_start_only(actual) {
                    Ok(settings) => {
                        model.state.settings = settings;
                        let _ = model.sync_auto_start_actual(actual);
                        let msg = format!(
                            "开机自启设置已按真实注册表同步为“{}”（已保存设置为“{}”）。",
                            if actual { "开启" } else { "关闭" },
                            if configured { "开启" } else { "关闭" }
                        );
                        desktop::logging::log("autostart.readback.sync", &msg);
                        startup_warnings.push(msg);
                    }
                    Err(err) => {
                        let msg =
                            format!("开机自启状态与设置不一致，且同步失败：{}", err.message);
                        desktop::logging::log("autostart.readback.sync.err", &err.message);
                        startup_warnings.push(msg);
                    }
                }
            } else {
                let _ = model.sync_auto_start_actual(actual);
                desktop::logging::log(
                    "autostart.readback",
                    &format!("value_name={} enabled={}", autostart_value, actual),
                );
            }
        }
        Err(err) => {
            let msg = format!(
                "无法读取开机自启状态：{err}；当前按已保存设置显示，保存时会再次尝试。"
            );
            desktop::logging::log("autostart.readback.err", &err);
            startup_warnings.push(msg);
        }
    }
    let exe_path = desktop::autostart::current_exe_for_autostart().ok();
    let pre_gpui_ms = started_at.elapsed().as_millis();

    eprintln!(
        "[gracevault] app starting: vault={} saves={} theme={:?} size={}x{} client={}x{} reduce_motion={} pre_gpui_ms={}",
        vault_dir.display(),
        save_root.display(),
        theme_override,
        outer_w,
        outer_h,
        client_w,
        client_h,
        reduce_motion,
        pre_gpui_ms
    );

    application()
        .with_assets(AppAssets)
        .run(move |cx| {
            let gpui_enter_ms = started_at.elapsed().as_millis();
            init(cx);
            hud::init(cx);
            cx.set_reduce_motion(reduce_motion);
            let kit_init_ms = started_at.elapsed().as_millis();

            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
                    None,
                    size(px(client_w), px(client_h)),
                    cx,
                ))),
                window_min_size: Some(size(px(min_client_w), px(min_client_h))),
                titlebar: Some(TitlebarOptions {
                    title: Some("法环存档助手".into()),
                    appears_transparent: false,
                    traffic_light_position: None,
                }),
                window_background: WindowBackgroundAppearance::Opaque,
                is_resizable: true,
                is_minimizable: true,
                is_movable: true,
                focus: true,
                show: true,
                ..Default::default()
            };

            // Open the main window first so the first frame paints immediately;
            // Win32 global hotkeys and system tray are initialized right after
            // first paint on the GPUI foreground thread (US-76 cold-start opt).
            open_window(options, cx, move |window, cx| {
                let main_hwnd = desktop::window::main_hwnd_from_window(window);
                let window_open_ms = started_at.elapsed().as_millis();
                desktop::logging::log(
                    "startup.perf",
                    &format!(
                        "single_instance_ms={single_instance_ms} model_open_ms={model_open_ms} pre_gpui_ms={pre_gpui_ms} gpui_enter_ms={gpui_enter_ms} kit_init_ms={kit_init_ms} window_open_ms={window_open_ms}"
                    ),
                );
                let runtime = DesktopRuntime::deferred(
                    desktop_tx,
                    desktop_rx,
                    tray_autosave,
                    autostart_value,
                    exe_path,
                    main_hwnd,
                    startup_warnings,
                    instance_guard,
                );
                cx.new(|cx| {
                    GraceApp::new(
                        cx,
                        window,
                        model,
                        theme_override,
                        system_dark,
                        Some(runtime),
                        started_at,
                    )
                })
            })
            .detach_and_log_err(cx);
        });
}
