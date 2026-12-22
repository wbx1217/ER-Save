//! Batch 4 core tests (contract §A): pure desktop-integration policy + the two
//! additive single-field settings methods.
//!
//! Covered here:
//! - hotkey parsing / canonical `Display` / reserved keys / duplicate
//!   detection / field-labelled validation / D5 defaults;
//! - the F9 double-press state machine (fake clock: 3 000 ms boundary, timeout,
//!   same target, reset, `NoTarget`, third press, clock going backwards);
//! - close behavior (`ask` / `tray` / `exit`, system shutdown / tray quit
//!   bypass, ask-dialog choices, remember, cancel, default focus, texts);
//! - the tray view model (newest 3, ordering + id tiebreak, ★/time/note label,
//!   deleted / `pre_restore` exclusion, active-profile filter, empty states,
//!   disabled save for vault-only profiles, labels, canonical item ids);
//! - auto-start value name / quoted command (spaces + Chinese), single-instance
//!   names, SteamID redaction;
//! - `AppService::set_close_behavior_only` / `set_auto_start_only`: only the
//!   one field changes, no prune / no prune confirmation, existing
//!   `apply_settings` semantics untouched.
//!
//! Everything is pure or sandboxed: no sleeps, no real clock, no real
//! `%APPDATA%` / registry / game, no real windows. Service tests use their own
//! directory under `<crate>/target/test-tmp/desktop-b4-<tag>-<pid>-<n>` with a
//! `FakeClock` and remove it on drop.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use gracevault_core::clock::FakeClock;
use gracevault_core::desktop::*;
use gracevault_core::service::*;
use gracevault_core::storage::{AppSettings, SaveMetadata, SnapshotRecord, Vault};

const SID: &str = "76561198330954970";
const SID2: &str = "76561198000000001";
const FILE: &str = "ER0000.sl2";
const FILE2: &str = "ER0001.sl2";
const T0_SECS: i64 = 2_000_000_000;

static TEST_COUNTER: AtomicU64 = AtomicU64::new(0);

fn pkey(filename: &str) -> (String, String) {
    (SID.to_string(), filename.to_string())
}

fn pkey2(filename: &str) -> (String, String) {
    (SID2.to_string(), filename.to_string())
}

// ===========================================================================
// 1. Hotkey bindings
// ===========================================================================

#[test]
fn hotkey_parse_defaults_and_display_canonical() {
    let defaults = default_bindings();
    assert_eq!(defaults.len(), 4);
    let displays: Vec<String> = defaults.iter().map(|b| b.to_string()).collect();
    assert_eq!(displays, vec!["F8", "Shift+F8", "F9", "Alt+E"]);

    // D5 defaults parse back to the same normalized bindings.
    for (text, expected) in [
        ("F8", &defaults[0]),
        ("Shift+F8", &defaults[1]),
        ("F9", &defaults[2]),
        ("Alt+E", &defaults[3]),
    ] {
        let parsed = HotkeyBinding::parse(text).expect("default hotkey parses");
        assert_eq!(&parsed, expected, "parsing {text}");
        assert_eq!(parsed.to_string(), text);
    }

    // Field order is Ctrl, Alt, Shift, Win, Key and the key is normalized.
    let all = HotkeyBinding::parse("ctrl+alt+shift+win+f12").unwrap();
    assert!(all.ctrl && all.alt && all.shift && all.win);
    assert_eq!(all.key, "F12");
    assert_eq!(all.to_string(), "Ctrl+Alt+Shift+Win+F12");
    assert_eq!(all.modifier_count(), 4);
    assert_eq!(HotkeyBinding::parse("F8").unwrap().modifier_count(), 0);

    // Defaults are valid, non-reserved and pairwise distinct.
    assert!(validate_hotkeys("F8", "Shift+F8", "F9", "Alt+E").is_empty());
    assert!(defaults.iter().all(|b| !b.is_reserved()));
    for i in 0..4 {
        for j in (i + 1)..4 {
            assert_ne!(defaults[i], defaults[j]);
        }
    }
}

#[test]
fn hotkey_parse_ignores_case_and_whitespace() {
    let a = HotkeyBinding::parse(" ctrl + shift + f8 ").unwrap();
    let b = HotkeyBinding::parse("CTRL+SHIFT+F8").unwrap();
    assert_eq!(a, b);
    assert_eq!(a.to_string(), "Ctrl+Shift+F8");
    assert!(a.ctrl && a.shift && !a.alt && !a.win);
    assert_eq!(a.key, "F8");

    // Modifier aliases and a different input order normalize to the same
    // canonical order (Ctrl+Alt+Shift+Win+Key).
    let c = HotkeyBinding::parse("control + alt + windows + a").unwrap();
    assert_eq!(c.to_string(), "Ctrl+Alt+Win+A");
    assert_eq!(c.key, "A");
    let d = HotkeyBinding::parse("win + alt + control + shift + f12").unwrap();
    assert_eq!(d.to_string(), "Ctrl+Alt+Shift+Win+F12");
    assert_eq!(
        HotkeyBinding::parse("Shift+Ctrl+F8").unwrap(),
        HotkeyBinding::parse("ctrl+shift+f8").unwrap()
    );
    assert_eq!(
        HotkeyBinding::parse("Alt+E").unwrap(),
        HotkeyBinding::parse("  ALT + e  ").unwrap()
    );

    // Whitespace *inside* a token is not ignored and is rejected.
    let err = HotkeyBinding::parse("Ctrl+ F 8").unwrap_err();
    assert!(err.contains("不支持的按键"), "{err}");
}

#[test]
fn hotkey_parse_named_keys_and_aliases() {
    let cases = [
        ("escape", "Escape"),
        ("Esc", "Escape"),
        ("TAB", "Tab"),
        ("enter", "Enter"),
        ("Return", "Enter"),
        ("SPACE", "Space"),
        ("spacebar", "Space"),
        ("Backspace", "Backspace"),
        ("Delete", "Delete"),
        ("del", "Delete"),
        ("Insert", "Insert"),
        ("ins", "Insert"),
        ("Home", "Home"),
        ("End", "End"),
        ("pageup", "PageUp"),
        ("pgup", "PageUp"),
        ("PageDown", "PageDown"),
        ("pgdn", "PageDown"),
        ("arrowup", "ArrowUp"),
        ("up", "ArrowUp"),
        ("down", "ArrowDown"),
        ("left", "ArrowLeft"),
        ("right", "ArrowRight"),
    ];
    for (input, expected) in cases {
        let binding = HotkeyBinding::parse(input).unwrap_or_else(|e| panic!("{input}: {e}"));
        assert_eq!(binding.key, expected, "input {input}");
        assert_eq!(binding.to_string(), expected, "input {input}");
        assert_eq!(binding.modifier_count(), 0, "input {input}");
    }

    let ctrl_esc = HotkeyBinding::parse("ctrl + Esc").unwrap();
    assert_eq!(ctrl_esc.key, "Escape");
    assert!(ctrl_esc.ctrl);
    assert_eq!(ctrl_esc.to_string(), "Ctrl+Escape");

    let ctrl_up = HotkeyBinding::parse("Ctrl+Up").unwrap();
    let ctrl_arrow_up = HotkeyBinding::parse("control+arrowup").unwrap();
    assert_eq!(ctrl_up, ctrl_arrow_up);
    assert_eq!(ctrl_up.to_string(), "Ctrl+ArrowUp");
}

#[test]
fn hotkey_parse_letters_digits_and_function_keys() {
    for c in 'A'..='Z' {
        let lower = c.to_ascii_lowercase().to_string();
        let binding = HotkeyBinding::parse(&lower).unwrap_or_else(|e| panic!("{lower}: {e}"));
        assert_eq!(binding.key, c.to_string());
        assert_eq!(binding.to_string(), c.to_string());
    }
    for d in '0'..='9' {
        let binding = HotkeyBinding::parse(&d.to_string()).unwrap();
        assert_eq!(binding.key, d.to_string());
        assert_eq!(binding.to_string(), d.to_string());
    }
    for n in 1..=12u32 {
        let lower = format!("f{n}");
        let binding = HotkeyBinding::parse(&lower).unwrap_or_else(|e| panic!("{lower}: {e}"));
        assert_eq!(binding.key, format!("F{n}"));
        assert_eq!(binding.to_string(), format!("F{n}"));
    }
    // The single letter F is a key in its own right (not a function key).
    let f = HotkeyBinding::parse("F").unwrap();
    assert_eq!(f.key, "F");
    assert_eq!(f.to_string(), "f".to_ascii_uppercase());
    // Lowercase input and uppercase input are the same binding.
    assert_eq!(
        HotkeyBinding::parse("f9").unwrap(),
        HotkeyBinding::parse("F9").unwrap()
    );
    assert_eq!(
        HotkeyBinding::parse("alt+e").unwrap(),
        HotkeyBinding::parse("ALT+E").unwrap()
    );
}

#[test]
fn hotkey_parse_rejects_empty_and_malformed() {
    for empty in ["", "   ", "\t\n"] {
        let err = HotkeyBinding::parse(empty).unwrap_err();
        assert!(err.contains("不能为空"), "input {empty:?}: {err}");
    }

    let cases: [(&str, &[&str]); 8] = [
        ("Ctrl+", &["格式无效", "多余的"]),
        ("+F8", &["格式无效", "多余的"]),
        ("Ctrl++F8", &["格式无效", "多余的"]),
        ("+", &["格式无效", "多余的"]),
        ("Ctrl+A+B", &["多个按键"]),
        ("A+B", &["多个按键"]),
        ("Ctrl+Ctrl+F8", &["修饰键重复", "Ctrl"]),
        ("Shift+shift+F8", &["修饰键重复", "Shift"]),
    ];
    for (input, needles) in cases {
        let err = HotkeyBinding::parse(input).unwrap_err();
        for needle in needles {
            assert!(
                err.contains(needle),
                "input {input:?}, err {err:?} missing {needle:?}"
            );
        }
    }
    let err = HotkeyBinding::parse("Win+windows+F8").unwrap_err();
    assert!(err.contains("修饰键重复") && err.contains("Win"), "{err}");
}

#[test]
fn hotkey_parse_rejects_pure_modifiers_and_unknown_keys() {
    for pure in [
        "Ctrl",
        "Alt",
        "Shift",
        "Win",
        "Ctrl+Alt",
        "Ctrl+Alt+Shift+Win",
        "control + windows",
    ] {
        let err = HotkeyBinding::parse(pure).unwrap_err();
        assert!(err.contains("缺少主键"), "input {pure:?}: {err}");
        assert!(err.contains("纯修饰键"), "input {pure:?}: {err}");
    }

    for (input, needle) in [
        ("F13", "F1–F12"),
        ("F0", "F1–F12"),
        ("F08", "F1–F12"),
        ("F99", "F1–F12"),
        ("F1x", "不支持的按键"),
        ("Please", "不支持的按键"),
        ("Ctrl+!", "不支持的按键"),
        ("Ctrl+Ab", "不支持的按键"),
        ("Ctrl+F8x", "不支持的按键"),
        ("请按快捷键", "不支持的按键"),
    ] {
        let err = HotkeyBinding::parse(input).unwrap_err();
        assert!(
            err.contains(needle),
            "input {input:?}, err {err:?} missing {needle:?}"
        );
    }
}

#[test]
fn hotkey_is_reserved_matrix() {
    // Reserved (both the method and the free function agree).
    let reserved = [
        "Escape",
        "Tab",
        "Enter",
        "Space",
        "Backspace",
        "Delete",
        "Ctrl+Escape",
        "Ctrl+Esc",
        "Shift+Tab",
        "Alt+Tab",
        "Ctrl+Alt+Delete",
        "Ctrl+Shift+Delete",
        "Alt+F4",
        "Ctrl+Alt+F4",
        "Alt+Shift+F4",
        "Win+L",
        "Win+Shift+L",
    ];
    for text in reserved {
        let binding = HotkeyBinding::parse(text).unwrap_or_else(|e| panic!("{text}: {e}"));
        assert!(binding.is_reserved(), "{text} should be reserved");
        assert!(is_reserved(&binding), "{text} should be reserved (free fn)");
        assert!(
            validate_hotkeys(text, "Shift+F8", "F9", "Alt+E")
                .iter()
                .any(|e| e.contains("保留")),
            "{text} should be rejected as reserved"
        );
    }

    // Not reserved: GraceVault's defaults and other ordinary combinations.
    let allowed = [
        "F8",
        "Shift+F8",
        "F9",
        "Alt+E",
        "F5",
        "Shift+F5",
        "Ctrl+Shift+F8",
        "Ctrl+F4",
        "Ctrl+Alt+S",
        "Win+E",
        "Alt+L",
        "Ctrl+Up",
        "Ctrl+0",
    ];
    for text in allowed {
        let binding = HotkeyBinding::parse(text).unwrap_or_else(|e| panic!("{text}: {e}"));
        assert!(!binding.is_reserved(), "{text} should NOT be reserved");
        assert!(!is_reserved(&binding));
    }
}

#[test]
fn validate_hotkeys_accepts_defaults_and_valid_custom_bindings() {
    assert!(validate_hotkeys("F8", "Shift+F8", "F9", "Alt+E").is_empty());
    assert!(validate_hotkeys("Ctrl+Shift+F8", "Alt+Shift+S", "Ctrl+F9", "Win+E").is_empty());
    // Whitespace/case/alias differences do not create false duplicates or errors.
    assert!(validate_hotkeys(" ctrl + f6 ", "shift+f6", "F7", "ALT+W").is_empty());
    assert!(validate_hotkeys("Ctrl+Up", "Ctrl+Down", "Ctrl+Left", "Ctrl+Right").is_empty());
    assert!(is_valid_hotkey_text("Ctrl+Shift+F8"));
    assert!(!is_valid_hotkey_text("Escape"));
    assert!(!is_valid_hotkey_text("请按"));
    assert!(!is_valid_hotkey_text(""));
}

#[test]
fn validate_hotkeys_reports_empty_fields() {
    let errors = validate_hotkeys("", "  ", "\t", "   ");
    assert_eq!(errors.len(), 4, "{errors:?}");
    for (i, error) in errors.iter().enumerate() {
        assert_eq!(
            *error,
            format!("快捷键「{}」不能为空", HOTKEY_FIELD_LABELS[i]),
            "slot {i}"
        );
    }
    let errors = validate_hotkeys("F8", "", "F9", "Alt+E");
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert_eq!(errors[0], "快捷键「保存并收藏」不能为空");
    assert_eq!(
        HOTKEY_FIELD_LABELS,
        ["保存当前存档", "保存并收藏", "还原", "显示/隐藏窗口"]
    );
}

#[test]
fn validate_hotkeys_reports_parse_errors_with_field_labels() {
    let cases = [
        ("请按快捷键", "Shift+F8", "F9", "Alt+E", "保存当前存档"),
        ("F8", "F8,,", "F9", "Alt+E", "保存并收藏"),
        ("F8", "Shift+F8", "F13", "Alt+E", "还原"),
        ("F8", "Shift+F8", "F9", "Ctrl+", "显示/隐藏窗口"),
        ("F8", "Shift+F8", "F9", "Ctrl+Ctrl+E", "显示/隐藏窗口"),
    ];
    for (save, star, restore, toggle, label) in cases {
        let errors = validate_hotkeys(save, star, restore, toggle);
        assert_eq!(errors.len(), 1, "{errors:?}");
        assert!(
            errors[0].contains(&format!("快捷键「{label}」无效：")),
            "label {label} missing: {}",
            errors[0]
        );
    }

    // Every invalid slot is reported (each error names its own field).
    let errors = validate_hotkeys("Ctrl+", "F8,,", "F13", "Abc");
    assert_eq!(errors.len(), 4, "{errors:?}");
    for (i, error) in errors.iter().enumerate() {
        assert!(
            error.contains(&format!("快捷键「{}」无效", HOTKEY_FIELD_LABELS[i])),
            "{error}"
        );
    }
}

#[test]
fn validate_hotkeys_rejects_reserved_keys() {
    let errors = validate_hotkeys("Escape", "Alt+F4", "Ctrl+Alt+Delete", "Win+L");
    assert_eq!(errors.len(), 4, "{errors:?}");
    let canonical = ["Escape", "Alt+F4", "Ctrl+Alt+Delete", "Win+L"];
    for (i, error) in errors.iter().enumerate() {
        assert!(error.contains("保留"), "{error}");
        assert!(error.contains(HOTKEY_FIELD_LABELS[i]), "{error}");
        assert!(error.contains(canonical[i]), "{error}");
    }

    let errors = validate_hotkeys("Ctrl+Esc", "Alt+Tab", "Tab", "Space");
    assert_eq!(errors.len(), 4, "{errors:?}");
    assert!(errors.iter().all(|e| e.contains("保留")), "{errors:?}");

    for key in ["Escape", "Tab", "Enter", "Space", "Backspace", "Delete"] {
        let errors = validate_hotkeys(key, "Shift+F8", "F9", "Alt+E");
        assert_eq!(errors.len(), 1, "{key}: {errors:?}");
        assert!(
            errors[0].contains("保留") && errors[0].contains("保存当前存档"),
            "{errors:?}"
        );
    }

    // Reserved keys are canonicalized before being echoed in the error.
    let errors = validate_hotkeys("ctrl + alt + delete", "Shift+F8", "F9", "Alt+E");
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert!(errors[0].contains("Ctrl+Alt+Delete"), "{errors:?}");
    assert!(errors[0].contains("保留"), "{errors:?}");
}

#[test]
fn validate_hotkeys_rejects_duplicates_after_normalization() {
    // Case + surrounding whitespace.
    let errors = validate_hotkeys("f8", "Shift+F8", " F8 ", "Alt+E");
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert!(errors[0].contains("重复"), "{errors:?}");
    assert!(
        errors[0].contains("保存当前存档") && errors[0].contains("还原"),
        "{errors:?}"
    );
    assert!(errors[0].contains("F8"), "{errors:?}");

    // Modifier order and case.
    let errors = validate_hotkeys("Shift+F8", "f8 + shift", "F9", "Alt+E");
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert!(
        errors[0].contains("重复") && errors[0].contains("Shift+F8"),
        "{errors:?}"
    );
    assert!(
        errors[0].contains("保存当前存档") && errors[0].contains("保存并收藏"),
        "{errors:?}"
    );

    let errors = validate_hotkeys("Ctrl+Shift+F8", "Shift+F8", "F9", "ctrl + shift + f8");
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert!(
        errors[0].contains("重复") && errors[0].contains("Ctrl+Shift+F8"),
        "{errors:?}"
    );
    assert!(
        errors[0].contains("保存当前存档") && errors[0].contains("显示/隐藏窗口"),
        "{errors:?}"
    );

    // Key aliases normalize to the same key.
    let errors = validate_hotkeys("Ctrl+Up", "Ctrl+ArrowUp", "F9", "Alt+E");
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert!(
        errors[0].contains("重复") && errors[0].contains("Ctrl+ArrowUp"),
        "{errors:?}"
    );

    // Three identical bindings produce one error per offending pair.
    let errors = validate_hotkeys("F8", "F8", "F8", "Alt+E");
    assert_eq!(errors.len(), 3, "{errors:?}");
    assert!(
        errors
            .iter()
            .all(|e| e.contains("重复") && e.contains("F8")),
        "{errors:?}"
    );
}

#[test]
fn validate_hotkeys_reports_every_error_together() {
    // save invalid, star reserved, restore/toggle duplicate.
    let errors = validate_hotkeys("请按", "Escape", "f8", "F8");
    assert_eq!(errors.len(), 3, "{errors:?}");
    assert!(
        errors[0].contains("保存当前存档") && errors[0].contains("无效"),
        "{errors:?}"
    );
    assert!(
        errors[1].contains("保存并收藏") && errors[1].contains("保留"),
        "{errors:?}"
    );
    assert!(
        errors[2].contains("重复")
            && errors[2].contains("还原")
            && errors[2].contains("显示/隐藏窗口")
            && errors[2].contains("F8"),
        "{errors:?}"
    );

    // Two identical reserved keys: reserved errors first, then the duplicate.
    let errors = validate_hotkeys("Ctrl+Alt+Delete", "ctrl + alt + delete", "F9", "Alt+E");
    assert_eq!(errors.len(), 3, "{errors:?}");
    assert!(
        errors[0].contains("保留") && errors[1].contains("保留"),
        "{errors:?}"
    );
    assert!(
        errors[2].contains("重复") && errors[2].contains("Ctrl+Alt+Delete"),
        "{errors:?}"
    );

    // Deterministic: the same input always yields the same error list.
    assert_eq!(
        validate_hotkeys("请按", "Escape", "f8", "F8"),
        validate_hotkeys("请按", "Escape", "f8", "F8")
    );
}

#[test]
fn parse_all_and_hotkey_action_metadata() {
    let parsed = parse_all("F8", "Shift+F8", "F9", "Alt+E");
    assert!(parsed.iter().all(|slot| slot.is_ok()), "{parsed:?}");
    let bindings: Vec<HotkeyBinding> = parsed.into_iter().map(|slot| slot.unwrap()).collect();
    assert_eq!(bindings, default_bindings().to_vec());

    assert_eq!(HotkeyAction::ALL.len(), 4);
    for (i, action) in HotkeyAction::ALL.into_iter().enumerate() {
        assert_eq!(action.index(), i);
        assert_eq!(action.label(), HOTKEY_FIELD_LABELS[i]);
        assert_eq!(action.default_binding(), default_bindings()[i]);
        assert_eq!(default_binding_for(action), default_bindings()[i]);
        assert_eq!(HotkeyAction::from_index(i), Some(action));
    }
    assert_eq!(HotkeyAction::from_index(4), None);
    assert_eq!(HotkeyAction::ALL.map(|a| a.label()), HOTKEY_FIELD_LABELS);
    assert_eq!(
        HotkeyAction::ALL.map(|a| a.setting_field()),
        [
            "hotkey_save",
            "hotkey_star_save",
            "hotkey_restore",
            "hotkey_toggle_window"
        ]
    );
    assert_eq!(
        HotkeyAction::ALL.map(|a| a.default_binding().to_string()),
        ["F8", "Shift+F8", "F9", "Alt+E"]
    );

    // Invalid slots carry their field label and the reason.
    let parsed = parse_all("F8", "Escape", "nope", "Alt+E");
    assert!(parsed[0].is_ok());
    assert!(parsed[3].is_ok());
    let reserved = parsed[1].as_ref().unwrap_err();
    assert!(
        reserved.contains("保存并收藏") && reserved.contains("保留"),
        "{reserved}"
    );
    let invalid = parsed[2].as_ref().unwrap_err();
    assert!(
        invalid.contains("还原") && invalid.contains("无效"),
        "{invalid}"
    );

    // Defaults are valid, non-reserved, and parse back from their own Display.
    assert!(default_bindings().iter().all(|b| !b.is_reserved()));
    for binding in default_bindings() {
        assert_eq!(HotkeyBinding::parse(&binding.to_string()).unwrap(), binding);
    }
}

// ===========================================================================
// 2. F9 double-press state machine (fake clock)
// ===========================================================================

fn target(snapshot_id: i64, label: &str) -> F9Target {
    F9Target::new(pkey(FILE), snapshot_id, label)
}

fn expect_first(outcome: F9Outcome, snapshot_id: i64) -> F9Target {
    match outcome {
        F9Outcome::FirstPress { target } => {
            assert_eq!(target.snapshot_id, snapshot_id);
            target
        }
        other => panic!("expected FirstPress({snapshot_id}), got {other:?}"),
    }
}

fn expect_confirm(outcome: F9Outcome, snapshot_id: i64) -> F9Target {
    match outcome {
        F9Outcome::Confirm { target } => {
            assert_eq!(target.snapshot_id, snapshot_id);
            target
        }
        other => panic!("expected Confirm({snapshot_id}), got {other:?}"),
    }
}

#[test]
fn f9_no_target_on_a_fresh_timer() {
    assert_eq!(F9_DOUBLE_PRESS_WINDOW_MS, 3_000);
    assert_eq!(F9_FIRST_PRESS_HINT, "再按一次 F9 确认还原");
    assert_eq!(F9_FIRST_PRESS_HINT, "再按一次 F9 确认还原");

    let mut timer = F9Timer::new();
    assert!(!timer.is_pending());
    assert_eq!(timer.pending(), None);
    assert_eq!(timer.pending_since_ms(), None);
    assert!(!timer.is_pending_at(0));
    assert_eq!(timer.expire(0), None);

    let out = timer.press(1_000, None);
    assert_eq!(out, F9Outcome::NoTarget);
    assert!(out.is_no_target() && !out.is_first_press() && !out.is_confirm());
    assert_eq!(out.target(), None);
    assert!(!timer.is_pending());

    // The type alias is the same state machine.
    let mut alias: RestoreDoublePress = F9Timer::new();
    let a = target(9, "alias");
    expect_first(alias.press(1, Some(a.clone())), 9);
    expect_confirm(alias.press(3_001, Some(a.clone())), 9);
}

#[test]
fn f9_first_press_then_confirm_exactly_at_boundary() {
    let mut timer = F9Timer::new();
    let a = target(42, "14:05 · 手动保存");

    let out = timer.press(1_000, Some(a.clone()));
    assert!(out.is_first_press() && !out.is_confirm());
    let first = expect_first(out, 42);
    assert_eq!(first.label, "14:05 · 手动保存");
    assert_eq!(first.profile_key, pkey(FILE));
    assert_eq!(first, a);

    assert!(timer.is_pending());
    assert_eq!(timer.pending(), Some(a.clone()));
    assert_eq!(timer.pending_since_ms(), Some(1_000));
    assert!(timer.is_pending_at(1_000));
    assert!(timer.is_pending_at(3_999));
    assert!(
        timer.is_pending_at(4_000),
        "elapsed == 3000 is still inside the window"
    );
    assert!(!timer.is_pending_at(4_001));

    // elapsed == 3000 (inclusive) confirms and clears pending.
    let out = timer.press(4_000, Some(a.clone()));
    assert!(out.is_confirm() && !out.is_first_press());
    let confirmed = expect_confirm(out, 42);
    assert_eq!(confirmed, a);
    assert!(!timer.is_pending());
    assert_eq!(timer.pending(), None);
    assert_eq!(timer.pending_since_ms(), None);

    // Two presses in the same millisecond (elapsed 0) also confirm.
    let mut timer = F9Timer::new();
    let a = target(43, "same ms");
    expect_first(timer.press(500, Some(a.clone())), 43);
    expect_confirm(timer.press(500, Some(a.clone())), 43);

    // 2 999 ms also confirms.
    let mut timer = F9Timer::new();
    expect_first(timer.press(1_000, Some(a.clone())), 43);
    expect_confirm(timer.press(3_999, Some(a.clone())), 43);
}

#[test]
fn f9_just_past_the_window_starts_over() {
    let mut timer = F9Timer::new();
    let a = target(42, "A");

    expect_first(timer.press(1_000, Some(a.clone())), 42);
    // 3001 ms: the old pending press is cancelled and this becomes a new first press.
    let out = timer.press(4_001, Some(a.clone()));
    assert!(out.is_first_press(), "{out:?}");
    expect_first(out, 42);
    assert!(timer.is_pending());
    assert_eq!(
        timer.pending_since_ms(),
        Some(4_001),
        "pending restarts from the new press"
    );

    // ...and can be confirmed relative to the *new* timestamp.
    expect_confirm(timer.press(7_001, Some(a.clone())), 42);
    assert!(!timer.is_pending());

    // After the timeout the old press cannot be revived.
    let mut timer = F9Timer::new();
    expect_first(timer.press(10_000, Some(a.clone())), 42);
    expect_first(timer.press(13_001, Some(a.clone())), 42);
    expect_confirm(timer.press(13_001 + 3_000, Some(a.clone())), 42);
}

#[test]
fn f9_three_presses_first_confirm_first() {
    let mut timer = F9Timer::new();
    let a = target(7, "latest");

    expect_first(timer.press(1_000, Some(a.clone())), 7);
    expect_confirm(timer.press(1_500, Some(a.clone())), 7);
    assert!(!timer.is_pending(), "confirm clears pending");

    // Third press starts a fresh cycle...
    expect_first(timer.press(2_000, Some(a.clone())), 7);
    assert!(timer.is_pending());
    assert_eq!(timer.pending(), Some(a.clone()));
    // ...and a fourth press within the window confirms again.
    expect_confirm(timer.press(5_000, Some(a.clone())), 7);

    // A fifth press immediately after the confirm is a FirstPress again.
    expect_first(timer.press(5_000, Some(a.clone())), 7);
}

#[test]
fn f9_target_identity_requires_same_profile_and_snapshot() {
    let a = F9Target::new(pkey(FILE), 7, "14:05 · 手动保存");
    let same_target_other_label = F9Target::new(pkey(FILE), 7, "另一个标签");
    let other_profile_same_id = F9Target::new(pkey2(FILE2), 7, "7 on another profile");
    let other_profile_same_filename = F9Target::new(pkey2(FILE), 7, "7 on another SteamID");
    let other_snapshot = F9Target::new(pkey(FILE), 8, "8 on the same profile");

    assert_eq!(a, same_target_other_label);
    assert!(a.same_target(&same_target_other_label));
    assert_ne!(a, other_profile_same_id);
    assert_ne!(a, other_profile_same_filename);
    assert_ne!(a, other_snapshot);
    assert_ne!(other_profile_same_id, other_snapshot);
    assert_eq!(a.profile_key, (SID.to_string(), FILE.to_string()));
    assert_eq!(a.snapshot_id, 7);

    // A label-only change on the same target still confirms within the window;
    // the confirming press's target (with its label) is returned.
    let mut timer = F9Timer::new();
    expect_first(timer.press(1_000, Some(a.clone())), 7);
    let out = timer.press(2_000, Some(same_target_other_label));
    let confirmed = expect_confirm(out, 7);
    assert_eq!(confirmed.label, "另一个标签");
    assert_eq!(confirmed.profile_key, pkey(FILE));
    assert!(!timer.is_pending());

    // Same snapshot id + filename but a different SteamID is a *different* target.
    let mut timer = F9Timer::new();
    expect_first(timer.press(1_000, Some(a.clone())), 7);
    expect_first(
        timer.press(1_100, Some(other_profile_same_filename.clone())),
        7,
    );
    expect_confirm(timer.press(1_200, Some(other_profile_same_filename)), 7);
}

#[test]
fn f9_different_target_replaces_pending() {
    let a = target(1, "a");
    let b = F9Target::new(pkey(FILE), 2, "b");
    let c = F9Target::new(pkey2(FILE2), 1, "c (same snapshot id, other profile)");

    let mut timer = F9Timer::new();
    expect_first(timer.press(1_000, Some(a.clone())), 1);

    // A press for another snapshot on the same profile restarts the cycle.
    expect_first(timer.press(1_100, Some(b.clone())), 2);
    assert_eq!(timer.pending(), Some(b.clone()));
    assert_eq!(timer.pending_since_ms(), Some(1_100));

    // A press for the same snapshot id on another profile also restarts it.
    expect_first(timer.press(1_200, Some(c.clone())), 1);
    assert_eq!(timer.pending(), Some(c.clone()));
    assert_eq!(timer.pending_since_ms(), Some(1_200));

    // Only the latest pending target can be confirmed.
    expect_confirm(timer.press(4_200, Some(c.clone())), 1);
    assert!(!timer.is_pending());

    // Going back to `a` after `c` confirmed is a fresh FirstPress (not a confirm).
    expect_first(timer.press(4_300, Some(a.clone())), 1);
    assert_eq!(timer.pending(), Some(a.clone()));
}

#[test]
fn f9_reset_and_no_target_cancel_pending() {
    let a = target(5, "a");
    let mut timer = F9Timer::new();

    expect_first(timer.press(1_000, Some(a.clone())), 5);
    timer.reset();
    assert!(!timer.is_pending());
    assert_eq!(timer.pending(), None);
    assert_eq!(timer.pending_since_ms(), None);

    // After reset, the same target inside the old window is a fresh first press.
    expect_first(timer.press(1_100, Some(a.clone())), 5);

    // reset() is idempotent and harmless when nothing is pending.
    timer.reset();
    timer.reset();
    assert!(!timer.is_pending());

    // NoTarget clears a pending press so the next press starts over.
    expect_first(timer.press(2_000, Some(a.clone())), 5);
    assert_eq!(timer.press(2_100, None), F9Outcome::NoTarget);
    assert!(!timer.is_pending());
    assert!(!timer.is_pending_at(2_100));
    expect_first(timer.press(2_200, Some(a.clone())), 5);
    expect_confirm(timer.press(5_200, Some(a.clone())), 5);

    // A reset while a hint is showing means a later press never confirms stale state.
    expect_first(timer.press(6_000, Some(a.clone())), 5);
    timer.reset();
    expect_first(timer.press(6_100, Some(a.clone())), 5);
    assert_eq!(timer.pending_since_ms(), Some(6_100));
}

#[test]
fn f9_expire_and_backwards_clock() {
    let a = target(9, "a");
    let mut timer = F9Timer::new();

    expect_first(timer.press(1_000, Some(a.clone())), 9);
    assert_eq!(timer.expire(1_000), None, "still inside the window");
    assert_eq!(timer.expire(4_000), None, "exactly 3000 ms is still inside");
    assert!(timer.is_pending());
    assert_eq!(
        timer.expire(4_001),
        Some(a.clone()),
        "expired: target is handed back"
    );
    assert!(!timer.is_pending());
    assert_eq!(timer.expire(5_000), None, "nothing pending any more");

    // is_pending_at boundaries around the window.
    expect_first(timer.press(10_000, Some(a.clone())), 9);
    assert!(timer.is_pending_at(10_000));
    assert!(timer.is_pending_at(13_000));
    assert!(!timer.is_pending_at(13_001));

    // A clock that goes backwards is treated as "not inside the window":
    // the press becomes a fresh FirstPress anchored at the new timestamp.
    let out = timer.press(9_000, Some(a.clone()));
    assert!(out.is_first_press(), "{out:?}");
    expect_first(out, 9);
    assert_eq!(timer.pending_since_ms(), Some(9_000));
    assert!(timer.is_pending_at(9_000));
    assert!(timer.is_pending_at(12_000));
    assert!(!timer.is_pending_at(12_001));
    assert!(!timer.is_pending_at(8_999));

    // ...and confirms relative to the new timestamp.
    expect_confirm(timer.press(12_000, Some(a.clone())), 9);
}

// ===========================================================================
// 3. Close behavior (US-59)
// ===========================================================================

#[test]
fn close_behavior_parse_display_and_labels() {
    use CloseBehavior::{Ask, Exit, Tray};
    assert_eq!(CloseBehavior::ALL, [Ask, Tray, Exit]);

    for (text, expected, canonical, label) in [
        ("ask", Ask, "ask", "每次询问"),
        ("TRAY", Tray, "tray", "最小化到托盘"),
        ("  Exit ", Exit, "exit", "直接退出"),
        ("\tTray\n", Tray, "tray", "最小化到托盘"),
    ] {
        let parsed = CloseBehavior::parse(text).unwrap_or_else(|| panic!("{text:?} should parse"));
        assert_eq!(parsed, expected, "{text:?}");
        let via_from_str: CloseBehavior = text.parse().expect("FromStr accepts the same values");
        assert_eq!(via_from_str, expected, "{text:?}");
        assert_eq!(parsed.as_str(), canonical);
        assert_eq!(parsed.to_string(), canonical);
        assert_eq!(parsed.label(), label);
    }

    for bad in [
        "",
        "   ",
        "minimize",
        "quit",
        "always",
        "ask2",
        "退出",
        "tray exit",
        "hide",
    ] {
        assert_eq!(CloseBehavior::parse(bad), None, "{bad:?}");
        let err = bad.parse::<CloseBehavior>().expect_err("must reject");
        assert!(err.contains("关闭行为无效"), "{bad:?}: {err}");
        assert!(
            err.contains("ask") && err.contains("tray") && err.contains("exit"),
            "{err}"
        );
    }
}

#[test]
fn decide_close_matrix() {
    use CloseBehavior::{Ask, Exit, Tray};
    use CloseContext as Ctx;
    use CloseDecision::{Ask as DAsk, Exit as DExit, HideToTray};

    let cases = [
        // (behavior, system_shutdown, tray_quit, expected)
        (Ask, false, false, DAsk),
        (Ask, true, false, DExit),
        (Ask, false, true, DExit),
        (Ask, true, true, DExit),
        (Tray, false, false, HideToTray),
        (Tray, true, false, DExit),
        (Tray, false, true, DExit),
        (Tray, true, true, DExit),
        (Exit, false, false, DExit),
        (Exit, true, false, DExit),
        (Exit, false, true, DExit),
        (Exit, true, true, DExit),
    ];
    for (behavior, system_shutdown, tray_quit, expected) in cases {
        let ctx = Ctx {
            system_shutdown,
            tray_quit,
        };
        let label = format!("{behavior:?} / shutdown={system_shutdown} / tray_quit={tray_quit}");
        assert_eq!(decide_close(behavior, ctx), expected, "{label}");
        assert_eq!(behavior.decide(ctx), expected, "{label}");
        assert_eq!(ctx.bypasses_ask(), system_shutdown || tray_quit, "{label}");
    }

    // Normal close (× / Alt+F4 / taskbar) and the default context.
    for behavior in CloseBehavior::ALL {
        assert_eq!(
            decide_close(behavior, Ctx::normal()),
            behavior.decide(Ctx::normal())
        );
    }
    assert_eq!(CloseContext::default(), CloseContext::normal());
    assert!(!CloseContext::normal().system_shutdown && !CloseContext::normal().tray_quit);
    assert_eq!(decide_close(Ask, CloseContext::default()), DAsk);
    assert_eq!(decide_close(Tray, CloseContext::default()), HideToTray);
    assert_eq!(decide_close(Exit, CloseContext::default()), DExit);

    // Stable tokens + predicates for logging / shell dispatch.
    assert_eq!(DAsk.as_str(), "ask");
    assert_eq!(HideToTray.as_str(), "hide_to_tray");
    assert_eq!(DExit.as_str(), "exit");
    assert!(DAsk.asks() && !DAsk.is_exit() && !DAsk.hides_to_tray());
    assert!(HideToTray.hides_to_tray() && !HideToTray.is_exit() && !HideToTray.asks());
    assert!(DExit.is_exit() && !DExit.asks() && !DExit.hides_to_tray());
}

#[test]
fn close_ask_state_defaults_and_controls() {
    use CloseAskChoice::{Cancel, Exit, MinimizeToTray};
    use CloseBehavior as CB;

    let mut state = CloseAskState::new();
    assert_eq!(state, CloseAskState::default());
    assert!(!state.remember);
    assert_eq!(state.default_focus, Cancel, "default focus must be 取消");
    assert_eq!(close_confirm_default_focus(), Cancel);
    assert_ne!(state.default_focus, Exit);
    assert!(!state.default_focus.is_destructive());

    state.toggle_remember();
    assert!(state.remember);
    state.toggle_remember();
    assert!(!state.remember);
    state.set_remember(true);
    assert!(state.remember);
    state.reset();
    assert!(
        !state.remember,
        "reset clears remember for the next dialog open"
    );
    assert_eq!(state.default_focus, Cancel);

    // reset() after a remembered choice returns to a fresh dialog.
    state.toggle_remember();
    state.reset();
    assert_eq!(state, CloseAskState::default());
    state.set_remember(true);
    state.reset();
    assert!(!state.remember);

    assert_eq!(
        CloseAskChoice::ALL,
        [MinimizeToTray, Exit, Cancel],
        "visual order: minimize, exit, cancel"
    );
    assert_eq!(
        CloseAskChoice::ALL.map(|c| c.label()),
        ["最小化到托盘", "直接退出", "取消"]
    );
    assert!(Exit.is_destructive());
    assert!(!MinimizeToTray.is_destructive());
    assert!(!Cancel.is_destructive());

    // The two close settings labels are distinct from the ask choices.
    assert_eq!(CB::Ask.label(), "每次询问");
    assert_eq!(CB::Tray.label(), "最小化到托盘");
    assert_eq!(CB::Exit.label(), "直接退出");
}

#[test]
fn resolve_close_ask_matrix() {
    use CloseAskChoice::{Cancel, Exit, MinimizeToTray};
    use CloseBehavior as CB;
    use CloseDecision::{Ask as DAsk, Exit as DExit, HideToTray};

    let cases: [(CloseAskChoice, bool, CloseDecision, Option<CloseBehavior>); 6] = [
        (Cancel, false, DAsk, None),
        (Cancel, true, DAsk, None),
        (MinimizeToTray, false, HideToTray, None),
        (MinimizeToTray, true, HideToTray, Some(CB::Tray)),
        (Exit, false, DExit, None),
        (Exit, true, DExit, Some(CB::Exit)),
    ];
    for (choice, remember, action, persist) in cases {
        let result = resolve_close_ask(choice, remember);
        let label = format!("{choice:?} / remember={remember}");
        assert_eq!(result.action, action, "{label}");
        assert_eq!(result.persist_behavior, persist, "{label}");
        assert_eq!(result.stays_open(), matches!(action, DAsk), "{label}");
        assert_eq!(
            result.hides_to_tray(),
            matches!(action, HideToTray),
            "{label}"
        );
        assert_eq!(result.should_exit(), matches!(action, DExit), "{label}");
    }

    // Cancel never persists anything, even with "以后都这样" checked.
    let cancel = resolve_close_ask(Cancel, true);
    assert!(cancel.stays_open() && cancel.persist_behavior.is_none());
    // Without remember nothing is persisted (one-off choice).
    assert_eq!(
        resolve_close_ask(MinimizeToTray, false).persist_behavior,
        None
    );
    assert_eq!(resolve_close_ask(Exit, false).persist_behavior, None);
    // Remember only ever persists the concrete behavior (never `ask`).
    for choice in [MinimizeToTray, Exit, Cancel] {
        if let Some(behavior) = resolve_close_ask(choice, true).persist_behavior {
            assert_ne!(behavior, CB::Ask, "{choice:?}");
        }
    }
}

#[test]
fn close_text_helpers() {
    use CloseAskChoice::{Cancel, Exit, MinimizeToTray};
    use CloseBehavior as CB;

    assert_eq!(close_confirm_title(), "关闭 GraceVault");
    let body = close_confirm_body();
    assert!(body.contains("最小化到托盘"), "{body}");
    assert!(body.contains("直接退出"), "{body}");
    assert!(body.contains("后台自动备份"), "{body}");
    assert!(body.contains("写操作"), "{body}");

    assert_eq!(close_remember_label(), "以后都这样（可在设置改回）");
    assert!(close_remember_label().contains("可在设置改回"));

    assert_eq!(close_choice_label(MinimizeToTray), "最小化到托盘");
    assert_eq!(close_choice_label(Exit), "直接退出");
    assert_eq!(close_choice_label(Cancel), "取消");
    assert_eq!(close_confirm_choices(), [MinimizeToTray, Exit, Cancel]);
    assert_eq!(close_confirm_default_focus(), Cancel);

    assert_eq!(CB::Ask.label(), "每次询问");
    assert_eq!(CB::Tray.label(), "最小化到托盘");
    assert_eq!(CB::Exit.label(), "直接退出");
}

// ===========================================================================
// 4. Tray view model (US-62)
// ===========================================================================

fn snap(id: i64, filename: &str, created_at: i64, title: &str, category: &str) -> TraySnapshot {
    TraySnapshot {
        id,
        title: title.to_string(),
        note: String::new(),
        created_at,
        starred: false,
        profile_key: pkey(filename),
        deleted: false,
        category: category.to_string(),
    }
}

fn active(filename: &str, on_disk: bool) -> TrayActiveProfile {
    TrayActiveProfile::new(pkey(filename), "褪色者", on_disk)
}

fn recent_ids(view: &TrayView) -> Vec<i64> {
    view.recent.iter().map(|item| item.snapshot_id).collect()
}

#[test]
fn tray_empty_and_no_profile_states() {
    use TrayItemId::{Quit, Recent, Save, Show, StarSave};

    let rows = vec![snap(1, FILE, 1_000, "手动保存", "manual")];

    // No active profile: nothing can be saved, no recent items even if rows exist.
    let view = build_tray_view(None, &rows, TRAY_RECENT_LIMIT);
    assert_eq!(view.active_profile, None);
    assert!(view.recent.is_empty());
    assert!(!view.can_save);
    assert!(!view.can_star_save);
    assert!(!view.can_recent);
    assert_eq!(view.item_ids(), vec![Show, Save, StarSave, Quit]);
    assert_eq!(view.recent_item(0), None);
    assert!(view.item_enabled(&Show));
    assert!(!view.item_enabled(&Save));
    assert!(!view.item_enabled(&StarSave));
    assert!(!view.item_enabled(&Recent(0)));
    assert!(view.item_enabled(&Quit));

    // Active on-disk profile but zero snapshots: saving the first snapshot must
    // stay possible; the recent section is empty/disabled.
    let active_profile = active(FILE, true);
    let view = build_tray_view(Some(&active_profile), &[], TRAY_RECENT_LIMIT);
    assert_eq!(
        view.active_profile.as_ref().map(|p| p.label()),
        Some("褪色者")
    );
    assert!(view.recent.is_empty());
    assert!(!view.can_recent);
    assert!(view.can_save);
    assert!(view.can_star_save);
    assert_eq!(view.item_ids(), vec![Show, Save, StarSave, Quit]);
    assert!(view.item_enabled(&Save));
    assert!(view.item_enabled(&StarSave));

    // Vault-only profile (save file missing): cannot save, but visible rows are
    // still listed as recent items (restore/rebuild entry points stay available).
    let vault_only = active(FILE, false);
    let view = build_tray_view(Some(&vault_only), &rows, TRAY_RECENT_LIMIT);
    assert!(!view.can_save);
    assert!(!view.can_star_save);
    assert_eq!(recent_ids(&view), vec![1]);
    assert!(view.can_recent);
    assert!(!view.item_enabled(&Save));
    assert!(!view.item_enabled(&StarSave));
    assert!(view.item_enabled(&Recent(0)));
}

#[test]
fn tray_recent_three_newest_with_id_tiebreak() {
    use TrayItemId::{Quit, Recent, Save, Show, StarSave};

    let active_profile = active(FILE, true);
    let rows = vec![
        snap(1, FILE, 1_000, "oldest", "manual"),
        snap(2, FILE, 2_000, "second", "auto"),
        // Same created_at: the higher id must sort first.
        snap(3, FILE, 3_000, "tie-low-id", "auto"),
        snap(4, FILE, 3_000, "tie-high-id", "manual"),
        snap(5, FILE, 4_000, "newest", "launch"),
        snap(6, FILE2, 9_000, "other profile", "manual"),
    ];
    let view = build_tray_view(Some(&active_profile), &rows, TRAY_RECENT_LIMIT);
    assert_eq!(
        recent_ids(&view),
        vec![5, 4, 3],
        "created_at DESC, then id DESC"
    );
    assert_eq!(view.recent.len(), 3);
    assert!(view.recent.iter().all(|item| item.enabled));
    assert_eq!(view.recent[0].profile_key, pkey(FILE));
    assert_eq!(
        view.recent[0].label,
        format_recent_label(4_000, false, "newest", "")
    );
    assert_eq!(view.recent_item(0), Some(&view.recent[0]));
    assert_eq!(view.recent_item(1), Some(&view.recent[1]));
    assert_eq!(view.recent_item(2), Some(&view.recent[2]));
    assert_eq!(view.recent_item(3), None);

    assert_eq!(
        view.item_ids(),
        vec![Show, Save, StarSave, Recent(0), Recent(1), Recent(2), Quit]
    );
    assert!(view.item_enabled(&Recent(0)));
    assert!(view.item_enabled(&Recent(1)));
    assert!(view.item_enabled(&Recent(2)));
    assert!(
        !view.item_enabled(&Recent(3)),
        "no fourth recent item exists"
    );
    assert!(view.can_recent);

    // Every item is from the top-3 cut, never the excluded rows.
    for id in recent_ids(&view) {
        assert!((3..=5).contains(&id), "unexpected recent id {id}");
    }
}

#[test]
fn tray_recent_labels_star_time_and_note_precedence() {
    // Pure label formatting: UTC HH:MM, ★ first, note overrides title.
    assert_eq!(
        format_recent_label(1_700_000_000, false, "手动保存", ""),
        "22:13 · 手动保存"
    );
    assert_eq!(
        format_recent_label(1_700_000_000, true, "手动保存", ""),
        "★ 22:13 · 手动保存"
    );
    assert_eq!(
        format_recent_label(1_700_000_000, true, "手动保存", "  我的备注  "),
        "★ 22:13 · 我的备注"
    );
    assert_eq!(
        format_recent_label(1_700_000_000, false, "手动保存", "   "),
        "22:13 · 手动保存"
    );
    assert_eq!(
        format_recent_label(3_600, false, " 标题 ", "备注"),
        "01:00 · 备注"
    );

    let mut starred = snap(10, FILE, 3_600, "手动保存", "manual");
    starred.starred = true;
    starred.note = "  Boss 前 ".to_string();
    let mut note_only = snap(11, FILE, 7_200, "title-should-not-show", "auto");
    note_only.note = "只显示备注".to_string();
    let mut blank_note = snap(12, FILE, 10_800, " 标题优先 ", "manual");
    blank_note.note = "   ".to_string();

    let view = build_tray_view(
        Some(&active(FILE, true)),
        &[starred.clone(), note_only, blank_note],
        3,
    );
    assert_eq!(recent_ids(&view), vec![12, 11, 10]);
    assert_eq!(view.recent[0].label, "03:00 · 标题优先");
    assert_eq!(view.recent[1].label, "02:00 · 只显示备注");
    assert_eq!(view.recent[2].label, "★ 01:00 · Boss 前");

    // TraySnapshot display helpers agree with the label builder.
    assert_eq!(starred.display_title(), "Boss 前");
    assert!(starred.is_visible());
    let mut plain = snap(20, FILE, 0, " 手动保存 ", "manual");
    plain.note = "  ".to_string();
    assert_eq!(plain.display_title(), "手动保存");
}

#[test]
fn tray_excludes_deleted_and_pre_restore_rows() {
    let mut deleted = snap(1, FILE, 5_000, "deleted", "manual");
    deleted.deleted = true;
    let mut deleted_starred = snap(2, FILE, 5_001, "deleted starred", "auto");
    deleted_starred.deleted = true;
    deleted_starred.starred = true;
    let restore_point = snap(3, FILE, 5_002, "restore point", "pre_restore");
    let mut deleted_restore_point = snap(4, FILE, 5_003, "deleted rp", "pre_restore");
    deleted_restore_point.deleted = true;

    assert!(!deleted.is_visible());
    assert!(!deleted_starred.is_visible());
    assert!(!restore_point.is_visible());
    assert!(!deleted_restore_point.is_visible());

    let visible = vec![
        snap(5, FILE, 1_000, "manual", "manual"),
        snap(6, FILE, 1_001, "auto", "auto"),
        snap(7, FILE, 1_002, "launch", "launch"),
        snap(8, FILE, 1_003, "exit", "exit"),
    ];
    for row in &visible {
        assert!(row.is_visible(), "{} should be visible", row.title);
    }

    let mut rows = vec![
        deleted,
        deleted_starred,
        restore_point,
        deleted_restore_point,
    ];
    rows.extend(visible);
    let view = build_tray_view(Some(&active(FILE, true)), &rows, TRAY_RECENT_LIMIT);
    assert_eq!(
        recent_ids(&view),
        vec![8, 7, 6],
        "only active, non-deleted, non-pre_restore rows"
    );
    for id in recent_ids(&view) {
        assert!(
            (5..=8).contains(&id),
            "excluded row leaked into recent: {id}"
        );
    }
    assert!(view.recent.iter().all(|item| item.label.contains(" · ")));

    // With only excluded rows there is nothing to show and recent is disabled.
    let excluded_only = vec![
        {
            let mut d = snap(30, FILE, 9_000, "d", "manual");
            d.deleted = true;
            d
        },
        snap(31, FILE, 9_001, "rp", "pre_restore"),
    ];
    let view = build_tray_view(Some(&active(FILE, true)), &excluded_only, TRAY_RECENT_LIMIT);
    assert!(view.recent.is_empty());
    assert!(!view.can_recent);
    assert!(view.can_save);
    assert_eq!(view.item_ids(), {
        use TrayItemId::{Quit, Save, Show, StarSave};
        vec![Show, Save, StarSave, Quit]
    });
}

#[test]
fn tray_filters_to_active_profile_and_switches() {
    let mut other_profile_row = snap(2, FILE2, 200, "er0001 only", "manual");
    other_profile_row.profile_key = pkey2(FILE2);
    let rows = vec![
        snap(1, FILE, 100, "er0000 old", "manual"),
        other_profile_row,
        snap(3, FILE, 300, "er0000 newer", "auto"),
    ];

    // Active = ER0000.sl2 → only its rows, newest first.
    let view_a = build_tray_view(Some(&active(FILE, true)), &rows, 3);
    assert_eq!(recent_ids(&view_a), vec![3, 1]);
    assert_eq!(view_a.recent[0].profile_key, pkey(FILE));
    assert_eq!(view_a.recent[1].profile_key, pkey(FILE));

    // Switch active profile → the tray recent list switches with it.
    let active_b = TrayActiveProfile::new(pkey2(FILE2), "褪色者", true);
    let view_b = build_tray_view(Some(&active_b), &rows, 3);
    assert_eq!(recent_ids(&view_b), vec![2]);
    assert_eq!(view_b.recent[0].profile_key, pkey2(FILE2));
    assert_eq!(
        view_b.active_profile.as_ref().map(|p| p.filename()),
        Some(FILE2)
    );

    // Active profile without snapshots: empty recent, save still enabled.
    let view_none = build_tray_view(Some(&active("ER0009.sl2", true)), &rows, 3);
    assert!(view_none.recent.is_empty());
    assert!(!view_none.can_recent);
    assert!(view_none.can_save);
    assert!(view_none.can_star_save);

    // Filename matching is case-insensitive (Windows file system); the
    // snapshot's own stored key is preserved on the item.
    let view_case = build_tray_view(Some(&active("er0000.SL2", true)), &rows, 3);
    assert_eq!(recent_ids(&view_case), vec![3, 1]);
    assert_eq!(
        view_case.recent[0].profile_key,
        (SID.to_string(), FILE.to_string())
    );

    // Same filename but another SteamID is a different profile.
    let other_steam = TrayActiveProfile::new(pkey2(FILE), "另一个档案", true);
    let view_other = build_tray_view(Some(&other_steam), &rows, 3);
    assert!(view_other.recent.is_empty());
    assert!(!view_other.can_recent);
    assert_eq!(
        view_other.active_profile.as_ref().map(|p| p.label()),
        Some("另一个档案")
    );

    // Empty display name falls back to the filename for labels/tooltips.
    let unnamed = TrayActiveProfile::new(pkey(FILE), "   ", true);
    assert_eq!(unnamed.label(), FILE);
    assert_eq!(unnamed.filename(), FILE);
}

#[test]
fn tray_max_recent_limit_is_clamped_to_three() {
    let rows: Vec<TraySnapshot> = (0..6)
        .map(|i| snap(100 + i, FILE, 1_000 + i, &format!("t{i}"), "auto"))
        .collect();
    let active_profile = active(FILE, true);
    assert_eq!(TRAY_RECENT_LIMIT, 3);

    let ids = |limit: usize| recent_ids(&build_tray_view(Some(&active_profile), &rows, limit));
    assert!(ids(0).is_empty());
    assert_eq!(ids(1), vec![105]);
    assert_eq!(ids(2), vec![105, 104]);
    assert_eq!(ids(3), vec![105, 104, 103]);
    assert_eq!(ids(4), vec![105, 104, 103], "clamped to TRAY_RECENT_LIMIT");
    assert_eq!(
        ids(100),
        vec![105, 104, 103],
        "clamped to TRAY_RECENT_LIMIT"
    );

    // limit 0: recent disabled even though snapshots exist; save stays enabled.
    let view = build_tray_view(Some(&active_profile), &rows, 0);
    assert!(view.recent.is_empty());
    assert!(!view.can_recent);
    assert!(view.can_save);
    assert!(view.can_star_save);

    // Fewer rows than the limit → only the available rows, still newest first.
    let two = build_tray_view(Some(&active_profile), &rows[..2], TRAY_RECENT_LIMIT);
    assert_eq!(recent_ids(&two), vec![101, 100]);
    assert!(two.can_recent);
}

#[test]
fn tray_show_and_hotkey_labels() {
    assert_eq!(TRAY_SHOW_LABEL, "显示主窗口");
    assert_eq!(TRAY_HIDE_LABEL, "隐藏主窗口");
    assert_eq!(TRAY_SAVE_LABEL, "保存当前存档");
    assert_eq!(TRAY_STAR_SAVE_LABEL, "收藏保存");
    assert_eq!(TRAY_QUIT_LABEL, "退出");
    assert_eq!(TRAY_RECENT_HEADER, "最近快照");
    assert_eq!(show_label_for(false), "显示主窗口");
    assert_eq!(show_label_for(true), "隐藏主窗口");

    let view = build_tray_view(Some(&active(FILE, true)), &[], 3);
    assert_eq!(
        view.show_label, "显示主窗口",
        "default until visibility is applied"
    );
    assert_eq!(view.save_label, "保存当前存档");
    assert_eq!(view.star_save_label, "收藏保存");

    // Visibility post-processing: main window visible → offer 隐藏主窗口.
    let view = view.with_main_visible(true);
    assert_eq!(view.show_label, "隐藏主窗口");
    assert_eq!(
        view.clone().with_main_visible(false).show_label,
        "显示主窗口"
    );
    let mut view = view;
    view.set_main_visible(false);
    assert_eq!(view.show_label, "显示主窗口");

    // Hotkey-aware labels (default binding texts).
    let view = view.with_hotkeys("F8", "Shift+F8");
    assert_eq!(view.save_label, "保存当前存档（F8）");
    assert_eq!(view.star_save_label, "收藏保存（Shift+F8）");
    assert_eq!(tray_save_label("F8"), "保存当前存档（F8）");
    assert_eq!(
        tray_save_label("Ctrl+Shift+F8"),
        "保存当前存档（Ctrl+Shift+F8）"
    );
    assert_eq!(tray_save_label(""), "保存当前存档");
    assert_eq!(tray_save_label("   "), "保存当前存档");
    assert_eq!(tray_star_save_label("Shift+F8"), "收藏保存（Shift+F8）");
    assert_eq!(tray_star_save_label(""), "收藏保存");
    assert_eq!(tray_star_save_label("  "), "收藏保存");

    // Empty hotkeys reset the labels to their bare form.
    let view = view.with_hotkeys("", "  ");
    assert_eq!(view.save_label, "保存当前存档");
    assert_eq!(view.star_save_label, "收藏保存");

    // with_main_visible / with_hotkeys do not disturb the rest of the view.
    let mut rows = vec![snap(1, FILE, 1_000, "x", "manual")];
    rows[0].starred = true;
    let view = build_tray_view(Some(&active(FILE, true)), &rows, 3)
        .with_main_visible(true)
        .with_hotkeys("F8", "Shift+F8");
    assert_eq!(recent_ids(&view), vec![1]);
    assert!(view.can_save);
    assert_eq!(view.recent[0].label, "★ 00:16 · x");
}

#[test]
fn tray_item_ids_keys_enabled_and_parse() {
    use TrayItemId::{Quit, Recent, Save, Show, StarSave};

    let cases = [
        (Show, "show"),
        (Save, "save"),
        (StarSave, "star_save"),
        (Recent(0), "recent:0"),
        (Recent(2), "recent:2"),
        (Recent(12), "recent:12"),
        (Quit, "quit"),
    ];
    for (id, key) in cases {
        assert_eq!(id.key(), key);
        assert_eq!(TrayItemId::parse(key), Some(id), "round-trip {key}");
    }
    for bad in [
        "",
        "SHOW",
        "Save",
        "save ",
        "star-save",
        "recent",
        "recent:",
        "recent:-1",
        "recent:x",
        "recent:1.0",
        "quit ",
        "unknown",
        "recent: 1",
        "Show",
    ] {
        assert_eq!(TrayItemId::parse(bad), None, "{bad:?} must not parse");
    }

    // Canonical ids line up with TrayView::recent order and enabled state.
    let rows = vec![
        snap(1, FILE, 1_000, "one", "manual"),
        snap(2, FILE, 2_000, "two", "manual"),
        snap(3, FILE, 3_000, "three", "manual"),
        snap(4, FILE, 4_000, "four", "manual"),
    ];
    let view = build_tray_view(Some(&active(FILE, true)), &rows, 3);
    let ids = view.item_ids();
    assert_eq!(
        ids,
        vec![Show, Save, StarSave, Recent(0), Recent(1), Recent(2), Quit]
    );
    for (index, item) in view.recent.iter().enumerate() {
        let id = TrayItemId::parse(&format!("recent:{index}")).unwrap();
        assert_eq!(id, Recent(index));
        assert!(view.item_enabled(&id));
        assert_eq!(item.snapshot_id, 4 - index as i64);
    }
    assert!(!view.item_enabled(&Recent(3)));
    assert!(view.item_enabled(&Show) && view.item_enabled(&Quit));

    // Disabled save items for a vault-only profile.
    let view = build_tray_view(Some(&active(FILE, false)), &rows, 3);
    assert!(!view.item_enabled(&Save));
    assert!(!view.item_enabled(&StarSave));
    assert!(view.item_enabled(&Show) && view.item_enabled(&Quit));
    assert!(view.item_enabled(&Recent(0)));
}

#[test]
fn format_hhmm_utc_wraps_day_boundaries() {
    let cases = [
        (0, "00:00"),
        (59, "00:00"),
        (60, "00:01"),
        (3_599, "00:59"),
        (3_600, "01:00"),
        (43_200, "12:00"),
        (86_399, "23:59"),
        (86_400, "00:00"),
        (86_460, "00:01"),
        (1_700_000_000, "22:13"),
        (1_700_000_000 + 86_400, "22:13"),
        (-1, "23:59"),
        (-60, "23:59"),
        (-86_400, "00:00"),
    ];
    for (secs, expected) in cases {
        assert_eq!(format_hhmm_utc(secs), expected, "secs={secs}");
    }
}

// ===========================================================================
// 5. Auto-start value / single-instance names / log redaction
// ===========================================================================

#[test]
fn autostart_value_name_and_quoted_command() {
    assert_eq!(AUTOSTART_VALUE_NAME, "GraceVault");
    assert_eq!(
        AUTOSTART_RUN_KEY,
        r"Software\Microsoft\Windows\CurrentVersion\Run"
    );

    // Spaces: the whole exe path is wrapped in double quotes.
    let spaced = Path::new(r"C:\Program Files\GraceVault\gracevault.exe");
    assert_eq!(
        autostart_command(spaced),
        r#""C:\Program Files\GraceVault\gracevault.exe""#
    );

    // Chinese directories + spaces are preserved verbatim inside the quotes.
    let chinese = Path::new(r"D:\游戏\法环 存档助手\gracevault.exe");
    let command = autostart_command(chinese);
    assert_eq!(command, "\"D:\\游戏\\法环 存档助手\\gracevault.exe\"");
    assert!(command.starts_with('"') && command.ends_with('"'));
    assert_eq!(command.trim_matches('"'), chinese.to_string_lossy());
    assert!(command.contains("法环 存档助手"));

    // Even a path without spaces/Chinese is quoted (stable Run value).
    let plain = Path::new(r"C:\GV\gv.exe");
    assert_eq!(autostart_command(plain), r#""C:\GV\gv.exe""#);

    // Empty path → empty command (callers must reject before writing).
    assert_eq!(autostart_command(Path::new("")), "");
    // Unicode path with emoji / non-ASCII characters survives.
    let mixed = Path::new(r"E:\Save 助手 λ\gracevault.exe");
    assert_eq!(
        autostart_command(mixed),
        "\"E:\\Save 助手 λ\\gracevault.exe\""
    );
}

#[test]
fn instance_names_default_and_test_namespace() {
    let names = default_instance_names();
    assert_eq!(names.mutex, r"Local\GraceVault.SingleInstance.v1");
    assert_eq!(names.wake_event, r"Local\GraceVault.SecondLaunch.v1");
    assert_eq!(names.mutex, DEFAULT_INSTANCE_MUTEX);
    assert_eq!(names.wake_event, DEFAULT_INSTANCE_EVENT);
    assert_ne!(names.mutex, names.wake_event);
    assert_eq!(default_instance_names(), names, "deterministic defaults");
    assert_eq!(
        InstanceNames::new("m", "e"),
        InstanceNames {
            mutex: "m".to_string(),
            wake_event: "e".to_string(),
        }
    );

    // Test namespace: same shape, under `.Test.`, never the production names.
    let test = test_instance_names("b4-123-7");
    assert_eq!(
        test.mutex,
        r"Local\GraceVault.Test.b4-123-7.SingleInstance.v1"
    );
    assert_eq!(
        test.wake_event,
        r"Local\GraceVault.Test.b4-123-7.SecondLaunch.v1"
    );
    assert!(test.mutex.starts_with(r"Local\GraceVault.Test."));
    assert!(test.wake_event.starts_with(r"Local\GraceVault.Test."));
    assert_ne!(test.mutex, names.mutex);
    assert_ne!(test.wake_event, names.wake_event);
    assert_ne!(test.mutex, test.wake_event);
    assert_ne!(test_instance_names("a"), test_instance_names("b"));
    assert_eq!(test_instance_names("a"), test_instance_names("a"));

    // Tags are sanitized: trimmed, illegal characters → `_`, max 48 chars.
    let weird = test_instance_names(" a b\\c/d:e ");
    assert_eq!(
        weird.mutex,
        r"Local\GraceVault.Test.a_b_c_d_e.SingleInstance.v1"
    );
    assert_eq!(weird, test_instance_names("a b\\c/d:e"));
    assert_eq!(
        test_instance_names("").mutex,
        r"Local\GraceVault.Test.default.SingleInstance.v1"
    );
    assert_eq!(
        test_instance_names("   ").wake_event,
        r"Local\GraceVault.Test.default.SecondLaunch.v1"
    );
    let long = test_instance_names(&"x".repeat(200));
    assert_eq!(
        long.mutex,
        format!(
            r"Local\GraceVault.Test.{}.SingleInstance.v1",
            "x".repeat(48)
        )
    );
    // A tag cannot break out of the `.Test.` namespace.
    let sneaky = test_instance_names(r"..\GraceVault.SingleInstance");
    assert!(sneaky.mutex.starts_with(r"Local\GraceVault.Test."));
    assert!(!sneaky.mutex.contains(r"..\"));
    assert!(!sneaky.mutex.contains(r"\.Test."));
}

#[test]
fn redact_steam_id_only_keeps_last_four() {
    let redacted = redact_steam_id(SID);
    assert_eq!(redacted, "…4970");
    assert!(redacted.ends_with("4970"));
    assert!(!redacted.contains(SID), "full SteamID must not appear");
    assert!(!redacted.contains("7656119833095"), "prefix must not leak");
    assert_eq!(redacted.chars().filter(|c| c.is_ascii_digit()).count(), 4);

    assert_eq!(redact_steam_id("123456789"), "…6789");
    assert_eq!(redact_steam_id("12345"), "…2345");
    assert_eq!(redact_steam_id("abcde"), "…bcde");
    assert_eq!(redact_steam_id("  76561198330954970  "), "…4970");

    // Short ids are fully masked (never echoed).
    for short in ["1", "12", "123", "1234", "abcd"] {
        let masked = redact_steam_id(short);
        assert_eq!(masked, "****", "short id {short:?}");
        assert!(!masked.contains(short));
    }
    assert_eq!(redact_steam_id(""), "");
    assert_eq!(redact_steam_id("   "), "");

    // The redaction is only the tail; the input is never returned unchanged.
    for id in [
        "76561198330954970",
        "76561198000000001",
        "12345678901234567",
    ] {
        let redacted = redact_steam_id(id);
        assert_ne!(redacted, id);
        assert!(!redacted.contains(id));
        assert_eq!(redacted.chars().count(), 5, "… + last 4 chars");
    }
}

#[test]
fn log_profile_label_hides_full_steam_id() {
    let label = log_profile_label("ER0000.sl2", SID);
    assert_eq!(label, "ER0000.sl2（SteamID …4970）");
    assert!(label.starts_with("ER0000.sl2"));
    assert!(!label.contains(SID));
    assert!(!label.contains("7656119833095"));
    assert!(label.contains("…4970"));

    assert_eq!(log_profile_label("ER0001.sl2", ""), "ER0001.sl2");
    assert_eq!(log_profile_label("", SID), "SteamID …4970");
    assert_eq!(log_profile_label("  ", "  "), "");
    assert_eq!(
        log_profile_label("er0000.sl2", "1234"),
        "er0000.sl2（SteamID ****）"
    );
}

// ===========================================================================
// 6. Service sandbox + single-field settings methods
// ===========================================================================

fn base_tmp() -> PathBuf {
    let base = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("target")
        .join("test-tmp");
    fs::create_dir_all(&base).expect("create target/test-tmp");
    base
}

fn clear_readonly_tree(path: &Path) {
    if let Ok(meta) = fs::metadata(path) {
        let mut perms = meta.permissions();
        if perms.readonly() {
            perms.set_readonly(false);
            let _ = fs::set_permissions(path, perms);
        }
        if meta.is_dir() {
            if let Ok(entries) = fs::read_dir(path) {
                for entry in entries.flatten() {
                    clear_readonly_tree(&entry.path());
                }
            }
        }
    }
}

/// Non-default settings used to prove the single-field methods touch only their
/// own field and never reset hotkeys / auto_start / auto-backup fields.
fn custom_settings() -> AppSettings {
    AppSettings {
        auto_backup_enabled: false,
        interval_minutes: 17,
        max_keep: 20,
        close_behavior: "ask".to_string(),
        auto_start: true,
        hotkey_save: "Ctrl+F6".to_string(),
        hotkey_star_save: "Shift+F6".to_string(),
        hotkey_restore: "F7".to_string(),
        hotkey_toggle_window: "Alt+W".to_string(),
        game_launch_path: r"D:\Games\Elden Ring\Game\eldenring.exe".to_string(),
        sound_enabled: false,
    }
}

/// `AppSettings` has no `PartialEq`; compare the full serialized value so any
/// accidental change to any field is caught.
fn settings_json(settings: &AppSettings) -> serde_json::Value {
    serde_json::to_value(settings).expect("AppSettings serializes")
}

fn row_ids(rows: &[SnapshotRecord]) -> Vec<i64> {
    let mut ids: Vec<i64> = rows.iter().map(|row| row.id).collect();
    ids.sort_unstable();
    ids
}

struct Sandbox {
    root: PathBuf,
    vault_dir: PathBuf,
    clock: FakeClock,
    config: ServiceConfig,
    svc: Option<AppService>,
}

impl Sandbox {
    fn new(tag: &str) -> Self {
        let n = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
        let root = base_tmp().join(format!("desktop-b4-{tag}-{}-{n}", std::process::id()));
        if root.exists() {
            clear_readonly_tree(&root);
            let _ = fs::remove_dir_all(&root);
        }
        let vault_dir = root.join("vault");
        let save_root = root.join("EldenRing");
        fs::create_dir_all(&vault_dir).expect("create vault dir");
        fs::create_dir_all(&save_root).expect("create save root");
        let clock = FakeClock::new(T0_SECS);
        let config = ServiceConfig::sandbox(&vault_dir, &save_root);
        let svc = AppService::open_with_clock(config.clone(), Arc::new(clock.clone()))
            .expect("open service");
        Self {
            root,
            vault_dir,
            clock,
            config,
            svc: Some(svc),
        }
    }

    fn svc(&self) -> &AppService {
        self.svc.as_ref().expect("service is open")
    }

    /// Close and reopen the service on the same sandbox vault (persistence check).
    fn reopen(&mut self) {
        self.svc.take();
        self.svc = Some(
            AppService::open_with_clock(self.config.clone(), Arc::new(self.clock.clone()))
                .expect("reopen service"),
        );
    }

    fn key() -> ProfileKey {
        ProfileKey::new(SID, FILE)
    }

    /// Short-lived auxiliary `Vault` connection on the same vault for direct
    /// seeding/reading. Never used while a service call is in flight.
    fn with_vault<R>(&self, f: impl FnOnce(&Vault) -> R) -> R {
        let vault = Vault::open_with_clock(&self.vault_dir, Arc::new(self.clock.clone()))
            .expect("aux vault open");
        let out = f(&vault);
        drop(vault);
        out
    }

    /// Seed settings straight into storage (bypassing `apply_settings` prune
    /// planning), used to create a vault that legitimately has an overage.
    fn save_settings_direct(&self, settings: &AppSettings) {
        self.with_vault(|vault| vault.save_settings(settings).expect("seed settings"));
    }

    fn seed_snapshot(
        &self,
        key: &ProfileKey,
        title: &str,
        category: &str,
        starred: bool,
        bytes: &[u8],
    ) -> SnapshotRecord {
        self.with_vault(|vault| {
            vault
                .create_snapshot(
                    &key.steam_id,
                    &key.filename,
                    title,
                    category,
                    starred,
                    bytes,
                    &SaveMetadata::default(),
                    None,
                    false,
                )
                .expect("seed create_snapshot")
                .expect("seed snapshot created")
        })
    }

    fn all_rows(&self, key: &ProfileKey) -> Vec<SnapshotRecord> {
        self.with_vault(|vault| {
            vault
                .list_snapshots(&key.steam_id, &key.filename)
                .expect("list snapshots")
        })
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        self.svc.take();
        clear_readonly_tree(&self.root);
        let _ = fs::remove_dir_all(&self.root);
    }
}

#[test]
fn service_set_close_behavior_only_persists_only_that_field() {
    let mut sb = Sandbox::new("close-only-fields");
    let custom = custom_settings();
    sb.svc()
        .apply_settings(&custom, false)
        .expect("seed custom settings");
    let _ = sb.svc().drain_events();
    assert_eq!(
        settings_json(&sb.svc().settings().unwrap()),
        settings_json(&custom)
    );
    let sv0 = sb.svc().state_version();

    let updated = sb
        .svc()
        .set_close_behavior_only("tray")
        .expect("set close behavior");
    let mut expected = custom.clone();
    expected.close_behavior = "tray".to_string();
    assert_eq!(settings_json(&updated), settings_json(&expected));
    // Every other field is explicitly untouched.
    assert!(!updated.auto_backup_enabled);
    assert_eq!(updated.interval_minutes, 17);
    assert_eq!(updated.max_keep, 20);
    assert!(updated.auto_start);
    assert_eq!(updated.hotkey_save, "Ctrl+F6");
    assert_eq!(updated.hotkey_star_save, "Shift+F6");
    assert_eq!(updated.hotkey_restore, "F7");
    assert_eq!(updated.hotkey_toggle_window, "Alt+W");
    assert_eq!(
        updated.game_launch_path,
        r"D:\Games\Elden Ring\Game\eldenring.exe"
    );
    assert!(!updated.sound_enabled);

    // Same convention as apply_settings: bump state_version + SettingsChanged.
    assert_eq!(sb.svc().state_version(), sv0 + 1);
    assert_eq!(
        sb.svc().drain_events(),
        vec![ServiceEvent::SettingsChanged],
        "only SettingsChanged; no snapshot/profile events"
    );
    assert!(sb.svc().take_warnings().is_empty());
    assert_eq!(
        settings_json(&sb.svc().settings().unwrap()),
        settings_json(&expected)
    );

    // Persisted to disk: reopen the vault/service and read it back.
    sb.reopen();
    assert_eq!(
        settings_json(&sb.svc().settings().unwrap()),
        settings_json(&expected)
    );
    let _ = sb.svc().drain_events();

    // Trimmed / case-insensitive input is stored in canonical form, and each
    // successful change is a settings change (bump + event).
    let sv1 = sb.svc().state_version();
    let updated = sb.svc().set_close_behavior_only("  EXIT ").unwrap();
    assert_eq!(updated.close_behavior, "exit");
    assert_eq!(sb.svc().state_version(), sv1 + 1);
    assert_eq!(sb.svc().drain_events(), vec![ServiceEvent::SettingsChanged]);

    let updated = sb.svc().set_close_behavior_only("Ask").unwrap();
    assert_eq!(updated.close_behavior, "ask");
    let mut expected_ask = custom.clone();
    expected_ask.close_behavior = "ask".to_string();
    assert_eq!(settings_json(&updated), settings_json(&expected_ask));
    assert_eq!(sb.svc().drain_events(), vec![ServiceEvent::SettingsChanged]);

    sb.reopen();
    assert_eq!(
        settings_json(&sb.svc().settings().unwrap()),
        settings_json(&expected_ask)
    );
}

#[test]
fn service_set_close_behavior_only_rejects_invalid_input_and_changes_nothing() {
    let mut sb = Sandbox::new("close-only-invalid");
    let custom = custom_settings();
    sb.svc()
        .apply_settings(&custom, false)
        .expect("seed custom settings");
    let _ = sb.svc().drain_events();
    let before = settings_json(&custom);
    let sv0 = sb.svc().state_version();

    for bad in [
        "",
        "   ",
        "minimize",
        "quit",
        "always",
        "trayy",
        "ask|exit",
        "exit;",
        "最小化到托盘",
        "tray exit",
    ] {
        let err = sb
            .svc()
            .set_close_behavior_only(bad)
            .expect_err("invalid close behavior must be rejected");
        assert_eq!(err.kind, ErrorKind::SettingsInvalid, "bad input {bad:?}");
        assert!(
            err.message.contains("关闭行为无效"),
            "{bad:?}: {}",
            err.message
        );
        assert!(
            err.message.contains("ask")
                && err.message.contains("tray")
                && err.message.contains("exit"),
            "{bad:?}: {}",
            err.message
        );
        assert_eq!(
            sb.svc().state_version(),
            sv0,
            "no bump on failure ({bad:?})"
        );
        assert!(
            sb.svc().drain_events().is_empty(),
            "no events on failure ({bad:?})"
        );
        assert_eq!(
            settings_json(&sb.svc().settings().unwrap()),
            before,
            "settings unchanged on failure ({bad:?})"
        );
        assert!(
            sb.svc().take_warnings().is_empty(),
            "no warnings on failure ({bad:?})"
        );
    }

    // Nothing was persisted either: reopening still sees the old settings.
    sb.reopen();
    assert_eq!(settings_json(&sb.svc().settings().unwrap()), before);

    // And a valid call after the rejected attempts still works.
    sb.svc()
        .set_close_behavior_only("exit")
        .expect("valid value still accepted");
    assert_eq!(sb.svc().settings().unwrap().close_behavior, "exit");
}

#[test]
fn service_single_field_methods_never_prune_or_require_confirmation() {
    // Vault seeded with a real overage: `max_keep = 2` but 5 unstarred auto
    // snapshots exist (plus one manual + one starred, which are exempt). A full
    // `apply_settings` would demand prune confirmation; the single-field
    // methods must not.
    let sb = Sandbox::new("single-field-no-prune");
    let key = Sandbox::key();
    let other = ProfileKey::new(SID2, FILE2);

    let seeded = AppSettings {
        max_keep: 2,
        close_behavior: "ask".to_string(),
        auto_start: false,
        ..AppSettings::default()
    };
    sb.save_settings_direct(&seeded);
    for i in 0..5u8 {
        sb.seed_snapshot(&key, &format!("auto-{i}"), "auto", false, &[0xA0 + i; 128]);
    }
    let manual = sb.seed_snapshot(&key, "manual", "manual", false, &[0xB0; 128]);
    let starred = sb.seed_snapshot(&key, "starred auto", "auto", true, &[0xB1; 128]);
    let other_row = sb.seed_snapshot(&other, "other auto", "auto", false, &[0xC0; 128]);
    let _ = sb.svc().drain_events();
    let sv0 = sb.svc().state_version();
    assert!(sb.svc().take_warnings().is_empty());

    let preview = sb.svc().preview_settings(&sb.svc().settings().unwrap());
    assert_eq!(
        preview.total_prune, 3,
        "overage exists before the calls: {preview:?}"
    );
    assert!(preview.errors.is_empty(), "{:?}", preview.errors);
    let before = sb.all_rows(&key);
    assert_eq!(before.len(), 7);

    // 1) close_behavior only: succeeds with no confirmation and prunes nothing.
    let updated = sb
        .svc()
        .set_close_behavior_only("tray")
        .expect("must not require prune confirmation");
    assert_eq!(updated.close_behavior, "tray");
    assert_eq!(updated.max_keep, 2, "max_keep stays as configured");
    assert_eq!(sb.svc().state_version(), sv0 + 1);
    assert_eq!(sb.svc().drain_events(), vec![ServiceEvent::SettingsChanged]);
    assert!(sb.svc().take_warnings().is_empty());
    assert_eq!(
        row_ids(&sb.all_rows(&key)),
        row_ids(&before),
        "no snapshot may be pruned"
    );
    assert_eq!(
        row_ids(&sb.all_rows(&other)),
        vec![other_row.id],
        "other profile untouched"
    );
    let preview = sb.svc().preview_settings(&updated);
    assert_eq!(
        preview.total_prune, 3,
        "the overage is still pending after close_behavior: {preview:?}"
    );

    // 2) auto_start only: same — no confirmation, no pruning.
    let updated = sb
        .svc()
        .set_auto_start_only(true)
        .expect("must not require prune confirmation");
    assert!(updated.auto_start);
    assert_eq!(updated.max_keep, 2);
    assert_eq!(updated.close_behavior, "tray");
    assert_eq!(sb.svc().state_version(), sv0 + 2);
    assert_eq!(sb.svc().drain_events(), vec![ServiceEvent::SettingsChanged]);
    assert!(sb.svc().take_warnings().is_empty());
    assert_eq!(
        row_ids(&sb.all_rows(&key)),
        row_ids(&before),
        "still no pruning"
    );
    let preview = sb.svc().preview_settings(&updated);
    assert_eq!(
        preview.total_prune, 3,
        "the overage is still pending after auto_start: {preview:?}"
    );

    // Reopen: settings persisted, rows untouched.
    let mut sb = sb;
    sb.reopen();
    let persisted = sb.svc().settings().unwrap();
    assert_eq!(persisted.close_behavior, "tray");
    assert!(persisted.auto_start);
    assert_eq!(persisted.max_keep, 2);
    assert_eq!(row_ids(&sb.all_rows(&key)), row_ids(&before));
    let _ = sb.svc().drain_events();

    // 3) Existing `apply_settings` semantics are unchanged: it still requires
    //    prune confirmation, and still prunes only after confirmation.
    let draft = sb.svc().settings().unwrap();
    let err = sb
        .svc()
        .apply_settings(&draft, false)
        .expect_err("apply_settings must still require prune confirmation");
    assert_eq!(
        err.kind,
        ErrorKind::PruneConfirmationRequired,
        "{}",
        err.message
    );
    assert_eq!(
        row_ids(&sb.all_rows(&key)),
        row_ids(&before),
        "unconfirmed apply changes nothing"
    );
    let _ = sb.svc().drain_events();

    let outcome = sb
        .svc()
        .apply_settings(&draft, true)
        .expect("confirmed apply succeeds");
    assert_eq!(outcome.pruned.len(), 1);
    assert_eq!(outcome.pruned[0].removed, 3);
    assert_eq!(outcome.settings.close_behavior, "tray");
    assert!(outcome.settings.auto_start);
    let after = sb.all_rows(&key);
    assert_eq!(after.len(), 4, "5 autos → 2 kept; manual + starred exempt");
    let ids = row_ids(&after);
    assert!(ids.contains(&manual.id), "manual snapshot must survive");
    assert!(
        ids.contains(&starred.id),
        "starred auto snapshot must survive"
    );
    assert_eq!(
        row_ids(&sb.all_rows(&other)),
        vec![other_row.id],
        "other profile untouched by prune"
    );
}

#[test]
fn service_set_auto_start_only_persists_only_that_field() {
    let mut sb = Sandbox::new("autostart-only-fields");
    let custom = custom_settings(); // auto_start = true
    sb.svc()
        .apply_settings(&custom, false)
        .expect("seed custom settings");
    let _ = sb.svc().drain_events();
    let sv0 = sb.svc().state_version();
    assert!(sb.svc().settings().unwrap().auto_start);

    let updated = sb
        .svc()
        .set_auto_start_only(false)
        .expect("disable auto_start");
    let mut expected = custom.clone();
    expected.auto_start = false;
    assert_eq!(settings_json(&updated), settings_json(&expected));
    assert_eq!(updated.close_behavior, "ask");
    assert!(!updated.auto_backup_enabled);
    assert_eq!(updated.interval_minutes, 17);
    assert_eq!(updated.max_keep, 20);
    assert_eq!(updated.hotkey_save, "Ctrl+F6");
    assert_eq!(updated.hotkey_star_save, "Shift+F6");
    assert_eq!(updated.hotkey_restore, "F7");
    assert_eq!(updated.hotkey_toggle_window, "Alt+W");
    assert!(!updated.sound_enabled);
    assert_eq!(sb.svc().state_version(), sv0 + 1);
    assert_eq!(sb.svc().drain_events(), vec![ServiceEvent::SettingsChanged]);
    assert!(sb.svc().take_warnings().is_empty());

    // Idempotent: setting the same value again still persists (no error), and
    // the state stays exactly as expected.
    let updated = sb.svc().set_auto_start_only(false).unwrap();
    assert!(!updated.auto_start);
    assert_eq!(settings_json(&updated), settings_json(&expected));
    assert_eq!(sb.svc().state_version(), sv0 + 2);
    assert_eq!(sb.svc().drain_events(), vec![ServiceEvent::SettingsChanged]);

    // Persisted across reopen; re-enabling touches only auto_start.
    sb.reopen();
    assert_eq!(
        settings_json(&sb.svc().settings().unwrap()),
        settings_json(&expected)
    );
    let _ = sb.svc().drain_events();

    let updated = sb
        .svc()
        .set_auto_start_only(true)
        .expect("re-enable auto_start");
    assert_eq!(settings_json(&updated), settings_json(&custom));
    assert_eq!(sb.svc().drain_events(), vec![ServiceEvent::SettingsChanged]);
    sb.reopen();
    assert_eq!(
        settings_json(&sb.svc().settings().unwrap()),
        settings_json(&custom)
    );
}

#[test]
fn service_single_field_methods_on_a_fresh_vault_keep_defaults() {
    let mut sb = Sandbox::new("single-field-fresh");
    let defaults = AppSettings::default();
    assert_eq!(
        settings_json(&sb.svc().settings().unwrap()),
        settings_json(&defaults)
    );
    assert_eq!(defaults.close_behavior, "ask");
    assert!(!defaults.auto_start);
    let sv0 = sb.svc().state_version();
    let _ = sb.svc().drain_events();

    // First-ever save via the narrow method: every other field stays default.
    let updated = sb
        .svc()
        .set_close_behavior_only("exit")
        .expect("set close behavior");
    let mut expected = defaults.clone();
    expected.close_behavior = "exit".to_string();
    assert_eq!(settings_json(&updated), settings_json(&expected));
    // D5 defaults are not overwritten by the narrow close-behavior method.
    assert_eq!(updated.hotkey_save, "F8");
    assert_eq!(updated.hotkey_star_save, "Shift+F8");
    assert_eq!(updated.hotkey_restore, "F9");
    assert_eq!(updated.hotkey_toggle_window, "Alt+E");
    assert!(updated.auto_backup_enabled);
    assert_eq!(updated.interval_minutes, 10);
    assert_eq!(updated.max_keep, 30);
    assert!(!updated.auto_start);
    assert!(updated.sound_enabled);
    assert_eq!(updated.game_launch_path, "");
    assert_eq!(sb.svc().state_version(), sv0 + 1);
    assert_eq!(sb.svc().drain_events(), vec![ServiceEvent::SettingsChanged]);

    sb.reopen();
    let updated = sb
        .svc()
        .set_auto_start_only(true)
        .expect("enable auto_start");
    let mut expected = defaults.clone();
    expected.close_behavior = "exit".to_string();
    expected.auto_start = true;
    assert_eq!(settings_json(&updated), settings_json(&expected));
    assert_eq!(
        updated.close_behavior, "exit",
        "auto_start-only must not reset close_behavior"
    );
    assert_eq!(updated.hotkey_save, "F8");
    assert_eq!(updated.hotkey_star_save, "Shift+F8");
    assert_eq!(updated.hotkey_restore, "F9");
    assert_eq!(updated.hotkey_toggle_window, "Alt+E");
    assert_eq!(sb.svc().drain_events(), vec![ServiceEvent::SettingsChanged]);

    sb.reopen();
    assert_eq!(
        settings_json(&sb.svc().settings().unwrap()),
        settings_json(&expected)
    );
}

#[test]
fn service_apply_settings_semantics_are_unchanged() {
    let sb = Sandbox::new("apply-unchanged");
    let sv0 = sb.svc().state_version();

    // apply_settings still validates close_behavior itself and changes nothing on error.
    let mut bad = AppSettings::default();
    bad.close_behavior = "minimize".to_string();
    let err = sb
        .svc()
        .apply_settings(&bad, false)
        .expect_err("apply_settings must still validate close_behavior");
    assert_eq!(err.kind, ErrorKind::SettingsInvalid);
    assert!(err.message.contains("关闭行为无效"), "{}", err.message);
    assert_eq!(sb.svc().state_version(), sv0, "failed apply must not bump");
    assert!(sb.svc().drain_events().is_empty());
    assert_eq!(
        settings_json(&sb.svc().settings().unwrap()),
        settings_json(&AppSettings::default()),
        "failed apply must not change anything"
    );

    // A valid full apply still bumps once and emits SettingsChanged.
    let mut ok = AppSettings::default();
    ok.close_behavior = "tray".to_string();
    let outcome = sb.svc().apply_settings(&ok, false).expect("valid apply");
    assert_eq!(outcome.settings.close_behavior, "tray");
    assert_eq!(outcome.state_version, sv0 + 1);
    assert_eq!(sb.svc().drain_events(), vec![ServiceEvent::SettingsChanged]);

    // The narrow method can set the same field back without touching anything else.
    let updated = sb.svc().set_close_behavior_only("ask").unwrap();
    assert_eq!(
        settings_json(&updated),
        settings_json(&AppSettings::default())
    );
    assert_eq!(sb.svc().drain_events(), vec![ServiceEvent::SettingsChanged]);
}
