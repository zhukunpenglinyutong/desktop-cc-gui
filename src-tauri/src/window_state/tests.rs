use super::*;

fn monitor(x: i32, y: i32, width: u32, height: u32) -> Display {
    Display {
        area: Rect {
            x,
            y,
            width,
            height,
        },
        scale: 1.0,
    }
}

pub(super) fn state(width: u32, height: u32, x: i32, y: i32) -> SavedState {
    SavedState {
        width,
        height,
        x,
        y,
        scale_factor: 1.0,
        maximized: false,
        fullscreen: false,
    }
}

#[test]
fn restore_keeps_geometry_on_a_visible_monitor() {
    let monitors = [monitor(0, 0, 1920, 1080)];
    let saved = state(1600, 900, 100, 80);
    let resolution = resolve(Some(&saved), &monitors);
    assert_eq!(
        resolution.placement,
        Placement::Restore(Rect {
            x: 100,
            y: 80,
            width: 1600,
            height: 900
        })
    );
}

#[test]
fn restore_discards_geometry_on_a_disconnected_monitor() {
    // 保存位置在已拔掉的副屏上：只剩 1920×1080 主屏时不能恢复过去。
    let monitors = [monitor(0, 0, 1920, 1080)];
    let saved = state(1200, 800, 3000, 200);
    assert!(matches!(
        resolve(Some(&saved), &monitors).placement,
        Placement::Default { .. }
    ));
}

#[test]
fn restore_discards_geometry_when_no_monitor_information() {
    let saved = state(1200, 800, 0, 0);
    assert!(matches!(
        resolve(Some(&saved), &[]).placement,
        Placement::Default { .. }
    ));
}

#[test]
fn restore_clamps_oversized_window_to_the_work_area() {
    let monitors = [monitor(0, 0, 1920, 1040)];
    let saved = state(3000, 2000, 0, 0);
    let Placement::Restore(rect) = resolve(Some(&saved), &monitors).placement else {
        panic!("expected restore");
    };
    assert_eq!((rect.width, rect.height), (1920, 1040));
}

#[test]
fn default_size_shrinks_to_the_work_area() {
    // 1440×900 屏幕扣掉任务栏只剩 852 高：默认 900 高会压到任务栏下面。
    let monitors = [monitor(0, 0, 1440, 852)];
    assert_eq!(
        resolve(None, &monitors).placement,
        Placement::Default(Rect {
            x: 20,
            y: 0,
            width: 1400,
            height: 852
        })
    );
    // 大屏上保持默认尺寸，不放大，并居中。
    assert_eq!(
        resolve(None, &[monitor(0, 0, 2560, 1400)]).placement,
        Placement::Default(Rect {
            x: 580,
            y: 250,
            width: 1400,
            height: 900
        })
    );
}

#[test]
fn restore_raises_undersized_window_to_the_minimum() {
    let monitors = [monitor(0, 0, 1920, 1080)];
    let saved = state(320, 200, 10, 10);
    let Placement::Restore(rect) = resolve(Some(&saved), &monitors).placement else {
        panic!("expected restore");
    };
    assert_eq!((rect.width, rect.height), (900, 600));
}

#[test]
fn implausible_records_fall_back_to_default() {
    for saved in [
        state(0, 900, 0, 0),
        state(1400, 0, 0, 0),
        state(50_000, 900, 0, 0),
        state(1400, 900, 99_999, 0),
    ] {
        assert!(
            matches!(
                resolve(Some(&saved), &[monitor(0, 0, 1920, 1080)]).placement,
                Placement::Default { .. }
            ),
            "{saved:?}"
        );
    }
}

#[test]
fn maximized_never_overwrites_the_normal_geometry() {
    let previous = state(1200, 800, 50, 40);
    // 最大化期间的 inner_size 是整屏尺寸，位置也常变成 0,0。
    let next = state_after_event(&previous, (1920, 1040), (0, 0), true, false, 1.0);
    assert_eq!((next.width, next.height), (1200, 800));
    assert_eq!((next.x, next.y), (50, 40));
    assert!(next.maximized);
    // 取消最大化后恢复普通几何记录。
    let restored = state_after_event(&next, (1200, 800), (50, 40), false, false, 1.0);
    assert_eq!((restored.width, restored.height), (1200, 800));
    assert!(!restored.maximized);
}

#[test]
fn fullscreen_also_preserves_the_normal_geometry() {
    let previous = state(1400, 900, 10, 20);
    let next = state_after_event(&previous, (2560, 1440), (0, 0), false, true, 1.0);
    assert_eq!((next.width, next.height), (1400, 900));
    assert!(next.fullscreen);
}

#[test]
fn resolution_flags_round_trip_through_resolve() {
    let monitors = [monitor(0, 0, 1920, 1080)];
    let mut saved = state(1400, 900, 20, 30);
    saved.maximized = true;
    saved.fullscreen = false;
    let resolution = resolve(Some(&saved), &monitors);
    assert!(resolution.maximized);
    assert!(!resolution.fullscreen);
}

#[test]
fn minimum_size_follows_the_target_display_scale() {
    // 物理像素坐标（Windows）：主屏 150%，右侧副屏 100%。
    let displays = [
        display_from(monitor(0, 0, 2880, 1680).area, 1.5, false),
        display_from(monitor(2880, 0, 1920, 1040).area, 1.0, false),
    ];
    // 副屏上 1000×700 物理像素 = 1000×700 逻辑，高于最小值，原样恢复，
    // 不能按主屏倍数抬成 1350×900。
    let saved = state(1000, 700, 3000, 100);
    let Placement::Restore(rect) = resolve(Some(&saved), &displays).placement else {
        panic!("expected restore");
    };
    assert_eq!((rect.width, rect.height), (1000, 700));
    // 同样的物理尺寸在 150% 主屏上只有约 667×467 逻辑：按主屏倍数抬到最小值。
    let saved = state(1000, 700, 100, 100);
    let Placement::Restore(rect) = resolve(Some(&saved), &displays).placement else {
        panic!("expected restore");
    };
    assert_eq!((rect.width, rect.height), (1350, 900));
}

#[test]
fn default_size_scales_with_the_primary_display() {
    let displays = [
        display_from(monitor(0, 0, 2880, 1680).area, 1.5, false),
        display_from(monitor(2880, 0, 1920, 1040).area, 1.0, false),
    ];
    assert_eq!(
        resolve(None, &displays).placement,
        Placement::Default(Rect {
            x: 390,
            y: 165,
            width: 2100,
            height: 1350
        })
    );
}

#[test]
fn mac_mixed_dpi_restores_on_the_saved_display_in_points() {
    // MacBook 内建屏 2x（1728×1117 点）+ 右侧 1x 外接屏（1920×1080 点）。tauri 给的
    // 工作区是各屏按自己倍数换算的物理像素：内建屏宽 3456，外接屏从 1728 开始，
    // 两块屏的物理坐标互相重叠、对不齐。换回点坐标后才是统一的一张坐标纸。
    let displays = [
        display_from(
            Rect {
                x: 0,
                y: 0,
                width: 3456,
                height: 2234,
            },
            2.0,
            true,
        ),
        display_from(
            Rect {
                x: 1728,
                y: 0,
                width: 1920,
                height: 1080,
            },
            1.0,
            true,
        ),
    ];
    assert_eq!(
        displays[0].area,
        Rect {
            x: 0,
            y: 0,
            width: 1728,
            height: 1117
        }
    );
    assert_eq!(displays[0].scale, 1.0);
    // 内建屏（2x）上的窗口：测得的物理像素按窗口自己的倍数除回点。
    assert_eq!(
        to_record_units(
            Rect {
                x: 400,
                y: 200,
                width: 2800,
                height: 1800
            },
            2.0,
            true
        ),
        Rect {
            x: 200,
            y: 100,
            width: 1400,
            height: 900
        }
    );
    // 外接屏（1x）上的窗口：点坐标原样恢复，仍在外接屏上，尺寸不减半、不被
    // 抬到最小值。
    let measured = Rect {
        x: 1900,
        y: 100,
        width: 1600,
        height: 1000,
    };
    let window = to_record_units(measured, 1.0, true);
    let saved = state(window.width, window.height, window.x, window.y);
    let Placement::Restore(rect) = resolve(Some(&saved), &displays).placement else {
        panic!("expected restore");
    };
    assert_eq!(
        rect,
        Rect {
            x: 1900,
            y: 100,
            width: 1600,
            height: 1000
        }
    );
    assert_eq!(rect.intersection(&displays[0].area), (0, 1000));
    assert_eq!(rect.intersection(&displays[1].area), (1600, 980));
}

#[test]
fn invalid_scale_factor_does_not_break_unit_conversion() {
    let rect = Rect {
        x: 10,
        y: 20,
        width: 300,
        height: 400,
    };
    for scale in [0.0, -1.0, f64::NAN, f64::INFINITY] {
        assert_eq!(to_record_units(rect, scale, true), rect, "{scale}");
        assert_eq!(display_from(rect, scale, false).scale, 1.0, "{scale}");
    }
}
