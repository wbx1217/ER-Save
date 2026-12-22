//! System tray icon + dynamic menu (US-62) built on `tray-icon 0.27`.
//!
//! # Lead wiring
//!
//! ```ignore
//! // GPUI foreground thread (owns the Win32 message loop):
//! let mut tray = desktop::tray::TrayController::new(tx.clone(), "法环存档助手")?;
//! // Whenever profile / snapshots / visibility / hotkeys change:
//! let view = gracevault_core::desktop::build_tray_view(active.as_ref(), &snapshots, 3)
//!     .with_main_visible(desktop::window::is_effectively_visible(main_hwnd))
//!     .with_hotkeys(&settings.hotkey_save, &settings.hotkey_star_save);
//! if let Err(e) = tray.update(&view) { /* persistent warning + log; keep running */ }
//! // On exit: drop(tray) removes the icon + menu.
//! ```
//!
//! The menu is **rebuilt** on every `update` (tray-icon's `set_menu` replaces the
//! native popup menu atomically; the tray-icon sources show `Menu` keeps its
//! child items and `TrayIcon::set_menu` detaches the old subclass / attaches the
//! new menu on the tray window). To make menu-event routing race-free, the
//! recent-snapshot items get **fresh ids on every rebuild**
//! (`gv.recent.<controller-gen>.<update-seq>.<index>.<snapshot_id>`); the
//! controller's shared map keeps the last `RECENT_HISTORY_LIMIT` (24) ids →
//! `(profile_key, snapshot_id, index)` targets, so a click delivered for a menu
//! that was visible a moment before an `update` still resolves to the exact
//! snapshot/profile the user saw. Fixed items use stable ids (`gv.toggle`,
//! `gv.save`, `gv.star_save`, `gv.quit`). `MenuEvent` → `DesktopEvent` and
//! `TrayIconEvent` (left button **up**) → `TrayLeftClick` are forwarded through a
//! static router installed once; callbacks only lock a tiny map and send on the
//! unbounded mpsc channel.
//!
//! ## Menu layout (`plan_menu` / `MenuPlan`, pure & unit-tested)
//!
//! ```text
//! 显示主窗口 / 隐藏主窗口          gv.toggle   [TrayToggle]   (label = TrayView.show_label)
//! ─────────────
//! 保存当前存档（F8）               gv.save     [TraySave]     (enabled = TrayView.can_save)
//! 收藏保存（Shift+F8）             gv.star_save[TrayStarSave] (enabled = TrayView.can_star_save)
//! ─────────────
//! 最近快照                         gv.recent_header (disabled)
//! ★ 14:05 · 备注或标题             gv.recent.<gen>.<seq>.<i>.<id> [TrayRecent{profile_key,snapshot_id,index}]
//! … up to 3 (TrayView.recent order)   or: （暂无快照） (disabled placeholder)
//! ─────────────
//! 退出                             gv.quit     [TrayQuit]
//! ```
//!
//! * Left click on the icon: `with_menu_on_left_click(false)` → no menu; emits
//!   `TrayLeftClick` (lead: show + activate; right-click opens the menu).
//! * Fixed ids are constants; `ENTRY_*` below. `TrayView.show_label` drives the
//!   toggle label only — the click always emits `TrayToggle`; the lead toggles
//!   based on the real window state (US-66).
//! * `update` builds the whole menu first; on failure it returns `Err` and keeps
//!   the previous menu + id map untouched. `new` failures return `Err` (and log
//!   `tray.build_failed`); neither panics. `TrayBuildFailed` is reserved (not
//!   emitted, avoiding double reporting with the synchronous `Err`).
//! * Icons: 32×32 RGBA generated in code (`tray_icon_rgba`): rounded orange tile
//!   with a dark pixel “S” (same family as the validated B2/B4 sys-integrations
//!   spike icon).
//! * Autosave name: production `GraceVault.Tray.B4` (`TRAY_AUTOSAVE_NAME`), tests
//!   use `GraceVault.Tray.B4Test` (`TRAY_TEST_AUTOSAVE_NAME`) via
//!   `new_with_autosave`; never the old app's shared tray name.
//!
//! ## Threading / lifecycle
//!
//! `TrayController::new*` and `update` must run on the thread that pumps the
//! Win32 message loop (GPUI foreground thread): tray-icon creates its hidden
//! window on the calling thread and the popup menu is shown by that thread's
//! window proc. Events are delivered on that same thread. `Drop` removes the
//! notification icon and destroys the tray window (tray-icon's `TrayIcon` Drop);
//! it also detaches the router so late events become no-ops.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};

use gracevault_core::desktop::{
    TRAY_QUIT_LABEL, TRAY_RECENT_HEADER, TRAY_RECENT_LIMIT, TRAY_SAVE_LABEL, TRAY_SHOW_LABEL,
    TRAY_STAR_SAVE_LABEL, TrayView,
};
use tray_icon::menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem};
use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};

use super::{DesktopEvent, DesktopEventSender, logging};

/// Default tooltip for the main app tray icon.
pub const TRAY_TOOLTIP: &str = "法环存档助手";
/// Production autosave name (project-specific; not the old Tauri app's name).
pub const TRAY_AUTOSAVE_NAME: &str = "GraceVault.Tray.B4";
/// Autosave name reserved for tests / harnesses.
pub const TRAY_TEST_AUTOSAVE_NAME: &str = "GraceVault.Tray.B4Test";
/// Fixed tray icon id (used to filter `TrayIconEvent`s belonging to this icon).
pub const TRAY_ICON_ID: &str = "gracevault.tray.b4";
/// Generated icon edge length in pixels (32×32 RGBA).
pub const TRAY_ICON_SIZE: u32 = 32;

/// Stable menu ids for fixed items.
pub const ID_TOGGLE: &str = "gv.toggle";
pub const ID_SAVE: &str = "gv.save";
pub const ID_STAR_SAVE: &str = "gv.star_save";
pub const ID_QUIT: &str = "gv.quit";
pub const ID_RECENT_HEADER: &str = "gv.recent_header";
pub const ID_RECENT_EMPTY: &str = "gv.recent_empty";
/// Prefix of per-update recent-snapshot ids.
pub const RECENT_ID_PREFIX: &str = "gv.recent.";
/// Disabled placeholder shown when there are no visible snapshots.
pub const TRAY_RECENT_EMPTY_LABEL: &str = "（暂无快照）";

/// How many recent menu ids (across rebuilds) stay resolvable. 24 = 8 updates
/// × 3 recent items; covers a menu that was on screen while several updates
/// happened, and any in-flight click delivered just after `set_menu`.
pub const RECENT_HISTORY_LIMIT: usize = 24;

// ---------------------------------------------------------------------------
// Pure menu plan
// ---------------------------------------------------------------------------

/// Target bound to a recent menu id at the moment that menu was built.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecentTarget {
    pub profile_key: (String, String),
    pub snapshot_id: i64,
    pub index: usize,
}

/// One entry of the planned native menu.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PlannedEntry {
    Separator,
    Item {
        id: String,
        label: String,
        enabled: bool,
    },
}

/// Result of [`plan_menu`]: the ordered entries plus the recent-id → target map
/// entries to commit when the menu is installed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MenuPlan {
    pub entries: Vec<PlannedEntry>,
    pub recent_entries: Vec<(String, RecentTarget)>,
}

impl MenuPlan {
    /// Ids of the planned entries in order (`None` for separators).
    pub fn item_ids(&self) -> Vec<Option<&str>> {
        self.entries
            .iter()
            .map(|e| match e {
                PlannedEntry::Separator => None,
                PlannedEntry::Item { id, .. } => Some(id.as_str()),
            })
            .collect()
    }

    /// Look up an item entry by id.
    pub fn item(&self, id: &str) -> Option<(&str, bool)> {
        self.entries.iter().find_map(|e| match e {
            PlannedEntry::Item {
                id: entry_id,
                label,
                enabled,
            } if entry_id == id => Some((label.as_str(), *enabled)),
            _ => None,
        })
    }
}

/// Deterministic id for a recent item in a specific menu generation.
fn recent_item_id(
    controller_generation: u64,
    update_seq: u64,
    index: usize,
    snapshot_id: i64,
) -> String {
    format!("{RECENT_ID_PREFIX}{controller_generation}.{update_seq}.{index}.{snapshot_id}")
}

/// Build the pure menu plan for `view` (no Win32 calls; unit-tested).
///
/// `controller_generation`/`update_seq` make recent ids unique per rebuild —
/// the same `view` rendered again yields new ids so old and new targets can
/// never be confused.
pub fn plan_menu(view: &TrayView, controller_generation: u64, update_seq: u64) -> MenuPlan {
    let mut entries = Vec::new();
    let mut recent_entries = Vec::new();

    // Show/hide main window (label follows real visibility; always enabled).
    entries.push(PlannedEntry::Item {
        id: ID_TOGGLE.to_string(),
        label: view.show_label.clone(),
        enabled: true,
    });
    entries.push(PlannedEntry::Separator);

    // Save / star-save: enabled only when an active on-disk profile exists.
    entries.push(PlannedEntry::Item {
        id: ID_SAVE.to_string(),
        label: view.save_label.clone(),
        enabled: view.can_save,
    });
    entries.push(PlannedEntry::Item {
        id: ID_STAR_SAVE.to_string(),
        label: view.star_save_label.clone(),
        enabled: view.can_star_save,
    });
    entries.push(PlannedEntry::Separator);

    // Recent snapshots section: disabled header + up to 3 items, or a disabled
    // placeholder when the view has none.
    entries.push(PlannedEntry::Item {
        id: ID_RECENT_HEADER.to_string(),
        label: TRAY_RECENT_HEADER.to_string(),
        enabled: false,
    });
    if view.recent.is_empty() {
        entries.push(PlannedEntry::Item {
            id: ID_RECENT_EMPTY.to_string(),
            label: TRAY_RECENT_EMPTY_LABEL.to_string(),
            enabled: false,
        });
    } else {
        for (index, item) in view.recent.iter().take(TRAY_RECENT_LIMIT).enumerate() {
            let id = recent_item_id(controller_generation, update_seq, index, item.snapshot_id);
            entries.push(PlannedEntry::Item {
                id: id.clone(),
                label: item.label.clone(),
                enabled: item.enabled && view.can_recent,
            });
            recent_entries.push((
                id,
                RecentTarget {
                    profile_key: item.profile_key.clone(),
                    snapshot_id: item.snapshot_id,
                    index,
                },
            ));
        }
    }
    entries.push(PlannedEntry::Separator);

    entries.push(PlannedEntry::Item {
        id: ID_QUIT.to_string(),
        label: TRAY_QUIT_LABEL.to_string(),
        enabled: true,
    });

    MenuPlan {
        entries,
        recent_entries,
    }
}

/// Initial menu installed by `TrayController::new` before the first `update`:
/// toggle + quit work, save/star-save disabled, recent section empty.
fn initial_menu_plan() -> MenuPlan {
    MenuPlan {
        entries: vec![
            PlannedEntry::Item {
                id: ID_TOGGLE.to_string(),
                label: TRAY_SHOW_LABEL.to_string(),
                enabled: true,
            },
            PlannedEntry::Separator,
            PlannedEntry::Item {
                id: ID_SAVE.to_string(),
                label: TRAY_SAVE_LABEL.to_string(),
                enabled: false,
            },
            PlannedEntry::Item {
                id: ID_STAR_SAVE.to_string(),
                label: TRAY_STAR_SAVE_LABEL.to_string(),
                enabled: false,
            },
            PlannedEntry::Separator,
            PlannedEntry::Item {
                id: ID_RECENT_HEADER.to_string(),
                label: TRAY_RECENT_HEADER.to_string(),
                enabled: false,
            },
            PlannedEntry::Item {
                id: ID_RECENT_EMPTY.to_string(),
                label: TRAY_RECENT_EMPTY_LABEL.to_string(),
                enabled: false,
            },
            PlannedEntry::Separator,
            PlannedEntry::Item {
                id: ID_QUIT.to_string(),
                label: TRAY_QUIT_LABEL.to_string(),
                enabled: true,
            },
        ],
        recent_entries: Vec::new(),
    }
}

// ---------------------------------------------------------------------------
// Shared routing state
// ---------------------------------------------------------------------------

#[derive(Default)]
struct TrayShared {
    recent_targets: HashMap<String, RecentTarget>,
    recent_order: VecDeque<String>,
}

/// Record a plan's recent ids in the shared map and prune ids older than the
/// last `RECENT_HISTORY_LIMIT` entries.
fn commit_plan(shared: &mut TrayShared, plan: &MenuPlan) {
    for (id, target) in &plan.recent_entries {
        shared.recent_targets.insert(id.clone(), target.clone());
        shared.recent_order.push_back(id.clone());
    }
    while shared.recent_order.len() > RECENT_HISTORY_LIMIT {
        if let Some(oldest) = shared.recent_order.pop_front() {
            shared.recent_targets.remove(&oldest);
        }
    }
}

/// Pure id → event routing for a menu click (used by the `MenuEvent` handler
/// and by tests). Disabled/unknown/stale ids return `None`.
fn event_for_menu_id(shared: &TrayShared, id: &str) -> Option<DesktopEvent> {
    match id {
        ID_TOGGLE => Some(DesktopEvent::TrayToggle),
        ID_SAVE => Some(DesktopEvent::TraySave),
        ID_STAR_SAVE => Some(DesktopEvent::TrayStarSave),
        ID_QUIT => Some(DesktopEvent::TrayQuit),
        ID_RECENT_HEADER | ID_RECENT_EMPTY => None,
        other => shared
            .recent_targets
            .get(other)
            .map(|target| DesktopEvent::TrayRecent {
                profile_key: target.profile_key.clone(),
                snapshot_id: target.snapshot_id,
                index: target.index,
            }),
    }
}

#[derive(Default)]
struct TrayRouter {
    generation: u64,
    tx: Option<DesktopEventSender>,
    shared: Option<Arc<Mutex<TrayShared>>>,
    icon_id: String,
}

static TRAY_ROUTER: OnceLock<Mutex<TrayRouter>> = OnceLock::new();
static TRAY_HANDLERS: OnceLock<()> = OnceLock::new();
static NEXT_TRAY_GENERATION: AtomicU64 = AtomicU64::new(1);

fn lock_router() -> MutexGuard<'static, TrayRouter> {
    TRAY_ROUTER
        .get_or_init(|| Mutex::new(TrayRouter::default()))
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}

fn lock_shared(shared: &Arc<Mutex<TrayShared>>) -> MutexGuard<'_, TrayShared> {
    shared.lock().unwrap_or_else(|e| e.into_inner())
}

/// Install the process-wide `MenuEvent` / `TrayIconEvent` handlers once. The
/// handlers read the static router, so a recreated controller simply replaces
/// the router contents.
fn ensure_event_handlers() {
    TRAY_HANDLERS.get_or_init(|| {
        MenuEvent::set_event_handler(Some(Arc::new(|event: MenuEvent| {
            handle_menu_event(&event.id.0);
        })));
        TrayIconEvent::set_event_handler(Some(|event: TrayIconEvent| {
            handle_tray_icon_event(&event);
        }));
    });
}

/// `MenuEvent` handler body: resolve the clicked id against the router's shared
/// id map and forward exactly one `DesktopEvent`. Also callable directly by
/// tests (no real menu is opened).
fn handle_menu_event(id: &str) {
    let (tx, shared) = {
        let router = lock_router();
        (router.tx.clone(), router.shared.clone())
    };
    let (Some(tx), Some(shared)) = (tx, shared) else {
        logging::log(
            "tray.menu",
            &format!("id={id} ignored (no active tray controller)"),
        );
        return;
    };
    let event = {
        let guard = lock_shared(&shared);
        event_for_menu_id(&guard, id)
    };
    match event {
        Some(event) => {
            logging::log("tray.menu", &format!("id={id} -> {}", event.kind()));
            // Unbounded mpsc: never blocks the Win32 menu callback.
            let _ = tx.send(event);
        }
        None => logging::log(
            "tray.menu",
            &format!("id={id} ignored (disabled/unknown/stale)"),
        ),
    }
}

/// `TrayIconEvent` handler body: a left-button **release** on our icon emits
/// `TrayLeftClick`; right/middle clicks, presses, double-clicks (which also
/// produce a Click/Up), enter/leave/move are ignored.
fn handle_tray_icon_event(event: &TrayIconEvent) {
    let TrayIconEvent::Click {
        id,
        button,
        button_state,
        ..
    } = event
    else {
        return;
    };
    if *button != MouseButton::Left || *button_state != MouseButtonState::Up {
        return;
    }
    let tx = {
        let router = lock_router();
        if id.0 != router.icon_id {
            return;
        }
        router.tx.clone()
    };
    let Some(tx) = tx else {
        return;
    };
    logging::log(
        "tray.left_click",
        &format!("icon_id={} -> TrayLeftClick", id.0),
    );
    let _ = tx.send(DesktopEvent::TrayLeftClick);
}

// ---------------------------------------------------------------------------
// Icon pixels
// ---------------------------------------------------------------------------

/// 32×32 RGBA tray icon: rounded orange tile with a dark pixel “S” (5×7 glyph
/// scaled 3×), transparent corners. Pure and deterministic (unit-tested).
pub fn tray_icon_rgba() -> Vec<u8> {
    const N: usize = TRAY_ICON_SIZE as usize;
    let mut rgba = vec![0u8; N * N * 4];
    let mut put = |x: usize, y: usize, px: [u8; 4]| {
        if x < N && y < N {
            let i = (y * N + x) * 4;
            rgba[i..i + 4].copy_from_slice(&px);
        }
    };
    let orange = [238u8, 155, 44, 255];
    let orange_hi = [250u8, 184, 86, 255];
    let dark = [30u8, 32, 40, 255];
    // Rounded orange tile (3 px transparent corners + stepped rounding).
    for y in 0..N {
        for x in 0..N {
            let edge = |v: usize| v < 3 || v >= N - 3;
            let corner_cut = (edge(x) && edge(y))
                || ((x == 3 || x == N - 4) && (y == 2 || y == N - 3))
                || ((y == 3 || y == N - 4) && (x == 2 || x == N - 3));
            if !corner_cut {
                // 1 px highlight along the top edge for a little depth.
                let px = if y == 3 && x > 4 && x < N - 5 {
                    orange_hi
                } else {
                    orange
                };
                put(x, y, px);
            }
        }
    }
    // Pixel "S" (5×7 glyph, scaled 3×) in dark ink.
    let glyph = [
        "01111", "10000", "10000", "01110", "00001", "00001", "11110",
    ];
    let ox = 8usize;
    let oy = 5usize;
    for (row, bits) in glyph.iter().enumerate() {
        for (col, ch) in bits.chars().enumerate() {
            if ch == '1' {
                for dy in 0..3 {
                    for dx in 0..3 {
                        put(ox + col * 3 + dx, oy + row * 3 + dy, dark);
                    }
                }
            }
        }
    }
    rgba
}

/// `&` starts a mnemonic in a native Windows menu label; escape user-visible
/// labels (`&&`) so snapshot titles/notes containing `&` render literally.
fn escape_mnemonic(label: &str) -> String {
    label.replace('&', "&&")
}

fn build_menu(plan: &MenuPlan) -> Result<Menu, String> {
    let menu = Menu::new();
    for entry in &plan.entries {
        match entry {
            PlannedEntry::Separator => {
                menu.append(&PredefinedMenuItem::separator())
                    .map_err(|e| format!("追加菜单分隔符失败：{e}"))?;
            }
            PlannedEntry::Item { id, label, enabled } => {
                let escaped = escape_mnemonic(label);
                let item = MenuItem::with_id(id.as_str(), escaped.as_str(), *enabled, None);
                menu.append(&item)
                    .map_err(|e| format!("追加菜单项 {id} 失败：{e}"))?;
            }
        }
    }
    Ok(menu)
}

// ---------------------------------------------------------------------------
// Controller
// ---------------------------------------------------------------------------

/// Owns the tray icon + menu and routes clicks to `DesktopEvent`s. Create,
/// update and drop on the GPUI foreground thread. See module docs.
pub struct TrayController {
    tray: TrayIcon,
    generation: u64,
    shared: Arc<Mutex<TrayShared>>,
    base_tooltip: String,
    update_seq: u64,
    last_view: Option<TrayView>,
}

impl TrayController {
    /// Create the tray icon with the production autosave name
    /// ([`TRAY_AUTOSAVE_NAME`]) and an initial menu (toggle + quit enabled,
    /// save/star-save/recent disabled until the first `update`).
    pub fn new(tx: DesktopEventSender, tooltip: impl Into<String>) -> Result<Self, String> {
        Self::new_with_autosave(tx, tooltip, TRAY_AUTOSAVE_NAME)
    }

    /// Like [`Self::new`] with an explicit autosave name. Tests MUST pass
    /// [`TRAY_TEST_AUTOSAVE_NAME`].
    pub fn new_with_autosave(
        tx: DesktopEventSender,
        tooltip: impl Into<String>,
        autosave_name: impl AsRef<str>,
    ) -> Result<Self, String> {
        let tooltip = tooltip.into();
        ensure_event_handlers();
        let generation = NEXT_TRAY_GENERATION.fetch_add(1, Ordering::Relaxed).max(1);
        let shared = Arc::new(Mutex::new(TrayShared::default()));

        let create = || -> Result<(TrayIcon, String), String> {
            let plan = initial_menu_plan();
            let menu = build_menu(&plan).map_err(|e| format!("托盘菜单创建失败：{e}"))?;
            let icon = Icon::from_rgba(tray_icon_rgba(), TRAY_ICON_SIZE, TRAY_ICON_SIZE)
                .map_err(|e| format!("托盘图标创建失败：{e}"))?;
            let tray = TrayIconBuilder::new()
                .with_id(TRAY_ICON_ID)
                .with_tooltip(tooltip.as_str())
                .with_menu(Box::new(menu))
                .with_menu_on_left_click(false)
                .with_menu_on_right_click(true)
                .with_icon(icon)
                .with_autosave_name(autosave_name.as_ref())
                .build()
                .map_err(|e| format!("系统托盘创建失败：{e}"))?;
            Ok((tray, tooltip.clone()))
        };
        let (tray, base_tooltip) = match create() {
            Ok(v) => v,
            Err(e) => {
                logging::log("tray.build_failed", &e);
                return Err(e);
            }
        };

        {
            let mut router = lock_router();
            router.generation = generation;
            router.tx = Some(tx);
            router.shared = Some(shared.clone());
            router.icon_id = TRAY_ICON_ID.to_string();
        }
        logging::log(
            "tray.build",
            &format!(
                "OK; icon={}x{} RGBA; autosave_name={}; tooltip=\"{}\"; generation={generation}",
                TRAY_ICON_SIZE,
                TRAY_ICON_SIZE,
                autosave_name.as_ref(),
                tooltip
            ),
        );
        Ok(Self {
            tray,
            generation,
            shared,
            base_tooltip,
            update_seq: 0,
            last_view: None,
        })
    }

    /// Rebuild and install the menu from `view` (labels, enabled states, up to 3
    /// recent items with fresh ids bound to their `(profile_key, snapshot_id,
    /// index)`), and refresh the tooltip with the active profile name.
    ///
    /// On failure returns a Chinese error and leaves the previous menu and
    /// recent-id map untouched (never panics). Tooltip refresh failures are
    /// logged but do not fail the update (the menu itself is already installed).
    pub fn update(&mut self, view: &TrayView) -> Result<(), String> {
        self.update_seq = self.update_seq.wrapping_add(1);
        let plan = plan_menu(view, self.generation, self.update_seq);
        let menu = match build_menu(&plan) {
            Ok(menu) => menu,
            Err(e) => {
                let msg = format!("托盘菜单更新失败：{e}");
                logging::log("tray.update_failed", &msg);
                return Err(msg);
            }
        };
        // The menu is fully built: commit its recent ids, then swap the menu.
        // Old ids stay resolvable for the last RECENT_HISTORY_LIMIT entries.
        {
            let mut shared = lock_shared(&self.shared);
            commit_plan(&mut shared, &plan);
        }
        self.tray.set_menu(Some(Box::new(menu)));

        // Best-effort tooltip: base tooltip + active profile display name.
        let tooltip = match view.active_profile.as_ref() {
            Some(profile) if !profile.display_name.trim().is_empty() => {
                format!("{} · {}", self.base_tooltip, profile.display_name.trim())
            }
            _ => self.base_tooltip.clone(),
        };
        let tooltip_result = self.tray.set_tooltip(Some(tooltip.as_str()));
        if let Err(e) = tooltip_result {
            logging::log("tray.tooltip_failed", &format!("{e}"));
        }

        logging::log(
            "tray.update",
            &format!(
                "OK; update_seq={}; toggle=\"{}\"; save_enabled={}; star_save_enabled={}; recent={}; tooltip=\"{}\"",
                self.update_seq,
                view.show_label,
                view.can_save,
                view.can_star_save,
                view.recent.len(),
                tooltip
            ),
        );
        self.last_view = Some(view.clone());
        Ok(())
    }

    /// The last `TrayView` successfully applied by [`Self::update`].
    pub fn last_view(&self) -> Option<&TrayView> {
        self.last_view.as_ref()
    }

    /// Controller generation (also embedded in recent menu ids / logs).
    pub fn generation(&self) -> u64 {
        self.generation
    }
}

impl Drop for TrayController {
    fn drop(&mut self) {
        // Detach the router first so late/in-flight events become no-ops.
        {
            let mut router = lock_router();
            if router.generation == self.generation {
                router.generation = 0;
                router.tx = None;
                router.shared = None;
                router.icon_id.clear();
            }
        }
        {
            let mut shared = lock_shared(&self.shared);
            shared.recent_targets.clear();
            shared.recent_order.clear();
        }
        logging::log(
            "tray.drop",
            &format!(
                "generation={}; removing notification icon + menu",
                self.generation
            ),
        );
        // `self.tray`'s Drop (tray-icon) calls Shell_NotifyIcon(NIM_DELETE) and
        // destroys the hidden tray window; it runs right after this body.
    }
}

impl std::fmt::Debug for TrayController {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TrayController")
            .field("generation", &self.generation)
            .field("update_seq", &self.update_seq)
            .field("tooltip", &self.base_tooltip)
            .field("has_view", &self.last_view.is_some())
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::desktop::{desktop_channel, drain_events};
    use gracevault_core::desktop::{TrayActiveProfile, TrayRecentItem};
    use std::sync::OnceLock;
    use tray_icon::TrayIconId;
    use tray_icon::dpi::PhysicalPosition;

    static SERIAL: OnceLock<Mutex<()>> = OnceLock::new();

    fn serial() -> MutexGuard<'static, ()> {
        SERIAL
            .get_or_init(|| Mutex::new(()))
            .lock()
            .unwrap_or_else(|e| e.into_inner())
    }

    fn recent(id: i64, profile: &str, label: &str) -> TrayRecentItem {
        TrayRecentItem {
            snapshot_id: id,
            profile_key: ("76561198000004970".to_string(), profile.to_string()),
            label: label.to_string(),
            enabled: true,
        }
    }

    /// View with an active profile + 3 recent snapshots, visible window.
    fn rich_view() -> TrayView {
        let active = TrayActiveProfile::new(
            ("76561198000004970".to_string(), "ER0000.sl2".to_string()),
            "褪色者",
            true,
        );
        TrayView {
            active_profile: Some(active),
            recent: vec![
                recent(31, "ER0000.sl2", "★ 14:05 · 女武神前"),
                recent(30, "ER0000.sl2", "13:40 · 火山官邸"),
                recent(29, "ER0000.sl2", "★ 12:10 · 一周目通关"),
            ],
            can_save: true,
            can_star_save: true,
            can_recent: true,
            show_label: "隐藏主窗口".to_string(),
            save_label: "保存当前存档（F8）".to_string(),
            star_save_label: "收藏保存（Shift+F8）".to_string(),
        }
    }

    /// View with no active profile, no snapshots, main window hidden.
    fn empty_view() -> TrayView {
        TrayView {
            active_profile: None,
            recent: Vec::new(),
            can_save: false,
            can_star_save: false,
            can_recent: false,
            show_label: "显示主窗口".to_string(),
            save_label: "保存当前存档".to_string(),
            star_save_label: "收藏保存".to_string(),
        }
    }

    fn labels(plan: &MenuPlan) -> Vec<String> {
        plan.entries
            .iter()
            .map(|e| match e {
                PlannedEntry::Separator => "---".to_string(),
                PlannedEntry::Item { label, .. } => label.clone(),
            })
            .collect()
    }

    #[test]
    fn icon_is_32x32_rgba_with_transparent_corners_and_opaque_tile() {
        let rgba = tray_icon_rgba();
        let n = TRAY_ICON_SIZE as usize;
        assert_eq!(rgba.len(), n * n * 4);
        let px = |x: usize, y: usize| -> [u8; 4] {
            let i = (y * n + x) * 4;
            [rgba[i], rgba[i + 1], rgba[i + 2], rgba[i + 3]]
        };
        // Transparent rounded corners.
        assert_eq!(px(0, 0)[3], 0);
        assert_eq!(px(n - 1, 0)[3], 0);
        assert_eq!(px(0, n - 1)[3], 0);
        assert_eq!(px(n - 1, n - 1)[3], 0);
        // Opaque orange tile near the edge.
        let tile = px(4, 10);
        assert_eq!(tile[3], 255);
        assert!(
            tile[0] > tile[1] && tile[1] > tile[2],
            "expected orange tile: {tile:?}"
        );
        // Dark glyph pixel in the middle area: glyph origin (8,5), 3× scale;
        // row 0 is "01111", so column 1 covers x=11..13 and y=5..7.
        let ink = px(12, 7);
        assert_eq!(ink, [30, 32, 40, 255]);
        // Mostly opaque: tile + glyph cover well over half the icon.
        let opaque = rgba.chunks_exact(4).filter(|p| p[3] == 255).count();
        assert!(opaque > n * n / 2, "opaque={opaque}/{}", n * n);
        assert!(opaque < n * n, "corners must stay transparent");
        // Deterministic.
        assert_eq!(tray_icon_rgba(), rgba);
    }

    #[test]
    fn plan_menu_rich_view_has_canonical_layout_labels_and_targets() {
        let view = rich_view();
        let plan = plan_menu(&view, 7, 1);
        assert_eq!(
            labels(&plan),
            vec![
                "隐藏主窗口",
                "---",
                "保存当前存档（F8）",
                "收藏保存（Shift+F8）",
                "---",
                "最近快照",
                "★ 14:05 · 女武神前",
                "13:40 · 火山官邸",
                "★ 12:10 · 一周目通关",
                "---",
                "退出",
            ]
        );
        // Toggle/quit enabled; save/star-save follow the view; header disabled.
        assert_eq!(plan.item(ID_TOGGLE), Some(("隐藏主窗口", true)));
        assert_eq!(plan.item(ID_SAVE), Some(("保存当前存档（F8）", true)));
        assert_eq!(
            plan.item(ID_STAR_SAVE),
            Some(("收藏保存（Shift+F8）", true))
        );
        assert_eq!(plan.item(ID_RECENT_HEADER), Some(("最近快照", false)));
        assert_eq!(plan.item(ID_QUIT), Some(("退出", true)));
        assert_eq!(plan.item(ID_RECENT_EMPTY), None);

        // Recent ids are fresh per generation, distinct, and bound to the exact
        // profile key + snapshot id + index (never only the index).
        assert_eq!(plan.recent_entries.len(), 3);
        let ids: Vec<&str> = plan
            .recent_entries
            .iter()
            .map(|(id, _)| id.as_str())
            .collect();
        assert_eq!(ids.len(), 3);
        let mut unique = ids.clone();
        unique.sort_unstable();
        unique.dedup();
        assert_eq!(unique.len(), 3, "ids must be distinct: {ids:?}");
        for (index, (id, target)) in plan.recent_entries.iter().enumerate() {
            assert!(id.starts_with(RECENT_ID_PREFIX), "{id}");
            assert!(id.contains(&format!(".{index}.")), "index in id: {id}");
            let item = &view.recent[index];
            assert_eq!(target.profile_key, item.profile_key);
            assert_eq!(target.snapshot_id, item.snapshot_id);
            assert_eq!(target.index, index);
            assert_eq!(plan.item(id), Some((item.label.as_str(), true)));
        }
        // A second generation of the same view gets different ids.
        let again = plan_menu(&view, 7, 2);
        for (a, b) in plan.recent_entries.iter().zip(again.recent_entries.iter()) {
            assert_ne!(a.0, b.0, "recent ids must be unique per rebuild");
        }
    }

    #[test]
    fn plan_menu_empty_view_disables_save_and_recent_with_placeholder() {
        let view = empty_view();
        let plan = plan_menu(&view, 1, 1);
        assert_eq!(
            labels(&plan),
            vec![
                "显示主窗口",
                "---",
                "保存当前存档",
                "收藏保存",
                "---",
                "最近快照",
                "（暂无快照）",
                "---",
                "退出",
            ]
        );
        assert_eq!(plan.item(ID_TOGGLE), Some(("显示主窗口", true)));
        assert_eq!(plan.item(ID_SAVE), Some(("保存当前存档", false)));
        assert_eq!(plan.item(ID_STAR_SAVE), Some(("收藏保存", false)));
        assert_eq!(plan.item(ID_RECENT_HEADER), Some(("最近快照", false)));
        assert_eq!(
            plan.item(ID_RECENT_EMPTY),
            Some((TRAY_RECENT_EMPTY_LABEL, false))
        );
        assert_eq!(plan.item(ID_QUIT), Some(("退出", true)));
        assert!(plan.recent_entries.is_empty());
    }

    #[test]
    fn plan_menu_profile_without_snapshots_still_allows_first_save() {
        // Core: on-disk profile with zero snapshots → can_save true, recent empty.
        let view = TrayView {
            active_profile: Some(TrayActiveProfile::new(
                ("76561198000004970".into(), "ER0000.sl2".into()),
                "褪色者",
                true,
            )),
            recent: Vec::new(),
            can_save: true,
            can_star_save: true,
            can_recent: false,
            show_label: "显示主窗口".into(),
            save_label: "保存当前存档（F8）".into(),
            star_save_label: "收藏保存（Shift+F8）".into(),
        };
        let plan = plan_menu(&view, 1, 1);
        assert_eq!(plan.item(ID_SAVE), Some(("保存当前存档（F8）", true)));
        assert_eq!(
            plan.item(ID_STAR_SAVE),
            Some(("收藏保存（Shift+F8）", true))
        );
        assert_eq!(
            plan.item(ID_RECENT_EMPTY),
            Some((TRAY_RECENT_EMPTY_LABEL, false))
        );
        assert!(plan.recent_entries.is_empty());
    }

    #[test]
    fn plan_menu_limits_recent_to_three_and_respects_item_enabled() {
        let mut view = rich_view();
        let mut extra = view.recent.clone();
        extra.push(recent(28, "ER0000.sl2", "11:00 · 不应出现"));
        view.recent = extra;
        view.recent[1].enabled = false;
        let plan = plan_menu(&view, 1, 1);
        assert_eq!(plan.recent_entries.len(), TRAY_RECENT_LIMIT);
        assert!(!labels(&plan).contains(&"11:00 · 不应出现".to_string()));
        let second_id = &plan.recent_entries[1].0;
        assert_eq!(plan.item(second_id), Some(("13:40 · 火山官邸", false)));
    }

    #[test]
    fn event_routing_fixed_ids_and_unknown_or_disabled_ids() {
        let shared = TrayShared::default();
        assert_eq!(
            event_for_menu_id(&shared, ID_TOGGLE),
            Some(DesktopEvent::TrayToggle)
        );
        assert_eq!(
            event_for_menu_id(&shared, ID_SAVE),
            Some(DesktopEvent::TraySave)
        );
        assert_eq!(
            event_for_menu_id(&shared, ID_STAR_SAVE),
            Some(DesktopEvent::TrayStarSave)
        );
        assert_eq!(
            event_for_menu_id(&shared, ID_QUIT),
            Some(DesktopEvent::TrayQuit)
        );
        assert_eq!(event_for_menu_id(&shared, ID_RECENT_HEADER), None);
        assert_eq!(event_for_menu_id(&shared, ID_RECENT_EMPTY), None);
        assert_eq!(event_for_menu_id(&shared, "gv.unknown"), None);
        assert_eq!(
            event_for_menu_id(&shared, "recent:0"),
            None,
            "index-only ids are never routed"
        );
        assert_eq!(event_for_menu_id(&shared, ""), None);
    }

    #[test]
    fn commits_keep_old_recent_targets_resolvable_and_prune_oldest() {
        let view_a = rich_view();
        let mut view_b = rich_view();
        view_b.recent = vec![recent(99, "ER0000.sl2", "★ 15:00 · 新快照")];
        view_b.recent[0].profile_key = ("76561198000009999".to_string(), "ER0001.sl2".to_string());
        let mut shared = TrayShared::default();

        let plan_a = plan_menu(&view_a, 1, 1);
        commit_plan(&mut shared, &plan_a);
        let ids_a: Vec<String> = plan_a
            .recent_entries
            .iter()
            .map(|(id, _)| id.clone())
            .collect();
        // Before any update: all targets resolve to A's snapshot/profile.
        let ev = event_for_menu_id(&shared, &ids_a[2]).unwrap();
        assert_eq!(
            ev,
            DesktopEvent::TrayRecent {
                profile_key: ("76561198000004970".into(), "ER0000.sl2".into()),
                snapshot_id: 29,
                index: 2,
            }
        );

        let plan_b = plan_menu(&view_b, 1, 2);
        commit_plan(&mut shared, &plan_b);
        let id_b = &plan_b.recent_entries[0].0;
        assert!(
            !ids_a.contains(id_b),
            "new id must not collide with old ids"
        );
        // New click → new target.
        assert_eq!(
            event_for_menu_id(&shared, id_b),
            Some(DesktopEvent::TrayRecent {
                profile_key: ("76561198000009999".into(), "ER0001.sl2".into()),
                snapshot_id: 99,
                index: 0,
            })
        );
        // A click from the previous menu (in-flight when `update` ran) still
        // resolves to the snapshot the user actually saw, not to B's index 2.
        assert_eq!(
            event_for_menu_id(&shared, &ids_a[2]),
            Some(DesktopEvent::TrayRecent {
                profile_key: ("76561198000004970".into(), "ER0000.sl2".into()),
                snapshot_id: 29,
                index: 2,
            })
        );

        // Many rebuilds: only the last RECENT_HISTORY_LIMIT ids survive.
        let mut seq = 2u64;
        let mut last_plan = plan_b.clone();
        for _ in 0..12 {
            seq += 1;
            last_plan = plan_menu(&view_a, 1, seq);
            commit_plan(&mut shared, &last_plan);
        }
        assert!(
            shared.recent_targets.len() <= RECENT_HISTORY_LIMIT,
            "len={} limit={RECENT_HISTORY_LIMIT}",
            shared.recent_targets.len()
        );
        assert_eq!(shared.recent_order.len(), shared.recent_targets.len());
        // The oldest ids were pruned; the newest resolve.
        assert_eq!(event_for_menu_id(&shared, &ids_a[0]), None);
        assert_eq!(event_for_menu_id(&shared, &ids_a[1]), None);
        let newest_id = &last_plan.recent_entries[0].0;
        assert!(event_for_menu_id(&shared, newest_id).is_some());
        // Pruning never removes ids from the most recent plan.
        for (id, _) in &last_plan.recent_entries {
            assert!(
                shared.recent_targets.contains_key(id),
                "latest id {id} must resolve"
            );
        }
    }

    #[test]
    fn mnemonic_escaping_doubles_ampersands() {
        assert_eq!(escape_mnemonic("保存当前存档（F8）"), "保存当前存档（F8）");
        assert_eq!(escape_mnemonic("A & B"), "A && B");
        assert_eq!(escape_mnemonic("R&D && more"), "R&&D &&&& more");
        // The pure plan keeps raw labels (tests/assertions compare directly);
        // only the native MenuItem text escapes.
        let mut view = rich_view();
        view.recent[0].label = "★ 9:00 · R&D".to_string();
        let plan = plan_menu(&view, 1, 1);
        assert!(labels(&plan).contains(&"★ 9:00 · R&D".to_string()));
    }

    /// Real tray-icon build + `set_menu` + event-router smoke test, using the
    /// dedicated test autosave name. Never opens a menu and never sends real
    /// mouse input; the router handlers are invoked directly. Skips gracefully
    /// when the environment refuses tray creation.
    #[test]
    fn real_tray_build_update_and_router_smoke() {
        let _serial = serial();
        let (tx, rx) = desktop_channel();
        let mut ctrl = match TrayController::new_with_autosave(
            tx.clone(),
            TRAY_TOOLTIP,
            TRAY_TEST_AUTOSAVE_NAME,
        ) {
            Ok(c) => c,
            Err(e) => {
                eprintln!("[tray test] SKIP: tray-icon build failed in this environment: {e}");
                return;
            }
        };
        eprintln!("[tray test] built real tray icon (autosave_name={TRAY_TEST_AUTOSAVE_NAME})");
        let view = rich_view();
        ctrl.update(&view).expect("first menu update must succeed");
        assert_eq!(ctrl.last_view(), Some(&view));
        let ctrl_gen = ctrl.generation();
        let first_plan = plan_menu(&view, ctrl_gen, 1);
        let first_ids: Vec<String> = first_plan
            .recent_entries
            .iter()
            .map(|(id, _)| id.clone())
            .collect();

        let empty = empty_view();
        ctrl.update(&empty)
            .expect("second menu update (empty view) must succeed");
        assert_eq!(ctrl.last_view(), Some(&empty));

        // Router: fixed ids → events.
        for (id, expected) in [
            (ID_TOGGLE, DesktopEvent::TrayToggle),
            (ID_SAVE, DesktopEvent::TraySave),
            (ID_STAR_SAVE, DesktopEvent::TrayStarSave),
            (ID_QUIT, DesktopEvent::TrayQuit),
        ] {
            handle_menu_event(id);
            assert_eq!(drain_events(&rx), vec![expected], "menu id {id}");
        }
        // Disabled/unknown ids emit nothing.
        handle_menu_event(ID_RECENT_HEADER);
        handle_menu_event(ID_RECENT_EMPTY);
        handle_menu_event("gv.unknown");
        assert!(drain_events(&rx).is_empty());

        // Router: an id from the PREVIOUS menu generation still resolves to the
        // snapshot/profile that menu showed (race safety across set_menu).
        handle_menu_event(&first_ids[1]);
        let events = drain_events(&rx);
        assert_eq!(
            events,
            vec![DesktopEvent::TrayRecent {
                profile_key: ("76561198000004970".into(), "ER0000.sl2".into()),
                snapshot_id: 30,
                index: 1,
            }],
            "stale-but-recent menu id must carry its own profile_key+snapshot_id"
        );

        // Router: tray icon left-button UP → TrayLeftClick; other buttons /
        // states / foreign icon ids are ignored.
        let icon_click = |button, button_state, icon_id: &str| TrayIconEvent::Click {
            id: TrayIconId::new(icon_id),
            position: PhysicalPosition::default(),
            rect: Default::default(),
            button,
            button_state,
        };
        handle_tray_icon_event(&icon_click(
            MouseButton::Left,
            MouseButtonState::Up,
            TRAY_ICON_ID,
        ));
        assert_eq!(drain_events(&rx), vec![DesktopEvent::TrayLeftClick]);
        for ignored in [
            icon_click(MouseButton::Left, MouseButtonState::Down, TRAY_ICON_ID),
            icon_click(MouseButton::Right, MouseButtonState::Up, TRAY_ICON_ID),
            icon_click(MouseButton::Middle, MouseButtonState::Up, TRAY_ICON_ID),
            icon_click(MouseButton::Left, MouseButtonState::Up, "someone.else"),
        ] {
            handle_tray_icon_event(&ignored);
        }
        assert!(
            drain_events(&rx).is_empty(),
            "non left-up / foreign icon events ignored"
        );

        // Drop detaches the router: late clicks are no-ops.
        drop(ctrl);
        handle_menu_event(ID_QUIT);
        handle_menu_event(&first_ids[0]);
        handle_tray_icon_event(&icon_click(
            MouseButton::Left,
            MouseButtonState::Up,
            TRAY_ICON_ID,
        ));
        assert!(drain_events(&rx).is_empty(), "no events after tray Drop");
        eprintln!("[tray test] PASS: real build + update + router (no menu opened)");
    }
}
