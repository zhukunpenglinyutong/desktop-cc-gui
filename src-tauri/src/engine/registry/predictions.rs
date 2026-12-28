use super::*;

impl ProcessRegistry {
    pub(crate) fn prediction(&self, run_id: &str) -> Option<ChildEntry> {
        self.6
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(run_id)
            .map(|parked| parked.entry.clone())
    }

    /// 有界分离辅助阶段，释放活跃会话别名，避免用户下一次发送被旧预测占用。
    /// 同时记住会话 id，便于同会话新发送或按会话停止时及时终止旧预测进程。
    pub(crate) fn park_prediction(
        &self,
        engine: &str,
        run_id: &str,
        session_id: Option<&str>,
    ) -> bool {
        const MAX_PREDICTION_RUNS: usize = 16;
        let Ok(mut active) = self.0.lock() else {
            return false;
        };
        let Some(entry) = active
            .values()
            .find(|entry| entry.run_id == run_id)
            .cloned()
        else {
            return false;
        };
        let session_id = session_id
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .or_else(|| {
                active
                    .iter()
                    .find(|(k, e)| e.run_id == run_id && k.as_str() != run_id)
                    .map(|(k, _)| k.clone())
            });
        // Lock order: active -> gate -> parked. Keep the gate until insertion
        // so cancellation either prevents parking or sees the parked process.
        let gate = self.7.lock().unwrap_or_else(|e| e.into_inner());
        if !gate.allowed.contains(run_id) || entry.killed.load(std::sync::atomic::Ordering::SeqCst)
        {
            return false;
        }
        let Ok(mut predictions) = self.6.lock() else {
            return false;
        };
        if predictions.len() >= MAX_PREDICTION_RUNS || predictions.contains_key(run_id) {
            return false;
        }
        predictions.insert(
            run_id.to_string(),
            ParkedPrediction {
                entry,
                engine: engine.to_string(),
                session_id,
            },
        );
        active.retain(|_, entry| entry.run_id != run_id);
        true
    }

    /// Capture before reading settings. A disable invalidates in-flight sends
    /// even if the user enables predictions again before stdin is writable.
    pub(crate) fn prediction_generation(&self) -> u64 {
        self.7.lock().unwrap_or_else(|e| e.into_inner()).generation
    }

    pub(crate) fn activate_prediction(&self, run_id: &str, generation: Option<u64>) -> bool {
        let mut gate = self.7.lock().unwrap_or_else(|e| e.into_inner());
        let allowed = generation == Some(gate.generation);
        if allowed {
            gate.allowed.insert(run_id.to_owned());
        } else {
            gate.allowed.remove(run_id);
        }
        allowed
    }

    #[cfg(test)]
    pub(crate) fn allow_prompt_suggestions(&self, run_id: &str, allowed: bool) {
        self.activate_prediction(run_id, allowed.then(|| self.prediction_generation()));
    }

    pub(crate) fn prompt_suggestions_allowed(&self, run_id: &str) -> bool {
        self.7
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .allowed
            .contains(run_id)
    }

    pub(super) fn prune_prompt_suggestions_gate(&self, run_id: &str) {
        // 持有活跃表锁，避免同名新回合在检查和撤销之间注册。
        let Ok(active) = self.0.lock() else {
            return;
        };
        if !active.values().any(|entry| entry.run_id == run_id) && self.prediction(run_id).is_none()
        {
            self.activate_prediction(run_id, None);
        }
    }

    /// 保存关闭开关时同步撤销所有活跃回合的预测权限，并标记取消已停靠的预测尾部；
    /// 进程清理在锁外处理，不能按会话别名误停正常聊天。
    pub(crate) fn cancel_predictions(self: &Arc<Self>) {
        let mut gate = self.7.lock().unwrap_or_else(|e| e.into_inner());
        gate.generation = gate.generation.wrapping_add(1);
        gate.allowed.clear();
        let entries: Vec<_> = self
            .6
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .values()
            .map(|parked| {
                parked
                    .entry
                    .killed
                    .store(true, std::sync::atomic::Ordering::SeqCst);
                parked.entry.clone()
            })
            .collect();
        drop(gate);
        if entries.is_empty() {
            return;
        }
        let registry = Arc::clone(self);
        tauri::async_runtime::spawn_blocking(move || {
            for entry in entries {
                registry.stop_prediction_if_current(entry);
            }
        });
    }

    /// 只快照同引擎同会话的旧预测，不按可能已被复用的会话别名终止活跃运行。
    pub(crate) async fn stop_predictions_for_session(
        self: &Arc<Self>,
        engine: &str,
        session_id: &str,
    ) {
        let entries: Vec<_> = self
            .6
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .values()
            .filter(|p| p.engine == engine && p.session_id.as_deref() == Some(session_id))
            .map(|p| p.entry.clone())
            .collect();
        if entries.is_empty() {
            return;
        }
        let registry = Arc::clone(self);
        if let Err(error) =
            tokio::task::spawn_blocking(move || registry.kill_entries(entries)).await
        {
            eprintln!("[engine] stopping previous prompt predictions failed: {error}");
        }
    }
}
