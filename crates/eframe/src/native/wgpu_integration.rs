//! Note that this file contains code very similar to [`super::glow_integration`].
//! When making changes to one you often also want to apply it to the other.
//!
//! This is also very complex code, and not very pretty.
//! There is a bunch of improvements we could do,
//! like removing a bunch of `unwraps`.

use core::{cell::RefCell, num::NonZeroU32};
use std::{rc::Rc, sync::Arc, time::Instant};

use egui_winit::ActionRequested;
use parking_lot::Mutex;
use raw_window_handle::{HasDisplayHandle as _, HasWindowHandle as _};
use winit::{
    event_loop::{ActiveEventLoop, EventLoop, EventLoopProxy},
    window::{Window, WindowId},
};

use ahash::HashMap;
use egui::{
    DeferredViewportUiCallback, FullOutput, ImmediateViewport, OrderedViewportIdMap, TexturesDelta,
    ViewportBuilder, ViewportClass, ViewportId, ViewportIdPair, ViewportIdSet, ViewportInfo,
    ViewportOutput,
};
#[cfg(feature = "accesskit")]
use egui_winit::accesskit_winit;
use log::warn;
use winit_integration::UserEvent;

use crate::{
    App, AppCreator, CreationContext, NativeOptions, Result, RootViewportMode, Storage,
    ViewportOpenStage,
    native::{
        epi_integration::EpiIntegration,
        winit_integration::{
            EventResult, PassMode, apply_window_frame_of_pass, paints_immediate_viewport,
            sleep_if_invisible_or_minimized,
        },
    },
};

use super::{
    epi_integration, event_loop_context, winit_integration,
    winit_integration::{AccessKitActivation, WinitApp},
};

// ----------------------------------------------------------------------------
// Types:

pub struct WgpuWinitApp<'app> {
    repaint_proxy: Arc<Mutex<EventLoopProxy<UserEvent>>>,
    app_name: String,
    native_options: NativeOptions,

    /// Set at initialization, then taken and set to `None` in `init_run_state`.
    app_creator: Option<AppCreator<'app>>,

    /// Set when we are actually up and running.
    running: Option<WgpuWinitRunning<'app>>,

    /// An optional pre-existing egui context. If `Some`, it is used instead of
    /// creating a new one via [`winit_integration::create_egui_context`]. Taken during initialization.
    egui_ctx: Option<egui::Context>,
}

/// State that is initialized when the application is first starts running via
/// a Resumed event. On Android this ensures that any graphics state is only
/// initialized once the application has an associated `SurfaceView`.
struct WgpuWinitRunning<'app> {
    integration: EpiIntegration,

    /// The users application.
    app: Box<dyn 'app + App>,

    /// Wrapped in an `Rc<RefCell<…>>` so it can be re-entrantly shared via a weak-pointer.
    shared: Rc<RefCell<SharedState>>,
}

/// Everything needed by the immediate viewport renderer.\
///
/// This is shared by all viewports.
///
/// Wrapped in an `Rc<RefCell<…>>` so it can be re-entrantly shared via a weak-pointer.
pub struct SharedState {
    egui_ctx: egui::Context,
    viewports: Viewports,
    painter: egui_wgpu::winit::Painter,
    viewport_from_window: HashMap<WindowId, ViewportId>,
    focused_viewport: Option<ViewportId>,
    resized_viewport: Option<ViewportId>,

    /// When each viewport last handed its AccessKit tree to the platform adapter, and the focus it held, for
    /// [`hold_back_accesskit`].
    accesskit_handed: HashMap<ViewportId, (Instant, egui::accesskit::NodeId)>,

    /// Passed on to each [`egui_winit::State`]. See [`NativeOptions::clipboard_shortcuts`].
    clipboard_shortcuts: bool,

    /// Each window's AccessKit adapter sends its events through this.
    event_loop_proxy: EventLoopProxy<UserEvent>,

    accesskit_activation: AccessKitActivation,

    /// Texture changes not yet applied. Every viewport paints with the one renderer, so they wait here, in the order
    /// egui made them, for whichever viewport paints next: a viewport that is not painted (a minimized root, a window
    /// that closes) holds back no allocation another viewport's later updates need.
    pending_delta: TexturesDelta,
    failed_opens: Option<super::windowless_root::FailedOpens>,

    /// Windows replaced by a recreated viewport's new window, for [`WinitApp::take_replaced_windows`].
    replaced_windows: Vec<(WindowId, WindowId)>,
}

impl Drop for SharedState {
    fn drop(&mut self) {
        // Avoid debug panic when dropping unapplied deltas on teardown
        self.pending_delta.clear();
    }
}

pub type Viewports = egui::OrderedViewportIdMap<Viewport>;

/// What an immediate viewport's window was last painted with ([`Viewport::last_paint`]).
#[derive(PartialEq)]
struct LastPaint {
    shapes: Vec<egui::epaint::ClippedShape>,
    pixels_per_point: f32,
    size: winit::dpi::PhysicalSize<u32>,
    window: winit::window::WindowId,
    transparent: Option<bool>,

    /// The frame the painter finishes ([`egui::ViewportCommand::WindowFrame`]): a frame that
    /// changes, comes or goes is painted even when the shapes are the same.
    frame: Option<egui::WindowFrame>,
}

/// Whether an immediate viewport's window is painted with `painting`: on its first paint, when
/// nothing was presented since the window last lost what it showed, when anything differs from
/// `last`, and on every pass whose shapes draw content kept outside them
/// ([`draws_content_outside_shapes`]): equal shapes do not show that such content is unchanged.
fn needs_paint(
    last: Option<&LastPaint>,
    painting: &LastPaint,
    show_after_first_paint: bool,
) -> bool {
    show_after_first_paint
        || last != Some(painting)
        || painting
            .shapes
            .iter()
            .any(|clipped| draws_content_outside_shapes(&clipped.shape))
}

/// Whether a viewport was asked for a painted frame, also while its window is hidden: a screenshot
/// or [`ActionRequested::PaintWhileHidden`].
fn paint_requested(actions: &[ActionRequested]) -> bool {
    actions.iter().any(ActionRequested::wants_paint)
}

/// Whether an immediate viewport's pass, which drew `painting`, is painted to its window: always
/// when a painted frame was requested, otherwise when the window isn't `hidden` and
/// [`needs_paint`].
fn paints_pass(
    hidden: bool,
    actions: &[ActionRequested],
    last: Option<&LastPaint>,
    painting: &LastPaint,
    show_after_first_paint: bool,
) -> bool {
    paint_requested(actions) || (!hidden && needs_paint(last, painting, show_after_first_paint))
}

/// Takes out of `actions` the requests that painting this frame answers, and returns the
/// callbacks of the screenshots among them. The clipboard requests stay.
fn take_paint_requests(actions: &mut Vec<ActionRequested>) -> Vec<egui::ScreenshotCallback> {
    let mut callbacks = Vec::new();
    actions.retain(|action| {
        if let ActionRequested::Screenshot(callback) = action {
            callbacks.push(callback.clone());
        }
        !action.wants_paint()
    });
    callbacks
}

/// Puts the screenshot callbacks a paint left unanswered (it had no surface to draw for) back
/// into `actions`, so the viewport's next paint answers them.
fn keep_unanswered(
    actions: &mut Vec<ActionRequested>,
    callbacks: impl IntoIterator<Item = egui::ScreenshotCallback>,
) {
    actions.extend(callbacks.into_iter().map(ActionRequested::Screenshot));
}

/// Whether `shape`, or a shape nested in it, draws content the shape does not hold: a paint
/// callback, which compares equal while the GPU state it draws changes, or a mesh or rectangle
/// filled with a user texture, whose pixels the app can replace under the same id.
fn draws_content_outside_shapes(shape: &egui::Shape) -> bool {
    match shape {
        egui::Shape::Callback(_) => true,
        egui::Shape::Vec(shapes) => shapes.iter().any(draws_content_outside_shapes),
        egui::Shape::PaintChunk(shapes) => shapes
            .iter()
            .any(|clipped| draws_content_outside_shapes(&clipped.shape)),
        _ => matches!(shape.texture_id(), egui::TextureId::User(_)),
    }
}

pub struct Viewport {
    ids: ViewportIdPair,
    class: ViewportClass,
    builder: ViewportBuilder,

    /// The transparency set by the last [`egui::ViewportCommand::Transparent`], which
    /// `builder` does not record. See [`Self::transparent`].
    commanded_transparent: Option<bool>,

    /// The frame set by the last [`egui::ViewportCommand::WindowFrame`], which the painter finishes.
    frame: Option<egui::WindowFrame>,

    deferred_commands: Vec<egui::viewport::ViewportCommand>,
    info: ViewportInfo,
    actions_requested: Vec<ActionRequested>,

    /// `None` for sync viewports.
    viewport_ui_cb: Option<Arc<DeferredViewportUiCallback>>,

    /// What eframe reported to [`crate::ViewportHooks::window_attached`] for `window`.
    ///
    /// Declared before `window` so that dropping the viewport reports the detach first.
    window_attachment: Option<super::viewport_hooks::WindowAttachment>,

    /// The owner this window was created with, which a modal window keeps disabled
    /// ([`egui::ViewportBuilder::with_modal`]). Declared before `window` so that dropping the
    /// viewport enables the owner before the window is destroyed.
    ownership: super::winit_integration::WindowOwnership,

    /// Window surface state that's initialized when the app starts running via a Resumed event
    /// and on Android will also be destroyed if the application is paused.
    window: Option<Arc<Window>>,

    /// `window` and `egui_winit` are initialized together.
    egui_winit: Option<egui_winit::State>,

    /// The window was created hidden and is shown once the viewport has painted.
    show_after_first_paint: bool,

    /// What an immediate viewport's window shows: the shapes, scale, size and transparency of
    /// its last paint, and the window it went to. A pass that draws the same again isn't painted,
    /// as while another window is resized, which runs every immediate viewport's pass, unless its
    /// shapes hold a paint callback or a user texture ([`needs_paint`]).
    last_paint: Option<LastPaint>,

    /// The inner size before the commands applied when the window was first shown, so the
    /// surface is resized if they changed it.
    first_show_inner_size: Option<winit::dpi::PhysicalSize<u32>>,

    requested_visible: Option<bool>,

    /// The visibility of a window that was closed to be created again, for its replacement.
    recreated_visible: Option<bool>,

    /// The size and position of a window that was closed to be created again, for its replacement.
    restore_geometry: Option<egui_winit::RecreatedWindowBounds>,
}

// ----------------------------------------------------------------------------

impl<'app> WgpuWinitApp<'app> {
    pub fn new(
        event_loop: &EventLoop<UserEvent>,
        app_name: &str,
        native_options: NativeOptions,
        egui_ctx: Option<egui::Context>,
        app_creator: AppCreator<'app>,
    ) -> Self {
        profiling::function_scope!();

        #[cfg(feature = "__screenshot")]
        assert!(
            std::env::var("EFRAME_SCREENSHOT_TO").is_err(),
            "EFRAME_SCREENSHOT_TO not yet implemented for wgpu backend"
        );

        Self {
            repaint_proxy: Arc::new(Mutex::new(event_loop.create_proxy())),
            app_name: app_name.to_owned(),
            native_options,
            running: None,
            app_creator: Some(app_creator),
            egui_ctx,
        }
    }

    /// Create a window for all viewports lacking one.
    fn initialized_all_windows(&mut self, event_loop: &ActiveEventLoop) {
        let Some(running) = &mut self.running else {
            return;
        };
        let mut shared = running.shared.borrow_mut();
        let SharedState {
            viewports,
            painter,
            viewport_from_window,
            clipboard_shortcuts,
            event_loop_proxy,
            failed_opens,
            replaced_windows,
            ..
        } = &mut *shared;

        let mut ids: Vec<ViewportId> = viewports.keys().copied().collect();
        // This runs on every window event.
        if super::winit_integration::has_owned_windows(
            viewports.values().map(|viewport| viewport.builder.owner),
        ) {
            drop_orphaned_windows(viewports, painter, &running.integration.egui_ctx, None);
            super::winit_integration::sort_owners_first(&mut ids, |id| {
                viewports.get(&id)?.builder.owner
            });
        }
        for id in ids {
            // The orphans are dropped, and their owners come first.
            let owner = resolve_owner(viewports, id, &[]);
            let Some(viewport) = viewports.get_mut(&id) else {
                continue;
            };
            if let Some(failed) = failed_opens.as_mut() {
                if viewport.class == ViewportClass::Deferred {
                    viewport.initialize_document(
                        event_loop,
                        &running.integration.egui_ctx,
                        viewport_from_window,
                        replaced_windows,
                        painter,
                        *clipboard_shortcuts,
                        event_loop_proxy,
                        failed,
                        owner,
                    );
                    if let Some(window) = &viewport.window
                        && viewport.show_after_first_paint
                    {
                        window.request_redraw();
                    }
                }
                continue;
            }
            viewport.initialize_window(
                event_loop,
                &running.integration.egui_ctx,
                viewport_from_window,
                replaced_windows,
                painter,
                *clipboard_shortcuts,
                event_loop_proxy,
                owner,
            );
        }
        if failed_opens
            .as_ref()
            .is_some_and(|failed| failed.has_pending())
        {
            running
                .integration
                .egui_ctx
                .request_repaint_of(ViewportId::ROOT);
        }
    }

    #[cfg(target_os = "android")]
    fn recreate_window(&self, event_loop: &ActiveEventLoop, running: &WgpuWinitRunning<'app>) {
        let SharedState {
            egui_ctx,
            viewports,
            viewport_from_window,
            painter,
            clipboard_shortcuts,
            event_loop_proxy,
            replaced_windows,
            ..
        } = &mut *running.shared.borrow_mut();

        initialize_or_update_viewport(
            viewports,
            ViewportIdPair::ROOT,
            ViewportClass::Root,
            self.native_options.viewport.clone(),
            None,
            painter,
        )
        .initialize_window(
            event_loop,
            egui_ctx,
            viewport_from_window,
            replaced_windows,
            painter,
            *clipboard_shortcuts,
            event_loop_proxy,
            super::winit_integration::CreatedOwner::None,
        );
    }

    #[cfg(target_os = "android")]
    fn drop_window(&mut self) -> Result<(), egui_wgpu::WgpuError> {
        if let Some(running) = &mut self.running {
            let SharedState {
                egui_ctx,
                viewports,
                painter,
                accesskit_activation,
                ..
            } = &mut *running.shared.borrow_mut();
            viewports.remove(&ViewportId::ROOT);
            accesskit_activation.retain(egui_ctx, &viewports.keys().copied().collect());
            pollster::block_on(painter.set_window(ViewportId::ROOT, None))?;
        }
        Ok(())
    }

    fn init_run_state(
        &mut self,
        egui_ctx: egui::Context,
        event_loop: &ActiveEventLoop,
        storage: Option<Box<dyn Storage>>,
        window: Option<Window>,
        builder: ViewportBuilder,
    ) -> crate::Result<&mut WgpuWinitRunning<'app>> {
        profiling::function_scope!();
        let failed_opens = window
            .is_none()
            .then(|| super::windowless_root::FailedOpens::for_logical_root(event_loop));
        // Inject the display handle into the wgpu setup so that wgpu can create
        // surfaces on platforms that require it (e.g. GLES on Wayland).
        let mut wgpu_options = self.native_options.wgpu_options.clone();
        if let egui_wgpu::WgpuSetup::CreateNew(ref mut create_new) = wgpu_options.wgpu_setup
            && create_new.display_handle.is_none()
        {
            create_new.display_handle = Some(Box::new(event_loop.owned_display_handle()));
        }
        let mut painter = pollster::block_on(egui_wgpu::winit::Painter::new(
            egui_ctx.clone(),
            wgpu_options,
            self.native_options.viewport.transparent.unwrap_or(false),
            egui_wgpu::RendererOptions {
                msaa_samples: self.native_options.multisampling as _,
                depth_stencil_format: egui_wgpu::depth_format_from_bits(
                    self.native_options.depth_buffer,
                    self.native_options.stencil_buffer,
                ),
                dithering: self.native_options.dithering,
                ..Default::default()
            },
        ));

        let mut viewport_info = ViewportInfo::default();
        let window = window.map(Arc::new);
        if let Some(window) = &window {
            egui_winit::update_viewport_info(&mut viewport_info, &egui_ctx, window, true);
            let pixels_per_point = egui_winit::pixels_per_point(&egui_ctx, window);
            egui_ctx.input_mut(|i| {
                i.raw
                    .viewports
                    .insert(ViewportId::ROOT, viewport_info.clone());
                i.pixels_per_point = pixels_per_point;
            });
            profiling::scope!("set_window");
            pollster::block_on(painter.set_window(ViewportId::ROOT, Some(Arc::clone(window))))?;
        } else {
            super::windowless_root::init_wgpu(&mut painter, event_loop)?;
            viewport_info.title = builder.title.clone();
            viewport_info.focused = Some(false);
            egui_ctx.input_mut(|i| {
                i.raw.focused = false;
                i.raw
                    .viewports
                    .insert(ViewportId::ROOT, viewport_info.clone());
            });
        }

        let wgpu_render_state = painter.render_state();

        let integration = EpiIntegration::new(
            egui_ctx.clone(),
            window.as_ref(),
            event_loop,
            &self.app_name,
            &self.native_options,
            storage,
            #[cfg(feature = "glow")]
            None,
            #[cfg(feature = "glow")]
            None,
            wgpu_render_state.clone(),
        );

        {
            let event_loop_proxy = Arc::clone(&self.repaint_proxy);

            egui_ctx.set_request_repaint_callback(move |info| {
                log::trace!("request_repaint_callback: {info:?}");
                let when = Instant::now() + info.delay;
                let cumulative_pass_nr = info.current_cumulative_pass_nr;

                event_loop_proxy
                    .lock()
                    .send_event(UserEvent::RequestRepaint {
                        when,
                        cumulative_pass_nr,
                        viewport_id: info.viewport_id,
                    })
                    .ok();
            });
        }

        let egui_winit = window.as_ref().map(|window| {
            let mut state = egui_winit::State::new(
                egui_ctx.clone(),
                ViewportId::ROOT,
                event_loop,
                Some(window.scale_factor() as f32),
                event_loop.system_theme(),
                painter.max_texture_side(),
            );
            state.set_clipboard_shortcuts(self.native_options.clipboard_shortcuts);
            #[cfg(target_os = "windows")]
            super::viewport_hooks::install_windows_clipboard_publisher(&mut state);
            #[cfg(feature = "accesskit")]
            state.init_accesskit(event_loop, window, self.repaint_proxy.lock().clone());
            state
        });

        let app_creator = core::mem::take(&mut self.app_creator)
            .expect("Single-use AppCreator has unexpectedly already been taken");

        crate::maybe_attach_inspection_plugin(&egui_ctx, Some(self.app_name.clone()));

        let cc = CreationContext {
            egui_ctx: egui_ctx.clone(),
            integration_info: integration.frame.info().clone(),
            storage: integration.frame.storage(),
            #[cfg(feature = "glow")]
            gl: None,
            #[cfg(feature = "glow")]
            get_proc_address: None,
            wgpu_render_state,
            window: window.clone(),
            raw_display_handle: if let Some(window) = &window {
                window.display_handle().map(|h| h.as_raw())
            } else {
                event_loop.display_handle().map(|h| h.as_raw())
            },
            owned_display_handle: Some(event_loop.owned_display_handle()),
            raw_window_handle: window
                .as_ref()
                .ok_or(raw_window_handle::HandleError::NotSupported)
                .and_then(|window| window.window_handle().map(|h| h.as_raw())),
        };
        let app = {
            profiling::scope!("user_app_creator");
            app_creator(&cc).map_err(crate::Error::AppCreation)?
        };

        let mut viewport_from_window = HashMap::default();
        if let Some(window) = &window {
            viewport_from_window.insert(window.id(), ViewportId::ROOT);
            super::viewport_hooks::with(|hooks| hooks.window_created(ViewportId::ROOT, window));
        }
        let logical_root = window.is_none();

        let mut viewports = Viewports::default();
        viewports.insert(
            ViewportId::ROOT,
            Viewport {
                ids: ViewportIdPair::ROOT,
                class: ViewportClass::Root,
                builder,
                commanded_transparent: None,
                frame: None,
                deferred_commands: vec![],
                info: viewport_info,
                actions_requested: Default::default(),
                viewport_ui_cb: None,
                window_attachment: None,
                ownership: Default::default(),
                window,
                egui_winit,
                show_after_first_paint: false,
                last_paint: None,
                first_show_inner_size: None,
                requested_visible: Some(true),
                recreated_visible: None,
                restore_geometry: None,
            },
        );
        if let Some(root) = viewports.get_mut(&ViewportId::ROOT) {
            super::viewport_hooks::sync_window(
                &mut root.window_attachment,
                ViewportId::ROOT,
                root.window.as_ref(),
            );
        }

        let shared = Rc::new(RefCell::new(SharedState {
            egui_ctx,
            viewport_from_window,
            viewports,
            painter,
            focused_viewport: (!logical_root).then_some(ViewportId::ROOT),
            resized_viewport: None,
            accesskit_handed: HashMap::default(),
            clipboard_shortcuts: self.native_options.clipboard_shortcuts,
            event_loop_proxy: self.repaint_proxy.lock().clone(),
            accesskit_activation: AccessKitActivation::default(),
            pending_delta: Default::default(),
            failed_opens,
            replaced_windows: Vec::new(),
        }));

        {
            // Create a weak pointer so that we don't keep state alive for too long.
            let shared = Rc::downgrade(&shared);
            let beginning = integration.beginning;

            egui::Context::set_immediate_viewport_renderer(move |_egui_ctx, immediate_viewport| {
                if let Some(shared) = shared.upgrade() {
                    render_immediate_viewport(beginning, &shared, immediate_viewport);
                } else {
                    log::warn!("render_sync_callback called after window closed");
                }
            });
        }

        Ok(self.running.insert(WgpuWinitRunning {
            integration,
            app,
            shared,
        }))
    }
}

impl WinitApp for WgpuWinitApp<'_> {
    fn egui_ctx(&self) -> Option<&egui::Context> {
        self.running.as_ref().map(|r| &r.integration.egui_ctx)
    }

    fn has_logical_root(&self) -> bool {
        self.running.is_some()
            && self.native_options.root_viewport_mode == RootViewportMode::Windowless
    }

    fn run_logical_root(
        &mut self,
        event_loop: &ActiveEventLoop,
        mode: PassMode,
    ) -> Result<EventResult> {
        let Some(running) = &mut self.running else {
            return Ok(EventResult::Wait);
        };
        let result = running.run_logical_root(mode);
        if mode == PassMode::Full && matches!(result, EventResult::Wait) {
            self.initialized_all_windows(event_loop);
        }
        Ok(result)
    }

    fn window(&self, window_id: WindowId) -> Option<Arc<Window>> {
        self.running
            .as_ref()
            .and_then(|r| {
                let shared = r.shared.borrow();
                let id = shared.viewport_from_window.get(&window_id)?;
                shared.viewports.get(id).map(|v| v.window.clone())
            })
            .flatten()
    }

    fn window_id_from_viewport_id(&self, id: ViewportId) -> Option<WindowId> {
        Some(
            self.running
                .as_ref()?
                .shared
                .borrow()
                .viewports
                .get(&id)?
                .window
                .as_ref()?
                .id(),
        )
    }

    fn take_replaced_windows(&mut self) -> Vec<(WindowId, WindowId)> {
        self.running.as_ref().map_or_else(Vec::new, |running| {
            core::mem::take(&mut running.shared.borrow_mut().replaced_windows)
        })
    }

    fn save(&mut self) {
        log::debug!("WinitApp::save called");
        if let Some(running) = self.running.as_mut() {
            running.save();
        }
    }

    fn save_and_destroy(&mut self) {
        if let Some(mut running) = self.running.take() {
            running.save_and_destroy();
        }
    }

    fn run_ui_and_paint(
        &mut self,
        event_loop: &ActiveEventLoop,
        window_id: WindowId,
        mode: PassMode,
    ) -> Result<EventResult> {
        self.initialized_all_windows(event_loop);

        if let Some(running) = &mut self.running {
            running.run_ui_and_paint(window_id, event_loop, mode)
        } else {
            Ok(EventResult::Wait)
        }
    }

    fn resumed(&mut self, event_loop: &ActiveEventLoop) -> crate::Result<EventResult> {
        log::debug!("Event::Resumed");

        let running = if let Some(running) = &self.running {
            #[cfg(target_os = "android")]
            self.recreate_window(event_loop, running);
            running
        } else {
            let storage = if let Some(file) = &self.native_options.persistence_path {
                epi_integration::create_storage_with_file(file)
            } else {
                epi_integration::create_storage(
                    self.native_options
                        .viewport
                        .app_id
                        .as_ref()
                        .unwrap_or(&self.app_name),
                )
            };
            let egui_ctx = self
                .egui_ctx
                .take()
                .unwrap_or_else(|| winit_integration::create_egui_context(storage.as_deref()));
            let (window, builder) =
                if self.native_options.root_viewport_mode == RootViewportMode::Windowless {
                    (None, self.native_options.viewport.clone())
                } else {
                    let (window, builder) = create_window(
                        &egui_ctx,
                        event_loop,
                        storage.as_deref(),
                        &mut self.native_options,
                    )?;
                    (Some(window), builder)
                };
            self.init_run_state(egui_ctx, event_loop, storage, window, builder)?
        };

        let state = running.shared.borrow();
        let viewport = &state.viewports[&ViewportId::ROOT];
        if state.failed_opens.is_some() {
            Ok(EventResult::RepaintLogicalRootAt(
                Instant::now(),
                PassMode::Full,
            ))
        } else if let Some(window) = &viewport.window {
            Ok(EventResult::RepaintNow(window.id()))
        } else {
            Ok(EventResult::Wait)
        }
    }

    fn suspended(&mut self, _: &ActiveEventLoop) -> crate::Result<EventResult> {
        #[cfg(target_os = "android")]
        self.drop_window()?;
        Ok(EventResult::Save)
    }

    fn device_event(
        &mut self,
        _: &ActiveEventLoop,
        _: winit::event::DeviceId,
        event: winit::event::DeviceEvent,
    ) -> crate::Result<EventResult> {
        if let winit::event::DeviceEvent::MouseMotion { delta } = event
            && let Some(running) = &mut self.running
        {
            // `MouseMotion` is not associated with any window, so we deliver it to
            // the viewport that has the pointer (or an ongoing drag), preferring the focused one.
            // We don't require that viewport to have focus, since another viewport may have stolen it
            // (e.g. on Wayland, where focus-stealing prevention can refuse `ViewportCommand::Focus`).
            let mut shared = running.shared.borrow_mut();
            let focused_viewport = shared.focused_viewport;
            let viewports = &mut shared.viewports;
            if let Some((window_id, repaint)) = focused_viewport
                .and_then(|id| viewports.get_mut(&id))
                .and_then(|viewport| viewport.on_mouse_motion(delta))
                .or_else(|| {
                    viewports
                        .values_mut()
                        .find_map(|viewport| viewport.on_mouse_motion(delta))
                })
            {
                // The motion is in egui's input either way. With no button held, the app's pointer-move gate
                // decides whether it needs a pass of its own.
                if repaint {
                    return Ok(EventResult::RepaintNext(window_id));
                }
            }
        }

        Ok(EventResult::Wait)
    }

    fn window_event(
        &mut self,
        event_loop: &ActiveEventLoop,
        window_id: WindowId,
        event: winit::event::WindowEvent,
    ) -> crate::Result<EventResult> {
        self.initialized_all_windows(event_loop);

        if let Some(running) = &mut self.running {
            Ok(running.on_window_event(window_id, &event))
        } else {
            // running is removed to get ready for exiting
            Ok(EventResult::Exit)
        }
    }

    #[cfg(feature = "accesskit")]
    fn on_accesskit_event(&mut self, event: accesskit_winit::Event) -> crate::Result<EventResult> {
        if let Some(running) = &mut self.running {
            let mut shared_lock = running.shared.borrow_mut();
            let SharedState {
                viewport_from_window,
                viewports,
                accesskit_activation,
                ..
            } = &mut *shared_lock;
            if let Some(&viewport_id) = viewport_from_window.get(&event.window_id)
                && let Some(viewport) = viewports.get_mut(&viewport_id)
                // Not an earlier window of a recreated viewport, which the app may still hold.
                && viewport.window.as_ref().is_some_and(|w| w.id() == event.window_id)
                && let Some(egui_winit) = &mut viewport.egui_winit
            {
                return Ok(winit_integration::on_accesskit_window_event(
                    egui_winit,
                    accesskit_activation,
                    viewport_id,
                    event.window_id,
                    &event.window_event,
                ));
            }
        }

        Ok(EventResult::Wait)
    }
}

impl WgpuWinitRunning<'_> {
    /// Saves the application state
    fn save(&mut self) {
        let shared = self.shared.borrow();
        // This is done because of the "save on suspend" logic on Android. Once the application is suspended, there is no window associated to it.
        let window = if let Some(Viewport { window, .. }) = shared.viewports.get(&ViewportId::ROOT)
        {
            window.as_deref()
        } else {
            None
        };
        self.integration.save(self.app.as_mut(), window);
    }

    fn save_and_destroy(&mut self) {
        profiling::function_scope!();

        // Finish pending screenshot callbacks before document teardown notifications, the final
        // save and App::on_exit.
        self.shared.borrow_mut().painter.finish_screenshots();

        // An accepted logical-root quit skips the pruning pass, so report the documents it still
        // publishes here, without a shared borrow and before any exit callback or drop.
        let (documents, detached) = {
            let mut shared = self.shared.borrow_mut();
            let SharedState {
                viewports,
                viewport_from_window,
                failed_opens,
                ..
            } = &mut *shared;
            let documents = super::run::take_quit_documents(
                failed_opens.is_some(),
                self.integration.should_close(),
                viewports.keys().copied(),
                viewport_from_window,
            );
            let detached: Vec<_> = documents
                .iter()
                .filter_map(|id| viewports.get_mut(id)?.window_attachment.take())
                .collect();
            (documents, detached)
        };
        super::run::notify_documents_destroyed(documents);
        // Report their detaches too, in the same order.
        drop(detached);

        self.integration.egui_ctx.on_exit();
        self.save();

        #[cfg(feature = "glow")]
        self.app.on_exit(None);

        #[cfg(not(feature = "glow"))]
        self.app.on_exit();

        let mut shared = self.shared.borrow_mut();
        shared.painter.destroy();
    }

    fn run_logical_root(&mut self, mode: PassMode) -> EventResult {
        let now = Instant::now();
        let (input, failures) = {
            let mut shared = self.shared.borrow_mut();
            let viewports = shared
                .viewports
                .iter()
                .map(|(id, viewport)| (*id, viewport.info.clone()))
                .collect();
            let failures = shared
                .failed_opens
                .as_mut()
                .map_or_else(Vec::new, |failed| failed.take_pending());
            (
                super::windowless_root::root_input(viewports, shared.painter.max_texture_side()),
                failures,
            )
        };
        for failure in failures {
            self.app.on_viewport_open_failed(&failure);
        }
        self.integration.pre_update();
        if mode == PassMode::LogicOnly {
            let mut output =
                self.integration
                    .update_logic_only(self.app.as_mut(), input, Vec::new());
            self.shared.borrow_mut().painter.wait_for_screenshots();
            if self.integration.should_close() {
                return EventResult::CloseLogicalRoot;
            }
            let mut state = self.shared.borrow_mut();
            let mut newly_requested = false;
            let close = super::windowless_root::apply_logic_commands(
                &mut output.viewport_commands,
                |id, commands| {
                    if let Some(viewport) = state.viewports.get_mut(&id) {
                        newly_requested |= viewport.process_commands_requesting_paint(
                            &self.integration.egui_ctx,
                            commands,
                        );
                    }
                },
            );
            if newly_requested {
                // Only a full pass runs the ui that paints an immediate viewport and answers
                // the request.
                self.integration
                    .egui_ctx
                    .request_repaint_of(ViewportId::ROOT);
            }
            if let Some(root) = state.viewports.get_mut(&ViewportId::ROOT) {
                super::windowless_root::queue_close(
                    &self.integration.egui_ctx,
                    &mut root.info,
                    close,
                );
            }
            return EventResult::Wait;
        }
        // Immediate children can re-enter the renderer. No shared borrow spans user code.
        let FullOutput {
            mut textures_delta,
            mut viewport_output,
            ..
        } = self
            .integration
            .update(self.app.as_mut(), None, input, Vec::new());
        // The screenshots the immediate viewports took are answered now that the app's ui has
        // returned: the viewports may not be painted again.
        self.shared.borrow_mut().painter.wait_for_screenshots();
        if self.integration.should_close() {
            // No child can paint again after the application has accepted shutdown.
            textures_delta.clear();
            return EventResult::CloseLogicalRoot;
        }
        let mut shared = self.shared.borrow_mut();
        let SharedState {
            egui_ctx,
            viewports,
            painter,
            viewport_from_window,
            accesskit_activation,
            pending_delta,
            failed_opens,
            ..
        } = &mut *shared;
        if let Some(failed) = failed_opens {
            failed.retain_declared(|id| viewport_output.contains_key(&id));
        }
        let mut close_again = false;
        if let Some(root_output) = viewport_output.get_mut(&ViewportId::ROOT) {
            close_again = root_output
                .commands
                .iter()
                .any(|command| matches!(command, egui::ViewportCommand::Close));
            root_output.commands.clear();
        }
        if let Some(root) = viewports.get_mut(&ViewportId::ROOT) {
            root.info.events.clear();
            if close_again {
                root.info.events.push(egui::ViewportEvent::Close);
            }
        }
        queue_textures(pending_delta, textures_delta, viewports);
        handle_viewport_output(
            egui_ctx,
            &viewport_output,
            viewports,
            painter,
            viewport_from_window,
            accesskit_activation,
            PruneViewports::PublishedOnly,
        );
        if close_again {
            egui_ctx.request_repaint_of(ViewportId::ROOT);
        }
        self.integration
            .report_frame_time(now.elapsed().as_secs_f32());
        self.integration.maybe_autosave(self.app.as_mut(), None);
        EventResult::Wait
    }

    /// This is called both for the root viewport, and all deferred viewports.
    fn run_ui_and_paint(
        &mut self,
        window_id: WindowId,
        event_loop: &ActiveEventLoop,
        mode: PassMode,
    ) -> Result<EventResult> {
        profiling::function_scope!();

        let Some(viewport_id) = self
            .shared
            .borrow()
            .viewport_from_window
            .get(&window_id)
            .copied()
        else {
            return Ok(EventResult::Wait);
        };

        profiling::finish_frame!();

        let Self {
            app,
            integration,
            shared,
        } = self;

        let mut frame_timer = crate::stopwatch::Stopwatch::new();
        frame_timer.start();

        let (viewport_ui_cb, raw_input, key_tokens, is_visible, show_ui) = {
            profiling::scope!("Prepare");
            let mut shared_lock = shared.borrow_mut();

            let SharedState {
                viewports,
                painter,
                failed_opens,
                resized_viewport,
                ..
            } = &mut *shared_lock;

            if viewport_id != ViewportId::ROOT {
                // The window may have lost what it showed (an OS asks for a redraw when it
                // shows a window again): its next pass is painted.
                if let Some(viewport) = viewports.get_mut(&viewport_id) {
                    viewport.last_paint = None;
                }
                let Some(viewport) = viewports.get(&viewport_id) else {
                    return Ok(EventResult::Wait);
                };

                if viewport.viewport_ui_cb.is_none() {
                    // This will only happen if this is an immediate viewport.
                    // That means that the viewport cannot be rendered by itself and needs his parent to be rendered.
                    if let Some(parent) = viewports.get(&viewport.ids.parent)
                        && let Some(window) = parent.window.as_ref()
                    {
                        // While macOS resizes the window, its parent paints it at once, so its
                        // frame is presented in the resize's transaction instead of the last one
                        // stretched to the new size.
                        let resizing =
                            cfg!(target_os = "macos") && *resized_viewport == Some(viewport_id);
                        return Ok(if resizing {
                            EventResult::RepaintNow(window.id())
                        } else {
                            EventResult::RepaintNext(window.id())
                        });
                    }
                    if viewport.ids.parent == ViewportId::ROOT && failed_opens.is_some() {
                        return Ok(EventResult::RepaintLogicalRootAt(Instant::now(), mode));
                    }
                    return Ok(EventResult::Wait);
                }
            }

            let Some(viewport) = viewports.get_mut(&viewport_id) else {
                return Ok(EventResult::Wait);
            };

            let Viewport {
                viewport_ui_cb,
                window,
                egui_winit,
                info,
                ..
            } = viewport;

            let viewport_ui_cb = viewport_ui_cb.clone();

            let Some(window) = window else {
                return Ok(EventResult::Wait);
            };
            egui_winit::update_viewport_info(info, &integration.egui_ctx, window, false);

            // A hidden window is not painted, since nothing would be shown — unless someone
            // wants the pixels anyway, e.g. to screenshot an app that is in the background:
            let is_visible = viewport.info.visible().unwrap_or(true)
                || paint_requested(&viewport.actions_requested);

            {
                profiling::scope!("set_window");
                painter.set_viewport_transparent(
                    viewport_id,
                    viewport
                        .commanded_transparent
                        .or(viewport.builder.transparent),
                );
                pollster::block_on(painter.set_window(viewport_id, Some(Arc::clone(window))))?;
            }

            let Some(egui_winit) = egui_winit.as_mut() else {
                return Ok(EventResult::Wait);
            };
            let (mut raw_input, key_tokens) = egui_winit.take_egui_input_with_key_tokens(window);

            let show_ui = mode == PassMode::Full
                && (is_visible || is_viewport_or_descendant_visible(viewports, viewport_id));

            integration.pre_update();

            raw_input.time = Some(integration.beginning.elapsed().as_secs_f64());
            raw_input.viewports = viewports
                .iter()
                .map(|(id, viewport)| (*id, viewport.info.clone()))
                .collect();

            (viewport_ui_cb, raw_input, key_tokens, is_visible, show_ui)
        };

        if !show_ui {
            // Nothing will be shown, so we run no egui pass at all.
            // That way all ui state is left untouched, and is still there
            // when this viewport becomes visible again.
            let is_root_viewport = viewport_ui_cb.is_none();
            if is_root_viewport {
                // The app logic keeps ticking, so it can e.g. ask to be shown again:
                let egui::LogicOutput {
                    platform_output,
                    viewport_commands,
                } = integration.update_logic_only(app.as_mut(), raw_input, key_tokens);

                let mut shared_mut = shared.borrow_mut();
                let SharedState { viewports, .. } = &mut *shared_mut;

                if let Some(viewport) = viewports.get_mut(&viewport_id) {
                    viewport.info.events.clear(); // they should have been processed
                    if let Viewport {
                        window: Some(window),
                        egui_winit: Some(egui_winit),
                        ..
                    } = viewport
                    {
                        egui_winit.handle_platform_output_with_event_loop(
                            window,
                            event_loop,
                            platform_output,
                        );
                    }
                }

                let mut newly_requested = false;
                for (id, commands) in viewport_commands {
                    if let Some(viewport) = viewports.get_mut(&id) {
                        newly_requested |= viewport
                            .process_commands_requesting_paint(&integration.egui_ctx, commands);
                    }
                }
                if newly_requested {
                    // This pass served the repaint the command asked for without painting, so
                    // ask for the one that runs the ui and answers the request.
                    integration.egui_ctx.request_repaint_of(viewport_id);
                }
            }

            shared.borrow_mut().painter.wait_for_screenshots();

            sleep_if_invisible_or_minimized(
                shared
                    .borrow()
                    .viewports
                    .get(&viewport_id)
                    .and_then(|viewport| viewport.window.as_deref()),
            );

            return Ok(if integration.should_close() {
                EventResult::CloseRequested
            } else {
                EventResult::Wait
            });
        }

        // ------------------------------------------------------------

        // Runs the update, which could call immediate viewports,
        // so make sure we hold no locks here!
        let full_output = integration.update(
            app.as_mut(),
            viewport_ui_cb.as_deref(),
            raw_input,
            key_tokens,
        );

        // ------------------------------------------------------------

        let mut shared_mut = shared.borrow_mut();
        let prune = shared_mut.failed_opens.is_none();

        let SharedState {
            egui_ctx,
            viewports,
            painter,
            viewport_from_window,
            accesskit_activation,
            pending_delta,
            accesskit_handed,
            ..
        } = &mut *shared_mut;

        let FullOutput {
            mut platform_output,
            textures_delta,
            shapes,
            pixels_per_point,
            mut viewport_output,
        } = full_output;

        queue_textures(pending_delta, textures_delta, viewports);

        if prune {
            remove_viewports_not_in(
                egui_ctx,
                viewports,
                painter,
                viewport_from_window,
                accesskit_activation,
                &viewport_output,
                false,
            );
        }

        // Synchronization between the integration layer and the painter layer
        if let Some(surface_config) = integration.frame.wgpu_surface_config {
            painter.set_surface_config(surface_config);
        }

        let Some(viewport) = viewports.get_mut(&viewport_id) else {
            return Ok(EventResult::Wait);
        };

        viewport.info.events.clear(); // they should have been processed

        let Viewport {
            window: Some(window),
            egui_winit: Some(egui_winit),
            ..
        } = viewport
        else {
            return Ok(EventResult::Wait);
        };

        // eframe handles platform output before the generic viewport-command loop. Pull this
        // viewport's IME permission commands forward so `IMEAllowed(false)` takes effect before
        // any surrounding text from this pass is published. An `IMEAllowed(true)` only becomes a
        // pending enable in the gate and is committed by this same platform-output pass if it
        // carries a real descriptor.
        let ime_commands = take_ime_allowed_commands(&mut viewport_output, viewport_id);
        if !ime_commands.is_empty() {
            egui_winit::process_viewport_commands(
                egui_ctx,
                &mut viewport.info,
                ime_commands,
                window,
                egui_winit,
                &mut viewport.actions_requested,
            );
        }

        hold_back_accesskit(
            egui_ctx,
            accesskit_handed,
            viewport_id,
            &mut platform_output,
        );
        egui_winit.handle_platform_output_with_event_loop(window, event_loop, platform_output);

        let vsync_secs = if is_visible {
            let clipped_primitives = egui_ctx.tessellate(shapes, pixels_per_point);

            let mut screenshot_callbacks = take_paint_requests(&mut viewport.actions_requested);
            apply_window_frame_of_pass(&viewport_output, viewport_id, &mut viewport.frame);
            painter.set_viewport_frame(viewport_id, viewport.frame);
            let vsync_secs = painter
                .paint_and_update_textures(
                    viewport_id,
                    pixels_per_point,
                    app.clear_color(&egui_ctx.global_style().visuals),
                    &clipped_primitives,
                    pending_delta,
                    &mut screenshot_callbacks,
                    window,
                )
                .unwrap_or_default();

            for action in viewport.actions_requested.drain(..) {
                match action {
                    ActionRequested::Screenshot { .. } | ActionRequested::PaintWhileHidden => {
                        // Taken by `take_paint_requests` above.
                    }
                    ActionRequested::Cut => {
                        egui_winit.request_cut(window);
                    }
                    ActionRequested::Copy => {
                        egui_winit.request_copy(window);
                    }
                    ActionRequested::Paste => {
                        // On Wayland this starts the bounded asynchronous paste bridge
                        // instead of a blocking `clipboard_text()`/image read.
                        egui_winit.request_paste(window);
                    }
                }
            }
            keep_unanswered(&mut viewport.actions_requested, screenshot_callbacks);

            if prune {
                integration.post_rendering(window);
            }
            if core::mem::take(&mut viewport.show_after_first_paint) {
                let mut positioning =
                    egui_winit::take_window_positioning_commands(&mut viewport.deferred_commands);
                if !egui_winit::has_window_state_command(&viewport.deferred_commands)
                    && let Some(output) = viewport_output.get_mut(&viewport_id)
                {
                    positioning.extend(egui_winit::take_window_positioning_commands(
                        &mut output.commands,
                    ));
                }
                egui_winit::RecreatedWindowBounds::update_pending_bounds(
                    &mut viewport.restore_geometry,
                    &positioning,
                );
                viewport.first_show_inner_size = Some(window.inner_size());
                egui_winit::process_viewport_commands(
                    &integration.egui_ctx,
                    &mut viewport.info,
                    positioning,
                    window,
                    egui_winit,
                    &mut viewport.actions_requested,
                );
                let visible = egui_winit::replacement_window_visibility(
                    viewport.requested_visible,
                    None,
                    core::iter::chain(
                        &viewport.deferred_commands,
                        viewport_output
                            .get(&viewport_id)
                            .into_iter()
                            .flat_map(|output| &output.commands),
                    ),
                ) != Some(false);
                viewport.ownership.set_shown(&viewport.builder, visible);
                window.set_visible(visible);
                viewport.requested_visible = Some(visible);
            }

            vsync_secs
        } else {
            0.0
        };

        // The screenshots this pass took, its immediate viewports' included, are answered now
        // that the app's ui has returned: the viewports may not be painted again.
        painter.wait_for_screenshots();

        let active_viewports_ids: ViewportIdSet = viewport_output.keys().copied().collect();

        handle_viewport_output(
            &integration.egui_ctx,
            &viewport_output,
            viewports,
            painter,
            viewport_from_window,
            accesskit_activation,
            PruneViewports::windowed(prune),
        );

        // Prune dead viewports only from a complete declaration snapshot.
        if prune {
            viewports.retain(|id, _| {
                let keep = active_viewports_ids.contains(id);
                if !keep {
                    super::viewport_hooks::with(|hooks| hooks.window_destroyed(*id));
                }
                keep
            });
            viewport_from_window.retain(|_, id| active_viewports_ids.contains(id));
            painter.gc_viewports(&active_viewports_ids);
        }

        let window = viewport_from_window
            .get(&window_id)
            .and_then(|id| viewports.get(id))
            .and_then(|vp| vp.window.as_ref());

        integration.report_frame_time(frame_timer.total_time_sec() - vsync_secs); // don't count auto-save time as part of regular frame time

        let window_for_autosave = if viewport_id == ViewportId::ROOT {
            window.map(|window| window.as_ref())
        } else {
            None
        };
        integration.maybe_autosave(app.as_mut(), window_for_autosave);

        sleep_if_invisible_or_minimized(window.map(|window| window.as_ref()));

        if integration.should_close() {
            Ok(EventResult::CloseRequested)
        } else {
            Ok(EventResult::Wait)
        }
    }

    fn on_window_event(
        &mut self,
        window_id: WindowId,
        event: &winit::event::WindowEvent,
    ) -> EventResult {
        let Self {
            integration,
            shared,
            ..
        } = self;
        let mut shared = shared.borrow_mut();

        let route = super::run::window_route(&shared.viewport_from_window, window_id, |id| {
            let viewport = shared.viewports.get(&id)?;
            Some(viewport.window.as_ref().map(|window| window.id()))
        });
        let viewport_id = match route {
            super::run::WindowRoute::Viewport(id) => Some(id),
            super::run::WindowRoute::Unknown => None,
            super::run::WindowRoute::Retired => return EventResult::Wait,
        };

        // On Windows, if a window is resized by the user, it should repaint synchronously, inside the
        // event handler. If this is not done, the compositor will assume that the window does not want
        // to redraw and continue ahead.
        //
        // In eframe's case, that causes the window to rapidly flicker, as it struggles to deliver
        // new frames to the compositor in time. The flickering is technically glutin or glow's fault, but we should be responding properly
        // to resizes anyway, as doing so avoids dropping frames.
        //
        // See: https://github.com/emilk/egui/issues/903
        let mut repaint_asap = false;

        // On MacOS the asap repaint is not enough. The drawn frames must be synchronized with
        // the CoreAnimation transactions driving the window resize process.
        //
        // Thus, Painter, responsible for wgpu surfaces and their resize, has to be notified of the
        // resize lifecycle, yet winit does not provide any events for that. To work around,
        // the last resized viewport is tracked until a later event outside the live resize stream
        // is received.
        //
        // AppKit can emit `Moved` events during top/left live resize because the window origin
        // changes along with the content size. Treat those as part of live resize on macOS.
        //
        // See: https://github.com/emilk/egui/issues/903
        let event_keeps_resize_active = matches!(event, winit::event::WindowEvent::Resized(_))
            || (cfg!(target_os = "macos") && matches!(event, winit::event::WindowEvent::Moved(_)));

        if !event_keeps_resize_active
            && let Some(id) = viewport_id
            && shared.resized_viewport == viewport_id
        {
            shared.painter.on_window_resize_state_change(id, false);
            shared.resized_viewport = None;
        }

        match event {
            winit::event::WindowEvent::Focused(focused) => {
                let focused = if cfg!(target_os = "macos")
                    && let Some(viewport_id) = viewport_id
                    && let Some(viewport) = shared.viewports.get(&viewport_id)
                    && let Some(window) = &viewport.window
                {
                    // TODO(emilk): remove this work-around once we update winit
                    // https://github.com/rust-windowing/winit/issues/4371
                    // https://github.com/emilk/egui/issues/7588
                    window.has_focus()
                } else {
                    *focused
                };

                shared.focused_viewport = focused.then_some(viewport_id).flatten();
            }

            // The reply to `Frame::request_activation_token`. Hold it for the app
            // to take, and repaint: a token is short-lived and single-use, so an
            // idle app must not have to wait for an unrelated event to notice it.
            winit::event::WindowEvent::ActivationTokenDone { token, .. } => {
                integration.frame.activation_token = Some(token.clone().into_raw());
                if let Some(viewport_id) = viewport_id {
                    integration.egui_ctx.request_repaint_of(viewport_id);
                } else {
                    integration.egui_ctx.request_repaint();
                }
            }

            winit::event::WindowEvent::Resized(physical_size) => {
                // The event can be stale: winit buffers events emitted while we create and set up
                // the window (e.g. maximize it), so it can arrive after the window has changed size again.
                let physical_size = viewport_id
                    .and_then(|id| shared.viewports.get(&id))
                    .and_then(|viewport| viewport.window.as_ref())
                    .map_or(*physical_size, |window| window.inner_size());

                // Resize with 0 width and height is used by winit to signal a minimize event on Windows.
                // See: https://github.com/rust-windowing/winit/issues/208
                // This solves an issue where the app would panic when minimizing on Windows.
                if let Some(id) = viewport_id
                    && let (Some(width), Some(height)) = (
                        NonZeroU32::new(physical_size.width),
                        NonZeroU32::new(physical_size.height),
                    )
                {
                    if shared.resized_viewport != viewport_id {
                        shared.resized_viewport = viewport_id;
                        shared.painter.on_window_resize_state_change(id, true);
                    }
                    shared.painter.on_window_resized(id, width, height);
                    repaint_asap = true;
                }
            }

            winit::event::WindowEvent::Occluded(is_occluded) => {
                if let Some(viewport_id) = viewport_id
                    && let Some(viewport) = shared.viewports.get_mut(&viewport_id)
                {
                    viewport.info.occluded = Some(*is_occluded);

                    // `update_viewport_info` doesn't read `minimized` on macOS once the window
                    // exists, so nothing clears it when the window is restored from the Dock;
                    // only `Occluded(false)` arrives then.
                    if cfg!(target_os = "macos") && !*is_occluded {
                        viewport.info.minimized = Some(false);
                    }
                }
            }

            winit::event::WindowEvent::CloseRequested => {
                if viewport_id == Some(ViewportId::ROOT) && integration.should_close() {
                    log::debug!(
                        "Received WindowEvent::CloseRequested for main viewport - shutting down."
                    );
                    return EventResult::CloseRequested;
                }

                log::debug!("Received WindowEvent::CloseRequested for viewport {viewport_id:?}");

                if let Some(viewport_id) = viewport_id
                    && let Some(viewport) = shared.viewports.get_mut(&viewport_id)
                {
                    // Tell viewport it should close:
                    viewport.info.events.push(egui::ViewportEvent::Close);

                    // We may need to repaint both us and our parent to close the window,
                    // and perhaps twice (once to notice the close-event, once again to enforce it).
                    // `request_repaint_of` does a double-repaint though:
                    integration.egui_ctx.request_repaint_of(viewport_id);
                    integration.egui_ctx.request_repaint_of(viewport.ids.parent);
                }
            }

            _ => {}
        }

        let event_response = viewport_id
            .and_then(|viewport_id| {
                let viewport = shared.viewports.get_mut(&viewport_id)?;
                egui_winit::RecreatedWindowBounds::apply_pending(
                    &mut viewport.restore_geometry,
                    &integration.egui_ctx,
                    &viewport.builder,
                    viewport.window.as_deref()?,
                    event,
                );
                Some(integration.on_window_event(
                    viewport.window.as_deref()?,
                    viewport.egui_winit.as_mut()?,
                    event,
                ))
            })
            .unwrap_or_default();

        if integration.should_close() {
            EventResult::CloseRequested
        } else if event_response.repaint {
            if repaint_asap {
                EventResult::RepaintNow(window_id)
            } else {
                EventResult::RepaintNext(window_id)
            }
        } else {
            EventResult::Wait
        }
    }
}

impl Viewport {
    /// Whether the window is transparent: the last [`egui::ViewportCommand::Transparent`], or
    /// else the builder's setting. `None` takes the painter's own setting.
    fn transparent(&self) -> Option<bool> {
        self.commanded_transparent.or(self.builder.transparent)
    }

    /// Forward raw mouse motion to egui.
    ///
    /// Returns the window if the event was used, and whether it needs a repaint.
    fn on_mouse_motion(&mut self, delta: (f64, f64)) -> Option<(winit::window::WindowId, bool)> {
        let window = self.window.as_ref()?;
        let egui_winit = self.egui_winit.as_mut()?;
        egui_winit
            .on_mouse_motion(delta)
            .then(|| (window.id(), egui_winit.mouse_motion_needs_repaint()))
    }

    /// Apply the commands, or defer them until both the window and its state exist.
    fn process_commands(
        &mut self,
        egui_ctx: &egui::Context,
        mut commands: Vec<egui::ViewportCommand>,
    ) {
        self.deferred_commands.append(&mut commands);

        // The deferred commands are newer than any already applied, and include the commands
        // of a builder change, so the last `Transparent` among them is the current setting.
        if let Some(transparent) =
            self.deferred_commands
                .iter()
                .rev()
                .find_map(|command| match command {
                    egui::ViewportCommand::Transparent(transparent) => Some(*transparent),
                    _ => None,
                })
        {
            self.commanded_transparent = Some(transparent);
        }
        // The last `WindowFrame` is the one in effect. The pass that paints this window takes its
        // own frame before painting (`apply_window_frame_of_pass`), so here it is already in effect; a
        // frame sent from another viewport's pass arrives only here, after that pass was painted,
        // and asks for a paint that finishes it.
        let frame = self.frame;
        for command in &self.deferred_commands {
            if let egui::ViewportCommand::WindowFrame(frame) = command {
                self.frame = *frame;
            }
        }
        if self.frame != frame {
            // An immediate viewport is painted by its parent's pass.
            let painted_by = if self.class == ViewportClass::Immediate {
                self.ids.parent
            } else {
                self.ids.this
            };
            egui_ctx.request_repaint_of(painted_by);
        }

        // Commands that touch IME now need the owning `State`, not just the window. Keep the
        // accumulated commands deferred until both exist.
        let (Some(window), Some(state)) = (self.window.as_ref(), self.egui_winit.as_mut()) else {
            return;
        };

        egui_winit::RecreatedWindowBounds::update_pending_bounds(
            &mut self.restore_geometry,
            &self.deferred_commands,
        );
        self.requested_visible = egui_winit::replacement_window_visibility(
            self.requested_visible,
            None,
            &self.deferred_commands,
        );
        // Before the commands run, so a hidden modal window's owner is enabled first.
        if !self.show_after_first_paint {
            let shown = self.requested_visible.or(self.builder.visible) != Some(false);
            self.ownership.set_shown(&self.builder, shown);
        }
        egui_winit::process_viewport_commands(
            egui_ctx,
            &mut self.info,
            core::mem::take(&mut self.deferred_commands),
            window,
            state,
            &mut self.actions_requested,
        );
    }

    /// Runs [`Self::process_commands`], and returns whether the commands asked for a painted
    /// frame (a screenshot or [`ActionRequested::PaintWhileHidden`]) that wasn't asked for yet.
    fn process_commands_requesting_paint(
        &mut self,
        egui_ctx: &egui::Context,
        commands: Vec<egui::ViewportCommand>,
    ) -> bool {
        let before = paint_requested(&self.actions_requested);
        self.process_commands(egui_ctx, commands);
        !before && paint_requested(&self.actions_requested)
    }

    /// Create winit window, if needed.
    #[allow(clippy::allow_attributes, clippy::too_many_arguments)]
    fn initialize_document(
        &mut self,
        event_loop: &ActiveEventLoop,
        egui_ctx: &egui::Context,
        windows_id: &mut HashMap<WindowId, ViewportId>,
        replaced_windows: &mut Vec<(WindowId, WindowId)>,
        painter: &mut egui_wgpu::winit::Painter,
        clipboard_shortcuts: bool,
        event_loop_proxy: &EventLoopProxy<UserEvent>,
        failed: &mut super::windowless_root::FailedOpens,
        owner: super::winit_integration::CreatedOwner<egui_winit::OwnerHandle>,
    ) {
        if self.window.is_some() {
            return;
        }
        let id = self.ids.this;
        let builder = self.builder.clone().with_visible(false);
        let restore_geometry = self.restore_geometry;
        let Some((window, (), pending_geometry)) = failed.prepare(id, || {
            super::windowless_root::open_document_window(
                || {
                    super::windowless_root::create_document_window(
                        egui_ctx,
                        event_loop,
                        &builder,
                        owner.window(),
                    )
                    .map(Arc::new)
                    .map_err(|error| (ViewportOpenStage::Window, error.into()))
                },
                |window| restore_geometry?.apply(egui_ctx, &builder, window),
                |window| {
                    #[cfg(test)]
                    if let Some(error) = super::windowless_root::failed_surface_for_fixture(id) {
                        return Err((ViewportOpenStage::Surface, error));
                    }
                    super::windowless_root::attach_wgpu_window(painter, id, window)
                        .map_err(|error| (ViewportOpenStage::Surface, error))
                },
            )
        }) else {
            return;
        };
        self.restore_geometry = pending_geometry;
        let mut state = egui_winit::State::new(
            egui_ctx.clone(),
            id,
            event_loop,
            Some(window.scale_factor() as f32),
            event_loop.system_theme(),
            painter.max_texture_side(),
        );
        state.set_clipboard_shortcuts(clipboard_shortcuts);
        #[cfg(target_os = "windows")]
        super::viewport_hooks::install_windows_clipboard_publisher(&mut state);
        #[cfg(feature = "accesskit")]
        state.init_accesskit(event_loop, &window, event_loop_proxy.clone());
        #[cfg(not(feature = "accesskit"))]
        let _ = event_loop_proxy;
        egui_winit::update_viewport_info(&mut self.info, egui_ctx, &window, true);
        self.show_after_first_paint = self.builder.visible != Some(false);
        #[cfg(all(target_os = "linux", feature = "wayland"))]
        failed.on_document_attached(&window, self.show_after_first_paint);
        super::run::route_window(windows_id, window.id(), id, replaced_windows);
        super::viewport_hooks::with(|hooks| hooks.window_created(id, &window));
        self.ownership = super::winit_integration::WindowOwnership::new(owner);
        self.window = Some(window);
        self.egui_winit = Some(state);
        super::viewport_hooks::sync_window(&mut self.window_attachment, id, self.window.as_ref());
    }

    #[allow(clippy::allow_attributes, clippy::too_many_arguments)]
    fn initialize_window(
        &mut self,
        event_loop: &ActiveEventLoop,
        egui_ctx: &egui::Context,
        windows_id: &mut HashMap<WindowId, ViewportId>,
        replaced_windows: &mut Vec<(WindowId, WindowId)>,
        painter: &mut egui_wgpu::winit::Painter,
        clipboard_shortcuts: bool,
        event_loop_proxy: &EventLoopProxy<UserEvent>,
        owner: super::winit_integration::CreatedOwner<egui_winit::OwnerHandle>,
    ) {
        if self.window.is_some() {
            return; // we already have one
        }

        profiling::function_scope!();

        let viewport_id = self.ids.this;

        // Hidden until the first paint, so no unpainted window shows; an AccessKit adapter must
        // also be attached before the window is first shown.
        // A window created again keeps the transparency its surface is given below.
        let mut hidden_builder = self.builder.clone().with_visible(false);
        hidden_builder.transparent = self.transparent();
        let attributes = egui_winit::apply_owner_to_window_attributes(
            egui_winit::apply_monitor_to_window_attributes(
                egui_winit::create_winit_window_attributes(egui_ctx, hidden_builder.clone()),
                &hidden_builder,
                event_loop,
            ),
            owner.window(),
        );
        let attributes = if let Some(geometry) = self.restore_geometry {
            geometry.apply_to_window_attributes(attributes, event_loop)
        } else {
            attributes
        };
        match event_loop.create_window(attributes) {
            Ok(window) => {
                self.ownership = super::winit_integration::WindowOwnership::new(owner);
                egui_winit::apply_viewport_builder_to_window(egui_ctx, &window, &hidden_builder);
                super::run::route_window(windows_id, window.id(), viewport_id, replaced_windows);
                if let Some(geometry) = self.restore_geometry.take() {
                    self.restore_geometry = geometry.apply(egui_ctx, &self.builder, &window);
                }
                super::viewport_hooks::with(|hooks| hooks.window_created(viewport_id, &window));

                let window = Arc::new(window);

                // Each window's surface takes its own builder's transparency, so a transparent
                // window (a popup with rounded corners) can open beside opaque ones.
                painter.set_viewport_transparent(viewport_id, self.transparent());
                let surface_attached = match pollster::block_on(
                    painter.set_window(viewport_id, Some(Arc::clone(&window))),
                ) {
                    Ok(()) => true,
                    Err(err) => {
                        log::error!("on set_window: viewport_id {viewport_id:?} {err}");
                        false
                    }
                };

                let mut egui_winit = egui_winit::State::new(
                    egui_ctx.clone(),
                    viewport_id,
                    event_loop,
                    Some(window.scale_factor() as f32),
                    event_loop.system_theme(),
                    painter.max_texture_side(),
                );
                egui_winit.set_clipboard_shortcuts(clipboard_shortcuts);
                #[cfg(target_os = "windows")]
                super::viewport_hooks::install_windows_clipboard_publisher(&mut egui_winit);
                #[cfg(feature = "accesskit")]
                egui_winit.init_accesskit(event_loop, &window, event_loop_proxy.clone());
                #[cfg(not(feature = "accesskit"))]
                let _ = event_loop_proxy;
                self.egui_winit = Some(egui_winit);

                egui_winit::update_viewport_info(&mut self.info, egui_ctx, &window, true);
                self.requested_visible = self.recreated_visible.take().or(self.requested_visible);
                self.show_after_first_paint =
                    self.requested_visible.or(self.builder.visible) != Some(false);
                self.window = Some(window);
                // Without a surface the window isn't attached: `window_attached` promises one.
                if surface_attached {
                    super::viewport_hooks::sync_window(
                        &mut self.window_attachment,
                        viewport_id,
                        self.window.as_ref(),
                    );
                }
            }
            Err(err) => {
                log::error!("Failed to create window: {err}");
            }
        }
    }
}

fn create_window(
    egui_ctx: &egui::Context,
    event_loop: &ActiveEventLoop,
    storage: Option<&dyn Storage>,
    native_options: &mut NativeOptions,
) -> Result<(Window, ViewportBuilder), winit::error::OsError> {
    profiling::function_scope!();

    let mut window_settings = epi_integration::load_window_settings(storage);
    let viewport_builder = epi_integration::viewport_builder(
        egui_ctx.zoom_factor(),
        event_loop,
        native_options,
        &mut window_settings,
    )
    .with_visible(false); // Start hidden until we render the first frame to fix white flash on startup (https://github.com/emilk/egui/pull/3631)

    let window = egui_winit::create_window(egui_ctx, event_loop, &viewport_builder)?;
    epi_integration::apply_window_settings(&window, window_settings);
    Ok((window, viewport_builder))
}

/// The owner to create the window of viewport `id` with ([`egui::ViewportBuilder::with_owner`]),
/// counting the owners in `orphans` as windowless.
fn resolve_owner(
    viewports: &Viewports,
    id: ViewportId,
    orphans: &[ViewportId],
) -> super::winit_integration::CreatedOwner<egui_winit::OwnerHandle> {
    super::winit_integration::resolve_owner(
        id,
        orphans,
        |id| viewports.get(&id)?.builder.owner,
        |id| viewports.get(&id)?.window.clone(),
    )
}

/// Drops the windows of the viewports [`super::winit_integration::orphaned_windows`] finds, of
/// viewport `only` if given, so they are created again, owned by their owner's current window.
/// Returns every orphan found, also those not dropped.
fn drop_orphaned_windows(
    viewports: &mut Viewports,
    painter: &mut egui_wgpu::winit::Painter,
    egui_ctx: &egui::Context,
    only: Option<ViewportId>,
) -> Vec<ViewportId> {
    // Most windows have no owner.
    if only.is_some_and(|id| {
        viewports
            .get(&id)
            .is_none_or(|viewport| viewport.builder.owner.is_none())
    }) {
        return Vec::new();
    }
    let links = viewports
        .iter()
        .map(|(id, viewport)| {
            let link = super::winit_integration::OwnerLink {
                window: viewport.window.as_ref().map(|window| window.id()),
                owner: viewport.builder.owner,
                created_with: viewport.ownership.created_with(),
            };
            (*id, link)
        })
        .collect();
    let orphans = super::winit_integration::orphaned_windows(&links);
    for &id in &orphans {
        if only.is_some_and(|only| only != id) {
            continue;
        }
        let Some(viewport) = viewports.get_mut(&id) else {
            continue;
        };
        log::debug!("Viewport {id:?} lost its window with its owner's; creating it again");
        // The window is already destroyed: its last recorded geometry is all that is left.
        viewport.restore_geometry =
            egui_winit::RecreatedWindowBounds::from_info(&viewport.info, egui_ctx.zoom_factor());
        super::viewport_hooks::sync_window(&mut viewport.window_attachment, id, None);
        viewport.ownership = Default::default();
        viewport.window = None;
        viewport.egui_winit = None;
        painter.remove_surface(id);
    }
    orphans
}

/// Is this viewport, or any of its (transitive) descendant viewports, visible, or asked for a
/// painted frame while it is hidden?
///
/// Immediate viewports are rendered inline while their parent's UI runs, so even
/// if this viewport's window is occluded or minimized we must still run its UI to
/// give any such descendant a chance to be painted.
fn is_viewport_or_descendant_visible(viewports: &Viewports, viewport_id: ViewportId) -> bool {
    let Some(viewport) = viewports.get(&viewport_id) else {
        return false;
    };
    if viewport.info.visible().unwrap_or(true) || paint_requested(&viewport.actions_requested) {
        return true;
    }
    viewports.values().any(|child| {
        child.ids.parent == viewport_id
            && child.ids.this != viewport_id
            && is_viewport_or_descendant_visible(viewports, child.ids.this)
    })
}

/// Adds a pass's texture changes to those waiting for the next paint. Whichever window paints next
/// applies them for all, so every window is painted again: what it shows may use a changed texture.
fn queue_textures(pending: &mut TexturesDelta, delta: TexturesDelta, viewports: &mut Viewports) {
    if !delta.is_empty() {
        for viewport in viewports.values_mut() {
            viewport.last_paint = None;
        }
    }
    pending.append(delta);
}

fn render_immediate_viewport(
    beginning: Instant,
    shared: &RefCell<SharedState>,
    immediate_viewport: ImmediateViewport<'_>,
) {
    profiling::function_scope!();

    let ImmediateViewport {
        ids,
        builder,
        mut viewport_ui_cb,
    } = immediate_viewport;

    let input = {
        let SharedState {
            egui_ctx,
            viewports,
            painter,
            viewport_from_window,
            clipboard_shortcuts,
            event_loop_proxy,
            failed_opens,
            replaced_windows,
            ..
        } = &mut *shared.borrow_mut();

        initialize_or_update_viewport(
            viewports,
            ids,
            ViewportClass::Immediate,
            builder,
            None,
            painter,
        );
        // Its owner may have got a new window earlier in this pass.
        let orphans = drop_orphaned_windows(viewports, painter, egui_ctx, Some(ids.this));
        let owner = resolve_owner(viewports, ids.this, &orphans);
        let Some(viewport) = viewports.get_mut(&ids.this) else {
            return;
        };
        if viewport.window.is_none() {
            event_loop_context::with_current_event_loop(|event_loop| {
                if let Some(failed) = failed_opens.as_mut() {
                    viewport.initialize_document(
                        event_loop,
                        egui_ctx,
                        viewport_from_window,
                        replaced_windows,
                        painter,
                        *clipboard_shortcuts,
                        event_loop_proxy,
                        failed,
                        owner,
                    );
                    if failed.has_pending() {
                        egui_ctx.request_repaint_of(ViewportId::ROOT);
                    }
                } else {
                    viewport.initialize_window(
                        event_loop,
                        egui_ctx,
                        viewport_from_window,
                        replaced_windows,
                        painter,
                        *clipboard_shortcuts,
                        event_loop_proxy,
                        owner,
                    );
                }
            });
        }

        let (Some(window), Some(egui_winit)) = (&viewport.window, &mut viewport.egui_winit) else {
            return;
        };
        egui_winit::update_viewport_info(&mut viewport.info, egui_ctx, window, false);

        let (mut input, key_tokens) = egui_winit.take_egui_input_with_key_tokens(window);
        input.viewports = viewports
            .iter()
            .map(|(id, viewport)| (*id, viewport.info.clone()))
            .collect();
        input.time = Some(beginning.elapsed().as_secs_f64());
        let egui_ctx = egui_ctx.clone();
        super::viewport_hooks::with(|hooks| {
            hooks.raw_input_with_key_tokens(&egui_ctx, &mut input, &key_tokens);
        });
        input
    };

    let egui_ctx = shared.borrow().egui_ctx.clone();

    // ------------------------------------------

    // Run the user code, which could re-entrantly call this function again (!).
    // Make sure no locks are held during this call.
    let egui::FullOutput {
        platform_output,
        textures_delta,
        shapes,
        pixels_per_point,
        mut viewport_output,
    } = egui_ctx.run_ui(input, |ui| {
        viewport_ui_cb(ui);
    });

    // ------------------------------------------

    let mut shared_mut = shared.borrow_mut();
    let prune = shared_mut.failed_opens.is_none();
    let SharedState {
        viewports,
        pending_delta,
        painter,
        viewport_from_window,
        accesskit_activation,
        ..
    } = &mut *shared_mut;

    // The delta belongs to the textures all viewports share: it waits for the next paint,
    // even when this viewport is gone.
    queue_textures(pending_delta, textures_delta, viewports);
    let Some(viewport) = viewports.get_mut(&ids.this) else {
        warn!("Viewport disappeared unexpectedly!");
        return;
    };

    viewport.info.events.clear(); // they should have been processed
    let (Some(egui_winit), Some(window)) = (&mut viewport.egui_winit, &viewport.window) else {
        return;
    };

    {
        profiling::scope!("set_window");
        // A window gets a new surface (on its first paint, or after the surfaces were removed)
        // that shows nothing yet.
        if !painter.has_surface(ids.this) {
            viewport.last_paint = None;
        }
        painter.set_viewport_transparent(
            ids.this,
            viewport
                .commanded_transparent
                .or(viewport.builder.transparent),
        );
        if let Err(err) = pollster::block_on(painter.set_window(ids.this, Some(Arc::clone(window))))
        {
            log::error!(
                "when rendering viewport_id={:?}, set_window Error {err}",
                ids.this
            );
        }
    }

    // This pass's own frame, before the paint fingerprint and the paint.
    apply_window_frame_of_pass(&viewport_output, ids.this, &mut viewport.frame);
    let painting = LastPaint {
        shapes,
        pixels_per_point,
        size: window.inner_size(),
        window: window.id(),
        transparent: viewport
            .commanded_transparent
            .or(viewport.builder.transparent),
        frame: viewport.frame,
    };
    let hidden = !paints_immediate_viewport(&viewport.info, viewport.show_after_first_paint);
    if hidden {
        // What the window showed may be gone when it is shown again: paint it then.
        viewport.last_paint = None;
    }
    if paints_pass(
        hidden,
        &viewport.actions_requested,
        viewport.last_paint.as_ref(),
        &painting,
        viewport.show_after_first_paint,
    ) {
        let mut screenshot_callbacks = take_paint_requests(&mut viewport.actions_requested);
        let clipped_primitives = egui_ctx.tessellate(painting.shapes.clone(), pixels_per_point);
        painter.set_viewport_frame(ids.this, viewport.frame);
        // A paint that presented nothing leaves the window showing what it showed before.
        let presented = painter.paint_and_update_textures(
            ids.this,
            pixels_per_point,
            [0.0, 0.0, 0.0, 0.0],
            &clipped_primitives,
            pending_delta,
            &mut screenshot_callbacks,
            window,
        );
        keep_unanswered(&mut viewport.actions_requested, screenshot_callbacks);
        viewport.last_paint = presented.filter(|_| !hidden).map(|_| painting);
    }
    if core::mem::take(&mut viewport.show_after_first_paint) {
        let mut positioning =
            egui_winit::take_window_positioning_commands(&mut viewport.deferred_commands);
        if !egui_winit::has_window_state_command(&viewport.deferred_commands)
            && let Some(output) = viewport_output.get_mut(&ids.this)
        {
            positioning.extend(egui_winit::take_window_positioning_commands(
                &mut output.commands,
            ));
        }
        egui_winit::RecreatedWindowBounds::update_pending_bounds(
            &mut viewport.restore_geometry,
            &positioning,
        );
        viewport.first_show_inner_size = Some(window.inner_size());
        egui_winit::process_viewport_commands(
            &egui_ctx,
            &mut viewport.info,
            positioning,
            window,
            egui_winit,
            &mut viewport.actions_requested,
        );
        let visible = egui_winit::replacement_window_visibility(
            viewport.requested_visible,
            None,
            core::iter::chain(
                &viewport.deferred_commands,
                viewport_output
                    .get(&ids.this)
                    .into_iter()
                    .flat_map(|output| &output.commands),
            ),
        ) != Some(false);
        viewport.ownership.set_shown(&viewport.builder, visible);
        window.set_visible(visible);
        viewport.requested_visible = Some(visible);
    }

    // As in the regular frame path, an `IMEAllowed` command must take effect before this
    // pass publishes surrounding text.
    let ime_commands = take_ime_allowed_commands(&mut viewport_output, ids.this);
    if !ime_commands.is_empty() {
        egui_winit::process_viewport_commands(
            &egui_ctx,
            &mut viewport.info,
            ime_commands,
            window,
            egui_winit,
            &mut viewport.actions_requested,
        );
    }

    event_loop_context::handle_platform_output(egui_winit, window, platform_output);

    handle_viewport_output(
        &egui_ctx,
        &viewport_output,
        viewports,
        painter,
        viewport_from_window,
        accesskit_activation,
        PruneViewports::windowed(prune),
    );
}

#[derive(Clone, Copy)]
enum PruneViewports {
    Skip,
    Windowed,
    PublishedOnly,
}

impl PruneViewports {
    fn windowed(prune: bool) -> Self {
        if prune { Self::Windowed } else { Self::Skip }
    }
}

fn remove_viewports_not_in(
    egui_ctx: &egui::Context,
    viewports: &mut Viewports,
    painter: &mut egui_wgpu::winit::Painter,
    viewport_from_window: &mut HashMap<WindowId, ViewportId>,
    accesskit_activation: &mut AccessKitActivation,
    viewport_output: &OrderedViewportIdMap<ViewportOutput>,
    published_only: bool,
) {
    let active_viewports_ids: ViewportIdSet = viewport_output.keys().copied().collect();
    // The logical root can withdraw an unpublished declaration after a rejected attach.
    let mut published = None::<ViewportIdSet>;
    viewports.retain(|id, _| {
        let keep = active_viewports_ids.contains(id);
        if !keep
            && (!published_only
                || published
                    .get_or_insert_with(|| viewport_from_window.values().copied().collect())
                    .contains(id))
        {
            super::viewport_hooks::with(|hooks| hooks.window_destroyed(*id));
        }
        keep
    });
    viewport_from_window.retain(|_, id| active_viewports_ids.contains(id));
    accesskit_activation.retain(egui_ctx, &active_viewports_ids);
    painter.gc_viewports(&active_viewports_ids);
}

/// Add new viewports, and update existing ones:
fn handle_viewport_output(
    egui_ctx: &egui::Context,
    viewport_output: &OrderedViewportIdMap<ViewportOutput>,
    viewports: &mut Viewports,
    painter: &mut egui_wgpu::winit::Painter,
    viewport_from_window: &mut HashMap<WindowId, ViewportId>,
    accesskit_activation: &mut AccessKitActivation,
    prune: PruneViewports,
) {
    for (
        viewport_id,
        ViewportOutput {
            parent,
            class,
            builder,
            viewport_ui_cb,
            commands,
            repaint_delay: _, // ignored - we listened to the repaint callback instead
        },
    ) in viewport_output.clone()
    {
        let ids = ViewportIdPair::from_self_and_parent(viewport_id, parent);

        let viewport =
            initialize_or_update_viewport(viewports, ids, class, builder, viewport_ui_cb, painter);

        let old_inner_size = viewport
            .first_show_inner_size
            .take()
            .or_else(|| viewport.window.as_ref().map(|window| window.inner_size()));

        if viewport.process_commands_requesting_paint(egui_ctx, commands)
            && viewport.class == ViewportClass::Immediate
        {
            // The parent's UI renders this viewport even if its window receives no redraw.
            egui_ctx.request_repaint_of(viewport.ids.parent);
        }

        // For Wayland : https://github.com/emilk/egui/issues/4196
        if cfg!(target_os = "linux")
            && let Some(window) = viewport.window.as_ref()
            && let Some(old_inner_size) = old_inner_size
        {
            let new_inner_size = window.inner_size();
            if new_inner_size != old_inner_size
                && let (Some(width), Some(height)) = (
                    NonZeroU32::new(new_inner_size.width),
                    NonZeroU32::new(new_inner_size.height),
                )
            {
                painter.on_window_resized(viewport_id, width, height);
            }
        }
    }

    if !matches!(prune, PruneViewports::Skip) {
        remove_viewports_not_in(
            egui_ctx,
            viewports,
            painter,
            viewport_from_window,
            accesskit_activation,
            viewport_output,
            matches!(prune, PruneViewports::PublishedOnly),
        );
    }
}

/// How often a viewport hands its AccessKit tree to the platform adapter while nothing but the tree's content changes.
const ACCESSKIT_INTERVAL: core::time::Duration = core::time::Duration::from_millis(100);

/// egui builds the whole AccessKit tree in every frame, and the platform adapter compares every node with the tree it
/// holds (on Windows a large share of a frame that only moves the pointer: nothing changed). Each update holds the
/// whole tree, so one held back loses nothing the next one does not carry: hand the adapter at most one update per
/// [`ACCESSKIT_INTERVAL`], at once when the keyboard focus moves, and ask for a repaint at the end of the interval, so
/// the tree of the last frame always arrives. A screen reader reads the adapter's tree, which so lags the screen by at
/// most the interval.
fn hold_back_accesskit(
    egui_ctx: &egui::Context,
    handed: &mut HashMap<ViewportId, (Instant, egui::accesskit::NodeId)>,
    viewport_id: ViewportId,
    platform_output: &mut egui::PlatformOutput,
) {
    let Some(update) = &platform_output.accesskit_update else {
        return;
    };
    let now = Instant::now();
    let held = handed.get(&viewport_id).is_some_and(|(at, focus)| {
        now.duration_since(*at) < ACCESSKIT_INTERVAL && *focus == update.focus
    });
    if held {
        platform_output.accesskit_update = None;
        egui_ctx.request_repaint_after_for(ACCESSKIT_INTERVAL, viewport_id);
    } else {
        handed.insert(viewport_id, (now, update.focus));
    }
}

/// Remove and return this viewport's `IMEAllowed` commands so they can be applied before
/// platform output. Other commands keep their existing post-render processing order.
fn take_ime_allowed_commands(
    viewport_output: &mut OrderedViewportIdMap<ViewportOutput>,
    viewport_id: ViewportId,
) -> Vec<egui::ViewportCommand> {
    let Some(output) = viewport_output.get_mut(&viewport_id) else {
        return Vec::new();
    };
    let mut ime_commands = Vec::new();
    output.commands.retain(|command| {
        if matches!(command, egui::ViewportCommand::IMEAllowed(_)) {
            ime_commands.push(command.clone());
            false
        } else {
            true
        }
    });
    ime_commands
}

fn initialize_or_update_viewport<'a>(
    viewports: &'a mut Viewports,
    ids: ViewportIdPair,
    class: ViewportClass,
    mut builder: ViewportBuilder,
    viewport_ui_cb: Option<Arc<dyn Fn(&mut egui::Ui) + Send + Sync>>,
    painter: &mut egui_wgpu::winit::Painter,
) -> &'a mut Viewport {
    use std::collections::btree_map::Entry;

    profiling::function_scope!();

    if builder.icon.is_none() {
        // Inherit icon from parent
        builder.icon = viewports
            .get_mut(&ids.parent)
            .and_then(|vp| vp.builder.icon.clone());
    }

    match viewports.entry(ids.this) {
        Entry::Vacant(entry) => {
            // New viewport:
            log::debug!("Creating new viewport {:?} ({:?})", ids.this, builder.title);
            entry.insert(Viewport {
                ids,
                class,
                requested_visible: Some(builder.visible.unwrap_or(true)),
                builder,
                commanded_transparent: None,
                frame: None,
                deferred_commands: vec![],
                info: Default::default(),
                actions_requested: Vec::new(),
                viewport_ui_cb,
                window_attachment: None,
                ownership: Default::default(),
                window: None,
                egui_winit: None,
                show_after_first_paint: false,
                last_paint: None,
                first_show_inner_size: None,
                recreated_visible: None,
                restore_geometry: None,
            })
        }

        Entry::Occupied(mut entry) => {
            // Patch an existing viewport:
            let viewport = entry.get_mut();

            viewport.class = class;
            viewport.ids.parent = ids.parent;
            viewport.viewport_ui_cb = viewport_ui_cb;

            let previous_position = viewport.builder.position;
            let previous_inner_size = viewport.builder.inner_size;
            let (mut delta_commands, recreate) = viewport.builder.patch(builder);

            if recreate {
                log::debug!(
                    "Recreating window for viewport {:?} ({:?})",
                    ids.this,
                    viewport.builder.title
                );
                viewport.restore_geometry = viewport.window.as_deref().and_then(|window| {
                    egui_winit::RecreatedWindowBounds::capture(window, &viewport.info)
                });
                if let Some(geometry) = &mut viewport.restore_geometry {
                    geometry.retain_unchanged_geometry(
                        previous_position,
                        previous_inner_size,
                        &viewport.builder,
                    );
                }
                viewport.recreated_visible = viewport.window.as_deref().and_then(|window| {
                    egui_winit::recreated_window_visibility(
                        viewport.requested_visible,
                        window.is_visible(),
                        viewport.show_after_first_paint,
                        core::iter::chain(&viewport.deferred_commands, &delta_commands),
                    )
                });
                super::viewport_hooks::sync_window(
                    &mut viewport.window_attachment,
                    viewport.ids.this,
                    None,
                );
                viewport.ownership = Default::default();
                viewport.window = None;
                viewport.egui_winit = None;
                if let Err(err) = pollster::block_on(painter.set_window(viewport.ids.this, None)) {
                    log::error!(
                        "when rendering viewport_id={:?}, set_window Error {err}",
                        viewport.ids.this
                    );
                }
            }

            viewport.deferred_commands.append(&mut delta_commands);

            entry.into_mut()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn output(focus: u64) -> egui::PlatformOutput {
        let root = egui::accesskit::NodeId(1);
        egui::PlatformOutput {
            accesskit_update: Some(egui::accesskit::TreeUpdate {
                nodes: vec![(
                    root,
                    egui::accesskit::Node::new(egui::accesskit::Role::Window),
                )],
                tree: Some(egui::accesskit::TreeInfo::new(root)),
                tree_id: egui::accesskit::TreeId::ROOT,
                focus: egui::accesskit::NodeId(focus),
            }),
            ..Default::default()
        }
    }

    /// The adapter gets at most one tree per interval, at once when the focus moves, and the held-back state is
    /// repainted for.
    #[test]
    fn the_adapter_gets_one_tree_per_interval_unless_the_focus_moves() {
        let ctx = egui::Context::default();
        let mut handed = HashMap::default();
        let id = ViewportId::ROOT;
        let handed_now = |handed: &mut HashMap<ViewportId, (Instant, egui::accesskit::NodeId)>,
                          focus: u64| {
            let mut out = output(focus);
            hold_back_accesskit(&ctx, handed, id, &mut out);
            out.accesskit_update.is_some()
        };
        assert!(handed_now(&mut handed, 1), "the first tree goes through");
        assert!(
            !handed_now(&mut handed, 1),
            "the next one within the interval is held back"
        );
        assert!(
            handed_now(&mut handed, 2),
            "a tree whose focus moved goes through at once"
        );
        if let Some(earlier) = Instant::now().checked_sub(ACCESSKIT_INTERVAL) {
            handed.insert(id, (earlier, egui::accesskit::NodeId(2)));
            assert!(
                handed_now(&mut handed, 2),
                "once the interval has passed, a tree goes through"
            );
        }
    }

    fn paint_of(shapes: Vec<egui::Shape>) -> LastPaint {
        let clip = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(100.0, 100.0));
        LastPaint {
            shapes: shapes
                .into_iter()
                .map(|shape| egui::epaint::ClippedShape::new(clip, shape))
                .collect(),
            pixels_per_point: 1.0,
            size: winit::dpi::PhysicalSize::new(100, 100),
            window: winit::window::WindowId::dummy(),
            transparent: None,
            frame: None,
        }
    }

    fn callback(callback: &Arc<dyn core::any::Any + Send + Sync>) -> egui::Shape {
        egui::Shape::Callback(egui::epaint::PaintCallback {
            rect: egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(10.0, 10.0)),
            callback: Arc::clone(callback),
        })
    }

    fn square() -> egui::Shape {
        egui::Shape::rect_filled(
            egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(10.0, 10.0)),
            0.0,
            egui::Color32::RED,
        )
    }

    /// A frame that comes, changes or goes is painted even when the pass draws the same shapes.
    #[test]
    fn a_frame_that_comes_changes_or_goes_is_painted_over_the_same_shapes() {
        let frame = egui::WindowFrame {
            rect: egui::Rect::from_min_size(egui::pos2(10.0, 10.0), egui::vec2(80.0, 80.0)),
            corner_radius: egui::CornerRadius::same(8),
            shadow: egui::Shadow::NONE,
        };
        let with = |frame: Option<egui::WindowFrame>| LastPaint {
            frame,
            ..paint_of(vec![square()])
        };
        let rounder = egui::WindowFrame {
            corner_radius: egui::CornerRadius::same(12),
            ..frame
        };
        assert!(
            needs_paint(Some(&with(None)), &with(Some(frame)), false),
            "comes"
        );
        assert!(
            needs_paint(Some(&with(Some(frame))), &with(Some(rounder)), false),
            "changes"
        );
        assert!(
            needs_paint(Some(&with(Some(frame))), &with(None), false),
            "goes"
        );
        assert!(
            !needs_paint(Some(&with(Some(frame))), &with(Some(frame)), false),
            "unchanged"
        );
    }

    /// A pass that draws the same shapes as the last paint, none of them a paint callback or a user
    /// texture, isn't painted again, and one that draws different shapes or is the window's first
    /// paint is.
    #[test]
    fn an_unchanged_pass_without_callbacks_is_not_painted() {
        let last = paint_of(vec![square()]);
        assert!(!needs_paint(Some(&last), &paint_of(vec![square()]), false));
        let nested = || paint_of(vec![egui::Shape::Vec(vec![square(), square()])]);
        assert!(
            !needs_paint(Some(&nested()), &nested(), false),
            "an unchanged shape vector is skipped"
        );
        assert!(needs_paint(Some(&last), &paint_of(vec![]), false));
        assert!(needs_paint(None, &paint_of(vec![square()]), false));
        assert!(needs_paint(Some(&last), &paint_of(vec![square()]), true));
    }

    /// A paint callback whose `Arc` is reused compares equal while the GPU state it draws changes,
    /// so its pass is painted again.
    #[test]
    fn a_pass_with_a_reused_paint_callback_is_painted() {
        let shared: Arc<dyn core::any::Any + Send + Sync> = Arc::new(());
        let last = paint_of(vec![square(), callback(&shared)]);
        let painting = paint_of(vec![square(), callback(&shared)]);
        assert!(last == painting, "the reused callback compares equal");
        assert!(needs_paint(Some(&last), &painting, false));
    }

    /// A paint callback nested in a shape vector or a paint chunk makes its pass painted again.
    #[test]
    fn a_pass_with_a_nested_paint_callback_is_painted() {
        let shared: Arc<dyn core::any::Any + Send + Sync> = Arc::new(());
        let nested_in_vec = || {
            paint_of(vec![egui::Shape::Vec(vec![
                square(),
                egui::Shape::Vec(vec![callback(&shared)]),
            ])])
        };
        assert!(needs_paint(Some(&nested_in_vec()), &nested_in_vec(), false));

        let clip = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(100.0, 100.0));
        let chunk: Arc<[egui::epaint::ClippedShape]> =
            Arc::from(vec![egui::epaint::ClippedShape::new(
                clip,
                callback(&shared),
            )]);
        let nested_in_chunk = || paint_of(vec![egui::Shape::PaintChunk(Arc::clone(&chunk))]);
        assert!(needs_paint(
            Some(&nested_in_chunk()),
            &nested_in_chunk(),
            false
        ));

        let plain_chunk: Arc<[egui::epaint::ClippedShape]> =
            Arc::from(vec![egui::epaint::ClippedShape::new(clip, square())]);
        let unchanged_chunk = || paint_of(vec![egui::Shape::PaintChunk(Arc::clone(&plain_chunk))]);
        assert!(
            !needs_paint(Some(&unchanged_chunk()), &unchanged_chunk(), false),
            "a chunk without callbacks is still skipped"
        );
    }

    /// A mesh with a user texture, whose pixels the app can replace under the same id, makes its
    /// pass painted again; one with a texture egui manages does not.
    #[test]
    fn a_pass_with_a_user_texture_is_painted() {
        let mesh = |texture_id| {
            let mut mesh = egui::Mesh::with_texture(texture_id);
            mesh.add_rect_with_uv(
                egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(10.0, 10.0)),
                egui::Rect::from_min_max(egui::Pos2::ZERO, egui::pos2(1.0, 1.0)),
                egui::Color32::WHITE,
            );
            paint_of(vec![egui::Shape::mesh(mesh)])
        };
        let user = egui::TextureId::User(7);
        assert!(needs_paint(Some(&mesh(user)), &mesh(user), false));
        let managed = egui::TextureId::Managed(7);
        assert!(!needs_paint(Some(&mesh(managed)), &mesh(managed), false));

        let textured_rect = || {
            let rect = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(10.0, 10.0));
            paint_of(vec![egui::Shape::Rect(
                egui::epaint::RectShape::filled(rect, 0.0, egui::Color32::WHITE).with_texture(
                    user,
                    egui::Rect::from_min_max(egui::Pos2::ZERO, egui::pos2(1.0, 1.0)),
                ),
            )])
        };
        assert!(needs_paint(Some(&textured_rect()), &textured_rect(), false));

        let nested_mesh = || {
            let LastPaint { shapes, .. } = mesh(user);
            let chunk: Arc<[egui::epaint::ClippedShape]> = Arc::from(shapes);
            paint_of(vec![egui::Shape::Vec(vec![
                square(),
                egui::Shape::PaintChunk(chunk),
            ])])
        };
        assert!(
            needs_paint(Some(&nested_mesh()), &nested_mesh(), false),
            "a user texture nested in a vector and a chunk is painted"
        );
    }

    fn screenshot() -> ActionRequested {
        ActionRequested::Screenshot(egui::ScreenshotCallback::new(|_| {}))
    }

    /// A requested frame is painted although the pass drew the same as the last paint or the
    /// window is hidden. Without a request, or with only a clipboard request, neither is.
    #[test]
    fn a_requested_frame_is_painted_unchanged_or_hidden() {
        let painting = paint_of(vec![square()]);
        let unchanged =
            |actions: &[_]| paints_pass(false, actions, Some(&painting), &painting, false);
        let hidden = |actions: &[_]| paints_pass(true, actions, None, &painting, false);

        for request in [screenshot(), ActionRequested::PaintWhileHidden] {
            let actions = [ActionRequested::Copy, request];
            assert!(unchanged(&actions), "{actions:?} paints an unchanged pass");
            assert!(hidden(&actions), "{actions:?} paints a hidden window");
        }
        for actions in [vec![], vec![ActionRequested::Copy]] {
            assert!(!unchanged(&actions), "{actions:?} paints no unchanged pass");
            assert!(!hidden(&actions), "{actions:?} paints no hidden window");
        }
        assert!(
            paints_pass(false, &[], None, &painting, false),
            "a visible window that shows nothing is painted"
        );
    }

    /// A paint answers every screenshot request once, in order, and leaves the clipboard
    /// requests; a screenshot it could not answer is requested again.
    #[test]
    fn an_unanswered_screenshot_stays_requested() {
        let asked = [1, 2].map(|_| egui::ScreenshotCallback::new(|_| {}));
        let [first, second] = asked.clone().map(ActionRequested::Screenshot);
        let mut actions = vec![
            first,
            ActionRequested::Copy,
            ActionRequested::PaintWhileHidden,
            second,
        ];

        let taken = take_paint_requests(&mut actions);
        assert_eq!(taken, asked);
        assert!(
            matches!(actions[..], [ActionRequested::Copy]),
            "only the clipboard request is left: {actions:?}"
        );
        assert!(!paint_requested(&actions));

        keep_unanswered(&mut actions, taken);
        assert!(paint_requested(&actions));
        assert_eq!(take_paint_requests(&mut actions), asked);
    }

    /// The ui of a hidden window runs while an immediate viewport below it, hidden too, waits for
    /// a requested frame: only that ui's pass can paint it.
    #[test]
    fn a_hidden_parent_runs_for_a_descendants_requested_frame() {
        let mut painter = painter_without_backends();
        let mut viewports = Viewports::default();
        let parent = ViewportId::from_hash_of("parent");
        let child = ViewportId::from_hash_of("child");
        for (id, parent) in [
            (ViewportId::ROOT, ViewportId::ROOT),
            (parent, ViewportId::ROOT),
            (child, parent),
        ] {
            let viewport = initialize_or_update_viewport(
                &mut viewports,
                ViewportIdPair::from_self_and_parent(id, parent),
                ViewportClass::Immediate,
                ViewportBuilder::default(),
                None,
                &mut painter,
            );
            viewport.info.minimized = Some(true);
        }
        assert!(!is_viewport_or_descendant_visible(
            &viewports,
            ViewportId::ROOT
        ));

        let actions = |viewports: &mut Viewports, requested| {
            viewports
                .get_mut(&child)
                .expect("the child was added above")
                .actions_requested = requested;
            is_viewport_or_descendant_visible(viewports, ViewportId::ROOT)
        };
        assert!(actions(&mut viewports, vec![screenshot()]));
        assert!(!actions(&mut viewports, vec![ActionRequested::Copy]));
    }

    /// A painter whose instance has no backends, so no driver is loaded.
    fn painter_without_backends() -> egui_wgpu::winit::Painter {
        let mut config = egui_wgpu::WgpuConfiguration::default();
        if let egui_wgpu::WgpuSetup::CreateNew(create_new) = &mut config.wgpu_setup {
            create_new.instance_descriptor.backends = egui_wgpu::wgpu::Backends::empty();
        }
        let mut future = core::pin::pin!(egui_wgpu::winit::Painter::new(
            egui::Context::default(),
            config,
            false,
            egui_wgpu::RendererOptions::default(),
        ));
        let mut cx = core::task::Context::from_waker(core::task::Waker::noop());
        match future.as_mut().poll(&mut cx) {
            core::task::Poll::Ready(painter) => painter,
            core::task::Poll::Pending => panic!("Painter::new did not finish at once"),
        }
    }

    /// A `Transparent` command sets the transparency the window's surface is given, until a
    /// builder change sets it again.
    #[test]
    fn a_transparent_command_sets_the_surface_transparency() {
        let ctx = egui::Context::default();
        let mut painter = painter_without_backends();
        let mut viewports = Viewports::default();
        let ids = ViewportIdPair::from_self_and_parent(
            ViewportId::from_hash_of("popup"),
            ViewportId::ROOT,
        );
        let mut frame = |builder: ViewportBuilder, commands: Vec<egui::ViewportCommand>| {
            let viewport = initialize_or_update_viewport(
                &mut viewports,
                ids,
                ViewportClass::Deferred,
                builder,
                None,
                &mut painter,
            );
            viewport.process_commands(&ctx, commands);
            viewport.transparent()
        };

        let opaque = ViewportBuilder::default();
        assert_eq!(frame(opaque.clone(), vec![]), None);
        assert_eq!(
            frame(
                opaque.clone(),
                vec![egui::ViewportCommand::Transparent(true)]
            ),
            Some(true),
            "the command makes the surface transparent"
        );
        assert_eq!(
            frame(opaque.clone(), vec![]),
            Some(true),
            "an unchanged builder keeps the command's setting"
        );
        assert_eq!(
            frame(opaque.with_transparent(false), vec![]),
            Some(false),
            "a builder that changes the transparency sets it again"
        );
    }
}

#[cfg(all(test, target_os = "linux", feature = "wayland"))]
#[expect(
    clippy::print_stderr,
    reason = "native QA collects only explicit non-secret fixture markers"
)]
#[expect(
    clippy::missing_assert_message,
    reason = "the fixture's assertions include test names and values"
)]
mod native_fixtures {
    use super::*;
    use crate::native::windowless_root::FAILED_SURFACE_FOR_FIXTURE;

    use core::sync::atomic::{AtomicU8, Ordering};
    use winit::platform::wayland::EventLoopBuilderExtWayland as _;

    fn first_document() -> ViewportId {
        ViewportId::from_hash_of("windowless fixture A")
    }

    fn second_document() -> ViewportId {
        ViewportId::from_hash_of("windowless fixture B")
    }

    #[derive(Default)]
    struct Observations {
        // 0: wait for initial pass, 1: dirty the first document, 2: open second,
        // 3: edit the first after the failure, 4: success.
        phase: AtomicU8,
        created: Mutex<Vec<(ViewportId, WindowId)>>,
        attached: Mutex<Vec<crate::ViewportWindowKey>>,
        detached: Mutex<Vec<crate::ViewportWindowKey>>,
        live: Mutex<HashMap<ViewportId, (crate::ViewportWindowKey, std::sync::Weak<Window>)>>,
    }

    impl Observations {
        /// What an app does at dialog time: the live window of `id`, from its own registry.
        fn attached_window(
            &self,
            id: ViewportId,
        ) -> Option<(crate::ViewportWindowKey, Arc<Window>)> {
            let live = self.live.lock();
            let (key, window) = live.get(&id)?;
            Some((*key, window.upgrade()?))
        }
    }

    impl crate::ViewportHooks for Observations {
        fn window_created(&self, id: ViewportId, window: &Window) {
            self.created.lock().push((id, window.id()));
        }

        fn window_attached(&self, key: crate::ViewportWindowKey, window: std::sync::Weak<Window>) {
            self.attached.lock().push(key);
            self.live.lock().insert(key.viewport_id(), (key, window));
        }

        fn window_detached(&self, key: crate::ViewportWindowKey) {
            self.detached.lock().push(key);
            let mut live = self.live.lock();
            if live
                .get(&key.viewport_id())
                .is_some_and(|(live, _)| *live == key)
            {
                live.remove(&key.viewport_id());
            }
        }

        fn raw_input(&self, _ctx: &egui::Context, input: &mut egui::RawInput) {
            if input.viewport_id != first_document() {
                return;
            }
            let inject = match self.phase.load(Ordering::Relaxed) {
                1 => "unsaved",
                3 => " continued",
                _ => return,
            };
            // Deliberately inject at the document raw-input boundary. This checks the
            // document's real widget/input path, not physical keyboard or compositor focus.
            input.focused = true;
            input.events.push(egui::Event::Text(inject.to_owned()));
        }
    }

    struct Probe {
        logical: bool,
        observed: Arc<Observations>,
        text: String,
        failure_count: usize,
    }

    impl App for Probe {
        fn ui(&mut self, ui: &mut egui::Ui, frame: &mut crate::Frame) {
            let ctx = ui.ctx().clone();
            assert_eq!(frame.winit_window().is_none(), self.logical);
            let closing = ui.input(|input| input.viewport().close_requested());
            if !self.logical {
                ui.label("Windowed control");
                self.observed.phase.store(4, Ordering::Relaxed);
            } else if self.observed.phase.load(Ordering::Relaxed) < 4 {
                let phase_at_start = self.observed.phase.load(Ordering::Relaxed);
                assert_eq!(
                    ctx.try_show_viewport_immediate(
                        first_document(),
                        ViewportBuilder::default()
                            .with_title("Windowless fixture A")
                            .with_inner_size([400.0, 240.0]),
                        |ui, class| {
                            assert!(class == ViewportClass::Immediate);
                            // The document's UI pass can resolve its own native window, as a
                            // Save As would to parent its dialog, with no eframe borrow held.
                            let (key, window) = self
                                .observed
                                .attached_window(first_document())
                                .expect("the document is attached before its first UI pass");
                            assert_eq!(key.window_id(), window.id());
                            assert!(window.window_handle().is_ok());
                            drop(window);
                            let editor = ui.text_edit_singleline(&mut self.text);
                            match phase_at_start {
                                0 => {
                                    editor.request_focus();
                                    self.observed.phase.store(1, Ordering::Relaxed);
                                }
                                1 => {
                                    assert_eq!(self.text, "unsaved");
                                    self.observed.phase.store(2, Ordering::Relaxed);
                                }
                                3 => {
                                    assert_eq!(self.text, "unsaved continued");
                                    self.observed.phase.store(4, Ordering::Relaxed);
                                }
                                _ => {}
                            }
                        },
                    ),
                    Some(())
                );
                if phase_at_start == 2 {
                    assert_eq!(self.text, "unsaved");
                    assert!(
                        ctx.try_show_viewport_immediate(
                            second_document(),
                            ViewportBuilder::default()
                                .with_title("Windowless fixture B")
                                .with_inner_size([400.0, 240.0]),
                            |_, _| panic!("a failed surface must not run the second document"),
                        )
                        .is_none()
                    );
                }
            }
            if self.observed.phase.load(Ordering::Relaxed) == 4 && !closing {
                ctx.send_viewport_cmd_to(ViewportId::ROOT, egui::ViewportCommand::Close);
            } else if !closing {
                ctx.request_repaint_after(core::time::Duration::from_millis(40));
            }
        }

        fn on_viewport_open_failed(&mut self, failure: &crate::ViewportOpenFailure) {
            self.failure_count += 1;
            assert_eq!(self.failure_count, 1);
            assert_eq!(failure.viewport_id, second_document());
            assert_eq!(failure.stage, ViewportOpenStage::Surface);
            assert_eq!(self.text, "unsaved");
            assert_eq!(self.observed.phase.load(Ordering::Relaxed), 2);
            self.observed.phase.store(3, Ordering::Relaxed);
        }
    }

    #[test]
    #[ignore = "requires an isolated native Wayland session"]
    fn windowed_or_dirty_survivor() -> crate::Result<()> {
        let mode = std::env::var("EFRAME_WINDOWLESS_FIXTURE")
            .expect("choose windowed-wgpu, windowed-glow, or dirty-survivor");
        let logical = mode.starts_with("dirty-survivor");
        let renderer = match mode.as_str() {
            "windowed-wgpu" | "dirty-survivor" => crate::Renderer::Wgpu,
            #[cfg(feature = "glow")]
            "windowed-glow" | "dirty-survivor-glow" => crate::Renderer::Glow,
            other => panic!("unrecognized case {other}"),
        };
        let observed = Arc::new(Observations::default());
        if logical {
            FAILED_SURFACE_FOR_FIXTURE.with(|selected| selected.set(Some(second_document())));
        }
        let capture = Arc::clone(&observed);
        let mut options = NativeOptions {
            renderer,
            viewport: ViewportBuilder::default()
                .with_title("Windowless fixture controller")
                .with_inner_size([400.0, 240.0]),
            event_loop_builder: Some(Box::new(|builder| {
                builder.with_wayland().with_any_thread(true);
            })),
            viewport_hooks: Some(Arc::clone(&observed) as Arc<dyn crate::ViewportHooks>),
            persistence_path: None,
            persist_window: false,
            ..Default::default()
        };
        if logical {
            options.root_viewport_mode = RootViewportMode::Windowless;
        }
        crate::run_native(
            "windowless fixture",
            options,
            Box::new(move |cc| {
                assert_eq!(cc.winit_window().is_none(), logical);
                if let Some(state) = &cc.wgpu_render_state {
                    let adapter = state.adapter.get_info();
                    eprintln!(
                        "fixture adapter: {} {:?} {:?}",
                        adapter.name, adapter.backend, adapter.device_type
                    );
                }
                Ok(Box::new(Probe {
                    logical,
                    observed: capture,
                    text: String::new(),
                    failure_count: 0,
                }))
            }),
        )?;
        assert_eq!(observed.phase.load(Ordering::Relaxed), 4);
        let created = observed.created.lock();
        assert_eq!(
            created.len(),
            1,
            "no new root/sibling viewport or survivor recreation: {created:?}"
        );
        assert_eq!(
            created[0].0,
            if logical {
                first_document()
            } else {
                ViewportId::ROOT
            }
        );
        let attached = observed.attached.lock();
        assert_eq!(
            attached.len(),
            1,
            "only the surviving window attaches, never the failed one: {attached:?}"
        );
        assert_eq!(attached[0].viewport_id(), created[0].0);
        assert_eq!(attached[0].window_id(), created[0].1);
        assert_eq!(
            *observed.detached.lock(),
            *attached,
            "detached exactly once, with the same key, by shutdown"
        );
        assert!(observed.live.lock().is_empty());
        eprintln!("{mode} retained {:?} and exited cleanly", created[0]);
        Ok(())
    }

    fn lease_document() -> ViewportId {
        ViewportId::from_hash_of("windowless lease fixture")
    }

    /// Closes, reopens and then recreates (by a builder change) a windowless document while the
    /// app holds the previous window, as a dialog parented to it would, and releases it on the
    /// event-loop thread.
    struct LeaseProbe {
        observed: Arc<Observations>,
        lease: Option<(crate::ViewportWindowKey, Arc<Window>)>,
        waited: u32,
    }

    impl LeaseProbe {
        fn show_document(
            &self,
            ctx: &egui::Context,
            recreated: bool,
        ) -> (crate::ViewportWindowKey, Arc<Window>) {
            let mut resolved = None;
            let shown = ctx.try_show_viewport_immediate(
                lease_document(),
                ViewportBuilder::default()
                    .with_title("Windowless lease fixture")
                    .with_inner_size([320.0, 200.0])
                    // Changing this recreates the window.
                    .with_maximize_button(!recreated),
                |ui, _| {
                    ui.label("Lease fixture");
                    resolved = self.observed.attached_window(lease_document());
                },
            );
            assert_eq!(shown, Some(()), "the document opens");
            resolved.expect("an open document resolves its window in its UI pass")
        }

        /// The held window is still a valid window after its detach.
        fn check_held(&self) {
            let (key, window) = self.lease.as_ref().expect("a window is held");
            assert!(self.observed.detached.lock().contains(key));
            assert_eq!(window.id(), key.window_id());
            assert!(window.window_handle().is_ok());
            assert!(window.display_handle().is_ok());
        }
    }

    impl App for LeaseProbe {
        fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut crate::Frame) {
            let ctx = ui.ctx().clone();
            if ui.input(|input| input.viewport().close_requested()) {
                return;
            }
            let phase = self.observed.phase.load(Ordering::Relaxed);
            let next = match phase {
                // Open the document and hold its window.
                0 => {
                    self.lease = Some(self.show_document(&ctx, false));
                    1
                }
                // Close the document by no longer showing it.
                1 => 2,
                // Wait for the detach; the held window stays valid.
                2 => {
                    let (key, _) = self.lease.as_ref().expect("held since phase 0");
                    if self.observed.detached.lock().contains(key) {
                        self.check_held();
                        assert!(self.observed.attached_window(lease_document()).is_none());
                        3
                    } else {
                        self.waited += 1;
                        assert!(self.waited < 50, "the closed document was never detached");
                        2
                    }
                }
                // Reopen the same viewport: a new key and a new window. Release the old one and
                // hold the new one.
                3 => {
                    let (old_key, old) = self.lease.take().expect("held since phase 0");
                    let (new_key, new) = self.show_document(&ctx, false);
                    assert_ne!(new_key, old_key);
                    assert!(!Arc::ptr_eq(&new, &old));
                    drop(old);
                    self.lease = Some((new_key, new));
                    4
                }
                // A builder change recreates the window while it is held: the held key is
                // detached before the replacement attaches, within this show.
                4 => {
                    let (recreated_key, recreated) = self.show_document(&ctx, true);
                    let (held_key, held) = self.lease.as_ref().expect("held since phase 3");
                    assert_ne!(recreated_key, *held_key);
                    assert_ne!(recreated.id(), held.id());
                    self.check_held();
                    self.lease = None;
                    5
                }
                // Keep the document a few frames while winit destroys the released windows.
                5..=9 => {
                    let _ = self.show_document(&ctx, true);
                    phase + 1
                }
                _ => {
                    ctx.send_viewport_cmd_to(ViewportId::ROOT, egui::ViewportCommand::Close);
                    return;
                }
            };
            self.observed.phase.store(next, Ordering::Relaxed);
            ctx.request_repaint_after(core::time::Duration::from_millis(40));
        }
    }

    #[test]
    #[ignore = "requires an isolated native Wayland session"]
    fn lease_across_close() -> crate::Result<()> {
        let renderer = match std::env::var("EFRAME_LEASE_FIXTURE").as_deref() {
            Ok("wgpu") => crate::Renderer::Wgpu,
            #[cfg(feature = "glow")]
            Ok("glow") => crate::Renderer::Glow,
            other => panic!("choose EFRAME_LEASE_FIXTURE=wgpu or glow, not {other:?}"),
        };
        let observed = Arc::new(Observations::default());
        let capture = Arc::clone(&observed);
        let options = NativeOptions {
            renderer,
            root_viewport_mode: RootViewportMode::Windowless,
            viewport: ViewportBuilder::default().with_title("Windowless lease controller"),
            event_loop_builder: Some(Box::new(|builder| {
                builder.with_wayland().with_any_thread(true);
            })),
            viewport_hooks: Some(Arc::clone(&observed) as Arc<dyn crate::ViewportHooks>),
            persistence_path: None,
            persist_window: false,
            ..Default::default()
        };
        crate::run_native(
            "windowless lease fixture",
            options,
            Box::new(move |_| {
                Ok(Box::new(LeaseProbe {
                    observed: capture,
                    lease: None,
                    waited: 0,
                }))
            }),
        )?;
        assert!(observed.phase.load(Ordering::Relaxed) >= 10);
        let attached = observed.attached.lock();
        assert_eq!(
            attached.len(),
            3,
            "opened, reopened and recreated: {attached:?}"
        );
        assert!(
            attached
                .iter()
                .all(|key| key.viewport_id() == lease_document())
        );
        assert_eq!(
            *observed.detached.lock(),
            *attached,
            "each attachment detached once, in order"
        );
        assert!(observed.live.lock().is_empty());
        eprintln!(
            "lease fixture ({renderer:?}) held windows across close and recreation and exited cleanly"
        );
        Ok(())
    }

    const ACTIVATION_APP_ID: &str = "com.storytold.WindowlessActivationProbe";

    struct ActivationProbe {
        logical: bool,
        launch: Instant,
        text: [String; 3],
        focused: [bool; 3],
        failed_candidates: usize,
    }

    impl ActivationProbe {
        fn verify_exit(&self) {
            assert_eq!(self.failed_candidates, usize::from(self.logical));
            eprintln!("activation fixture exit");
        }

        fn draw_document(&mut self, ui: &mut egui::Ui, i: usize, title: &str) {
            let focused = ui.input(|input| input.focused);
            let editor = ui.text_edit_singleline(&mut self.text[i]);
            ui.label(title);
            if focused && !self.focused[i] {
                // Only focus the widget once the OS reports that its native window is focused.
                editor.request_focus();
                eprintln!("activation fixture keyboard-enter {title}");
            }
            self.focused[i] = focused;
            if editor.changed() {
                eprintln!(
                    "activation fixture edit {title} {}",
                    self.text[i].chars().count()
                );
            }
        }
    }

    impl App for ActivationProbe {
        fn ui(&mut self, ui: &mut egui::Ui, frame: &mut crate::Frame) {
            assert_eq!(frame.winit_window().is_none(), self.logical);
            let ctx = ui.ctx().clone();
            if self.logical {
                for (i, title) in ["Rejected Candidate", "Eligible Document", "Later Document"]
                    .into_iter()
                    .enumerate()
                {
                    if (i == 0 && self.failed_candidates != 0)
                        || (i == 2 && self.launch.elapsed() < core::time::Duration::from_secs(2))
                    {
                        continue;
                    }
                    let result = ctx.try_show_viewport_immediate(
                        ViewportId::from_hash_of(title),
                        ViewportBuilder::default()
                            .with_title(title)
                            .with_app_id(ACTIVATION_APP_ID)
                            .with_inner_size([430.0, 250.0]),
                        |ui, class| {
                            assert!(i != 0 && class == ViewportClass::Immediate);
                            self.draw_document(ui, i, title);
                        },
                    );
                    assert_eq!(result.is_some(), i != 0);
                }
            } else {
                self.draw_document(ui, 0, "Windowed Control");
            }
            if self.launch.elapsed() > core::time::Duration::from_secs(30) {
                if !ui.input(|input| input.viewport().close_requested()) {
                    ctx.send_viewport_cmd_to(ViewportId::ROOT, egui::ViewportCommand::Close);
                }
            } else {
                ctx.request_repaint_after(core::time::Duration::from_millis(180));
            }
        }

        fn on_viewport_open_failed(&mut self, failure: &crate::ViewportOpenFailure) {
            assert_eq!(
                failure.viewport_id,
                ViewportId::from_hash_of("Rejected Candidate")
            );
            assert_eq!(failure.stage, ViewportOpenStage::Surface);
            self.failed_candidates += 1;
            assert_eq!(self.failed_candidates, 1);
            eprintln!("activation fixture rejected candidate at surface attach");
        }

        #[cfg(feature = "glow")]
        fn on_exit(&mut self, _gl: Option<&glow::Context>) {
            self.verify_exit();
        }

        #[cfg(not(feature = "glow"))]
        fn on_exit(&mut self) {
            self.verify_exit();
        }
    }

    #[test]
    #[ignore = "requires a genuine StartupNotify desktop-entry launch"]
    fn startup_activation_probe() -> crate::Result<()> {
        let mode =
            std::env::var("EFRAME_ACTIVATION_FIXTURE").expect("choose windowed or first-fails");
        let logical = match mode.as_str() {
            "windowed" => false,
            "first-fails" => true,
            _ => panic!("unknown fixture mode"),
        };
        let renderer = match std::env::var("EFRAME_FIXTURE_RENDERER").as_deref() {
            Ok("wgpu") | Err(_) => crate::Renderer::Wgpu,
            #[cfg(feature = "glow")]
            Ok("glow") => crate::Renderer::Glow,
            _ => panic!("unknown fixture renderer"),
        };
        if logical {
            FAILED_SURFACE_FOR_FIXTURE.with(|selected| {
                selected.set(Some(ViewportId::from_hash_of("Rejected Candidate")));
            });
        }
        let mut options = NativeOptions {
            renderer,
            viewport: ViewportBuilder::default()
                .with_title("Windowed Control")
                .with_app_id(ACTIVATION_APP_ID)
                .with_inner_size([430.0, 250.0]),
            event_loop_builder: Some(Box::new(|builder| {
                builder.with_wayland().with_any_thread(true);
            })),
            persist_window: false,
            ..Default::default()
        };
        if logical {
            options.root_viewport_mode = RootViewportMode::Windowless;
        }
        crate::run_native(
            ACTIVATION_APP_ID,
            options,
            Box::new(move |cc| {
                assert_eq!(cc.winit_window().is_none(), logical);
                if let Some(state) = &cc.wgpu_render_state {
                    let adapter = state.adapter.get_info();
                    eprintln!(
                        "activation fixture adapter {} {:?} {:?}",
                        adapter.name, adapter.backend, adapter.device_type
                    );
                }
                Ok(Box::new(ActivationProbe {
                    logical,
                    launch: Instant::now(),
                    text: Default::default(),
                    focused: Default::default(),
                    failed_candidates: 0,
                }))
            }),
        )
    }
}
