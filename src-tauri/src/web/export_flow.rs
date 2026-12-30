//! Per-connection flow control. Limit the number of unanswered chunks all
//! the way to the browser, including any queues beyond the local socket.
use super::InvokeReq;
use std::collections::HashMap;
use std::time::Duration;
use tokio::sync::watch;

const WINDOW: usize = 4;

#[derive(Default)]
pub(super) struct Transfers(HashMap<u64, watch::Sender<usize>>);

impl Transfers {
    pub(super) fn begin(&mut self, req: &InvokeReq) -> Window {
        // Old clients do not acknowledge frames. Preserve their original stream.
        if req.args["windowed"] != true {
            return Window(None);
        }
        let Some(id) = req.id.as_u64() else {
            return Window(None);
        };
        self.0.retain(|_, tx| !tx.is_closed());
        let (tx, rx) = watch::channel(0);
        self.0.insert(id, tx);
        Window(Some(rx))
    }

    pub(super) fn control(&mut self, req: &InvokeReq) {
        let Some(id) = req.id.as_u64() else { return };
        match req.kind.as_str() {
            "exportCancel" => {
                self.0.remove(&id);
            }
            "exportAck" => {
                let Some(tx) = self.0.get(&id) else { return };
                if let Some(received) = req.args["received"]
                    .as_u64()
                    .and_then(|n| n.try_into().ok())
                {
                    tx.send_if_modified(|count| {
                        if received <= *count {
                            return false;
                        }
                        *count = received;
                        true
                    });
                }
            }
            _ => {}
        }
    }
}

#[derive(Clone, Default)]
pub(super) struct Window(Option<watch::Receiver<usize>>);

impl Window {
    // Dropping the sender on cancel or disconnect also interrupts a pending
    // host read, compression or queue wait. Native blocking I/O can finish.
    pub(super) async fn cancelled(mut self) {
        if let Some(rx) = &mut self.0 {
            while rx.changed().await.is_ok() {}
        } else {
            std::future::pending::<()>().await;
        }
    }

    pub(super) async fn allow(&mut self, sent: usize) -> Option<()> {
        let Some(rx) = &mut self.0 else {
            return Some(());
        };
        // Never let a stalled client retain a snapshot indefinitely.
        tokio::time::timeout(Duration::from_secs(60), async {
            loop {
                if rx.has_changed().is_err() {
                    return None;
                }
                let received = *rx.borrow_and_update();
                if received > sent {
                    return None;
                }
                if sent - received < WINDOW {
                    return Some(());
                }
                rx.changed().await.ok()?;
            }
        })
        .await
        .ok()
        .flatten()
    }
}
