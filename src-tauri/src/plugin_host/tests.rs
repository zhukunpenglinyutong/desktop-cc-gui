use super::sampling::{select_wechat_candidate, unsupported_platform_error};
use super::*;

fn bounds(width: u32, height: u32) -> PluginWindowBounds {
    PluginWindowBounds {
        x: 0,
        y: 0,
        width,
        height,
    }
}

#[test]
fn wechat_sampler_matches_executable_name_not_title_or_substring() {
    let selected = select_wechat_candidate([
        ("C:/Other/WeChatHelper.exe".to_string(), bounds(1400, 1000)),
        (
            "C:/Program Files/Tencent/Weixin.exe".to_string(),
            bounds(470, 350),
        ),
        (
            "C:/Program Files/Tencent/WEIXIN.EXE".to_string(),
            bounds(1000, 800),
        ),
    ])
    .unwrap();
    // On-disk casing is normalized to the SDK's literal union member.
    assert_eq!(selected.executable, "Weixin.exe");
    assert_eq!(selected.bounds, bounds(1000, 800));
}

#[test]
fn wechat_sampler_reports_not_found_for_no_usable_process_window() {
    let error = select_wechat_candidate([
        ("C:/Other/WeChat.exe".to_string(), bounds(200, 120)),
        ("C:/Other/not-wechat.exe".to_string(), bounds(1000, 800)),
    ])
    .unwrap_err();
    assert!(error.starts_with("NotFound:"), "{error}");
}

#[test]
fn window_bounds_validate_minimum_and_multi_monitor_visibility() {
    let monitors = [(-1920, 0, 1920, 1080), (0, 0, 2560, 1440)];
    assert!(validate_window_bounds_against_rects(
        PluginWindowBounds {
            x: -1800,
            y: 50,
            width: 800,
            height: 600
        },
        &monitors,
    )
    .is_ok());
    assert!(validate_window_bounds_against_rects(
        PluginWindowBounds {
            x: 10,
            y: 10,
            width: 639,
            height: 480
        },
        &monitors,
    )
    .is_err());
    assert!(validate_window_bounds_against_rects(
        PluginWindowBounds {
            x: 5000,
            y: 5000,
            width: 800,
            height: 600
        },
        &monitors,
    )
    .is_err());
}

#[test]
fn unsupported_error_is_explicit() {
    assert!(unsupported_platform_error().starts_with("Unsupported:"));
}

#[test]
fn chrome_correction_lands_outer_on_target_and_degrades_safely() {
    // Exact first pass (no chrome, or a platform where set_size is outer):
    // the correction is the identity and no second request is issued.
    assert_eq!(correct_for_chrome(980, 980), 980);
    // Windows client-area sizing: requesting 980 produced 994 (borders)
    // and 720 produced 758 (title bar) — the 2026-09-24 acceptance miss.
    // The second pass requests target minus the overshoot.
    assert_eq!(correct_for_chrome(980, 994), 966);
    assert_eq!(correct_for_chrome(720, 758), 682);
    // 125% DPI chrome (+18/+47 physical) corrects the same way.
    assert_eq!(correct_for_chrome(1225, 1243), 1207);
    assert_eq!(correct_for_chrome(900, 947), 853);
    // A degenerate measurement (chrome larger than the target) must never
    // reach the OS as a zero/underflowed size.
    assert_eq!(correct_for_chrome(100, 400), 100);
}

#[test]
fn host_grant_gate_rejects_missing_permission_and_disabled_plugins() {
    let empty = Vec::<String>::new();
    let error = require_permission("window-assistant", "host:models", true, &empty).unwrap_err();
    assert!(error.contains("host:models"), "{error}");
    let granted = vec!["host:models".to_string()];
    assert!(require_permission("window-assistant", "host:models", true, &granted).is_ok());
    let error = require_permission("window-assistant", "host:models", false, &granted).unwrap_err();
    assert!(error.contains("disabled"), "{error}");
}
