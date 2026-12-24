//! Note that this file contains code very similar to [`super::wgpu_integration`].
//! When making changes to one you often also want to apply it to the other.
//!
//! This is also very complex code, and not very pretty.
//! There is a bunch of improvements we could do,
//! like removing a bunch of `unwraps`.

#![expect(clippy::undocumented_unsafe_blocks)]
#![expect(clippy::unwrap_used)]

use core::{cell::RefCell, num::NonZeroU32};
use std::{rc::Rc, sync::Arc, time::Instant};

use egui_winit::ActionRequested;
use glutin::{
    config::GlConfig as _,
    context::NotCurrentGlContext as _,
    display::GetGlDisplay as _,
    prelude::{GlDisplay as _, PossiblyCurrentGlContext as _},
    surface::GlSurface as _,
};
use raw_window_handle::HasWindowHandle as _;
use winit::{
    event_loop::{ActiveEventLoop, EventLoop, EventLoopProxy},
    window::{Window, WindowId},
};

use ahash::HashMap;
use egui::{
    DeferredViewportUiCallback, ImmediateViewport, OrderedViewportIdMap, ViewportBuilder,
    ViewportClass, ViewportId, ViewportIdPair, ViewportInfo, ViewportOutput,
};
#[cfg(feature = "accesskit")]
use egui_winit::accesskit_winit;
use log::warn;

use super::{
    epi_integration, event_loop_context,
    winit_integration::{
        AccessKitActivation, EventResult, PassMode, UserEvent, WinitApp, create_egui_context,
    },
};
use crate::epaint::textures::TexturesDelta;
use crate::{
    App, AppCreator, CreationContext, NativeOptions, Result, RootViewportMode, Storage,
    ViewportOpenStage,
    native::{
        epi_integration::EpiIntegration,
        winit_integration::{
            apply_window_frame_of_pass, paints_immediate_viewport, sleep_if_invisible_or_minimized,
        },
    },
};

// ----------------------------------------------------------------------------
// Types:

pub struct GlowWinitApp<'app> {
    repaint_proxy: Arc<egui::mutex::Mutex<EventLoopProxy<UserEvent>>>,
    app_name: String,
    native_options: NativeOptions,
    running: Option<GlowWinitRunning<'app>>,

    // Note that since this `AppCreator` is FnOnce we are currently unable to support
    // re-initializing the `GlowWinitRunning` state on Android if the application
    // suspends and resumes.
    app_creator: Option<AppCreator<'app>>,

    /// An optional pre-existing egui context. If `Some`, it is used instead of
    /// creating a new one via [`create_egui_context`]. Taken during initialization.
    egui_ctx: Option<egui::Context>,
}

/// State that is initialized when the application is first starts running via
/// a Resumed event. On Android this ensures that any graphics state is only
/// initialized once the application has an associated `SurfaceView`.
struct GlowWinitRunning<'app> {
    integration: EpiIntegration,
    app: Box<dyn 'app + App>,

    // These needs to be shared with the immediate viewport renderer, hence the Rc/Arc/RefCells:
    glutin: Rc<RefCell<GlutinWindowContext>>,

    // NOTE: one painter shared by all viewports.
    painter: Rc<RefCell<egui_glow::Painter>>,
}

/// This struct will contain both persistent and temporary glutin state.
///
/// Platform Quirks:
/// * Microsoft Windows: requires that we create a window before opengl context.
/// * Android: window and surface should be destroyed when we receive a suspend event. recreate on resume event.
///
/// winit guarantees that we will get a Resumed event on startup on all platforms.
/// * Before Resumed event: `gl_config`, `gl_context` can be created at any time. on windows, a window must be created to get `gl_context`.
/// * Resumed: `gl_surface` will be created here. `window` will be re-created here for android.
/// * Suspended: on android, we drop window + surface.  on other platforms, we don't get Suspended event.
///
/// The setup is divided between the `new` fn and `on_resume` fn. we can just assume that `on_resume` is a continuation of
/// `new` fn on all platforms. only on android, do we get multiple resumed events because app can be suspended.
struct GlutinWindowContext {
    egui_ctx: egui::Context,

    swap_interval: glutin::surface::SwapInterval,
    gl_config: glutin::config::Config,

    max_texture_side: Option<usize>,

    /// Passed on to each [`egui_winit::State`]. See [`NativeOptions::clipboard_shortcuts`].
    clipboard_shortcuts: bool,

    current_gl_context: Option<glutin::context::PossiblyCurrentContext>,
    not_current_gl_context: Option<glutin::context::NotCurrentContext>,

    /// The viewport whose `gl_surface` the context was last made current with.
    ///
    /// `None` if the context is not current, or if that surface has since been dropped.
    ///
    /// We track this ourselves instead of only asking glutin's `Surface::is_current`,
    /// because on Windows (WGL) that only checks if the _context_ is current, ignoring the surface.
    /// With several viewports sharing one context, that gives the wrong answer.
    /// See <https://github.com/emilk/egui/issues/4289>.
    current_viewport: Option<ViewportId>,

    viewports: OrderedViewportIdMap<Viewport>,
    viewport_from_window: HashMap<WindowId, ViewportId>,
    window_from_viewport: OrderedViewportIdMap<WindowId>,

    /// Windows replaced by a recreated viewport's new window, for [`WinitApp::take_replaced_windows`].
    replaced_windows: Vec<(WindowId, WindowId)>,

    focused_viewport: Option<ViewportId>,

    /// Each window's AccessKit adapter sends its events through this.
    event_loop_proxy: EventLoopProxy<UserEvent>,

    accesskit_activation: AccessKitActivation,

    /// Texture changes not yet applied. Every viewport paints with the one painter, so they wait here, in the order
    /// egui made them, for whichever viewport paints next: a viewport that is not painted (a minimized root, a window
    /// that closes) holds back no allocation another viewport's later updates need.
    pending_delta: TexturesDelta,
    failed_opens: Option<super::windowless_root::FailedOpens>,
    #[cfg(target_os = "windows")]
    controller_surface: Option<glutin::surface::Surface<glutin::surface::PbufferSurface>>,
    // WGL gl_config retains the bootstrap HDC. Keep this last, after all GL objects.
    _bootstrap_window: Option<Window>,
}

impl Drop for GlutinWindowContext {
    fn drop(&mut self) {
        // Avoid debug panic when dropping unapplied deltas on teardown
        self.pending_delta.clear();
    }
}

struct Viewport {
    ids: ViewportIdPair,
    class: ViewportClass,
    builder: ViewportBuilder,
    deferred_commands: Vec<egui::viewport::ViewportCommand>,
    info: ViewportInfo,
    actions_requested: Vec<egui_winit::ActionRequested>,

    /// The user-callback that shows the ui.
    /// None for immediate viewports.
    viewport_ui_cb: Option<Arc<DeferredViewportUiCallback>>,

    /// What eframe reported to [`crate::ViewportHooks::window_attached`] for `window`.
    ///
    /// Declared before `window` so that dropping the viewport reports the detach first.
    window_attachment: Option<super::viewport_hooks::WindowAttachment>,

    /// The owner this window was created with, which a modal window keeps disabled
    /// ([`egui::ViewportBuilder::with_modal`]). Declared before `window` so that dropping the
    /// viewport enables the owner before the window is destroyed.
    ownership: super::winit_integration::WindowOwnership,

    // These three live and die together.
    // TODO(emilk): clump them together into one struct!
    gl_surface: Option<glutin::surface::Surface<glutin::surface::WindowSurface>>,
    window: Option<Arc<Window>>,
    egui_winit: Option<egui_winit::State>,

    /// The window was created hidden and is shown once the viewport has painted.
    show_after_first_paint: bool,

    /// The inner size before the commands applied when the window was first shown, so the
    /// surface is resized if they changed it.
    first_show_inner_size: Option<winit::dpi::PhysicalSize<u32>>,

    requested_visible: Option<bool>,

    /// The visibility of a window that was closed to be created again, for its replacement.
    recreated_visible: Option<bool>,

    /// The size and position of a window that was closed to be created again, for its replacement.
    restore_geometry: Option<egui_winit::RecreatedWindowBounds>,

    /// The transparency last given to winit for the current window, at creation or through
    /// [`egui::ViewportCommand::Transparent`]. Meaningless while there is no window.
    ///
    /// On Wayland, winit turns this into the surface's opaque region, which the compositor applies
    /// with the next surface commit: for us, the next buffer swap.
    transparent_hint: bool,

    /// The frame set by the last [`egui::ViewportCommand::WindowFrame`], which the painter finishes.
    frame: Option<egui::WindowFrame>,
}

impl Viewport {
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
        let commands = core::mem::take(&mut self.deferred_commands);
        if let Some(transparent) = last_transparent_command(&commands) {
            self.transparent_hint = transparent;
        }
        // The last `WindowFrame` is the one in effect. The pass that paints this window takes its
        // own frame before painting (`apply_window_frame_of_pass`), so here it is already in effect; a
        // frame sent from another viewport's pass arrives only here, after that pass was painted,
        // and asks for a paint that finishes it.
        let frame = self.frame;
        for command in &commands {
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
        egui_winit::process_viewport_commands(
            egui_ctx,
            &mut self.info,
            commands,
            window,
            state,
            &mut self.actions_requested,
        );
    }
}

/// The value of the last [`egui::ViewportCommand::Transparent`], which is the one winit keeps.
fn last_transparent_command(commands: &[egui::ViewportCommand]) -> Option<bool> {
    commands.iter().rev().find_map(|command| match command {
        egui::ViewportCommand::Transparent(transparent) => Some(*transparent),
        _ => None,
    })
}

fn use_opaque_immediate_framebuffer(logical_root: bool, transparent_hint: bool) -> bool {
    logical_root && !transparent_hint
}

fn is_wayland_window(window: &Window) -> bool {
    window.window_handle().is_ok_and(|handle| {
        matches!(
            handle.as_raw(),
            raw_window_handle::RawWindowHandle::Wayland(_)
        )
    })
}

/// Set the alpha of every pixel in the default framebuffer to one, keeping its color.
///
/// For a window winit declares opaque, so that the buffer we submit is opaque too. Restores the
/// color mask, scissor test, clear color and draw framebuffer binding it changes, so a paint
/// callback that left another framebuffer bound still finds it bound.
#[expect(
    unsafe_code,
    reason = "the caller has made the immediate child's GL surface current"
)]
fn make_default_framebuffer_opaque(gl: &glow::Context) {
    use glow::HasContext as _;

    profiling::function_scope!();
    let version = gl.version();
    let gl3 = version.major >= 3;
    let indexed_mask = gl3 && (!version.is_embedded || (version.major, version.minor) >= (3, 2));
    let framebuffer_target = if gl3 {
        glow::DRAW_FRAMEBUFFER
    } else {
        glow::FRAMEBUFFER
    };
    let has_framebuffers = gl3
        || version.is_embedded
        || gl
            .supported_extensions()
            .contains("GL_ARB_framebuffer_object")
        || gl
            .supported_extensions()
            .contains("GL_EXT_framebuffer_object");
    // SAFETY: this window's surface and the painter's context are current. Only the default
    // draw buffer is alpha-cleared, with the temporary state restored before returning.
    unsafe {
        let framebuffer = has_framebuffers
            .then(|| gl.get_parameter_framebuffer(glow::DRAW_FRAMEBUFFER_BINDING))
            .flatten();
        if framebuffer.is_some() {
            gl.bind_framebuffer(framebuffer_target, None);
        }
        let [red, green, blue, alpha] = gl.get_parameter_bool_array(glow::COLOR_WRITEMASK);
        let scissor_test = gl.is_enabled(glow::SCISSOR_TEST);
        let discard = gl3 && gl.is_enabled(glow::RASTERIZER_DISCARD);
        if scissor_test {
            gl.disable(glow::SCISSOR_TEST);
        }
        if discard {
            gl.disable(glow::RASTERIZER_DISCARD);
        }
        if indexed_mask {
            gl.color_mask_draw_buffer(0, false, false, false, true);
        } else {
            gl.color_mask(false, false, false, true);
        }
        if gl3 {
            gl.clear_buffer_f32_slice(glow::COLOR, 0, &[0.0, 0.0, 0.0, 1.0]);
        } else {
            let mut clear_color = [0.0_f32; 4];
            gl.get_parameter_f32_slice(glow::COLOR_CLEAR_VALUE, &mut clear_color);
            gl.clear_color(0.0, 0.0, 0.0, 1.0);
            gl.clear(glow::COLOR_BUFFER_BIT);
            gl.clear_color(
                clear_color[0],
                clear_color[1],
                clear_color[2],
                clear_color[3],
            );
        }
        if indexed_mask {
            gl.color_mask_draw_buffer(0, red, green, blue, alpha);
        } else {
            gl.color_mask(red, green, blue, alpha);
        }
        if discard {
            gl.enable(glow::RASTERIZER_DISCARD);
        }
        if scissor_test {
            gl.enable(glow::SCISSOR_TEST);
        }
        if framebuffer.is_some() {
            gl.bind_framebuffer(framebuffer_target, framebuffer);
        }
    }
}

// ----------------------------------------------------------------------------

fn create_window_for_viewport(
    egui_ctx: &egui::Context,
    gl_config: &glutin::config::Config,
    builder: &ViewportBuilder,
    event_loop: &ActiveEventLoop,
    startup_notify: bool,
    restore_geometry: Option<egui_winit::RecreatedWindowBounds>,
    owner: Option<egui_winit::OwnerHandle>,
) -> Result<(Arc<Window>, ViewportInfo)> {
    let window_attributes = egui_winit::apply_owner_to_window_attributes(
        egui_winit::apply_monitor_to_window_attributes(
            egui_winit::create_winit_window_attributes_with_startup_notify(
                egui_ctx,
                builder.clone(),
                startup_notify,
            ),
            builder,
            event_loop,
        ),
        owner,
    );
    let window_attributes = if let Some(geometry) = restore_geometry {
        geometry.apply_to_window_attributes(window_attributes, event_loop)
    } else {
        window_attributes
    };
    if window_attributes.transparent()
        && gl_config.supports_transparency() == Some(false)
        && !cfg!(target_os = "windows")
    {
        log::error!("Cannot create transparent window: the GL config does not support it");
    }

    let window = cfg_select! {
        target_os = "windows" => {
            if window_attributes.transparent() {
                // Preserve explicitly requested transparency for both root and child windows.
                // Some GL paths report no transparency support although composition works.
                event_loop.create_window(window_attributes)?
            } else {
                glutin_winit::finalize_window(event_loop, window_attributes, gl_config)?
            }
        }
        _ => {
            // Keep the normal platform-specific finalization path elsewhere.
            glutin_winit::finalize_window(event_loop, window_attributes, gl_config)?
        }
    };
    egui_winit::apply_viewport_builder_to_window(egui_ctx, &window, builder);

    let mut viewport_info = ViewportInfo::default();
    egui_winit::update_viewport_info(&mut viewport_info, egui_ctx, &window, true);
    Ok((Arc::new(window), viewport_info))
}

// ----------------------------------------------------------------------------

impl<'app> GlowWinitApp<'app> {
    pub fn new(
        event_loop: &EventLoop<UserEvent>,
        app_name: &str,
        native_options: NativeOptions,
        egui_ctx: Option<egui::Context>,
        app_creator: AppCreator<'app>,
    ) -> Self {
        profiling::function_scope!();
        Self {
            repaint_proxy: Arc::new(egui::mutex::Mutex::new(event_loop.create_proxy())),
            app_name: app_name.to_owned(),
            native_options,
            running: None,
            app_creator: Some(app_creator),
            egui_ctx,
        }
    }

    #[expect(unsafe_code)]
    fn create_glutin_context(
        egui_ctx: &egui::Context,
        event_loop: &ActiveEventLoop,
        storage: Option<&dyn Storage>,
        native_options: &mut NativeOptions,
        event_loop_proxy: EventLoopProxy<UserEvent>,
    ) -> Result<(GlutinWindowContext, egui_glow::Painter)> {
        profiling::function_scope!();
        let logical_root = native_options.root_viewport_mode == RootViewportMode::Windowless;
        let mut window_settings = epi_integration::load_window_settings(storage);
        let winit_window_builder = if logical_root {
            native_options.viewport.clone()
        } else {
            epi_integration::viewport_builder(
                egui_ctx.zoom_factor(),
                event_loop,
                native_options,
                &mut window_settings,
            )
            .with_visible(false) // Start hidden until the first frame on the normal windowed path.
        };

        let mut glutin_window_context = unsafe {
            GlutinWindowContext::new(
                egui_ctx,
                winit_window_builder,
                native_options,
                event_loop,
                event_loop_proxy,
            )?
        };

        if !logical_root {
            // Creates the window - must come before we create our glow context.
            glutin_window_context.initialize_window(ViewportId::ROOT, event_loop, &[])?;
            let viewport = &glutin_window_context.viewports[&ViewportId::ROOT];
            let window = viewport.window.as_ref().unwrap();
            epi_integration::apply_window_settings(window, window_settings);
        }

        let gl = unsafe {
            profiling::scope!("glow::Context::from_loader_function");
            Arc::new(glow::Context::from_loader_function(|s| {
                let s = std::ffi::CString::new(s)
                    .expect("failed to construct C string from string for gl proc address");

                glutin_window_context.get_proc_address(&s)
            }))
        };

        let painter = egui_glow::Painter::new(
            gl,
            "",
            native_options.glow_options.shader_version,
            native_options.dithering,
        )?;

        Ok((glutin_window_context, painter))
    }

    fn init_run_state(
        &mut self,
        event_loop: &ActiveEventLoop,
    ) -> Result<&mut GlowWinitRunning<'app>> {
        profiling::function_scope!();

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
            .unwrap_or_else(|| create_egui_context(storage.as_deref()));

        let (mut glutin, painter) = Self::create_glutin_context(
            &egui_ctx,
            event_loop,
            storage.as_deref(),
            &mut self.native_options,
            self.repaint_proxy.lock().clone(),
        )?;
        let gl = Arc::clone(painter.gl());

        let max_texture_side = painter.max_texture_side();
        glutin.max_texture_side = Some(max_texture_side);
        for viewport in glutin.viewports.values_mut() {
            if let Some(egui_winit) = viewport.egui_winit.as_mut() {
                egui_winit.set_max_texture_side(max_texture_side);
            }
        }

        let painter = Rc::new(RefCell::new(painter));

        let integration = EpiIntegration::new(
            egui_ctx,
            glutin.window_opt(ViewportId::ROOT).as_ref(),
            event_loop,
            &self.app_name,
            &self.native_options,
            storage,
            Some(Arc::clone(&gl)),
            Some(Box::new({
                let painter = Rc::clone(&painter);
                move |native| painter.borrow_mut().register_native_texture(native)
            })),
            #[cfg(feature = "wgpu_no_default_features")]
            None,
        );

        {
            let event_loop_proxy = Arc::clone(&self.repaint_proxy);
            integration
                .egui_ctx
                .set_request_repaint_callback(move |info| {
                    log::trace!("request_repaint_callback: {info:?}");
                    let when = Instant::now() + info.delay;
                    let cumulative_pass_nr = info.current_cumulative_pass_nr;
                    event_loop_proxy
                        .lock()
                        .send_event(UserEvent::RequestRepaint {
                            viewport_id: info.viewport_id,
                            when,
                            cumulative_pass_nr,
                        })
                        .ok();
                });
        }

        if self
            .native_options
            .viewport
            .mouse_passthrough
            .unwrap_or(false)
            && let Some(window) = glutin.window_opt(ViewportId::ROOT)
            && let Err(err) = window.set_cursor_hittest(false)
        {
            log::warn!("set_cursor_hittest(false) failed: {err}");
        }

        let app_creator = core::mem::take(&mut self.app_creator)
            .expect("Single-use AppCreator has unexpectedly already been taken");

        crate::maybe_attach_inspection_plugin(&integration.egui_ctx, Some(self.app_name.clone()));

        let app: Box<dyn 'app + App> = {
            // Use latest raw_window_handle for eframe compatibility
            use raw_window_handle::{HasDisplayHandle as _, HasWindowHandle as _};

            let gl_config = glutin.gl_config.clone();
            let get_proc_address = move |addr: &_| gl_config.display().get_proc_address(addr);
            let window = glutin.window_opt(ViewportId::ROOT);
            let cc = CreationContext {
                egui_ctx: integration.egui_ctx.clone(),
                integration_info: integration.frame.info().clone(),
                storage: integration.frame.storage(),
                gl: Some(gl),
                get_proc_address: Some(Arc::new(get_proc_address)),
                #[cfg(feature = "wgpu_no_default_features")]
                wgpu_render_state: None,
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
            profiling::scope!("app_creator");
            app_creator(&cc).map_err(crate::Error::AppCreation)?
        };

        let glutin = Rc::new(RefCell::new(glutin));

        {
            // Create weak pointers so that we don't keep
            // state alive for too long.
            let glutin = Rc::downgrade(&glutin);
            let painter = Rc::downgrade(&painter);
            let beginning = integration.beginning;

            egui::Context::set_immediate_viewport_renderer(move |egui_ctx, immediate_viewport| {
                if let (Some(glutin), Some(painter)) = (glutin.upgrade(), painter.upgrade()) {
                    render_immediate_viewport(
                        egui_ctx,
                        &glutin,
                        &painter,
                        beginning,
                        immediate_viewport,
                    );
                } else {
                    log::warn!("render_sync_callback called after window closed");
                }
            });
        }

        Ok(self.running.insert(GlowWinitRunning {
            integration,
            app,
            glutin,
            painter,
        }))
    }
}

impl WinitApp for GlowWinitApp<'_> {
    fn egui_ctx(&self) -> Option<&egui::Context> {
        self.running.as_ref().map(|r| &r.integration.egui_ctx)
    }

    fn window(&self, window_id: WindowId) -> Option<Arc<Window>> {
        let running = self.running.as_ref()?;
        let glutin = running.glutin.borrow();
        let viewport_id = *glutin.viewport_from_window.get(&window_id)?;
        if let Some(viewport) = glutin.viewports.get(&viewport_id) {
            viewport.window.clone()
        } else {
            None
        }
    }

    fn window_id_from_viewport_id(&self, id: ViewportId) -> Option<WindowId> {
        self.running
            .as_ref()?
            .glutin
            .borrow()
            .window_from_viewport
            .get(&id)
            .copied()
    }

    fn take_replaced_windows(&mut self) -> Vec<(WindowId, WindowId)> {
        self.running.as_ref().map_or_else(Vec::new, |running| {
            core::mem::take(&mut running.glutin.borrow_mut().replaced_windows)
        })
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
        self.running
            .as_mut()
            .map_or(Ok(EventResult::Wait), |running| {
                running.run_logical_root(event_loop, mode)
            })
    }

    fn save(&mut self) {
        log::debug!("WinitApp::save called");
        if let Some(running) = self.running.as_mut() {
            profiling::function_scope!();

            // This is used because of the "save on suspend" logic on Android. Once the application is suspended, there is no window associated to it, which was causing panics when `.window().expect()` was used.
            let window_opt = running.glutin.borrow().window_opt(ViewportId::ROOT);

            running
                .integration
                .save(running.app.as_mut(), window_opt.as_deref());
        }
    }

    fn save_and_destroy(&mut self) {
        if let Some(mut running) = self.running.take() {
            profiling::function_scope!();

            // An accepted logical-root quit skips the pruning pass, so report the documents it
            // still publishes here, without a glutin borrow and before any exit callback or drop.
            let (documents, detached) = {
                let mut glutin = running.glutin.borrow_mut();
                let glutin = &mut *glutin;
                let documents = super::run::take_quit_documents(
                    glutin.failed_opens.is_some(),
                    running.integration.should_close(),
                    glutin.viewports.keys().copied(),
                    &mut glutin.viewport_from_window,
                );
                let detached: Vec<_> = documents
                    .iter()
                    .filter_map(|id| glutin.viewports.get_mut(id)?.window_attachment.take())
                    .collect();
                (documents, detached)
            };
            super::run::notify_documents_destroyed(documents);
            // Report their detaches too, in the same order.
            drop(detached);

            running.integration.egui_ctx.on_exit();
            let window = running.glutin.borrow().window_opt(ViewportId::ROOT);
            running
                .integration
                .save(running.app.as_mut(), window.as_deref());
            if running.glutin.borrow().failed_opens.is_some()
                && let Err(err) = running.glutin.borrow_mut().make_controller_current()
            {
                log::error!("could not bind windowless Glow context during shutdown: {err}");
                running.app.on_exit(None);
                return;
            }
            running.app.on_exit(Some(running.painter.borrow().gl()));
            running.painter.borrow_mut().destroy();
        }
    }

    fn run_ui_and_paint(
        &mut self,
        event_loop: &ActiveEventLoop,
        window_id: WindowId,
        mode: PassMode,
    ) -> Result<EventResult> {
        if let Some(running) = &mut self.running {
            running.run_ui_and_paint(event_loop, window_id, mode)
        } else {
            Ok(EventResult::Wait)
        }
    }

    fn resumed(&mut self, event_loop: &ActiveEventLoop) -> crate::Result<EventResult> {
        log::debug!("Event::Resumed");

        let running = if let Some(running) = &mut self.running {
            // Not the first resume event. Create all outstanding windows.
            running
                .glutin
                .borrow_mut()
                .initialize_all_windows(event_loop);
            running
        } else {
            // First resume event. Create our root window etc.
            self.init_run_state(event_loop)?
        };
        let glutin = running.glutin.borrow();
        if glutin.failed_opens.is_some() {
            Ok(EventResult::RepaintLogicalRootAt(
                Instant::now(),
                PassMode::Full,
            ))
        } else {
            Ok(EventResult::RepaintNow(
                glutin.window_from_viewport[&ViewportId::ROOT],
            ))
        }
    }

    fn suspended(&mut self, _: &ActiveEventLoop) -> crate::Result<EventResult> {
        if let Some(running) = &mut self.running {
            running.glutin.borrow_mut().on_suspend()?;
        }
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
            let mut glutin = running.glutin.borrow_mut();
            let focused_viewport = glutin.focused_viewport;
            let viewports = &mut glutin.viewports;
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
        _: &ActiveEventLoop,
        window_id: WindowId,
        event: winit::event::WindowEvent,
    ) -> Result<EventResult> {
        if let Some(running) = &mut self.running {
            Ok(running.on_window_event(window_id, &event))
        } else {
            Ok(EventResult::Exit)
        }
    }

    #[cfg(feature = "accesskit")]
    fn on_accesskit_event(&mut self, event: accesskit_winit::Event) -> crate::Result<EventResult> {
        use super::winit_integration;

        if let Some(running) = &self.running {
            let glutin = &mut *running.glutin.borrow_mut();
            if let Some(viewport_id) = glutin.viewport_from_window.get(&event.window_id).copied()
                && let Some(viewport) = glutin.viewports.get_mut(&viewport_id)
                // Not an earlier window of a recreated viewport, which the app may still hold.
                && viewport.window.as_ref().is_some_and(|w| w.id() == event.window_id)
                && let Some(egui_winit) = &mut viewport.egui_winit
            {
                return Ok(winit_integration::on_accesskit_window_event(
                    egui_winit,
                    &mut glutin.accesskit_activation,
                    viewport_id,
                    event.window_id,
                    &event.window_event,
                ));
            }
        }

        Ok(EventResult::Wait)
    }
}

impl GlowWinitRunning<'_> {
    fn run_logical_root(
        &mut self,
        event_loop: &ActiveEventLoop,
        mode: PassMode,
    ) -> Result<EventResult> {
        let now = Instant::now();
        let (input, failures) = {
            let mut glutin = self.glutin.borrow_mut();
            glutin.make_controller_current()?;
            let viewports = glutin
                .viewports
                .iter()
                .map(|(id, viewport)| (*id, viewport.info.clone()))
                .collect();
            let failures = glutin
                .failed_opens
                .as_mut()
                .map_or_else(Vec::new, |failed| failed.take_pending());
            (
                super::windowless_root::root_input(viewports, glutin.max_texture_side),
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
            if self.integration.should_close() {
                return Ok(EventResult::CloseLogicalRoot);
            }
            let mut state = self.glutin.borrow_mut();
            let close = super::windowless_root::apply_logic_commands(
                &mut output.viewport_commands,
                |id, commands| {
                    if let Some(viewport) = state.viewports.get_mut(&id) {
                        viewport.process_commands(&self.integration.egui_ctx, commands);
                    }
                },
            );
            if let Some(root) = state.viewports.get_mut(&ViewportId::ROOT) {
                super::windowless_root::queue_close(
                    &self.integration.egui_ctx,
                    &mut root.info,
                    close,
                );
            }
            return Ok(EventResult::Wait);
        }
        let egui::FullOutput {
            mut textures_delta,
            mut viewport_output,
            ..
        } = self
            .integration
            .update(self.app.as_mut(), None, input, Vec::new());
        if self.integration.should_close() {
            textures_delta.clear();
            return Ok(EventResult::CloseLogicalRoot);
        }
        let mut glutin = self.glutin.borrow_mut();
        glutin.pending_delta.append(textures_delta);
        glutin.make_controller_current()?;
        if let Some(failed) = glutin.failed_opens.as_mut() {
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
        if let Some(root) = glutin.viewports.get_mut(&ViewportId::ROOT) {
            root.info.events.clear();
            if close_again {
                root.info.events.push(egui::ViewportEvent::Close);
            }
        }
        glutin.handle_viewport_output(
            event_loop,
            &self.integration.egui_ctx,
            &viewport_output,
            true,
        );
        if close_again {
            self.integration
                .egui_ctx
                .request_repaint_of(ViewportId::ROOT);
        }
        self.integration
            .report_frame_time(now.elapsed().as_secs_f32());
        self.integration.maybe_autosave(self.app.as_mut(), None);
        Ok(EventResult::Wait)
    }

    fn run_ui_and_paint(
        &mut self,
        event_loop: &ActiveEventLoop,
        window_id: WindowId,
        mode: PassMode,
    ) -> Result<EventResult> {
        profiling::function_scope!();

        let Some(viewport_id) = self
            .glutin
            .borrow()
            .viewport_from_window
            .get(&window_id)
            .copied()
        else {
            return Ok(EventResult::Wait);
        };

        profiling::finish_frame!();

        let mut frame_timer = crate::stopwatch::Stopwatch::new();
        frame_timer.start();

        {
            let glutin = self.glutin.borrow();
            let viewport = &glutin.viewports[&viewport_id];
            let is_immediate = viewport.viewport_ui_cb.is_none();
            if is_immediate && viewport_id != ViewportId::ROOT {
                // This will only happen if this is an immediate viewport.
                // That means that the viewport cannot be rendered by itself and needs his parent to be rendered.
                if let Some(parent_viewport) = glutin.viewports.get(&viewport.ids.parent)
                    && let Some(window) = parent_viewport.window.as_ref()
                {
                    return Ok(EventResult::RepaintNext(window.id()));
                }
                if viewport.ids.parent == ViewportId::ROOT && glutin.failed_opens.is_some() {
                    return Ok(EventResult::RepaintLogicalRootAt(Instant::now(), mode));
                }
                return Ok(EventResult::Wait);
            }
        }

        let (raw_input, key_tokens, viewport_ui_cb, is_visible, show_ui) = {
            let mut glutin = self.glutin.borrow_mut();
            let egui_ctx = glutin.egui_ctx.clone();
            let Some(viewport) = glutin.viewports.get_mut(&viewport_id) else {
                return Ok(EventResult::Wait);
            };
            let Some(window) = viewport.window.as_ref() else {
                return Ok(EventResult::Wait);
            };
            egui_winit::update_viewport_info(&mut viewport.info, &egui_ctx, window, false);

            // A hidden window is not painted, since nothing would be shown — unless someone
            // wants the pixels anyway, e.g. to screenshot an app that is in the background:
            let is_visible = viewport.info.visible().unwrap_or(true)
                || viewport
                    .actions_requested
                    .iter()
                    .any(egui_winit::ActionRequested::wants_paint);

            let Some(egui_winit) = viewport.egui_winit.as_mut() else {
                return Ok(EventResult::Wait);
            };
            let (mut raw_input, key_tokens) = egui_winit.take_egui_input_with_key_tokens(window);
            let viewport_ui_cb = viewport.viewport_ui_cb.clone();

            let show_ui = mode == PassMode::Full
                && (is_visible
                    || is_viewport_or_descendant_visible(&glutin.viewports, viewport_id));

            self.integration.pre_update();

            raw_input.time = Some(self.integration.beginning.elapsed().as_secs_f64());
            raw_input.viewports = glutin
                .viewports
                .iter()
                .map(|(id, viewport)| (*id, viewport.info.clone()))
                .collect();

            (raw_input, key_tokens, viewport_ui_cb, is_visible, show_ui)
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
                } = self
                    .integration
                    .update_logic_only(self.app.as_mut(), raw_input, key_tokens);

                let mut glutin = self.glutin.borrow_mut();
                if let Some(viewport) = glutin.viewports.get_mut(&viewport_id) {
                    viewport.info.events.clear(); // they should have been processed
                    if let Some(window) = viewport.window.clone()
                        && let Some(egui_winit) = viewport.egui_winit.as_mut()
                    {
                        egui_winit.handle_platform_output_with_event_loop(
                            &window,
                            event_loop,
                            platform_output,
                        );
                    }
                }
                for (id, commands) in viewport_commands {
                    if let Some(viewport) = glutin.viewports.get_mut(&id) {
                        viewport.process_commands(&self.integration.egui_ctx, commands);
                    }
                }
            }

            sleep_if_invisible_or_minimized(
                self.glutin
                    .borrow()
                    .viewports
                    .get(&viewport_id)
                    .and_then(|viewport| viewport.window.as_deref()),
            );

            return Ok(if self.integration.should_close() {
                EventResult::CloseRequested
            } else {
                EventResult::Wait
            });
        }

        // HACK: In order to get the right clear_color, the system theme needs to be set, which
        // usually only happens in the `update` call. So we call Options::begin_pass early
        // to set the right theme. Without this there would be a black flash on the first frame.
        self.integration
            .egui_ctx
            .options_mut(|opt| opt.begin_pass(&raw_input));
        let clear_color = self
            .app
            .clear_color(&self.integration.egui_ctx.global_style().visuals);

        let has_many_viewports = self.glutin.borrow().viewports.len() > 1;
        let clear_before_update = !has_many_viewports; // HACK: for some reason, an early clear doesn't "take" on Mac with multiple viewports.

        if is_visible && clear_before_update {
            // clear before we call update, so users can paint between clear-color and egui windows:

            let mut glutin = self.glutin.borrow_mut();
            let GlutinWindowContext {
                viewports,
                current_gl_context,
                not_current_gl_context,
                current_viewport,
                ..
            } = &mut *glutin;
            let viewport = &viewports[&viewport_id];
            let Some(window) = viewport.window.as_ref() else {
                return Ok(EventResult::Wait);
            };
            let Some(gl_surface) = viewport.gl_surface.as_ref() else {
                return Ok(EventResult::Wait);
            };

            let screen_size_in_pixels: [u32; 2] = window.inner_size().into();

            {
                frame_timer.pause();
                change_gl_context(
                    current_gl_context,
                    not_current_gl_context,
                    current_viewport,
                    viewport_id,
                    gl_surface,
                );
                frame_timer.resume();
            }

            self.painter
                .borrow()
                .clear(screen_size_in_pixels, clear_color);
        }

        // ------------------------------------------------------------
        // The update function, which could call immediate viewports,
        // so make sure we don't hold any locks here required by the immediate viewports rendeer.

        let full_output = self.integration.update(
            self.app.as_mut(),
            viewport_ui_cb.as_deref(),
            raw_input,
            key_tokens,
        );

        // ------------------------------------------------------------

        let Self {
            integration,
            app,
            glutin,
            painter,
            ..
        } = self;

        let mut glutin = glutin.borrow_mut();
        let mut painter = painter.borrow_mut();

        let egui::FullOutput {
            platform_output,
            textures_delta,
            shapes,
            pixels_per_point,
            mut viewport_output,
        } = full_output;
        glutin.pending_delta.append(textures_delta);

        let prune = glutin.failed_opens.is_none();
        if prune {
            glutin.remove_viewports_not_in(&viewport_output);
        }

        let GlutinWindowContext {
            viewports,
            current_gl_context,
            not_current_gl_context,
            current_viewport,
            pending_delta,
            ..
        } = &mut *glutin;

        let Some(viewport) = viewports.get_mut(&viewport_id) else {
            return Ok(EventResult::Wait);
        };

        viewport.info.events.clear(); // they should have been processed
        let window = viewport.window.clone().unwrap();
        let gl_surface = viewport.gl_surface.as_ref().unwrap();
        let egui_winit = viewport.egui_winit.as_mut().unwrap();

        // eframe handles platform output before the generic viewport-command loop. Pull this
        // viewport's IME permission commands forward so `IMEAllowed(false)` takes effect before
        // any surrounding text from this pass is published. An `IMEAllowed(true)` only becomes a
        // pending enable in the gate and is committed by this same platform-output pass if it
        // carries a real descriptor.
        let ime_commands = take_ime_allowed_commands(&mut viewport_output, viewport_id);
        if !ime_commands.is_empty() {
            egui_winit::process_viewport_commands(
                &integration.egui_ctx,
                &mut viewport.info,
                ime_commands,
                &window,
                egui_winit,
                &mut viewport.actions_requested,
            );
        }

        egui_winit.handle_platform_output_with_event_loop(&window, event_loop, platform_output);

        if is_visible {
            let clipped_primitives = integration.egui_ctx.tessellate(shapes, pixels_per_point);

            {
                // We may need to switch contexts again, because of immediate viewports:
                frame_timer.pause();
                change_gl_context(
                    current_gl_context,
                    not_current_gl_context,
                    current_viewport,
                    viewport_id,
                    gl_surface,
                );
                frame_timer.resume();
            }

            let screen_size_in_pixels: [u32; 2] = window.inner_size().into();

            if !clear_before_update {
                painter.clear(screen_size_in_pixels, clear_color);
            }

            painter.paint_and_update_textures(
                screen_size_in_pixels,
                pixels_per_point,
                &clipped_primitives,
                pending_delta,
            );
            apply_window_frame_of_pass(&viewport_output, viewport_id, &mut viewport.frame);
            if let Some(frame) = &viewport.frame {
                painter.paint_window_frame(screen_size_in_pixels, pixels_per_point, frame);
            }

            {
                let mut screenshot_callbacks = Vec::new();
                for action in viewport.actions_requested.drain(..) {
                    match action {
                        ActionRequested::Screenshot(callback) => {
                            screenshot_callbacks.push(callback);
                        }
                        ActionRequested::PaintWhileHidden => {
                            // Painting this frame is all it asked for.
                        }
                        ActionRequested::Cut => {
                            egui_winit.request_cut(&window);
                        }
                        ActionRequested::Copy => {
                            egui_winit.request_copy(&window);
                        }
                        ActionRequested::Paste => {
                            // On Wayland this starts the bounded asynchronous paste bridge
                            // instead of a blocking `clipboard_text()`/image read.
                            egui_winit.request_paste(&window);
                        }
                    }
                }

                if !screenshot_callbacks.is_empty() {
                    let screenshot = Arc::new(painter.read_screen_rgba(screen_size_in_pixels));
                    for callback in screenshot_callbacks {
                        callback.complete(Arc::clone(&screenshot));
                    }
                }

                if prune {
                    integration.post_rendering(&window);
                }
                if core::mem::take(&mut viewport.show_after_first_paint) {
                    let mut positioning = egui_winit::take_window_positioning_commands(
                        &mut viewport.deferred_commands,
                    );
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
                        &window,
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
            }

            {
                // vsync - don't count as frame-time:
                frame_timer.pause();
                profiling::scope!("swap_buffers");
                let context = current_gl_context.as_ref().ok_or_else(|| {
                    egui_glow::PainterError::from(
                        "failed to get current context to swap buffers".to_owned(),
                    )
                })?;

                // On Wayland this makes winit hold back the next `RedrawRequested` until the
                // compositor sends a frame callback. That is our frame pacing there, since we
                // swap with interval 0 on Wayland (see `GlutinWindowContext::new`).
                // egui-wgpu does the same. A no-op on other platforms.
                window.pre_present_notify();
                gl_surface.swap_buffers(context)?;
                frame_timer.resume();
            }

            // give it time to settle:
            #[cfg(feature = "__screenshot")]
            if integration.egui_ctx.cumulative_pass_nr() == 2
                && let Ok(path) = std::env::var("EFRAME_SCREENSHOT_TO")
            {
                save_screenshot_and_exit(&path, &painter, screen_size_in_pixels);
            }
        }

        glutin.handle_viewport_output(event_loop, &integration.egui_ctx, &viewport_output, prune);

        integration.report_frame_time(frame_timer.total_time_sec()); // don't count auto-save time as part of regular frame time

        integration.maybe_autosave(
            app.as_mut(),
            (viewport_id == ViewportId::ROOT).then_some(&window),
        );

        sleep_if_invisible_or_minimized(Some(&window));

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
        let mut glutin = self.glutin.borrow_mut();
        let route = super::run::window_route(&glutin.viewport_from_window, window_id, |id| {
            let viewport = glutin.viewports.get(&id)?;
            Some(viewport.window.as_ref().map(|window| window.id()))
        });
        let viewport_id = match route {
            super::run::WindowRoute::Viewport(id) => Some(id),
            super::run::WindowRoute::Unknown => None,
            super::run::WindowRoute::Retired => return EventResult::Wait,
        };

        // On Windows, if a window is resized by the user, it should repaint synchronously, inside the
        // event handler.
        //
        // If this is not done, the compositor will assume that the window does not want to redraw,
        // and continue ahead.
        //
        // In eframe's case, that causes the window to rapidly flicker, as it struggles to deliver
        // new frames to the compositor in time.
        //
        // The flickering is technically glutin or glow's fault, but we should be responding properly
        // to resizes anyway, as doing so avoids dropping frames.
        //
        // See: https://github.com/emilk/egui/issues/903
        let mut repaint_asap = false;

        match event {
            winit::event::WindowEvent::Focused(focused) => {
                let focused = if cfg!(target_os = "macos")
                    && let Some(viewport_id) = viewport_id
                    && let Some(viewport) = glutin.viewports.get(&viewport_id)
                    && let Some(window) = &viewport.window
                {
                    // TODO(emilk): remove this work-around once we update winit
                    // https://github.com/rust-windowing/winit/issues/4371
                    // https://github.com/emilk/egui/issues/7588
                    window.has_focus()
                } else {
                    *focused
                };

                glutin.focused_viewport = focused.then_some(viewport_id).flatten();
            }

            // The reply to `Frame::request_activation_token`. Hold it for the app
            // to take, and repaint: a token is short-lived and single-use, so an
            // idle app must not have to wait for an unrelated event to notice it.
            winit::event::WindowEvent::ActivationTokenDone { token, .. } => {
                self.integration.frame.activation_token = Some(token.clone().into_raw());
                if let Some(viewport_id) = viewport_id {
                    self.integration.egui_ctx.request_repaint_of(viewport_id);
                } else {
                    self.integration.egui_ctx.request_repaint();
                }
            }

            winit::event::WindowEvent::Resized(physical_size) => {
                // The event can be stale: winit buffers events emitted while we create and set up
                // the window (e.g. maximize it), so it can arrive after the window has changed size again.
                let physical_size = &viewport_id
                    .and_then(|id| glutin.viewports.get(&id))
                    .and_then(|viewport| viewport.window.as_ref())
                    .map_or(*physical_size, |window| window.inner_size());

                // Resize with 0 width and height is used by winit to signal a minimize event on Windows.
                // See: https://github.com/rust-windowing/winit/issues/208
                // This solves an issue where the app would panic when minimizing on Windows.
                if 0 < physical_size.width
                    && 0 < physical_size.height
                    && let Some(viewport_id) = viewport_id
                {
                    repaint_asap = true;
                    glutin.resize(viewport_id, *physical_size);
                }
            }

            winit::event::WindowEvent::Occluded(is_occluded) => {
                if let Some(viewport_id) = viewport_id
                    && let Some(viewport) = glutin.viewports.get_mut(&viewport_id)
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
                if viewport_id == Some(ViewportId::ROOT) && self.integration.should_close() {
                    log::debug!(
                        "Received WindowEvent::CloseRequested for main viewport - shutting down."
                    );
                    return EventResult::CloseRequested;
                }

                log::debug!("Received WindowEvent::CloseRequested for viewport {viewport_id:?}");

                if let Some(viewport_id) = viewport_id
                    && let Some(viewport) = glutin.viewports.get_mut(&viewport_id)
                {
                    // Tell viewport it should close:
                    viewport.info.events.push(egui::ViewportEvent::Close);

                    // We may need to repaint both us and our parent to close the window,
                    // and perhaps twice (once to notice the close-event, once again to enforce it).
                    // `request_repaint_of` does a double-repaint though:
                    self.integration.egui_ctx.request_repaint_of(viewport_id);
                    self.integration
                        .egui_ctx
                        .request_repaint_of(viewport.ids.parent);
                }
            }
            _ => {}
        }

        if self.integration.should_close() {
            return EventResult::CloseRequested;
        }

        let mut event_response = egui_winit::EventResponse {
            consumed: false,
            repaint: false,
        };
        if let Some(viewport_id) = viewport_id {
            if let Some(viewport) = glutin.viewports.get_mut(&viewport_id) {
                if let (Some(window), Some(egui_winit)) =
                    (&viewport.window, &mut viewport.egui_winit)
                {
                    egui_winit::RecreatedWindowBounds::apply_pending(
                        &mut viewport.restore_geometry,
                        &self.integration.egui_ctx,
                        &viewport.builder,
                        window,
                        event,
                    );
                    event_response = self.integration.on_window_event(window, egui_winit, event);
                }
            } else {
                log::trace!("Ignoring event: no viewport for {viewport_id:?}");
            }
        } else {
            log::trace!("Ignoring event: no viewport_id");
        }

        if event_response.repaint {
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

fn change_gl_context(
    current_gl_context: &mut Option<glutin::context::PossiblyCurrentContext>,
    not_current_gl_context: &mut Option<glutin::context::NotCurrentContext>,
    current_viewport: &mut Option<ViewportId>,
    viewport_id: ViewportId,
    gl_surface: &glutin::surface::Surface<glutin::surface::WindowSurface>,
) {
    profiling::function_scope!();

    // Early-out to save a lot of time: switching context is expensive,
    // especially on Windows (https://github.com/emilk/egui/issues/4173).
    //
    // We cannot rely only on `gl_surface.is_current`, because on Windows it ignores the surface
    // and only checks if the context is current. With several viewports sharing one context
    // (or after the surface the context was current on has been dropped), it gives the wrong
    // answer: https://github.com/emilk/egui/issues/4289
    // So we keep track of which viewport the context is current on ourselves.
    if *current_viewport == Some(viewport_id)
        && let Some(current_gl_context) = current_gl_context
    {
        profiling::scope!("is_current");
        if gl_surface.is_current(current_gl_context) {
            return;
        }
    }

    let not_current = if let Some(not_current_context) = not_current_gl_context.take() {
        not_current_context
    } else {
        profiling::scope!("make_not_current");
        *current_viewport = None;
        current_gl_context
            .take()
            .unwrap()
            .make_not_current()
            .unwrap()
    };

    profiling::scope!("make_current");
    *current_gl_context = Some(not_current.make_current(gl_surface).unwrap());
    *current_viewport = Some(viewport_id);
}

impl GlutinWindowContext {
    #[expect(unsafe_code)]
    unsafe fn new(
        egui_ctx: &egui::Context,
        viewport_builder: ViewportBuilder,
        native_options: &NativeOptions,
        event_loop: &ActiveEventLoop,
        event_loop_proxy: EventLoopProxy<UserEvent>,
    ) -> Result<Self> {
        profiling::function_scope!();

        // There is a lot of complexity with opengl creation,
        // so prefer extensive logging to get all the help we can to debug issues.

        use glutin::prelude::*;
        // convert native options to glutin options
        let hardware_acceleration = match native_options.glow_options.hardware_acceleration {
            egui_glow::HardwareAcceleration::Required => Some(true),
            egui_glow::HardwareAcceleration::Preferred => None,
            egui_glow::HardwareAcceleration::Off => Some(false),
        };
        // On Wayland, winit paces `RedrawRequested` by the compositor's frame callbacks
        // (see `pre_present_notify`), which is what vsync means there. A blocking swap would add
        // nothing but a way to hang: a compositor may never present a hidden window's buffer.
        // See <https://github.com/emilk/egui/issues/5136>.
        let is_wayland = {
            use raw_window_handle::{HasDisplayHandle as _, RawDisplayHandle};
            event_loop
                .display_handle()
                .is_ok_and(|handle| matches!(handle.as_raw(), RawDisplayHandle::Wayland(_)))
        };
        let swap_interval = if native_options.glow_options.vsync && !is_wayland {
            glutin::surface::SwapInterval::Wait(NonZeroU32::MIN)
        } else {
            glutin::surface::SwapInterval::DontWait
        };
        /*  opengl setup flow goes like this:
            1. we create a configuration for opengl "Display" / "Config" creation
            2. choose between special extensions like glx or egl or wgl and use them to create config/display
            3. opengl context configuration
            4. opengl context creation
        */
        // start building config for gl display
        let config_template_builder = glutin::config::ConfigTemplateBuilder::new()
            .prefer_hardware_accelerated(hardware_acceleration)
            .with_depth_size(native_options.depth_buffer)
            .with_stencil_size(native_options.stencil_buffer)
            .with_transparency(native_options.viewport.transparent.unwrap_or(false));
        // we don't know if multi sampling option is set. so, check if its more than 0.
        let config_template_builder = if native_options.multisampling > 0 {
            config_template_builder.with_multisampling(
                native_options
                    .multisampling
                    .try_into()
                    .expect("failed to fit multisamples option of native_options into u8"),
            )
        } else {
            config_template_builder
        };

        log::debug!("trying to create glutin Display with config: {config_template_builder:?}");

        let logical_root = native_options.root_viewport_mode == RootViewportMode::Windowless;
        let failed_opens =
            logical_root.then(|| super::windowless_root::FailedOpens::for_logical_root(event_loop));
        let (window, bootstrap_window, gl_config) = if logical_root {
            let (bootstrap, config) =
                super::windowless_root::glow_config(event_loop, config_template_builder)?;
            (None, bootstrap, config)
        } else {
            // Create GL display. This may probably create a window too on most platforms. Definitely on `MS windows`. Never on Android.
            let display_builder = glutin_winit::DisplayBuilder::new()
                // we might want to expose this option to users in the future. maybe using an env var or using native_options.
                //
                // The justification for FallbackEgl over PreferEgl is at https://github.com/emilk/egui/pull/2526#issuecomment-1400229576 .
                .with_preference(glutin_winit::ApiPreference::FallbackEgl)
                .with_window_attributes(Some(egui_winit::apply_monitor_to_window_attributes(
                    egui_winit::create_winit_window_attributes(egui_ctx, viewport_builder.clone()),
                    &viewport_builder,
                    event_loop,
                )));

            let (window, gl_config) = {
                profiling::scope!("DisplayBuilder::build");

                display_builder
                    .build(
                        event_loop,
                        config_template_builder.clone(),
                        |mut config_iterator| {
                            let config = config_iterator.next().expect(
                                "failed to find a matching configuration for creating glutin config",
                            );
                            log::debug!(
                                "using the first config from config picker closure. config: {config:?}"
                            );
                            config
                        },
                    )
                    .map_err(|e| crate::Error::NoGlutinConfigs(config_template_builder.build(), e))?
            };
            (window, None, gl_config)
        };
        if let Some(window) = &window {
            egui_winit::apply_viewport_builder_to_window(egui_ctx, window, &viewport_builder);
        }

        let gl_display = gl_config.display();
        log::debug!(
            "successfully created GL Display with version: {} and supported features: {:?}",
            gl_display.version_string(),
            gl_display.supported_features()
        );
        let glutin_raw_window_handle = window.as_ref().or(bootstrap_window.as_ref()).map(|w| {
            w.window_handle()
                .expect("Failed to get window handle")
                .as_raw()
        });
        log::debug!("creating gl context using raw window handle: {glutin_raw_window_handle:?}");

        let [default_attributes, fallback_attributes @ ..] =
            context_attributes_to_try(glutin_raw_window_handle);
        let gl_context = create_first_context(
            default_attributes,
            fallback_attributes,
            |context_attributes| unsafe {
                profiling::scope!("create_context");
                gl_config
                    .display()
                    .create_context(&gl_config, context_attributes)
            },
        )?;
        let not_current_gl_context = Some(gl_context);
        #[cfg(target_os = "windows")]
        let controller_surface = if logical_root {
            let attributes =
                glutin::surface::SurfaceAttributesBuilder::<glutin::surface::PbufferSurface>::new()
                    .build(NonZeroU32::MIN, NonZeroU32::MIN);
            // SAFETY: this display owns this config, which supports both window surfaces and pbuffers.
            Some(unsafe { gl_display.create_pbuffer_surface(&gl_config, &attributes)? })
        } else {
            None
        };

        let mut viewport_from_window = HashMap::default();
        let mut window_from_viewport = OrderedViewportIdMap::default();
        let mut viewport_info = ViewportInfo::default();
        if logical_root {
            viewport_info.title = viewport_builder.title.clone();
            viewport_info.focused = Some(false);
            egui_ctx.input_mut(|input| {
                input.raw.focused = false;
                input
                    .raw
                    .viewports
                    .insert(ViewportId::ROOT, viewport_info.clone());
            });
        }
        if let Some(window) = &window {
            viewport_from_window.insert(window.id(), ViewportId::ROOT);
            super::viewport_hooks::with(|hooks| hooks.window_created(ViewportId::ROOT, window));
            window_from_viewport.insert(ViewportId::ROOT, window.id());
            egui_winit::update_viewport_info(&mut viewport_info, egui_ctx, window, true);

            // Tell egui right away about native_pixels_per_point etc,
            // so that the app knows about it during app creation:
            let pixels_per_point = egui_winit::pixels_per_point(egui_ctx, window);

            egui_ctx.input_mut(|i| {
                i.raw
                    .viewports
                    .insert(ViewportId::ROOT, viewport_info.clone());

                i.pixels_per_point = pixels_per_point;
            });
        }

        let mut viewports = OrderedViewportIdMap::default();
        let transparent_hint = viewport_builder.transparent.unwrap_or(false);
        viewports.insert(
            ViewportId::ROOT,
            Viewport {
                ids: ViewportIdPair::ROOT,
                class: ViewportClass::Root,
                builder: viewport_builder,
                deferred_commands: vec![],
                info: viewport_info,
                actions_requested: Default::default(),
                viewport_ui_cb: None,
                window_attachment: None,
                ownership: Default::default(),
                gl_surface: None,
                window: window.map(Arc::new),
                egui_winit: None,
                show_after_first_paint: false,
                first_show_inner_size: None,
                requested_visible: Some(true),
                recreated_visible: None,
                restore_geometry: None,
                transparent_hint,
                frame: None,
            },
        );

        // the fun part with opengl gl is that we never know whether there is an error. the context creation might have failed, but
        // it could keep working until we try to make surface current or swap buffers or something else. future glutin improvements might
        // help us start from scratch again if we fail context creation and go back to preferEgl or try with different config etc..
        // https://github.com/emilk/egui/pull/2541#issuecomment-1370767582

        let mut slf = Self {
            egui_ctx: egui_ctx.clone(),
            swap_interval,
            gl_config,
            current_gl_context: None,
            not_current_gl_context,
            current_viewport: None,
            viewports,
            viewport_from_window,
            max_texture_side: None,
            clipboard_shortcuts: native_options.clipboard_shortcuts,
            window_from_viewport,
            replaced_windows: Vec::new(),
            focused_viewport: (!logical_root).then_some(ViewportId::ROOT),
            event_loop_proxy,
            accesskit_activation: AccessKitActivation::default(),
            pending_delta: Default::default(),
            failed_opens,
            #[cfg(target_os = "windows")]
            controller_surface,
            _bootstrap_window: bootstrap_window,
        };

        if logical_root {
            slf.make_controller_current()?;
        } else {
            slf.initialize_window(ViewportId::ROOT, event_loop, &[])?;
        }

        Ok(slf)
    }

    /// Binds the resource context to a non-presenting target. Called only in opt-in mode.
    fn make_controller_current(&mut self) -> Result {
        #[cfg(target_os = "macos")]
        use glutin::context::{NotCurrentContext, PossiblyCurrentContext};

        #[cfg(target_os = "windows")]
        {
            let surface = self.controller_surface.as_ref().ok_or_else(|| {
                crate::Error::UnsupportedConfiguration("windowless WGL pbuffer missing".into())
            })?;
            if let Some(context) = self.current_gl_context.as_ref() {
                context.make_current(surface)?;
            } else if let Some(context) = self.not_current_gl_context.take() {
                self.current_gl_context = Some(context.make_current(surface)?);
            }
        }
        #[cfg(target_os = "macos")]
        {
            let unsupported = || {
                crate::Error::UnsupportedConfiguration(
                    "windowless Glow on macOS requires CGL".into(),
                )
            };
            if let Some(context) = self.current_gl_context.as_ref() {
                #[expect(unreachable_patterns)]
                match context {
                    PossiblyCurrentContext::Cgl(context) => context.make_current_surfaceless()?,
                    _ => return Err(unsupported()),
                }
            } else if let Some(context) = self.not_current_gl_context.take() {
                #[expect(unreachable_patterns)]
                match context {
                    NotCurrentContext::Cgl(context) => {
                        self.current_gl_context = Some(PossiblyCurrentContext::Cgl(
                            context.make_current_surfaceless()?,
                        ));
                    }
                    _ => return Err(unsupported()),
                }
            }
        }
        #[cfg(any(
            target_os = "linux",
            target_os = "dragonfly",
            target_os = "freebsd",
            target_os = "netbsd",
            target_os = "openbsd"
        ))]
        super::windowless_root::make_current_surfaceless(
            &mut self.current_gl_context,
            &mut self.not_current_gl_context,
        )?;

        if self.current_gl_context.is_none() {
            return Err(crate::Error::UnsupportedConfiguration(
                "windowless Glow controller has no resource context".into(),
            ));
        }
        self.current_viewport = None;
        Ok(())
    }

    /// Create a surface, window, and winit integration for all viewports lacking any of that.
    ///
    /// Errors will be logged.
    fn initialize_all_windows(&mut self, event_loop: &ActiveEventLoop) {
        profiling::function_scope!();

        // The orphans are dropped, and their owners come first.
        let mut viewports: Vec<ViewportId> = self.viewports.keys().copied().collect();
        if super::winit_integration::has_owned_windows(
            self.viewports
                .values()
                .map(|viewport| viewport.builder.owner),
        ) {
            self.drop_orphaned_windows(None);
            super::winit_integration::sort_owners_first(&mut viewports, |id| {
                self.viewports.get(&id)?.builder.owner
            });
        }

        for viewport_id in viewports {
            if self.failed_opens.is_some() {
                if self.viewports[&viewport_id].class == ViewportClass::Deferred {
                    self.initialize_document(viewport_id, event_loop, &[]);
                    if let Some(window) = self.window_opt(viewport_id)
                        && self.viewports[&viewport_id].show_after_first_paint
                    {
                        window.request_redraw();
                    }
                }
                continue;
            }
            if let Err(err) = self.initialize_window(viewport_id, event_loop, &[]) {
                log::error!("Failed to initialize a window for viewport {viewport_id:?}: {err}");
            }
        }
    }

    /// Attach a document without publishing a partial window or dropping the live GL context.
    ///
    /// An owner in `orphans` counts as windowless (see [`Self::drop_orphaned_windows`]).
    #[expect(unsafe_code)]
    fn initialize_document(
        &mut self,
        id: ViewportId,
        event_loop: &ActiveEventLoop,
        orphans: &[ViewportId],
    ) {
        let owner = self.resolve_owner(id, orphans);
        let Some(viewport) = self.viewports.get_mut(&id) else {
            return;
        };
        if viewport.window.is_some() {
            return;
        }
        let Some(failed) = self.failed_opens.as_mut() else {
            return;
        };
        let builder = viewport.builder.clone().with_visible(false);
        let visible = viewport.builder.visible != Some(false);
        let restore_geometry = viewport.restore_geometry;
        let Some(((window, mut info), surface, pending_geometry)) = failed.prepare(id, || {
            super::windowless_root::open_document_window(
                || {
                    create_window_for_viewport(
                        &self.egui_ctx,
                        &self.gl_config,
                        &builder,
                        event_loop,
                        false,
                        restore_geometry,
                        owner.window(),
                    )
                    .map_err(|error| (ViewportOpenStage::Window, error))
                },
                |(window, _)| restore_geometry?.apply(&self.egui_ctx, &builder, window),
                |(window, _)| {
                    #[cfg(test)]
                    if let Some(error) = super::windowless_root::failed_surface_for_fixture(id) {
                        return Err((ViewportOpenStage::Surface, error));
                    }
                    let surface_error = |error| (ViewportOpenStage::Surface, error);
                    let handle = window.window_handle().map_err(|error| {
                        surface_error(crate::Error::UnsupportedConfiguration(error.to_string()))
                    })?;
                    let size = window.inner_size();
                    let attributes = glutin::surface::SurfaceAttributesBuilder::<
                        glutin::surface::WindowSurface,
                    >::new()
                    .build(
                        handle.as_raw(),
                        NonZeroU32::new(size.width).unwrap_or(NonZeroU32::MIN),
                        NonZeroU32::new(size.height).unwrap_or(NonZeroU32::MIN),
                    );
                    // SAFETY: this window stays owned alongside the surface, and outlives it.
                    let surface = unsafe {
                        self.gl_config
                            .display()
                            .create_window_surface(&self.gl_config, &attributes)
                    }
                    .map_err(|error| surface_error(error.into()))?;
                    let context = self.current_gl_context.as_ref().ok_or_else(|| {
                        surface_error(crate::Error::UnsupportedConfiguration(
                            "missing Glow resource context".into(),
                        ))
                    })?;
                    // Binding by reference does not consume our shared context if the new surface
                    // fails.
                    context
                        .make_current(&surface)
                        .map_err(|error| surface_error(error.into()))?;
                    if let Err(error) = surface.set_swap_interval(context, self.swap_interval) {
                        log::warn!("could not set swap interval for document {id:?}: {error}");
                    }
                    Ok(surface)
                },
            )
        }) else {
            if failed.has_pending() {
                self.egui_ctx.request_repaint_of(ViewportId::ROOT);
            }
            return;
        };
        if restore_geometry.is_some() {
            viewport.restore_geometry = pending_geometry;
            egui_winit::update_viewport_info(&mut info, &self.egui_ctx, &window, true);
        }
        viewport.ownership = super::winit_integration::WindowOwnership::new(owner);
        let mut state = egui_winit::State::new(
            self.egui_ctx.clone(),
            id,
            event_loop,
            Some(window.scale_factor() as f32),
            event_loop.system_theme(),
            self.max_texture_side,
        );
        state.set_clipboard_shortcuts(self.clipboard_shortcuts);
        #[cfg(target_os = "windows")]
        super::viewport_hooks::install_windows_clipboard_publisher(&mut state);
        #[cfg(feature = "accesskit")]
        state.init_accesskit(event_loop, &window, self.event_loop_proxy.clone());
        #[cfg(all(target_os = "linux", feature = "wayland"))]
        failed.on_document_attached(&window, visible);
        self.current_viewport = Some(id);
        super::run::route_window(
            &mut self.viewport_from_window,
            window.id(),
            id,
            &mut self.replaced_windows,
        );
        self.window_from_viewport.insert(id, window.id());
        super::viewport_hooks::with(|hooks| hooks.window_created(id, &window));
        viewport.info = info;
        viewport.egui_winit = Some(state);
        viewport.gl_surface = Some(surface);
        viewport.window = Some(window);
        viewport.show_after_first_paint = visible;
        viewport.transparent_hint = builder.transparent.unwrap_or(false);
        super::viewport_hooks::sync_window(
            &mut viewport.window_attachment,
            id,
            viewport.window.as_ref(),
        );
    }

    /// The owner to create the window of viewport `id` with
    /// ([`egui::ViewportBuilder::with_owner`]).
    /// Counts the owners in `orphans` as windowless.
    fn resolve_owner(
        &self,
        id: ViewportId,
        orphans: &[ViewportId],
    ) -> super::winit_integration::CreatedOwner<egui_winit::OwnerHandle> {
        super::winit_integration::resolve_owner(
            id,
            orphans,
            |id| self.viewports.get(&id)?.builder.owner,
            |id| self.viewports.get(&id)?.window.clone(),
        )
    }

    /// Drops the windows of the viewports [`super::winit_integration::orphaned_windows`] finds,
    /// of viewport `only` if given, so they are created again, owned by their owner's current
    /// window. Returns every orphan found, also those not dropped.
    fn drop_orphaned_windows(&mut self, only: Option<ViewportId>) -> Vec<ViewportId> {
        // Most windows have no owner.
        if only.is_some_and(|id| {
            self.viewports
                .get(&id)
                .is_none_or(|viewport| viewport.builder.owner.is_none())
        }) {
            return Vec::new();
        }
        let links = self
            .viewports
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
            let Some(viewport) = self.viewports.get_mut(&id) else {
                continue;
            };
            log::debug!("Viewport {id:?} lost its window with its owner's; creating it again");
            // The window is already destroyed: its last recorded geometry is all that is left.
            viewport.restore_geometry = egui_winit::RecreatedWindowBounds::from_info(
                &viewport.info,
                self.egui_ctx.zoom_factor(),
            );
            super::viewport_hooks::sync_window(&mut viewport.window_attachment, id, None);
            viewport.ownership = Default::default();
            viewport.window = None;
            viewport.egui_winit = None;
            viewport.gl_surface = None;
            if self.current_viewport == Some(id) {
                self.current_viewport = None;
            }
        }
        orphans
    }

    /// Create a surface, window, and winit integration for the viewport, if missing.
    ///
    /// An owner in `orphans` counts as windowless (see [`Self::drop_orphaned_windows`]).
    #[expect(unsafe_code)]
    pub(crate) fn initialize_window(
        &mut self,
        viewport_id: ViewportId,
        event_loop: &ActiveEventLoop,
        orphans: &[ViewportId],
    ) -> Result {
        profiling::function_scope!();

        let owner = self.resolve_owner(viewport_id, orphans);
        let viewport = self
            .viewports
            .get_mut(&viewport_id)
            .expect("viewport doesn't exist");

        let creates_window = viewport.window.is_none();
        let creates_state = viewport.egui_winit.is_none();

        let window = if let Some(window) = &mut viewport.window {
            window
        } else {
            log::debug!("Creating a window for viewport {viewport_id:?}");
            // Hidden until the first paint, so no unpainted window shows; an AccessKit adapter
            // must also be attached before the window is first shown.
            let (window, mut viewport_info) = create_window_for_viewport(
                &self.egui_ctx,
                &self.gl_config,
                &viewport.builder.clone().with_visible(false),
                event_loop,
                true,
                viewport.restore_geometry,
                owner.window(),
            )?;
            if let Some(geometry) = viewport.restore_geometry.take() {
                viewport.restore_geometry =
                    geometry.apply(&self.egui_ctx, &viewport.builder, &window);
                egui_winit::update_viewport_info(&mut viewport_info, &self.egui_ctx, &window, true);
            }
            viewport.info = viewport_info;
            viewport.requested_visible = viewport
                .recreated_visible
                .take()
                .or(viewport.requested_visible);
            viewport.show_after_first_paint =
                viewport.requested_visible.or(viewport.builder.visible) != Some(false);
            viewport.transparent_hint = viewport.builder.transparent.unwrap_or(false);
            viewport.ownership = super::winit_integration::WindowOwnership::new(owner);
            viewport.window.insert(window)
        };

        let egui_winit = viewport.egui_winit.get_or_insert_with(|| {
            log::debug!("Initializing egui_winit for viewport {viewport_id:?}");
            let mut egui_winit = egui_winit::State::new(
                self.egui_ctx.clone(),
                viewport_id,
                event_loop,
                Some(window.scale_factor() as f32),
                event_loop.system_theme(),
                self.max_texture_side,
            );
            egui_winit.set_clipboard_shortcuts(self.clipboard_shortcuts);
            #[cfg(target_os = "windows")]
            super::viewport_hooks::install_windows_clipboard_publisher(&mut egui_winit);
            egui_winit
        });

        // A new window needs its own adapter, also when its `State` outlived the old window
        // (Android suspend drops only the window).
        #[cfg(feature = "accesskit")]
        if creates_window || creates_state {
            egui_winit.init_accesskit(event_loop, window, self.event_loop_proxy.clone());
        }
        #[cfg(not(feature = "accesskit"))]
        let _ = (
            creates_window,
            creates_state,
            egui_winit,
            &self.event_loop_proxy,
        );

        if viewport.gl_surface.is_none() {
            log::debug!("Creating a gl_surface for viewport {viewport_id:?}");

            // surface attributes
            let (width_px, height_px): (u32, u32) = window.inner_size().into();
            let width_px = NonZeroU32::new(width_px).unwrap_or(NonZeroU32::MIN);
            let height_px = NonZeroU32::new(height_px).unwrap_or(NonZeroU32::MIN);
            let surface_attributes = {
                glutin::surface::SurfaceAttributesBuilder::<glutin::surface::WindowSurface>::new()
                    .build(
                        window
                            .window_handle()
                            .expect("Failed to get display handle")
                            .as_raw(),
                        width_px,
                        height_px,
                    )
            };

            log::trace!("creating surface with attributes: {surface_attributes:?}");
            let gl_surface = unsafe {
                self.gl_config
                    .display()
                    .create_window_surface(&self.gl_config, &surface_attributes)?
            };

            log::trace!("surface created successfully: {gl_surface:?}. making context current");

            let not_current_gl_context =
                if let Some(not_current_context) = self.not_current_gl_context.take() {
                    not_current_context
                } else {
                    self.current_viewport = None;
                    self.current_gl_context
                        .take()
                        .unwrap()
                        .make_not_current()
                        .unwrap()
                };
            let current_gl_context = not_current_gl_context.make_current(&gl_surface)?;
            self.current_viewport = Some(viewport_id);

            // try setting swap interval. but its not absolutely necessary, so don't panic on failure.
            log::trace!("made context current. setting swap interval for surface");
            if let Err(err) = gl_surface.set_swap_interval(&current_gl_context, self.swap_interval)
            {
                log::warn!("Failed to set swap interval due to error: {err}");
            }

            // we will reach this point only once in most platforms except android.
            // create window/surface/make context current once and just use them forever.

            viewport.gl_surface = Some(gl_surface);

            self.current_gl_context = Some(current_gl_context);
        }

        // This runs on every frame; report a window only when it is new for this viewport.
        if super::run::route_window(
            &mut self.viewport_from_window,
            window.id(),
            viewport_id,
            &mut self.replaced_windows,
        ) != Some(viewport_id)
        {
            super::viewport_hooks::with(|hooks| hooks.window_created(viewport_id, window));
        }
        self.window_from_viewport.insert(viewport_id, window.id());

        // The window now has its surface and routing; this is a no-op unless the window is new.
        super::viewport_hooks::sync_window(
            &mut viewport.window_attachment,
            viewport_id,
            viewport.window.as_ref(),
        );

        Ok(())
    }

    /// only applies for android. but we basically drop surface + window and make context not current
    fn on_suspend(&mut self) -> Result {
        log::debug!("received suspend event. dropping window and surface");
        for (id, viewport) in &mut self.viewports {
            super::viewport_hooks::sync_window(&mut viewport.window_attachment, *id, None);
            viewport.gl_surface = None;
            viewport.ownership = Default::default();
            viewport.window = None;
        }
        self.current_viewport = None;
        if let Some(current) = self.current_gl_context.take() {
            log::debug!("context is current, so making it non-current");
            self.not_current_gl_context = Some(current.make_not_current()?);
        } else {
            log::debug!("context is already not current??? could be duplicate suspend event");
        }
        Ok(())
    }

    fn viewport(&self, viewport_id: ViewportId) -> &Viewport {
        self.viewports
            .get(&viewport_id)
            .expect("viewport doesn't exist")
    }

    fn window_opt(&self, viewport_id: ViewportId) -> Option<Arc<Window>> {
        self.viewport(viewport_id).window.clone()
    }

    fn resize(&mut self, viewport_id: ViewportId, physical_size: winit::dpi::PhysicalSize<u32>) {
        let width_px = NonZeroU32::new(physical_size.width).unwrap_or(NonZeroU32::MIN);
        let height_px = NonZeroU32::new(physical_size.height).unwrap_or(NonZeroU32::MIN);

        if let Some(viewport) = self.viewports.get(&viewport_id)
            && let Some(gl_surface) = &viewport.gl_surface
        {
            change_gl_context(
                &mut self.current_gl_context,
                &mut self.not_current_gl_context,
                &mut self.current_viewport,
                viewport_id,
                gl_surface,
            );
            gl_surface.resize(
                self.current_gl_context
                    .as_ref()
                    .expect("failed to get current context to resize surface"),
                width_px,
                height_px,
            );
        }
    }

    fn get_proc_address(&self, addr: &core::ffi::CStr) -> *const core::ffi::c_void {
        self.gl_config.display().get_proc_address(addr)
    }

    pub(crate) fn remove_viewports_not_in(
        &mut self,
        viewport_output: &OrderedViewportIdMap<ViewportOutput>,
    ) {
        if let Some(current_viewport) = self.current_viewport
            && !viewport_output.contains_key(&current_viewport)
        {
            // The context is still current, but on a surface we are about to drop.
            self.current_viewport = None;
        }

        // A windowless declaration may have been rejected before window_created. The
        // routing map records publication, even while a published window is being recreated.
        let published_only = self.failed_opens.is_some();
        let mut published = None::<egui::ViewportIdSet>;
        self.viewports.retain(|id, _| {
            let keep = viewport_output.contains_key(id);
            if !keep
                && (!published_only
                    || published
                        .get_or_insert_with(|| {
                            self.viewport_from_window.values().copied().collect()
                        })
                        .contains(id))
            {
                super::viewport_hooks::with(|hooks| hooks.window_destroyed(*id));
            }
            keep
        });
        self.viewport_from_window
            .retain(|_, id| viewport_output.contains_key(id));
        self.window_from_viewport
            .retain(|id, _| viewport_output.contains_key(id));
        self.accesskit_activation
            .retain(&self.egui_ctx, &viewport_output.keys().copied().collect());
    }

    fn handle_viewport_output(
        &mut self,
        event_loop: &ActiveEventLoop,
        egui_ctx: &egui::Context,
        viewport_output: &OrderedViewportIdMap<ViewportOutput>,
        prune: bool,
    ) {
        profiling::function_scope!();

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

            let viewport = initialize_or_update_viewport(
                &mut self.viewports,
                &mut self.current_viewport,
                ids,
                class,
                builder,
                viewport_ui_cb,
            );

            let old_inner_size = viewport
                .first_show_inner_size
                .take()
                .or_else(|| viewport.window.as_ref().map(|window| window.inner_size()));

            viewport.process_commands(egui_ctx, commands);

            // For Wayland : https://github.com/emilk/egui/issues/4196
            if cfg!(target_os = "linux")
                && let Some(window) = &viewport.window
                && let Some(old_inner_size) = old_inner_size
            {
                let new_inner_size = window.inner_size();
                if new_inner_size != old_inner_size {
                    self.resize(viewport_id, new_inner_size);
                }
            }
        }

        // Pruned first: Windows destroys the windows a removed viewport's window owns, and they
        // are created again here.
        if prune {
            self.remove_viewports_not_in(viewport_output);
        }

        // Create windows for any new viewports:
        self.initialize_all_windows(event_loop);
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
    viewports: &'a mut OrderedViewportIdMap<Viewport>,
    current_viewport: &mut Option<ViewportId>,
    ids: ViewportIdPair,
    class: ViewportClass,
    mut builder: ViewportBuilder,
    viewport_ui_cb: Option<Arc<dyn Fn(&mut egui::Ui) + Send + Sync>>,
) -> &'a mut Viewport {
    profiling::function_scope!();

    use std::collections::btree_map::Entry;

    if builder.icon.is_none() {
        // Inherit icon from parent
        builder.icon = viewports
            .get_mut(&ids.parent)
            .and_then(|vp| vp.builder.icon.clone());
    }

    let root_transparent = viewports
        .get(&ViewportId::ROOT)
        .and_then(|viewport| viewport.builder.transparent);

    match viewports.entry(ids.this) {
        Entry::Vacant(entry) => {
            // New viewport:
            if ids.this != ViewportId::ROOT && builder.transparent.is_none() {
                // Child viewports inherit the root setting unless they explicitly override it.
                builder.transparent = root_transparent;
            }
            log::debug!("Creating new viewport {:?} ({:?})", ids.this, builder.title);
            entry.insert(Viewport {
                ids,
                class,
                requested_visible: Some(builder.visible.unwrap_or(true)),
                builder,
                deferred_commands: vec![],
                info: Default::default(),
                actions_requested: Default::default(),
                viewport_ui_cb,
                window_attachment: None,
                ownership: Default::default(),
                window: None,
                egui_winit: None,
                gl_surface: None,
                show_after_first_paint: false,
                first_show_inner_size: None,
                recreated_visible: None,
                restore_geometry: None,
                transparent_hint: false,
                frame: None,
            })
        }

        Entry::Occupied(mut entry) => {
            // Patch an existing viewport:
            let viewport = entry.get_mut();

            viewport.ids.parent = ids.parent;
            viewport.class = class;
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
                super::viewport_hooks::sync_window(&mut viewport.window_attachment, ids.this, None);
                viewport.ownership = Default::default();
                viewport.window = None;
                viewport.egui_winit = None;
                viewport.gl_surface = None;
                if *current_viewport == Some(ids.this) {
                    *current_viewport = None;
                }
            }

            viewport.deferred_commands.append(&mut delta_commands);

            entry.into_mut()
        }
    }
}

/// Is this viewport, or any of its (transitive) descendant viewports, visible?
///
/// Immediate viewports are rendered inline while their parent's UI runs, so even
/// if this viewport's window is occluded or minimized we must still run its UI to
/// give any visible descendant a chance to be painted.
fn is_viewport_or_descendant_visible(
    viewports: &OrderedViewportIdMap<Viewport>,
    viewport_id: ViewportId,
) -> bool {
    let Some(viewport) = viewports.get(&viewport_id) else {
        return false;
    };
    if viewport.info.visible().unwrap_or(true) {
        return true;
    }
    viewports.values().any(|child| {
        child.ids.parent == viewport_id
            && child.ids.this != viewport_id // ROOT is its own parent; avoid self-recursion.
            && is_viewport_or_descendant_visible(viewports, child.ids.this)
    })
}

/// This is called (via a callback) by user code to render immediate viewports,
/// i.e. viewport that are directly nested inside a parent viewport.
fn render_immediate_viewport(
    egui_ctx: &egui::Context,
    glutin: &RefCell<GlutinWindowContext>,
    painter: &RefCell<egui_glow::Painter>,
    beginning: Instant,
    immediate_viewport: ImmediateViewport<'_>,
) {
    profiling::function_scope!();

    let ImmediateViewport {
        ids,
        builder,
        mut viewport_ui_cb,
    } = immediate_viewport;

    let viewport_id = ids.this;

    {
        let mut glutin = glutin.borrow_mut();
        let glutin = &mut *glutin;

        initialize_or_update_viewport(
            &mut glutin.viewports,
            &mut glutin.current_viewport,
            ids,
            ViewportClass::Immediate,
            builder,
            None,
        );
        // Its owner may have got a new window earlier in this pass.
        let orphans = glutin.drop_orphaned_windows(Some(viewport_id));

        let ret = event_loop_context::with_current_event_loop(|event_loop| {
            if glutin.failed_opens.is_some() {
                glutin.initialize_document(viewport_id, event_loop, &orphans);
                Ok(())
            } else {
                glutin.initialize_window(viewport_id, event_loop, &orphans)
            }
        });

        if let Some(Err(err)) = ret {
            log::error!(
                "Failed to initialize a window for immediate viewport {viewport_id:?}: {err}"
            );
            return;
        }
    }

    let input = {
        let mut glutin = glutin.borrow_mut();

        let Some(viewport) = glutin.viewports.get_mut(&viewport_id) else {
            return;
        };
        let (Some(egui_winit), Some(window)) = (&mut viewport.egui_winit, &viewport.window) else {
            return;
        };
        egui_winit::update_viewport_info(&mut viewport.info, egui_ctx, window, false);

        let (mut raw_input, key_tokens) = egui_winit.take_egui_input_with_key_tokens(window);
        raw_input.viewports = glutin
            .viewports
            .iter()
            .map(|(id, viewport)| (*id, viewport.info.clone()))
            .collect();
        raw_input.time = Some(beginning.elapsed().as_secs_f64());
        super::viewport_hooks::with(|hooks| {
            hooks.raw_input_with_key_tokens(egui_ctx, &mut raw_input, &key_tokens);
        });
        raw_input
    };

    // ---------------------------------------------------
    // Call the user ui-code, which could re-entrantly call this function again!
    // No locks may be hold while calling this function.

    let egui::FullOutput {
        platform_output,
        textures_delta,
        shapes,
        pixels_per_point,
        mut viewport_output,
    } = egui_ctx.run_ui(input, |ui| {
        viewport_ui_cb(ui);
    });

    // ---------------------------------------------------

    let mut glutin = glutin.borrow_mut();
    let logical_root = glutin.failed_opens.is_some();

    let GlutinWindowContext {
        current_gl_context,
        not_current_gl_context,
        current_viewport,
        viewports,
        pending_delta,
        ..
    } = &mut *glutin;

    // The delta belongs to the textures all viewports share: it waits for the next paint,
    // even when this viewport is gone.
    pending_delta.append(textures_delta);
    let Some(viewport) = viewports.get_mut(&viewport_id) else {
        warn!("Viewport disappeared unexpectedly!");
        return;
    };

    viewport.info.events.clear(); // they should have been processed

    let transparent_hint = viewport.transparent_hint;
    let (Some(egui_winit), Some(window), Some(gl_surface)) = (
        &mut viewport.egui_winit,
        &viewport.window,
        &viewport.gl_surface,
    ) else {
        return;
    };

    if paints_immediate_viewport(&viewport.info, viewport.show_after_first_paint) {
        let clipped_primitives = egui_ctx.tessellate(shapes, pixels_per_point);
        let screen_size_in_pixels: [u32; 2] = window.inner_size().into();

        change_gl_context(
            current_gl_context,
            not_current_gl_context,
            current_viewport,
            viewport_id,
            gl_surface,
        );

        let current_gl_context = current_gl_context.as_ref().unwrap();

        if !gl_surface.is_current(current_gl_context) {
            log::error!(
                "egui::show_viewport_immediate: viewport {:?} ({:?}) was not created on main thread.",
                viewport.ids.this,
                viewport.builder.title
            );
        }

        egui_glow::painter::clear(
            painter.borrow().gl(),
            screen_size_in_pixels,
            [0.0, 0.0, 0.0, 0.0],
        );

        painter.borrow_mut().paint_and_update_textures(
            screen_size_in_pixels,
            pixels_per_point,
            &clipped_primitives,
            pending_delta,
        );
        apply_window_frame_of_pass(&viewport_output, viewport_id, &mut viewport.frame);
        if let Some(frame) = &viewport.frame {
            painter
                .borrow_mut()
                .paint_window_frame(screen_size_in_pixels, pixels_per_point, frame);
        }

        // For windowless documents on Wayland, winit declares non-transparent windows fully opaque. This pass
        // cleared to transparent black and painted on top of that, so the buffer still has alpha
        // below one wherever nothing opaque was painted. Some compositors then show stale pixels of
        // whatever was beneath the window there, so make the buffer as opaque as its declaration.
        // The swap below commits the opaque region last given to winit, which `transparent_hint`
        // follows as each command is applied. `Transparent` commands from this pass are applied
        // after the swap, so like the region they take effect with the next frame.
        if use_opaque_immediate_framebuffer(logical_root, transparent_hint)
            && is_wayland_window(window)
        {
            make_default_framebuffer_opaque(painter.borrow().gl());
        }

        {
            profiling::scope!("swap_buffers");
            if let Err(err) = gl_surface.swap_buffers(current_gl_context) {
                log::error!("swap_buffers failed: {err}");
            }
        }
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
            egui_ctx,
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

    // As in the regular frame path, an `IMEAllowed` command must take effect before this
    // pass publishes surrounding text.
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

    event_loop_context::handle_platform_output(egui_winit, window, platform_output);

    event_loop_context::with_current_event_loop(|event_loop| {
        let prune = glutin.failed_opens.is_none();
        glutin.handle_viewport_output(event_loop, egui_ctx, &viewport_output, prune);
    });
}

/// The OpenGL contexts to ask for, in order of preference.
///
/// 1. glutin's default, which is OpenGL 3.3 core.
/// 2. OpenGL ES 2.0, for drivers that have no desktop OpenGL 3.3.
/// 3. A compatibility profile without a minimum version. Drivers answer it with the newest
///    version they support (e.g. OpenGL 3.1 on Intel HD Graphics 3000 under Windows), which
///    `egui_glow` can use. This saves drivers that reject 3.3 core and cannot make ES contexts
///    through WGL either.
fn context_attributes_to_try(
    raw_window_handle: Option<raw_window_handle::RawWindowHandle>,
) -> [glutin::context::ContextAttributes; 3] {
    use glutin::context::{ContextApi, ContextAttributesBuilder, GlProfile};

    [
        ContextAttributesBuilder::new().build(raw_window_handle),
        ContextAttributesBuilder::new()
            .with_context_api(ContextApi::Gles(None))
            .build(raw_window_handle),
        ContextAttributesBuilder::new()
            .with_profile(GlProfile::Compatibility)
            .build(raw_window_handle),
    ]
}

/// Call `create` with `first`, then with each of `fallbacks` until one succeeds.
///
/// Logs every failure, and returns the last error if none succeeds.
fn create_first_context<A: core::fmt::Debug, T, E: core::fmt::Display>(
    first: A,
    fallbacks: impl IntoIterator<Item = A>,
    mut create: impl FnMut(&A) -> core::result::Result<T, E>,
) -> core::result::Result<T, E> {
    let mut result = create(&first);
    let mut attributes = first;
    for fallback in fallbacks {
        let Err(err) = &result else {
            break;
        };
        log::warn!(
            "Failed to create context using context attributes {attributes:?} due to error: {err}"
        );
        log::debug!("Retrying with fallback context attributes: {fallback:?}");
        result = create(&fallback);
        attributes = fallback;
    }
    result
}

#[cfg(feature = "__screenshot")]
fn save_screenshot_and_exit(
    path: &str,
    painter: &egui_glow::Painter,
    screen_size_in_pixels: [u32; 2],
) {
    assert!(
        egui::load::has_extension(path, "png"),
        "Expected EFRAME_SCREENSHOT_TO to end with '.png', got {path:?}"
    );
    let screenshot = painter.read_screen_rgba(screen_size_in_pixels);
    image::save_buffer(
        path,
        screenshot.as_raw(),
        screenshot.width() as u32,
        screenshot.height() as u32,
        image::ColorType::Rgba8,
    )
    .unwrap_or_else(|err| {
        panic!("Failed to save screenshot to {path:?}: {err}");
    });
    log::info!("Screenshot saved to {path:?}.");

    #[expect(clippy::exit)]
    std::process::exit(0);
}

#[cfg(test)]
mod tests {
    use super::{
        context_attributes_to_try, create_first_context, last_transparent_command,
        use_opaque_immediate_framebuffer,
    };
    use egui::ViewportCommand;

    #[test]
    fn only_opaque_windowless_immediate_windows_need_the_alpha_workaround() {
        assert!(!use_opaque_immediate_framebuffer(false, false));
        assert!(!use_opaque_immediate_framebuffer(false, true));
        assert!(!use_opaque_immediate_framebuffer(true, true));
        assert!(use_opaque_immediate_framebuffer(true, false));
    }

    #[test]
    fn last_transparent_command_wins() {
        assert_eq!(last_transparent_command(&[]), None);
        assert_eq!(
            last_transparent_command(&[ViewportCommand::Title("a".to_owned())]),
            None
        );
        assert_eq!(
            last_transparent_command(&[
                ViewportCommand::Transparent(true),
                ViewportCommand::Title("a".to_owned()),
                ViewportCommand::Transparent(false),
                ViewportCommand::Visible(true),
            ]),
            Some(false)
        );
        assert_eq!(
            last_transparent_command(&[
                ViewportCommand::Transparent(false),
                ViewportCommand::Transparent(true),
            ]),
            Some(true)
        );
    }

    #[test]
    fn context_attributes_end_with_compatibility_profile() {
        let attempts = context_attributes_to_try(None).map(|attributes| format!("{attributes:?}"));
        assert!(attempts[0].contains("profile: None") && attempts[0].contains("api: None"));
        assert!(attempts[1].contains("api: Some(Gles(None))"));
        assert!(
            attempts[2].contains("profile: Some(Compatibility)")
                && attempts[2].contains("api: None"),
            "the last resort asks for a compatibility profile of any version: {}",
            attempts[2]
        );
    }

    #[test]
    fn create_first_context_stops_at_first_success() {
        let mut tried = vec![];
        let result: Result<&str, String> = create_first_context("core", ["es", "compat"], |&a| {
            tried.push(a);
            if a == "es" {
                Ok(a)
            } else {
                Err(format!("{a} failed"))
            }
        });
        assert_eq!(result, Ok("es"));
        assert_eq!(tried, ["core", "es"]);
    }

    #[test]
    fn create_first_context_tries_every_fallback_and_returns_last_error() {
        let mut tried = vec![];
        let result: Result<(), String> = create_first_context("core", ["es", "compat"], |&a| {
            tried.push(a);
            Err(format!("{a} failed"))
        });
        assert_eq!(result, Err("compat failed".to_owned()));
        assert_eq!(tried, ["core", "es", "compat"]);

        let mut tried = vec![];
        let result: Result<&str, String> = create_first_context("core", ["es", "compat"], |&a| {
            tried.push(a);
            if a == "compat" {
                Ok(a)
            } else {
                Err(format!("{a} failed"))
            }
        });
        assert_eq!(result, Ok("compat"));
        assert_eq!(tried, ["core", "es", "compat"]);
    }
}
