//! Logical-root bookkeeping shared by the native renderers.

use std::{collections::HashSet, time::Instant};

use egui::ViewportId;

use super::winit_integration::PassMode;
use crate::{ViewportOpenFailure, ViewportOpenStage};

/// The renderer limit must agree with the document passes: all viewports share the font atlas.
pub(super) fn root_input(
    viewports: egui::ViewportIdMap<egui::ViewportInfo>,
    max_texture_side: Option<usize>,
) -> egui::RawInput {
    egui::RawInput {
        viewport_id: ViewportId::ROOT,
        viewports,
        focused: false,
        max_texture_side,
        ..Default::default()
    }
}

#[derive(Default)]
pub(super) struct RootDeadline {
    full: Option<Instant>,
    logic: Option<Instant>,
}

impl RootDeadline {
    pub(super) fn schedule(&mut self, when: Instant, mode: PassMode) {
        let slot = match mode {
            PassMode::Full => &mut self.full,
            PassMode::LogicOnly => &mut self.logic,
        };
        *slot = Some(slot.map_or(when, |previous| previous.min(when)));
    }

    pub(super) fn next(&self) -> Option<Instant> {
        core::iter::chain(self.full, self.logic).min()
    }

    #[cfg(any(target_os = "windows", test))]
    pub(super) fn due_full_at(&self, now: Instant) -> Option<Instant> {
        self.full.filter(|&when| when <= now)
    }

    pub(super) fn take_due(&mut self, now: Instant) -> Option<PassMode> {
        let full = self.full.is_some_and(|when| when <= now);
        let logic = self.logic.is_some_and(|when| when <= now);
        if logic {
            self.logic = None;
        }
        if full {
            self.full = None;
            Some(PassMode::Full) // A full pass already runs app logic.
        } else {
            logic.then_some(PassMode::LogicOnly)
        }
    }
}

/// Suppresses retries for a failed declaration until a complete root pass stops declaring it.
/// Neither this state nor its callbacks own other documents or their rendering resources.
#[derive(Default)]
pub(super) struct FailedOpens {
    blocked: HashSet<ViewportId>,
    pending: Vec<ViewportOpenFailure>,
    #[cfg(all(target_os = "linux", feature = "wayland"))]
    startup_token: Option<winit::window::ActivationToken>,
}

impl FailedOpens {
    /// Take the token into the controller before building renderers or calling user code.
    pub(super) fn for_logical_root(event_loop: &winit::event_loop::ActiveEventLoop) -> Self {
        #[cfg(all(target_os = "linux", feature = "wayland"))]
        {
            use winit::platform::startup_notify::{
                EventLoopExtStartupNotify as _, reset_activation_token_env,
            };
            use winit::platform::wayland::ActiveEventLoopExtWayland as _;
            if event_loop.is_wayland() {
                let startup_token = event_loop.read_token_from_env();
                // No child process, helper or failed candidate should inherit it.
                if startup_token.is_some() {
                    reset_activation_token_env();
                }
                return Self {
                    startup_token,
                    ..Self::default()
                };
            }
        }
        let _ = event_loop;
        Self::default()
    }

    /// Call only after native/render resources are attached. Explicitly hidden declarations
    /// leave the token untouched. The compositor alone decides whether to focus the target.
    #[cfg(all(target_os = "linux", feature = "wayland"))]
    pub(super) fn on_document_attached(
        &mut self,
        window: &winit::window::Window,
        initially_visible: bool,
    ) {
        if initially_visible && let Some(token) = self.startup_token.take() {
            use winit::platform::wayland::WindowExtWayland as _;
            if window.activate_with_token(token).is_err() {
                log::debug!("Wayland startup activation is unavailable for this window");
            }
        }
    }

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
        core::mem::take(&mut self.pending)
    }
}

/// Create a document window, move and size it to its restored geometry, then attach its surface.
///
/// The surface is configured at the window's inner size when it attaches. On Wayland a size
/// request takes effect at once and sends no resize event, so the geometry is restored first.
/// Returns the window, its surface and what `restore` returned (bounds still pending, if any).
pub(super) fn open_document_window<W, S, G>(
    create: impl FnOnce() -> Result<W, (ViewportOpenStage, crate::Error)>,
    restore: impl FnOnce(&W) -> G,
    attach: impl FnOnce(&W) -> Result<S, (ViewportOpenStage, crate::Error)>,
) -> Result<(W, S, G), (ViewportOpenStage, crate::Error)> {
    let window = create()?;
    let restored = restore(&window);
    let surface = attach(&window)?;
    Ok((window, surface, restored))
}

#[cfg(test)]
mod tests {
    use core::{cell::Cell, time::Duration};

    use super::*;

    #[test]
    fn alternating_root_and_document_passes_keep_the_renderer_font_atlas() {
        let ctx = egui::Context::default();
        let document = ViewportId::from_hash_of("document");
        let limit = Some(4096);
        let root = || {
            root_input(
                [
                    (ViewportId::ROOT, egui::ViewportInfo::default()),
                    (document, egui::ViewportInfo::default()),
                ]
                .into_iter()
                .collect(),
                limit,
            )
        };
        let document_input = || egui::RawInput {
            viewport_id: document,
            max_texture_side: limit,
            focused: true,
            ..root()
        };
        let uploads_atlas = |input| {
            let mut out = ctx.run_ui(input, |ui| {
                ui.label("Windowless document");
            });
            let uploaded = out
                .textures_delta
                .set
                .get(&egui::TextureId::default())
                .is_some_and(|deltas| deltas.iter().any(egui::epaint::ImageDelta::is_whole));
            out.textures_delta.clear();
            uploaded
        };
        assert!(uploads_atlas(root()), "the initial pass creates an atlas");
        assert!(
            !uploads_atlas(document_input()),
            "entering the document must not replace the root's atlas"
        );
        let logic_input = root();
        assert_eq!(logic_input.max_texture_side, limit);
        let _ = ctx.run_logic(&logic_input, |_| {});
        for input in [root(), document_input(), root()] {
            assert!(
                !uploads_atlas(input),
                "switching between root and document must not replace the atlas"
            );
        }
    }

    #[test]
    fn logical_root_does_not_redirect_native_commands_to_documents() {
        let document = ViewportId::from_hash_of("document");
        let mut commands = [
            (
                ViewportId::ROOT,
                vec![
                    egui::ViewportCommand::Close,
                    egui::ViewportCommand::Screenshot(egui::ScreenshotCallback::new(|_| {
                        panic!("a root without a surface cannot answer a screenshot");
                    })),
                ],
            ),
            (
                document,
                vec![egui::ViewportCommand::Title("Document".into())],
            ),
        ]
        .into_iter()
        .collect();
        let mut delivered = Vec::new();
        assert!(apply_logic_commands(&mut commands, |id, commands| {
            delivered.push((id, commands));
        }));
        assert!(commands.is_empty());
        assert_eq!(
            delivered,
            [(
                document,
                vec![egui::ViewportCommand::Title("Document".into())]
            )]
        );
    }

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
        deadline.schedule(later, PassMode::Full);
        deadline.schedule(soon, PassMode::Full);
        deadline.schedule(later, PassMode::Full);
        assert_eq!(deadline.next(), Some(soon));
        assert_eq!(deadline.take_due(now), None);
        assert_eq!(deadline.take_due(soon), Some(PassMode::Full));
        assert_eq!(deadline.take_due(later), None);
    }

    #[test]
    fn missed_redraw_does_not_promote_a_later_repaint_or_run_a_second_logic_tick() {
        let now = Instant::now();
        let later = now + Duration::from_secs(1);
        let mut deadline = RootDeadline::default();
        deadline.schedule(later, PassMode::Full);
        deadline.schedule(now, PassMode::LogicOnly);
        assert_eq!(deadline.next(), Some(now));
        assert_eq!(deadline.take_due(now), Some(PassMode::LogicOnly));
        assert_eq!(deadline.take_due(now), None);
        assert_eq!(deadline.next(), Some(later));
        deadline.schedule(later, PassMode::LogicOnly);
        assert_eq!(deadline.take_due(later), Some(PassMode::Full));
        assert_eq!(deadline.take_due(later), None);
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

    #[test]
    fn document_surface_attaches_at_the_restored_window_size() {
        let builder_size = (400, 240);
        let restored_size = (800, 600);
        let opened = open_document_window(
            || Ok(Cell::new(builder_size)),
            |window| {
                window.set(restored_size);
                Some("pending bounds")
            },
            |window| Ok(window.get()),
        );
        let Ok((window, surface_size, pending)) = opened else {
            panic!("the document opens");
        };
        assert_eq!(
            surface_size, restored_size,
            "the surface is configured at the restored size, not the builder's"
        );
        assert_eq!(window.get(), surface_size);
        assert_eq!(pending, Some("pending bounds"));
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

#[cfg(feature = "wgpu_no_default_features")]
pub(super) fn create_document_window(
    ctx: &egui::Context,
    event_loop: &winit::event_loop::ActiveEventLoop,
    builder: &egui::ViewportBuilder,
    owner: Option<egui_winit::OwnerHandle>,
) -> Result<winit::window::Window, winit::error::OsError> {
    let attributes =
        egui_winit::create_winit_window_attributes_with_startup_notify(ctx, builder.clone(), false);
    let attributes =
        egui_winit::apply_monitor_to_window_attributes(attributes, builder, event_loop);
    let attributes = egui_winit::apply_owner_to_window_attributes(attributes, owner);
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

/// Applies named native viewport commands without treating logic-only output as a snapshot.
pub(super) fn apply_logic_commands(
    commands: &mut egui::OrderedViewportIdMap<Vec<egui::ViewportCommand>>,
    mut process: impl FnMut(ViewportId, Vec<egui::ViewportCommand>),
) -> bool {
    let close = commands
        .remove(&ViewportId::ROOT)
        .is_some_and(|commands| commands.contains(&egui::ViewportCommand::Close));
    for (id, commands) in core::mem::take(commands) {
        process(id, commands);
    }
    close
}

/// Deliver a logical-root Close through the next app pass, so `CancelClose` still works.
pub(super) fn queue_close(ctx: &egui::Context, info: &mut egui::ViewportInfo, close: bool) {
    info.events.clear();
    if close {
        info.events.push(egui::ViewportEvent::Close);
        ctx.request_repaint_of(ViewportId::ROOT);
    }
}
