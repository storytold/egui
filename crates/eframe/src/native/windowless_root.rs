//! Logical-root bookkeeping shared by the native renderers.

use std::{collections::HashSet, time::Instant};

use egui::ViewportId;

use crate::{ViewportOpenFailure, ViewportOpenStage};

#[derive(Default)]
pub(super) struct RootDeadline(Option<Instant>);

impl RootDeadline {
    /// Coalesce requests without imposing the redraw/visibility rules for native windows.
    pub(super) fn schedule(&mut self, when: Instant) {
        self.0 = Some(self.0.map_or(when, |previous| previous.min(when)));
    }

    pub(super) fn next(&self) -> Option<Instant> {
        self.0
    }

    pub(super) fn take_due(&mut self, now: Instant) -> bool {
        if self.0.is_some_and(|when| when <= now) {
            self.0 = None;
            true
        } else {
            false
        }
    }
}

/// Suppresses retries for a failed declaration until a complete root pass stops declaring it.
/// Neither this state nor its callbacks own other documents or their rendering resources.
#[derive(Default)]
pub(super) struct FailedOpens {
    blocked: HashSet<ViewportId>,
    pending: Vec<ViewportOpenFailure>,
}

impl FailedOpens {
    /// Prepare a document in local variables; its caller only commits the returned resources
    /// after every fallible step has succeeded. Failed resources drop before the app is notified.
    pub(super) fn prepare<T>(
        &mut self,
        id: ViewportId,
        open: impl FnOnce() -> Result<T, (ViewportOpenStage, crate::Error)>,
    ) -> Option<T> {
        if self.blocked.contains(&id) {
            return None;
        }
        match open() {
            Ok(prepared) => Some(prepared),
            Err((stage, error)) => {
                self.blocked.insert(id);
                self.pending.push(ViewportOpenFailure {
                    viewport_id: id,
                    stage,
                    error,
                });
                None
            }
        }
    }

    /// Do not call from immediate child passes: their partial output is not a declaration snapshot.
    pub(super) fn retain_declared(&mut self, is_declared: impl Fn(ViewportId) -> bool) {
        self.blocked.retain(|id| is_declared(*id));
    }

    pub(super) fn has_pending(&self) -> bool {
        !self.pending.is_empty()
    }

    pub(super) fn take_pending(&mut self) -> Vec<ViewportOpenFailure> {
        std::mem::take(&mut self.pending)
    }
}

#[cfg(test)]
mod tests {
    use std::{cell::Cell, time::Duration};

    use super::*;

    #[test]
    fn windowed_is_default_and_clone_preserves_opt_in() {
        use crate::{NativeOptions, RootViewportMode};

        let mut options = NativeOptions::default();
        assert_eq!(options.root_viewport_mode, RootViewportMode::Windowed);
        options.root_viewport_mode = RootViewportMode::Windowless;
        assert_eq!(
            options.clone().root_viewport_mode,
            RootViewportMode::Windowless
        );
    }

    #[test]
    fn zero_window_deadline_coalesces_to_the_earliest_request() {
        let now = Instant::now();
        let soon = now + Duration::from_millis(10);
        let later = now + Duration::from_millis(20);
        let mut deadline = RootDeadline::default();
        assert_eq!(deadline.next(), None);
        deadline.schedule(later);
        deadline.schedule(soon);
        deadline.schedule(later);
        assert_eq!(deadline.next(), Some(soon));
        assert!(!deadline.take_due(now));
        assert!(deadline.take_due(soon));
        assert!(!deadline.take_due(later));
    }

    #[test]
    fn failed_prepare_drops_only_candidate_and_reports_once_until_withdrawn() {
        struct Window<'a>(&'a Cell<u32>);
        impl Drop for Window<'_> {
            fn drop(&mut self) {
                self.0.set(self.0.get() + 1);
            }
        }
        let first = ViewportId::from_hash_of("first document");
        let second = ViewportId::from_hash_of("second document");
        let mut failure_state = FailedOpens::default();
        let first_drops = Cell::new(0);
        let second_drops = Cell::new(0);
        let first_window = failure_state.prepare(first, || Ok(Window(&first_drops)));
        let open_second = || {
            let _candidate = Window(&second_drops);
            Err::<Window<'_>, _>((
                ViewportOpenStage::Surface,
                crate::Error::UnsupportedConfiguration("injected second surface failure".into()),
            ))
        };
        assert!(failure_state.prepare(second, open_second).is_none());
        assert!(failure_state.prepare(second, open_second).is_none());
        assert_eq!(second_drops.get(), 1);
        let failures = failure_state.take_pending();
        assert_eq!(failures.len(), 1);
        assert_eq!(failures[0].viewport_id, second);
        assert_eq!(failures[0].stage, ViewportOpenStage::Surface);
        assert!(failure_state.take_pending().is_empty());
        assert!(first_window.is_some());
        assert_eq!(first_drops.get(), 0);
        failure_state.retain_declared(|id| id == first);
        assert!(
            failure_state
                .prepare(second, || Ok(Window(&second_drops)))
                .is_some()
        );
    }
}

#[cfg(any(
    target_os = "linux",
    target_os = "dragonfly",
    target_os = "freebsd",
    target_os = "netbsd",
    target_os = "openbsd"
))]
#[cfg(any(feature = "wgpu_no_default_features", feature = "glow"))]
use super::windowless_linux as platform;
#[cfg(all(
    target_os = "macos",
    any(feature = "wgpu_no_default_features", feature = "glow")
))]
use super::windowless_macos as platform;
#[cfg(all(
    target_os = "windows",
    any(feature = "wgpu_no_default_features", feature = "glow")
))]
use super::windowless_windows as platform;

#[cfg(any(
    target_os = "linux",
    target_os = "dragonfly",
    target_os = "freebsd",
    target_os = "netbsd",
    target_os = "openbsd",
    target_os = "macos",
    target_os = "windows"
))]
#[cfg(feature = "wgpu_no_default_features")]
pub(super) use platform::init_wgpu;

#[cfg(any(
    target_os = "linux",
    target_os = "dragonfly",
    target_os = "freebsd",
    target_os = "netbsd",
    target_os = "openbsd",
    target_os = "macos",
    target_os = "windows"
))]
#[cfg(feature = "glow")]
pub(super) use platform::glow_config;

#[cfg(not(any(
    target_os = "linux",
    target_os = "dragonfly",
    target_os = "freebsd",
    target_os = "netbsd",
    target_os = "openbsd",
    target_os = "macos",
    target_os = "windows"
)))]
#[cfg(feature = "glow")]
pub(super) fn glow_config(
    _event_loop: &winit::event_loop::ActiveEventLoop,
    _template: glutin::config::ConfigTemplateBuilder,
) -> crate::Result<(Option<winit::window::Window>, glutin::config::Config)> {
    Err(crate::Error::UnsupportedConfiguration(
        "windowless Glow is not supported on this platform".into(),
    ))
}

#[cfg(any(
    target_os = "linux",
    target_os = "dragonfly",
    target_os = "freebsd",
    target_os = "netbsd",
    target_os = "openbsd"
))]
#[cfg(feature = "glow")]
pub(super) use platform::make_current_surfaceless;

#[cfg(not(any(
    target_os = "linux",
    target_os = "dragonfly",
    target_os = "freebsd",
    target_os = "netbsd",
    target_os = "openbsd",
    target_os = "macos",
    target_os = "windows"
)))]
#[cfg(feature = "wgpu_no_default_features")]
pub(super) fn init_wgpu(
    _painter: &mut egui_wgpu::winit::Painter,
    _event_loop: &winit::event_loop::ActiveEventLoop,
) -> crate::Result<()> {
    Err(crate::Error::UnsupportedConfiguration(
        "windowless wgpu is not supported on this platform".into(),
    ))
}

#[cfg(any(feature = "wgpu_no_default_features", feature = "glow"))]
pub(super) fn create_document_window(
    ctx: &egui::Context,
    event_loop: &winit::event_loop::ActiveEventLoop,
    builder: &egui::ViewportBuilder,
    visible: bool,
) -> Result<winit::window::Window, winit::error::OsError> {
    let attributes = egui_winit::create_winit_window_attributes_with_startup_notify(
        ctx,
        builder.clone(),
        visible,
    );
    let attributes =
        egui_winit::apply_monitor_to_window_attributes(attributes, builder, event_loop);
    let window = event_loop.create_window(attributes)?;
    egui_winit::apply_viewport_builder_to_window(ctx, &window, builder);
    Ok(window)
}

#[cfg(any(
    target_os = "linux",
    target_os = "dragonfly",
    target_os = "freebsd",
    target_os = "netbsd",
    target_os = "openbsd"
))]
#[cfg(feature = "wgpu_no_default_features")]
pub(super) use platform::attach_wgpu_window;

#[cfg(not(any(
    target_os = "linux",
    target_os = "dragonfly",
    target_os = "freebsd",
    target_os = "netbsd",
    target_os = "openbsd"
)))]
#[cfg(feature = "wgpu_no_default_features")]
pub(super) fn attach_wgpu_window(
    painter: &mut egui_wgpu::winit::Painter,
    id: ViewportId,
    window: &std::sync::Arc<winit::window::Window>,
) -> crate::Result<()> {
    pollster::block_on(painter.set_window_checked(id, std::sync::Arc::clone(window)))
        .map_err(crate::Error::from)
}

#[cfg(test)]
thread_local! {
    pub(super) static FAILED_SURFACE_FOR_FIXTURE: core::cell::Cell<Option<ViewportId>> = const { core::cell::Cell::new(None) };
}

#[cfg(test)]
pub(super) fn failed_surface_for_fixture(id: ViewportId) -> Option<crate::Error> {
    FAILED_SURFACE_FOR_FIXTURE.with(|selected| {
        if selected.get() != Some(id) {
            return None;
        }
        selected.set(None);
        Some(crate::Error::UnsupportedConfiguration(
            "fixture rejected a document surface".into(),
        ))
    })
}
