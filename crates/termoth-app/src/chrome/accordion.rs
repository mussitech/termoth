//! Interruptible height accordion for collapsible chrome sections.

use std::time::{Duration, Instant};

use gpui::{
    AnyElement, App, Bounds, Element, ElementId, GlobalElementId, InspectorElementId, IntoElement,
    LayoutId, ParentElement, Pixels, Styled, Window, div, ease_out_quint,
};

/// Duration of one accordion open or close transition.
pub const ACCORDION_DURATION: Duration = Duration::from_millis(160);

/// Open fraction travelling from `from` towards `to`, kept across frames as element state.
#[derive(Debug, Clone, Copy)]
struct Tween {
    from: f32,
    to: f32,
    started_at: Instant,
    /// Travels at an even pace instead of easing out.
    even: bool,
}

impl Tween {
    /// The one condition that stops the frames and pins the value to its exact target.
    fn settled(&self, now: Instant) -> bool {
        (self.from - self.to).abs() <= f32::EPSILON
            || now.saturating_duration_since(self.started_at) >= ACCORDION_DURATION
    }

    fn value(&self, now: Instant) -> f32 {
        if self.settled(now) {
            return self.to;
        }
        let elapsed = now.saturating_duration_since(self.started_at);
        let delta = (elapsed.as_secs_f32() / ACCORDION_DURATION.as_secs_f32()).min(1.0);
        let eased = if self.even {
            delta
        } else {
            ease_out_quint()(delta)
        };
        self.from + (self.to - self.from) * eased
    }
}

/// Owner-side record of one section's open state, so it can tell whether the section is still
/// moving without reaching into element state.
#[derive(Debug, Clone, Copy)]
pub struct SectionMotion {
    open: bool,
    changed_at: Option<Instant>,
}

impl SectionMotion {
    #[must_use]
    pub const fn new(open: bool) -> Self {
        Self {
            open,
            changed_at: None,
        }
    }

    /// Call once per render with the same `open` and `animate` handed to the [`Accordion`].
    pub fn observe(&mut self, open: bool, animate: bool, now: Instant) {
        if !animate {
            self.changed_at = None;
        } else if self.open != open {
            self.changed_at = Some(now);
        }
        self.open = open;
    }

    #[must_use]
    pub fn is_running(&self, now: Instant) -> bool {
        self.changed_at
            .is_some_and(|at| now.saturating_duration_since(at) < ACCORDION_DURATION)
    }
}

/// Clips `content` to an animated fraction of its known natural height.
///
/// Toggling mid-flight restarts from the current height, so rapid toggles never jump. Clipped
/// rows fall outside the content mask and take no pointer input, and a fully closed accordion
/// does not mount its content at all.
pub struct Accordion {
    id: ElementId,
    open: bool,
    animate: bool,
    even_close: bool,
    content_height: Pixels,
    content: Option<AnyElement>,
}

impl std::fmt::Debug for Accordion {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Accordion")
            .field("id", &self.id)
            .field("open", &self.open)
            .finish_non_exhaustive()
    }
}

impl Accordion {
    /// `content_height` must match the laid-out height of `content`. Pass `animate: false` to
    /// snap to the target (reduced motion, or while drop-target geometry has to be stable).
    #[must_use]
    pub fn new(
        id: impl Into<ElementId>,
        open: bool,
        animate: bool,
        content_height: Pixels,
        content: impl IntoElement,
    ) -> Self {
        Self {
            id: id.into(),
            open,
            animate,
            even_close: false,
            content_height,
            content: Some(content.into_any_element()),
        }
    }

    /// Closes at an even pace. For a lone row, which easing out would empty in the first
    /// quarter of the time, so that it reads as a cut.
    #[must_use]
    pub const fn even_close(mut self) -> Self {
        self.even_close = true;
        self
    }
}

impl Element for Accordion {
    type RequestLayoutState = AnyElement;
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        Some(self.id.clone())
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        global_id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let target = if self.open { 1.0 } else { 0.0 };
        let progress = window.with_optional_element_state(
            global_id,
            |state: Option<Option<Tween>>, window| {
                let now = Instant::now();
                // A first mount starts at its target, so restored state never animates.
                let mut tween = state.flatten().unwrap_or(Tween {
                    from: target,
                    to: target,
                    started_at: now,
                    even: false,
                });
                if !self.animate {
                    tween.from = target;
                    tween.to = target;
                } else if (tween.to - target).abs() > f32::EPSILON {
                    tween = Tween {
                        from: tween.value(now),
                        to: target,
                        started_at: now,
                        even: self.even_close && !self.open,
                    };
                }
                let progress = tween.value(now);
                if !tween.settled(now) {
                    window.request_animation_frame();
                }
                (progress, Some(tween))
            },
        );

        let mut clip = div().w_full().flex_shrink_0().flex().flex_col();
        if progress < 1.0 {
            clip = clip.h(self.content_height * progress).overflow_hidden();
        }
        if progress > 0.0
            && let Some(content) = self.content.take()
        {
            clip = clip.child(content);
        }
        let mut element = clip.into_any_element();
        (element.request_layout(window, cx), element)
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        _bounds: Bounds<Pixels>,
        element: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        element.prepaint(window, cx);
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        _bounds: Bounds<Pixels>,
        element: &mut Self::RequestLayoutState,
        _prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        element.paint(window, cx);
    }
}
