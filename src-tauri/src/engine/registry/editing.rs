use super::*;

pub(crate) struct SessionEditGuard<'a> {
    registry: &'a ProcessRegistry,
    session_id: &'a str,
}

impl Drop for SessionEditGuard<'_> {
    fn drop(&mut self) {
        self.registry
            .3
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(self.session_id);
    }
}
impl ProcessRegistry {
    /// Atomically exclude existing/launching turns and new sends to this session.
    pub(crate) fn begin_session_edit<'a>(
        &'a self,
        session_id: &'a str,
    ) -> Result<SessionEditGuard<'a>, String> {
        let map = self
            .0
            .lock()
            .map_err(|_| "native session process registry is unavailable".to_string())?;
        if map.contains_key(session_id) {
            return Err(
                "native session cannot be edited while a turn is running or launching".into(),
            );
        }
        let mut edits = self
            .3
            .lock()
            .map_err(|_| "native session edit registry is unavailable".to_string())?;
        if !edits.insert(session_id.to_string()) {
            return Err("native session save is already in progress".into());
        }
        Ok(SessionEditGuard {
            registry: self,
            session_id,
        })
    }

    /// Call under the launch map lock, before inserting the run reservation.
    pub(crate) fn ensure_session_not_editing(
        &self,
        session_id: Option<&str>,
    ) -> Result<(), String> {
        let Some(session_id) = session_id else {
            return Ok(());
        };
        let edits = self
            .3
            .lock()
            .map_err(|_| "native session edit registry is unavailable".to_string())?;
        if edits.contains(session_id) {
            return Err("native session is being saved; wait for the save to finish".into());
        }
        Ok(())
    }
}
