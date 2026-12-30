use super::*;

impl ProcessRegistry {
    /// Record that `run_id` settled its turn but still waits for the CLI's
    /// follow-up turn on `session_id`, snapshotting its launch settings so a
    /// later send can tell whether the live process still matches them.
    pub(crate) fn set_awaiting_followup(
        &self,
        session_id: &str,
        run_id: &str,
        prefs: FollowupPrefs,
    ) -> oneshot::Receiver<FollowupRequest> {
        let (sender, receiver) = oneshot::channel();
        if let Ok(mut map) = self.2.lock() {
            map.insert(
                session_id.to_string(),
                ParkedTurn {
                    input: Some(sender),
                    identity: Arc::new(AwaitingFollowup {
                        session_id: session_id.to_string(),
                        run_id: run_id.to_string(),
                        prefs,
                    }),
                },
            );
        }
        receiver
    }

    /// Whether `run_id` settled its turn but stays for a background task's
    /// follow-up turn (see `set_awaiting_followup`).
    pub fn is_awaiting_followup(&self, run_id: &str) -> bool {
        self.2
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .values()
            .any(|waiting| waiting.identity.run_id == run_id)
    }

    /// The run no longer waits (follow-up arrived, run settled or exited).
    pub(crate) fn clear_awaiting_followup(&self, run_id: &str) {
        if let Ok(mut map) = self.2.lock() {
            map.retain(|_, waiting| waiting.identity.run_id != run_id);
        }
    }

    pub(crate) fn awaiting_followup(&self, session_id: &str) -> Option<Arc<AwaitingFollowup>> {
        let map = self.2.lock().ok()?;
        let parked = map.get(session_id)?;
        parked.input.as_ref().map(|_| Arc::clone(&parked.identity))
    }

    // Keep MCP waiting while the CLI is starting its own reply.
    pub(crate) fn close_followup_input(&self, run: &str) {
        if let Ok(mut map) = self.2.lock() {
            if let Some(parked) = map.values_mut().find(|p| p.identity.run_id == run) {
                parked.input.take();
            }
        }
    }

    // Compare the exact generation and claim the sender under the same lock.
    pub(crate) fn take_awaiting_followup(
        &self,
        expected: &Arc<AwaitingFollowup>,
    ) -> Option<oneshot::Sender<FollowupRequest>> {
        let mut map = self.2.lock().ok()?;
        let current = map.get_mut(&expected.session_id)?;
        if !Arc::ptr_eq(&current.identity, expected) {
            return None;
        }
        // Claim only the input. MCP must keep waiting until the reader actually
        // switches owners, publishes a resumption, or exits.
        current.input.take()
    }

    // 由读取器串行切换轮次。只有进程和管道属于旧轮，新轮使用自己的取消标志和回调。
    pub(crate) fn switch_claude_turn(
        &self,
        session: &str,
        old: &str,
        new: &str,
        reuse: bool,
    ) -> Result<ChildEntry, String> {
        let mut map = self.0.lock().map_err(|e| e.to_string())?;
        let previous = map.get(old).ok_or("CCGUI_FOLLOWUP_CHANGED")?.clone();
        let mut next = map.get(new).ok_or("CCGUI_FOLLOWUP_CHANGED")?.clone();
        if previous.killed.load(std::sync::atomic::Ordering::SeqCst)
            || next.killed.load(std::sync::atomic::Ordering::SeqCst)
            || map.get(session).is_none_or(|e| e.run_id != old)
        {
            return Err("CCGUI_FOLLOWUP_CHANGED".into());
        }
        if reuse {
            activity::handoff_claude(old, new, previous.pid);
            // Replies are routed by visible turn id. Wake any caller still
            // waiting on the retired route before making the next one live.
            self.reject_pending_rpc_replies(old, "The CLI stopped accepting task requests");
            next.child = previous.child;
            next.pid = previous.pid;
            next.stdin = previous.stdin;
            next.reader_abort = previous.reader_abort;
            map.retain(|_, entry| entry.run_id != old);
            map.insert(new.to_string(), next.clone());
            let mut senders = self.5.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(sender) = senders.remove(old) {
                senders.insert(new.to_string(), sender);
            }
        }
        map.insert(session.to_string(), next.clone());
        drop(map);
        self.clear_awaiting_followup(old);
        Ok(next)
    }

    pub(crate) fn release_claude_session(&self, session: &str, run: &str) {
        if let Ok(mut map) = self.0.lock() {
            if session != run && map.get(session).is_some_and(|e| e.run_id == run) {
                map.remove(session);
            }
        }
    }

    pub(crate) fn close_idle_codebuddy(&self, session_id: &str) {
        let Ok(active) = self.0.lock() else { return };
        if active.contains_key(session_id) {
            return;
        }
        if let Ok(mut idle) = self.4.lock() {
            if let Some(parked) = idle.get_mut(session_id) {
                parked.resume.take();
            }
        }
    }

    pub(crate) async fn retire_codebuddy(&self, session_id: &str) -> Result<(), String> {
        let exited = self.4.lock().ok().and_then(|mut pool| {
            let parked = pool.get_mut(session_id)?;
            parked.resume.take();
            Some(parked.exited.clone())
        });
        if let Some(mut exited) = exited {
            tokio::time::timeout(READER_SETTLE_GRACE, exited.changed())
                .await
                .map_err(|_| "Timed out waiting for the CodeBuddy process to exit")?
                .ok();
        }
        Ok(())
    }

    /// Move a parked child into the reserved run while both maps are locked.
    /// Shutdown and interrupt can always find the child in one of the maps.
    pub(crate) fn activate_codebuddy(
        &self,
        run_id: &str,
        session_id: &str,
        token: &Arc<std::sync::atomic::AtomicBool>,
        child: &ChildEntry,
    ) -> bool {
        let mut active = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let mut idle = self.4.lock().unwrap_or_else(|e| e.into_inner());
        let Some(reserved) = active.get(run_id).cloned() else {
            return false;
        };
        // The old writer can finish after the caller dropped its future
        // and retried under the same run ID.
        if reserved.pid != 0 || reserved.run_id != run_id || !Arc::ptr_eq(&reserved.killed, token) {
            return false;
        }
        if !idle
            .get(session_id)
            .is_some_and(|parked| parked.entry.pid == child.pid)
        {
            return false;
        }
        let entry = ChildEntry {
            child: child.child.clone(),
            pid: child.pid,
            stdin: child.stdin.clone(),
            ..reserved
        };
        for key in [run_id, session_id] {
            if let Some(reserved) = active.get_mut(key).filter(|entry| entry.run_id == run_id) {
                *reserved = entry.clone();
            }
        }
        idle.remove(session_id);
        true
    }
}
