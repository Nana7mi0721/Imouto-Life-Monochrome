use std::time::{Duration, Instant};

use wolf_render::{RenderError, Renderer};

use crate::session::ShellSession;
use crate::ui_render::ViewportTransform;

const MAX_ATTEMPTS: u32 = 5;
const BACKOFF: Duration = Duration::from_millis(250);
const STABLE_WINDOW: Duration = Duration::from_secs(2);

#[derive(Debug, PartialEq, Eq)]
pub enum Recovery {
    Restored,
    RetryAt(Instant),
    Exhausted,
}

#[derive(Default)]
pub struct DisplayRecovery {
    attempts: u32,
    next_retry: Option<Instant>,
    presenting_since: Option<Instant>,
}

impl DisplayRecovery {
    #[must_use]
    pub fn attempts(&self) -> u32 {
        self.attempts
    }

    // A device can be created successfully and fail on the first submission.
    // Only sustained presentation replenishes the retry budget.
    pub fn presented(&mut self, now: Instant) {
        if self.attempts != 0 {
            let start = *self.presenting_since.get_or_insert(now);
            if now.saturating_duration_since(start) >= STABLE_WINDOW {
                *self = Self::default();
            }
        }
    }

    #[must_use]
    pub fn recover(
        &mut self,
        now: Instant,
        restore: impl FnOnce() -> Result<(), RenderError>,
    ) -> Recovery {
        self.presenting_since = None;
        if self.attempts >= MAX_ATTEMPTS {
            return Recovery::Exhausted;
        }
        if let Some(retry) = self.next_retry.filter(|deadline| now < *deadline) {
            return Recovery::RetryAt(retry);
        }
        self.attempts += 1;
        let result = restore();
        let retry = now + BACKOFF;
        self.next_retry = Some(retry);
        match result {
            Ok(()) => Recovery::Restored,
            Err(_) if self.attempts == MAX_ATTEMPTS => Recovery::Exhausted,
            Err(_) => Recovery::RetryAt(retry),
        }
    }
}

pub fn restore_renderer(
    session: &mut ShellSession,
    renderer: &mut Option<Renderer>,
    reattach: impl FnOnce(&mut Renderer) -> Result<(), RenderError>,
    create: impl FnOnce() -> Result<Renderer, RenderError>,
) -> Result<(), RenderError> {
    if let Some(r) = renderer.as_mut() {
        if !r.is_device_lost() && !session.render_bridge.needs_renderer_rebuild() {
            r.detach_surface();
            if reattach(r).is_ok() && !r.is_device_lost() {
                return Ok(());
            }
        }
    }

    // Release the previous swapchain before creating another for the same window.
    *renderer = None;
    let mut replacement = create()?;
    session.install_renderer_font(&mut replacement);
    if replacement.is_device_lost() {
        return Err(RenderError::DeviceLost);
    }
    session.render_bridge.on_renderer_rebuilt();
    *renderer = Some(replacement);
    Ok(())
}

pub fn redraw_after_resume(
    session: &mut ShellSession,
    renderer: &mut Renderer,
) -> Result<(), RenderError> {
    // A window lifetime is independent of the fixed logic clock and sound queue.
    let size = renderer.size();
    let viewport =
        ViewportTransform::from_surface_and_mode([size.width, size.height], renderer.scale_mode());
    session.render_only(renderer, viewport, None);
    if renderer.last_present_succeeded() && !renderer.needs_surface_recreation() {
        Ok(())
    } else {
        Err(RenderError::DeviceLost)
    }
}
