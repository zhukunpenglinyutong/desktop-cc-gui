use super::*;
use crate::relay::agent::{redial_delay, redial_until_connected, CONNECT_TIMEOUT};
use crate::relay::session::queue_heartbeat;

/// A dial that fails must not end the session. It used to: the first
/// connect error called `give_up`, dropped `RelayState`, and left the
/// switch reading 连接中转 — a Cloudflare blip became a manual repair,
/// because nothing brought the tunnel back until the user toggled it.
#[tokio::test]
async fn a_failed_dial_is_retried_instead_of_ending_the_session() {
    let (stop_tx, mut stop) = watch::channel(false);
    let attempts = Arc::new(AtomicU64::new(0));
    let counted = Arc::clone(&attempts);
    let failures = Arc::new(Mutex::new(Vec::<(u32, String)>::new()));
    let reported = Arc::clone(&failures);
    // The second failure flips the switch off. A give-up implementation
    // would have returned after the first, so two attempts prove the retry.
    let dial = move || {
        let n = counted.fetch_add(1, Ordering::SeqCst) + 1;
        let stop = stop_tx.clone();
        async move {
            if n >= 2 {
                let _ = stop.send(true);
            }
            Err::<(), String>("cloudflare unavailable".into())
        }
    };

    let outcome = redial_until_connected(&mut stop, dial, |attempt, error| {
        reported.lock().push((attempt, error));
    })
    .await;

    assert!(outcome.is_none(), "only stop ends the loop");
    assert_eq!(
        attempts.load(Ordering::SeqCst),
        2,
        "the failed dial was retried"
    );
    assert_eq!(
        failures.lock().len(),
        2,
        "every failure reaches the settings card"
    );
}

/// Unattended machines are reachable by contract: with the switch on, a
/// Worker that stays down is retried for as long as it takes, and only the
/// switch itself ends the loop. Six consecutive failures used to be three
/// more than the old code survived.
#[tokio::test(start_paused = true)]
async fn a_worker_that_stays_down_is_retried_indefinitely() {
    let (stop_tx, mut stop) = watch::channel(false);
    let dialed = Arc::new(AtomicU64::new(0));
    let counted = Arc::clone(&dialed);
    let dial = move || {
        let attempt = counted.fetch_add(1, Ordering::SeqCst) + 1;
        let stop = stop_tx.clone();
        async move {
            if attempt >= 6 {
                let _ = stop.send(true);
            }
            Err::<(), String>(format!("cloudflare unavailable #{attempt}"))
        }
    };
    let reported = Arc::new(Mutex::new(Vec::<u32>::new()));
    let log = Arc::clone(&reported);

    let outcome = redial_until_connected(&mut stop, dial, move |attempt, error| {
        assert!(error.contains("cloudflare unavailable"));
        log.lock().push(attempt);
    })
    .await;

    assert!(outcome.is_none(), "only the switch ends the loop");
    assert_eq!(dialed.load(Ordering::SeqCst), 6, "every failure redialed");
    assert_eq!(
        reported.lock().as_slice(),
        &[1, 2, 3, 4, 5, 6],
        "the switch can show how many times it has tried"
    );
}

/// 无人值守 is what makes a relaunch dial: an address on file is not
/// enough, and the marker needs both halves of the address to be usable.
#[test]
fn autostart_follows_the_unattended_marker() {
    let mut settings = crate::settings::AppSettings::default();
    assert!(autostart_target(&settings).is_none(), "off until asked for");
    settings.web_relay_url = Some("https://relay.example".into());
    settings.web_relay_key = Some("KEY".into());
    assert!(
        autostart_target(&settings).is_none(),
        "an address alone is not a request to reconnect"
    );
    settings.web_relay_unattended = Some(true);
    assert_eq!(
        autostart_target(&settings),
        Some(("https://relay.example".to_string(), "KEY".to_string()))
    );
    settings.web_relay_unattended = Some(false);
    assert!(autostart_target(&settings).is_none(), "off stays off");

    settings.web_relay_unattended = Some(true);
    settings.web_relay_key = Some("   ".into());
    assert!(
        autostart_target(&settings).is_none(),
        "a blank key cannot dial"
    );
}

/// A dial that never answers must not park the agent task: the deadline
/// turns the hang into one reported failure and the loop redials.
#[tokio::test(start_paused = true)]
async fn a_hung_dial_times_out_and_is_retried() {
    let (stop_tx, mut stop) = watch::channel(false);
    let dialed = Arc::new(AtomicU64::new(0));
    let counted = Arc::clone(&dialed);
    let dial = move || {
        let attempt = counted.fetch_add(1, Ordering::SeqCst) + 1;
        let stop = stop_tx.clone();
        async move {
            if attempt >= 2 {
                let _ = stop.send(true);
            }
            // A half-open Worker: the handshake never answers.
            std::future::pending::<Result<(), String>>().await
        }
    };
    let failures = Arc::new(Mutex::new(Vec::<String>::new()));
    let reported = Arc::clone(&failures);

    let outcome = redial_until_connected(&mut stop, dial, move |_, error| {
        reported.lock().push(error);
    })
    .await;

    assert!(outcome.is_none(), "only stop ends the loop");
    assert_eq!(
        dialed.load(Ordering::SeqCst),
        2,
        "the timed-out dial was retried"
    );
    assert!(
        failures.lock()[0].contains("超时"),
        "the hang is reported as a timeout"
    );
}

/// The stop watch must win over a dial that never answers — otherwise
/// switching the relay off leaves the agent task parked in the handshake.
#[tokio::test(start_paused = true)]
async fn the_switch_cancels_a_hung_dial() {
    let (stop_tx, mut stop) = watch::channel(false);
    let dial = || std::future::pending::<Result<(), String>>();
    tokio::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_secs(5)).await;
        let _ = stop_tx.send(true);
    });

    let started = tokio::time::Instant::now();
    let outcome = redial_until_connected(&mut stop, dial, |_, _| {}).await;

    assert!(outcome.is_none(), "a stopped dial never publishes a socket");
    assert!(
        started.elapsed() < CONNECT_TIMEOUT,
        "the switch ended the dial long before the deadline"
    );
}

/// A handshake that completes as the switch flips must not be served:
/// the socket is dropped, not published.
#[tokio::test]
async fn a_socket_won_as_the_switch_flips_is_not_published() {
    let (stop_tx, mut stop) = watch::channel(false);
    let dial = move || {
        let stop = stop_tx.clone();
        async move {
            let _ = stop.send(true);
            tokio::task::yield_now().await;
            Ok::<u8, String>(7)
        }
    };

    let outcome = redial_until_connected(&mut stop, dial, |_, _| {}).await;

    assert!(outcome.is_none(), "stop beats a late success");
}

#[test]
fn full_outbound_queue_does_not_arm_heartbeat_timeout() {
    let (out, _rx) = mpsc::channel(1);
    assert!(
        out.try_send(OutFrame::Text(String::new())).is_ok(),
        "fill the only queue slot"
    );
    let mut ping_sent_at = None;

    assert!(queue_heartbeat(&out, &mut ping_sent_at));
    assert!(
        ping_sent_at.is_none(),
        "a Ping that never entered the queue cannot be awaited"
    );
}

#[tokio::test(start_paused = true)]
async fn slow_export_does_not_start_ping_deadline_before_flush() {
    let (out, mut rx) = mpsc::channel(100);
    for _ in 0..81 {
        out.try_send(OutFrame::Text(String::new())).unwrap();
    }
    let mut pending = None;
    assert!(queue_heartbeat(&out, &mut pending));
    let mut ack = pending.unwrap();
    for _ in 0..81 {
        tokio::time::advance(std::time::Duration::from_millis(600)).await;
        assert!(matches!(rx.recv().await, Some(OutFrame::Text(_))));
        assert!(matches!(
            ack.try_recv(),
            Err(tokio::sync::oneshot::error::TryRecvError::Empty)
        ));
    }
    let Some(OutFrame::Ping(sent)) = rx.recv().await else {
        panic!()
    };
    let now = tokio::time::Instant::now();
    sent.send(now).unwrap();
    assert_eq!(ack.await.unwrap(), now);
}

#[test]
fn redial_backoff_grows_then_caps() {
    assert_eq!(redial_delay(0).as_millis(), 1_000);
    assert_eq!(redial_delay(1).as_millis(), 1_000);
    assert_eq!(redial_delay(2).as_millis(), 2_000);
    assert_eq!(redial_delay(6).as_millis(), 30_000);
    assert_eq!(redial_delay(99).as_millis(), 30_000);
}

#[test]
fn unattended_restart_uses_only_the_confirmed_address_and_key() {
    let mut settings = crate::settings::AppSettings {
        web_relay_url: Some("https://old.example".into()),
        web_relay_key: Some("old".into()),
        ..Default::default()
    };
    for (url, key) in [
        ("https://new.example", " "),
        ("https://", "new"),
        ("bad address", "new"),
    ] {
        let invalid = RelayTarget {
            url: url.into(),
            key: key.into(),
        };
        assert!(set_unattended(&mut settings, true, Some(invalid)).is_err());
        assert!(autostart_target(&settings).is_none());
        assert_eq!(
            settings.web_relay_url.as_deref(),
            Some("https://old.example")
        );
        assert_eq!(settings.web_relay_key.as_deref(), Some("old"));
    }
    let target = RelayTarget {
        url: " https://new.example ".into(),
        key: " new ".into(),
    };
    set_unattended(&mut settings, true, Some(target)).unwrap();
    let expected = Some(("https://new.example".to_string(), "new".to_string()));
    assert_eq!(autostart_target(&settings), expected);
    set_unattended(&mut settings, false, None).unwrap();
    assert!(autostart_target(&settings).is_none());
    set_unattended(&mut settings, true, None).unwrap();
    assert_eq!(autostart_target(&settings), expected);
}
