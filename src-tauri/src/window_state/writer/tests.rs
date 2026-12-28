use super::super::{read_at, tests::state};
use super::*;

#[test]
fn state_file_round_trips_and_recovers_from_corruption() {
    let dir = std::env::temp_dir().join(format!("ccgui-window-state-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("window-state.json");
    let saved = SavedState {
        width: 1600,
        height: 1000,
        x: -40,
        y: 60,
        scale_factor: 1.25,
        maximized: true,
        fullscreen: false,
    };
    write_at(&path, &saved);
    assert_eq!(read_at(&path), Some(saved));
    // 损坏文件按无记录处理，重新写回后恢复可用。
    std::fs::write(&path, "{not json").unwrap();
    assert_eq!(read_at(&path), None);
    let fallback = state(1400, 900, 0, 0);
    write_at(&path, &fallback);
    assert_eq!(read_at(&path), Some(fallback));
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn repeated_moves_restart_debounce_and_an_unchanged_sample_needs_no_write() {
    let now = Instant::now();
    let initial = state(900, 600, 0, 0);
    let mut pending = PendingWrite {
        state: initial.clone(),
        dirty: false,
        last_change: now,
    };
    assert!(!pending.ready(now + DEBOUNCE));
    pending.mark_dirty(now);
    let last_move = now + Duration::from_millis(400);
    pending.mark_dirty(last_move);
    assert!(!pending.ready(now + DEBOUNCE));
    assert!(pending.ready(last_move + DEBOUNCE));
    assert_eq!(pending.commit(&initial, initial.clone()), None);
    assert!(!pending.dirty);
}

#[test]
fn flush_retains_the_last_valid_geometry_after_a_late_sample_or_destruction() {
    let initial = state(900, 600, 0, 0);
    let moved = state(900, 600, 100, 100);
    let mut pending = PendingWrite {
        state: initial.clone(),
        dirty: true,
        last_change: Instant::now(),
    };
    assert_eq!(pending.commit(&initial, moved.clone()), Some(moved.clone()));
    pending.mark_dirty(Instant::now());
    assert_eq!(pending.commit(&initial, initial.clone()), None);
    assert!(pending.dirty);
    let final_state = state(1200, 700, 200, 150);
    assert_eq!(
        pending.flush(&moved, Some(final_state.clone())),
        final_state
    );
    assert!(!pending.dirty);
    assert_eq!(pending.flush(&moved, Some(initial)), final_state);
    assert_eq!(pending.flush(&final_state, None), final_state);
}
