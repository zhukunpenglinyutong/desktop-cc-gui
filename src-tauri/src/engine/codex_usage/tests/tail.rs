use super::*;

use std::io::Write;

fn record_line(input: i64, output: i64, total: i64) -> String {
    format!(
        "{}\n",
        serde_json::json!({
            "timestamp": "2026-09-11T01:00:00Z",
            "type": "token_usage_record",
            "payload": {
                "thread_id": T1,
                "usage": {
                    "input_tokens": input,
                    "cached_input_tokens": 400,
                    "cache_write_input_tokens": 500,
                    "output_tokens": output,
                    "total_tokens": total,
                },
                "turn_token_usage": { "input_tokens": input, "output_tokens": output },
            },
        })
    )
}

fn token_count_line(input: i64, output: i64, total: i64, window: i64) -> String {
    format!(
        "{}\n",
        serde_json::json!({
            "timestamp": "2026-09-11T01:00:00Z",
            "type": "event_msg",
            "payload": {
                "type": "token_count",
                "info": {
                    "total_token_usage": { "input_tokens": 900, "output_tokens": 900 },
                    "last_token_usage": {
                        "input_tokens": input,
                        "output_tokens": output,
                        "total_tokens": total,
                    },
                    "model_context_window": window,
                },
            },
        })
    )
}

/// A tail over a rollout file the test appends to, like the CLI does.
fn tail_over(dir: &Path, thread_id: &str) -> (UsageTail, PathBuf) {
    let day = dir.join("sessions").join("2026").join("09").join("11");
    std::fs::create_dir_all(&day).unwrap();
    let path = day.join(format!("rollout-2026-09-11T01-00-00-{thread_id}.jsonl"));
    std::fs::File::create(&path).unwrap();
    let tail = UsageTail::open_in(dir, thread_id).expect("tail opens");
    (tail, path)
}

fn append(path: &Path, text: &str) {
    let mut file = std::fs::OpenOptions::new().append(true).open(path).unwrap();
    file.write_all(text.as_bytes()).unwrap();
    file.flush().unwrap();
}

#[test]
fn response_ids_reach_the_live_step_reducer() {
    let dir = scratch("responses");
    let (mut tail, path) = tail_over(&dir, T1);
    for (id, output) in [("a", 9), ("b", 20), ("a", 10)] {
        let mut record: Value = serde_json::from_str(&record_line(1000, output, 1000 + output)).unwrap();
        record["payload"]["response_id"] = Value::from(id);
        append(&path, &format!("{record}\n"));
    }
    let reports = tail.poll();
    assert_eq!(reports.len(), 3);
    assert_eq!(reports[0]["usage_step_id"], "a");
    assert_eq!(reports[1]["usage_step_id"], "b");
    assert_eq!(reports[2]["usage_step_id"], "a");
    drop(tail);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn each_response_record_is_reported_once() {
    let dir = scratch("records");
    let (mut tail, path) = tail_over(&dir, T1);
    assert!(tail.poll().is_empty(), "nothing yet");

    append(&path, &record_line(1000, 40, 1040));
    append(&path, &record_line(2000, 60, 2060));
    let polled = tail.poll();
    assert_eq!(polled.len(), 2, "one report per response");
    assert_eq!(polled[0]["input_tokens"], 1000);
    assert_eq!(polled[0]["cached_input_tokens"], 400);
    assert_eq!(polled[0]["cache_write_input_tokens"], 500);
    assert_eq!(polled[1]["output_tokens"], 60);
    assert!(tail.poll().is_empty(), "already read");
    std::fs::remove_dir_all(&dir).ok();
}

/// `codex exec resume` appends to the rollout the thread wrote the first
/// time, so the file already holds every past response. One real thread's
/// 47 MB rollout carried 771 records summing to 102M tokens; reading from
/// byte 0 ledgered all of them again on every launch.
#[test]
fn history_already_in_the_rollout_is_not_reported() {
    let dir = scratch("resume");
    let day = dir.join("sessions").join("2026").join("09").join("11");
    std::fs::create_dir_all(&day).unwrap();
    let path = day.join(format!("rollout-2026-09-11T01-00-00-{T4}.jsonl"));
    std::fs::write(
        &path,
        format!(
            "{}{}",
            record_line(9_000, 500, 9_500),
            record_line(8_000, 400, 8_400)
        ),
    )
    .unwrap();

    let mut tail = UsageTail::open_in(&dir, T4).expect("tail opens");
    assert!(
        tail.poll().is_empty(),
        "earlier turns are not this run's usage"
    );

    append(&path, &record_line(1_000, 40, 1_040));
    let polled = tail.poll();
    assert_eq!(polled.len(), 1, "only what was appended after open");
    assert_eq!(polled[0]["input_tokens"], 1_000);
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn adjacent_counts_repair_only_their_own_unmeasured_response() {
    let dir = scratch("missing-response");
    let (mut tail, path) = tail_over(&dir, T1);
    let record = |id| format!("{}\n", serde_json::json!({
        "type":"token_usage_record","payload":{"response_id":id,"turn_id":"t"}
    }));
    append(&path, &record("a"));
    append(&path, &token_count_line(100, 10, 110, 1000));
    append(&path, &token_count_line(100, 10, 110, 1000));
    append(&path, &record("b"));
    let reports = tail.poll();
    assert_eq!(reports.len(), 2);
    assert_eq!(reports[0]["usage_step_id"], "a");
    assert_eq!(reports[0]["output_tokens"], 10);
    assert_eq!(reports[1]["usage_step_id"], "b");
    assert!(!has_response_counters(&reports[1]));
    append(&path, &token_count_line(100, 20, 120, 0));
    let reports = tail.poll();
    assert_eq!(reports.len(), 1);
    assert_eq!(reports[0]["usage_step_id"], "b");
    assert_eq!(reports[0]["output_tokens"], 20);
    assert_eq!(reports[0]["model_context_window"], 1000);
    append(&path, &record("c"));
    append(&path, "{\"type\":\"event_msg\",\"payload\":{\"type\":\"task_complete\"}}\n");
    append(&path, &token_count_line(100, 30, 130, 1000));
    let reports = tail.poll();
    assert_eq!(reports.len(), 1);
    assert!(!has_response_counters(&reports[0]));
    drop(tail);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn repeated_token_counts_do_not_become_reports() {
    let dir = scratch("counts");
    let (mut tail, path) = tail_over(&dir, T2);
    append(&path, &token_count_line(500, 10, 510, 258_400));
    append(&path, &token_count_line(500, 10, 510, 258_400));
    assert!(
        tail.poll().is_empty(),
        "token_count is a window update, not a report"
    );
    assert_eq!(tail.context_window, Some(258_400));
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn a_record_carries_the_window_and_a_half_written_line_waits() {
    let dir = scratch("window");
    let (mut tail, path) = tail_over(&dir, T3);
    append(&path, &token_count_line(1, 1, 2, 258_400));
    let line = record_line(700, 30, 730);
    append(&path, &line[..line.len() - 6]);
    assert!(tail.poll().is_empty(), "partial line is not a report");

    append(&path, &line[line.len() - 6..]);
    let polled = tail.poll();
    assert_eq!(polled.len(), 1);
    assert_eq!(polled[0]["total_tokens"], 730);
    assert_eq!(polled[0]["model_context_window"], 258_400);
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn following_token_count_attaches_one_million_window_without_double_billing() {
    let dir = scratch("million");
    let (mut tail, path) = tail_over(&dir, T_MILLION);
    append(&path, &record_line(89_000, 1_000, 90_000));
    append(&path, &token_count_line(89_000, 1_000, 90_000, 1_000_000));
    let reports = tail.poll();
    assert_eq!(reports.len(), 1);
    assert_eq!(reports[0]["model_context_window"], 1_000_000);
    assert!(tail.poll().is_empty());
    std::fs::remove_dir_all(&dir).ok();
}
