use super::*;

use crate::engine::registry::FollowupRequest;
pub(super) enum Frame {
    Idle,
    Writing {
        write: std::pin::Pin<Box<dyn std::future::Future<Output = FollowupRequest> + Send>>,
        needs_reply: bool,
    },
    Staged {
        request: FollowupRequest,
        needs_reply: bool,
    },
    // The old turn needs a control response to finish. Only in this case
    // submit the line before switching routes. Never retry a queued line.
    Queued(FollowupRequest),
}

impl Frame {
    pub(super) async fn prepare(
        &mut self,
        ctx: &RunContext,
        state: &mut TurnState,
        can_commit: bool,
    ) -> bool {
        *self = match std::mem::replace(self, Frame::Idle) {
            Frame::Staged {
                mut request,
                needs_reply: true,
            } if !can_commit && request.stdin.is_some() => {
                if !frame_live(ctx, &request)
                    || !finish_frame(&mut request, &ctx.core.registry).await
                {
                    ctx.dispatch_event(state, EngineEvent::Error("CCGUI_FOLLOWUP_CHANGED".into()));
                    return false;
                }
                Frame::Queued(request)
            }
            other => other,
        };
        true
    }

    pub(super) async fn commit(
        &mut self,
        ctx: &mut RunContext,
        state: &mut TurnState,
        stderr_reset: Option<&StderrReset>,
        queued: bool,
    ) {
        if let Frame::Staged { mut request, .. } | Frame::Queued(mut request) =
            std::mem::replace(self, Frame::Idle)
        {
            if !reset_process_diagnostics(ctx, stderr_reset).await && !queued {
                request.stdin = None;
            }
            let result = accept_claude_turn(ctx, state, &mut request, queued).await;
            let _ = request.reply.send(result);
        }
    }

    pub(super) fn note_control_request(&mut self, event: &EngineEvent) {
        if matches!(
            event,
            EngineEvent::ControlPermission { .. }
                | EngineEvent::ElicitationDecline { .. }
                | EngineEvent::ControlRequestError { .. }
                | EngineEvent::Question { .. }
        ) {
            if let Frame::Writing { needs_reply, .. } | Frame::Staged { needs_reply, .. } = self {
                *needs_reply = true;
            }
        }
    }
}
