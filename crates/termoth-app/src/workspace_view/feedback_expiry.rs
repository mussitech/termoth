//! The "Applied" band goes away by itself: it only confirms what the person just did.

use std::time::Duration;

use gpui::Context;

use super::WorkspaceView;

const APPLIED_LINGER: Duration = Duration::from_secs(4);

impl WorkspaceView {
    pub(super) fn expire_applied_feedback(&mut self, cx: &mut Context<Self>) {
        let Some(shown) = self.shared.control_plane.applied_feedback() else {
            return;
        };
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(APPLIED_LINGER).await;
            // A view that is gone has no band left to clear.
            let _ = this.update(cx, |this, cx| {
                if this.shared.control_plane.expire_applied_feedback(shown) {
                    // The cards move up under the pointer.
                    this.arm_approval_surface_mount_guard();
                    cx.notify();
                }
            });
        })
        .detach();
    }
}
