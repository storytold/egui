#![expect(clippy::missing_errors_doc)]
#![expect(clippy::undocumented_unsafe_blocks)]
#![expect(clippy::unwrap_used)] // TODO(emilk): avoid unwraps
#![expect(unsafe_code)]

use crate::{RenderState, SurfaceConfig, SurfaceErrorAction, WgpuConfiguration, renderer};
use crate::{
    RendererOptions,
    capture::{CaptureState, CapturedScreenshot},
};
use core::num::NonZeroU32;
use egui::{Context, ViewportId, ViewportIdMap, ViewportIdSet, mutex::Mutex};
use std::sync::Arc;

struct SurfaceState {
    surface: wgpu::Surface<'static>,
    // The window `surface` holds on to, if it holds one (not with `set_window_unsafe`).
    window: Option<Arc<winit::window::Window>>,
    alpha_mode: wgpu::CompositeAlphaMode,

    /// The surface's default configuration, asked for once when the surface is installed:
    /// the capability query behind it costs milliseconds on some drivers and its answer
    /// does not change with the window's size, so a resize only puts its own size in.
    default_config: wgpu::SurfaceConfiguration,
    width: u32,
    height: u32,
    // `width` and `height` are the size the surface is configured at,
    // which `surface_fit` keeps within the device's `max_texture_dimension_2d`; these are the
    // window's own size, and `render_scale` is how much smaller the surface is drawn.
    window_width: u32,
    window_height: u32,
    render_scale: f32,
    resizing: bool,
    needs_reconfigure: bool,
    needs_recreate: bool,
}

/// The size to configure a window's surface at, and the factor egui
/// draws it at, so that neither side exceeds `max_side` (the device's
/// `max_texture_dimension_2d`).
///
/// `Surface::configure` rejects a larger surface, and wgpu reports that as an uncaptured
/// validation error, which panics: a window bigger than the GPU's limit (restored at another
/// monitor's scale, stretched across monitors, …) closed the app before it opened. Both sides
/// shrink by the same factor and egui draws at that factor, so the whole window is drawn into
/// the surface. Where the swapchain is stretched over the window (DX12 uses
/// `DXGI_SCALING_STRETCH`) it fills the window and lines up with the pointer, only softer;
/// wgpu's GL backend copies it unscaled into a corner instead. Degraded either way, but not a
/// crash. A window within the limit is returned unchanged, with a factor of 1. The longer side
/// becomes exactly `max_side`, and a side that isn't zero never becomes zero (an empty surface
/// can't be configured either).
pub fn surface_fit(width: u32, height: u32, max_side: u32) -> (u32, u32, f32) {
    let max_side = max_side.max(1);
    if width <= max_side && height <= max_side {
        return (width, height, 1.0);
    }
    let longest = width.max(height);
    let scale = (f64::from(max_side) / f64::from(longest)).min(1.0);
    // `as` saturates and `scale` is finite and in (0, 1]: no overflow, NaN or panic. The longer
    // side is set rather than computed, so floating-point rounding can't leave it a pixel short.
    let fit = |side: u32| {
        if side == 0 {
            0
        } else if side == longest {
            max_side
        } else {
            ((f64::from(side) * scale).floor() as u32).clamp(1, max_side)
        }
    };
    (fit(width), fit(height), scale as f32)
}

/// Removes the entries of `surfaces` that `remove` selects and drops them, or, while
/// `device_lost`, calls `before_leak` on each and leaks it.
///
/// When a frame is presented after its device was lost, wgpu keeps the frame in the surface,
/// and wgpu's Vulkan backend panics when that surface is dropped (`Trying to destroy a
/// SwapchainAcquireSemaphore that is still in use by a SurfaceTexture`,
/// <https://github.com/gfx-rs/wgpu/issues/9277>).
///
/// Remove the leak once the oldest `wgpu` release this crate supports includes the fix for
/// wgpu#9277 (wgpu 30.0.2 does not).
fn remove_surfaces<T>(
    surfaces: &mut ViewportIdMap<T>,
    mut remove: impl FnMut(ViewportId) -> bool,
    device_lost: bool,
    mut before_leak: impl FnMut(&T),
) {
    let ids: Vec<ViewportId> = surfaces.keys().copied().filter(|id| remove(*id)).collect();
    for id in ids {
        let Some(surface) = surfaces.remove(&id) else {
            continue;
        };
        if device_lost {
            before_leak(&surface);
            #[expect(clippy::mem_forget, reason = "dropping it panics on a lost device")]
            core::mem::forget(surface);
        }
    }
}

/// Whether [`remove_surfaces`] leaks the surfaces it removes: only after the device was lost,
/// and only on Vulkan, the backend that panics when such a surface is dropped. On other
/// backends the surfaces are dropped and their windows released.
fn leaks_removed_surfaces(device_lost: bool, backend: wgpu::Backend) -> bool {
    device_lost && backend == wgpu::Backend::Vulkan
}

/// The longest [`Painter::wait_for_screenshots`] blocks for a new screenshot's submission, and
/// [`Painter::finish_screenshots`] for the submissions still running when the app closes.
const SCREENSHOT_WAIT_TIMEOUT: core::time::Duration = core::time::Duration::from_secs(1);

/// How long after a timed-out wait, or a check that found a readback still running,
/// [`Painter::wait_for_screenshots`] asks for the next pass, which checks again.
const SCREENSHOT_RECHECK_INTERVAL: core::time::Duration = core::time::Duration::from_millis(100);

/// A screenshot's submission that [`Painter::wait_for_screenshots`] has not finished waiting
/// for.
#[derive(Debug)]
enum PendingScreenshot {
    /// A new submission, waited for for at most [`SCREENSHOT_WAIT_TIMEOUT`].
    Wait(wgpu::SubmissionIndex),

    /// A submission whose wait timed out. The device is checked with [`wgpu::PollType::Poll`],
    /// which does not block, until no screenshot readback is running. A wait with a zero
    /// timeout would not block either, but wgpu's DX12 backend registers a fence event for each
    /// such wait.
    Recheck,
}

impl PendingScreenshot {
    fn poll_type(&self) -> wgpu::PollType {
        match self {
            Self::Wait(submission) => wgpu::PollType::Wait {
                submission_index: Some(submission.clone()),
                timeout: Some(SCREENSHOT_WAIT_TIMEOUT),
            },
            Self::Recheck => wgpu::PollType::Poll,
        }
    }

    /// What is still pending after a poll of this kind returned `result`, with
    /// `readbacks_running` telling whether a screenshot readback has not finished yet: a
    /// [`Self::Recheck`] after a timed-out wait or a successful check while a readback is
    /// running, otherwise nothing (the wait succeeded, no readback is running, or the poll
    /// failed).
    fn after(
        &self,
        result: &Result<wgpu::PollStatus, wgpu::PollError>,
        readbacks_running: bool,
    ) -> Option<Self> {
        match (self, result) {
            (Self::Wait(_), Err(wgpu::PollError::Timeout)) | (Self::Recheck, Ok(_))
                if readbacks_running =>
            {
                Some(Self::Recheck)
            }
            _ => None,
        }
    }
}

/// Runs `f` and returns an error it raises on `device`, instead of
/// handing it to wgpu's uncaptured-error handler, which panics by default.
///
/// eframe configures a window's surface before the app is created, so no app code can install
/// a handler in time, and a surface the device can't configure closed the app before its window
/// appeared: wgpu's GL backend on a 2015 Intel driver timed out waiting for the GPU to go idle
/// (`ConfigureSurfaceError::GpuWaitTimeout`). Returned as an error instead, eframe returns
/// `Error::Wgpu` and the app can fall back (for example to OpenGL).
///
/// Validation, out-of-memory and internal errors are caught, one scope each; each scope keeps
/// the first error of its kind, and a validation error is returned before an out-of-memory one,
/// which is returned before an internal one. Not caught: a lost device (wgpu reports that only
/// to the device-lost callback, so `f` seems to succeed), a panic inside `f`, and errors raised
/// on other threads (wgpu's error scopes belong to the calling thread).
pub async fn catch_errors<T>(
    device: &wgpu::Device,
    f: impl FnOnce() -> T,
) -> Result<T, wgpu::Error> {
    let validation = device.push_error_scope(wgpu::ErrorFilter::Validation);
    let out_of_memory = device.push_error_scope(wgpu::ErrorFilter::OutOfMemory);
    let internal = device.push_error_scope(wgpu::ErrorFilter::Internal);
    // Should `f` panic, the guards pop their scopes as they drop, innermost first.
    let value = f();
    // Popped innermost first, as wgpu requires; each pop takes effect at once.
    let internal = internal.pop();
    let out_of_memory = out_of_memory.pop();
    let validation = validation.pop();
    let (validation, out_of_memory, internal) =
        (validation.await, out_of_memory.await, internal.await);
    match validation.or(out_of_memory).or(internal) {
        Some(error) => Err(error),
        None => Ok(value),
    }
}

/// Everything you need to paint egui with [`wgpu`] on [`winit`].
///
/// Alternatively you can use [`crate::Renderer`] directly.
///
/// NOTE: all egui viewports share the same painter.
pub struct Painter {
    context: Context,
    config: WgpuConfiguration,
    options: RendererOptions,
    support_transparent_backbuffer: bool,

    /// Set once the transparency warning has been logged, so a window that opens often
    /// (a tooltip) does not log it each time.
    warned_no_transparency: bool,
    screen_capture_state: Option<CaptureState>,

    /// The newest submission that takes a screenshot that [`Self::wait_for_screenshots`] has
    /// not finished waiting for.
    pending_screenshot: Option<PendingScreenshot>,

    /// Readbacks completed by wgpu, whose app callbacks run in [`Self::wait_for_screenshots`].
    completed_screenshots: Arc<Mutex<Vec<CapturedScreenshot>>>,

    /// Each running screenshot readback holds a clone until wgpu runs or drops its callback,
    /// so a strong count above 1 means a readback has not finished.
    running_readbacks: Arc<()>,

    instance: wgpu::Instance,
    render_state: Option<RenderState>,

    /// Shared by surfaces on this device. Created only when a callback can expose the desktop.
    opaque_alpha: Option<wgpu::RenderPipeline>,

    // Per viewport/window:
    depth_texture_view: ViewportIdMap<wgpu::TextureView>,
    msaa_texture_view: ViewportIdMap<wgpu::TextureView>,
    surfaces: ViewportIdMap<SurfaceState>,

    /// Viewports whose transparency differs from `support_transparent_backbuffer`
    /// ([`Self::set_viewport_transparent`]).
    transparent: ViewportIdMap<bool>,
}

impl Painter {
    /// Manages [`wgpu`] state, including surface state, required to render egui.
    ///
    /// Only the [`wgpu::Instance`] is initialized here. Device selection and the initialization
    /// of render + surface state is deferred until the painter is given its first window target
    /// via [`set_window()`](Self::set_window). (Ensuring that a device that's compatible with the
    /// native window is chosen)
    ///
    /// Before calling [`paint_and_update_textures()`](Self::paint_and_update_textures) a
    /// [`wgpu::Surface`] must be initialized (and corresponding render state) by calling
    /// [`set_window()`](Self::set_window) once you have
    /// a [`winit::window::Window`] with a valid `.raw_window_handle()`
    /// associated.
    pub async fn new(
        context: Context,
        config: WgpuConfiguration,
        support_transparent_backbuffer: bool,
        options: RendererOptions,
    ) -> Self {
        let instance = config.wgpu_setup.new_instance().await;

        Self {
            context,
            config,
            options,
            support_transparent_backbuffer,
            warned_no_transparency: false,
            screen_capture_state: None,
            pending_screenshot: None,
            completed_screenshots: Default::default(),
            running_readbacks: Arc::new(()),

            instance,
            render_state: None,
            opaque_alpha: None,

            depth_texture_view: Default::default(),
            surfaces: Default::default(),
            msaa_texture_view: Default::default(),
            transparent: Default::default(),
        }
    }

    /// Sets whether the surface of `viewport_id` has a transparent backbuffer; `None` takes the
    /// painter's own setting (the `support_transparent_backbuffer` given to [`Self::new`]).
    ///
    /// Call it before [`set_window`](Self::set_window) to create the surface with it. A surface
    /// that exists already is reconfigured before its next paint when its alpha mode changes.
    pub fn set_viewport_transparent(&mut self, viewport_id: ViewportId, transparent: Option<bool>) {
        let was = self.viewport_transparent(viewport_id);
        match transparent {
            Some(transparent) if transparent != self.support_transparent_backbuffer => {
                self.transparent.insert(viewport_id, transparent);
            }
            _ => {
                self.transparent.remove(&viewport_id);
            }
        }
        let now = self.viewport_transparent(viewport_id);
        if was == now {
            return;
        }
        let Some(render_state) = self.render_state.as_ref() else {
            return;
        };
        let Some(surface_state) = self.surfaces.get_mut(&viewport_id) else {
            return;
        };
        let alpha_mode = Self::alpha_mode(
            now,
            &surface_state.surface,
            &render_state.adapter,
            &mut self.warned_no_transparency,
        );
        if surface_state.alpha_mode != alpha_mode {
            surface_state.alpha_mode = alpha_mode;
            surface_state.needs_reconfigure = true;
        }
    }

    /// Whether `viewport_id` has a surface: a window without one shows nothing painted yet.
    pub fn has_surface(&self, viewport_id: ViewportId) -> bool {
        self.surfaces.contains_key(&viewport_id)
    }

    /// Whether the surface of `viewport_id` has a transparent backbuffer.
    pub fn viewport_transparent(&self, viewport_id: ViewportId) -> bool {
        self.transparent
            .get(&viewport_id)
            .copied()
            .unwrap_or(self.support_transparent_backbuffer)
    }

    /// Choose the same mode on initial install, surface recovery and transparency changes.
    fn alpha_mode(
        transparent: bool,
        surface: &wgpu::Surface<'_>,
        adapter: &wgpu::Adapter,
        warned_no_transparency: &mut bool,
    ) -> wgpu::CompositeAlphaMode {
        let windows_dx12 = cfg!(windows) && adapter.get_info().backend == wgpu::Backend::Dx12;
        // A capability query can cost milliseconds on some drivers.
        if !transparent && !windows_dx12 {
            return wgpu::CompositeAlphaMode::Auto;
        }
        let supported = surface.get_capabilities(adapter).alpha_modes;
        let alpha_mode = composite_alpha_mode(transparent, windows_dx12, &supported);
        if transparent && alpha_mode == wgpu::CompositeAlphaMode::Auto && !*warned_no_transparency {
            *warned_no_transparency = true;
            log::warn!(
                "Transparent window was requested, but the active wgpu surface does not support a `CompositeAlphaMode` with transparency."
            );
        }
        alpha_mode
    }

    /// Get the [`RenderState`].
    ///
    /// Will return [`None`] if the render state has not been initialized yet.
    pub fn render_state(&self) -> Option<RenderState> {
        self.render_state.clone()
    }

    /// The surface configuration (present mode, frame latency) the surfaces are configured with.
    pub fn surface_config(&self) -> SurfaceConfig {
        self.config.surface
    }

    /// Change the surface configuration (present mode, frame latency) at runtime.
    ///
    /// All surfaces are reconfigured before the next paint.
    ///
    /// This is cheap to call every frame.
    pub fn set_surface_config(&mut self, surface_config: SurfaceConfig) {
        if self.config.surface == surface_config {
            return;
        }

        self.config.surface = surface_config;

        #[expect(clippy::iter_over_hash_type)]
        for surface in self.surfaces.values_mut() {
            surface.needs_reconfigure = true;
        }
    }

    fn configure_surface(
        surface_state: &SurfaceState,
        render_state: &RenderState,
        config: &SurfaceConfig,
    ) {
        profiling::function_scope!();

        let SurfaceConfig {
            present_mode,
            desired_maximum_frame_latency,
        } = *config;

        // Transaction presentation can hold a drawable during AppKit live resize. Keep the
        // configured low-latency path normally, but use three Metal drawables while resizing.
        #[cfg(all(target_os = "macos", feature = "macos-window-resize-jitter-fix"))]
        let desired_maximum_frame_latency = if surface_state.resizing {
            Some(desired_maximum_frame_latency.unwrap_or(2).max(2))
        } else {
            desired_maximum_frame_latency
        };

        let width = surface_state.width;
        let height = surface_state.height;

        let mut surf_config = wgpu::SurfaceConfiguration {
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            format: render_state.target_format,
            present_mode,
            alpha_mode: surface_state.alpha_mode,
            view_formats: vec![render_state.target_format],
            width,
            height,
            ..surface_state.default_config.clone()
        };

        if let Some(desired_maximum_frame_latency) = desired_maximum_frame_latency {
            surf_config.desired_maximum_frame_latency = desired_maximum_frame_latency;
        }

        surface_state
            .surface
            .configure(&render_state.device, &surf_config);
    }

    /// Drop the existing [`wgpu::Surface`] for `viewport_id` and create a fresh one for the
    /// given window via [`wgpu::Instance::create_surface`], then configure it.
    ///
    /// Used to recover from [`wgpu::CurrentSurfaceTexture::Lost`], where reconfiguring the
    /// existing surface object cannot recover.
    fn recreate_surface(
        &mut self,
        viewport_id: ViewportId,
        window: &Arc<winit::window::Window>,
    ) -> Result<(), crate::WgpuError> {
        profiling::function_scope!();

        // A lost device can't configure a new surface, and its old one can't be dropped.
        if self.device_lost() {
            return Ok(());
        }
        let Some(old_state) = self.surfaces.remove(&viewport_id) else {
            return Ok(());
        };

        let surface = self.instance.create_surface(Arc::clone(window))?;
        // The window's size; `width` and `height` may have been fitted.
        self.install_surface(
            surface,
            Some(Arc::clone(window)),
            viewport_id,
            old_state.window_width,
            old_state.window_height,
            old_state.resizing,
        );
        Ok(())
    }

    /// Updates (or clears) the [`winit::window::Window`] associated with the [`Painter`]
    ///
    /// This creates a [`wgpu::Surface`] for the given Window (as well as initializing render
    /// state if needed) that is used for egui rendering.
    ///
    /// This must be called before trying to render via
    /// [`paint_and_update_textures`](Self::paint_and_update_textures)
    ///
    /// # Portability
    ///
    /// _In particular it's important to note that on Android a it's only possible to create
    /// a window surface between `Resumed` and `Paused` lifecycle events, and Winit will panic on
    /// attempts to query the raw window handle while paused._
    ///
    /// On Android [`set_window`](Self::set_window) should be called with `Some(window)` for each
    /// `Resumed` event and `None` for each `Paused` event. Currently, on all other platforms
    /// [`set_window`](Self::set_window) may be called with `Some(window)` as soon as you have a
    /// valid [`winit::window::Window`].
    ///
    /// # Errors
    /// If the provided wgpu configuration does not match an available device.
    pub async fn set_window(
        &mut self,
        viewport_id: ViewportId,
        window: Option<Arc<winit::window::Window>>,
    ) -> Result<(), crate::WgpuError> {
        profiling::scope!("Painter::set_window"); // profile_function gives bad names for async functions

        if let Some(window) = window {
            let size = window.inner_size();
            if !self.surfaces.contains_key(&viewport_id) {
                let surface = self.instance.create_surface(Arc::clone(&window))?;
                self.add_surface(surface, Some(window), viewport_id, size)
                    .await?;
            }
        } else {
            log::warn!("No window - clearing all surfaces");
            self.remove_surfaces(|_| true);
        }
        Ok(())
    }

    /// Updates (or clears) the [`winit::window::Window`] associated with the [`Painter`] without taking ownership of the window.
    ///
    /// Like [`set_window`](Self::set_window) except:
    ///
    /// # Safety
    /// The user is responsible for ensuring that the window is alive for as long as it is set.
    pub async unsafe fn set_window_unsafe(
        &mut self,
        viewport_id: ViewportId,
        window: Option<&winit::window::Window>,
    ) -> Result<(), crate::WgpuError> {
        profiling::scope!("Painter::set_window_unsafe"); // profile_function gives bad names for async functions

        if let Some(window) = window {
            let size = window.inner_size();
            if !self.surfaces.contains_key(&viewport_id) {
                let surface = unsafe {
                    self.instance
                        .create_surface_unsafe(wgpu::SurfaceTargetUnsafe::from_window(&window)?)?
                };
                self.add_surface(surface, None, viewport_id, size).await?;
            }
        } else {
            log::warn!("No window - clearing all surfaces");
            self.remove_surfaces(|_| true);
        }
        Ok(())
    }

    /// Creates the render state with no window, if it does not exist yet.
    ///
    /// No surface is created or installed. See [`RenderState::create_without_surface`].
    ///
    /// # Errors
    /// Wgpu initialization may fail due to incompatible hardware or driver for a given config.
    pub async fn init_render_state_without_surface(
        &mut self,
        target_format: fn(&wgpu::AdapterInfo) -> wgpu::TextureFormat,
    ) -> Result<(), crate::WgpuError> {
        if self.render_state.is_none() {
            self.render_state = Some(
                RenderState::create_without_surface(
                    &self.config,
                    &self.instance,
                    target_format,
                    self.options,
                )
                .await?,
            );
        }
        Ok(())
    }

    /// Like [`Self::set_window`], but checks a new surface against the existing render state first.
    ///
    /// For render state created by [`Self::init_render_state_without_surface`], whose adapter and
    /// target format were chosen before any window existed. If the adapter cannot present to the
    /// window at all, or not in the render state's target format, this returns an error and
    /// keeps nothing for `viewport_id`, where [`Self::set_window`] could panic while configuring
    /// the surface. Without render state it behaves exactly like [`Self::set_window`] with
    /// `Some(window)`, which picks an adapter compatible with this window.
    ///
    /// # Errors
    /// [`crate::WgpuError::NoSurfaceFormatsAvailable`] if the adapter cannot present the window
    /// in the target format; otherwise the errors of [`Self::set_window`].
    pub async fn set_window_checked(
        &mut self,
        viewport_id: ViewportId,
        window: Arc<winit::window::Window>,
    ) -> Result<(), crate::WgpuError> {
        profiling::scope!("Painter::set_window_checked");
        if self.surfaces.contains_key(&viewport_id) {
            return Ok(());
        }
        let size = window.inner_size();
        let surface = self.instance.create_surface(Arc::clone(&window))?;
        if let Some(render_state) = &self.render_state {
            let formats = surface.get_capabilities(&render_state.adapter).formats;
            if !formats.contains(&render_state.target_format) {
                log::warn!(
                    "The adapter cannot present this window in {:?}; supported formats: {formats:?}",
                    render_state.target_format
                );
                return Err(crate::WgpuError::NoSurfaceFormatsAvailable);
            }
        }
        self.add_surface(surface, Some(window), viewport_id, size)
            .await
    }

    async fn add_surface(
        &mut self,
        surface: wgpu::Surface<'static>,
        window: Option<Arc<winit::window::Window>>,
        viewport_id: ViewportId,
        size: winit::dpi::PhysicalSize<u32>,
    ) -> Result<(), crate::WgpuError> {
        // The device is kept for `catch_errors` below.
        let render_state = match self.render_state.take() {
            Some(render_state) => render_state,
            None => {
                RenderState::create(&self.config, &self.instance, Some(&surface), self.options)
                    .await?
            }
        };
        let device = render_state.device.clone();
        self.render_state = Some(render_state);
        // A surface the device can't configure is returned as an error
        // instead of wgpu's default handler panicking; for the root window at start-up, eframe
        // returns it as `Error::Wgpu` before the app is created, and the app can fall back.
        // Nothing is kept for the window. A window whose size is zero here is first configured
        // later, on resize, outside this.
        let installed = catch_errors(&device, || {
            self.install_surface(surface, window, viewport_id, size.width, size.height, false);
        })
        .await;
        if let Err(error) = installed {
            self.remove_surfaces(|id| id == viewport_id);
            self.depth_texture_view.remove(&viewport_id);
            self.msaa_texture_view.remove(&viewport_id);
            return Err(crate::WgpuError::ConfigureSurface(error));
        }
        Ok(())
    }

    /// Inserts a freshly created surface into [`Self::surfaces`] and configures it.
    ///
    /// Render state must already be initialised before calling this.
    // NOTE: The same assumption is already required by `resize_and_generate_depth_texture_view_and_msaa_view`.
    fn install_surface(
        &mut self,
        surface: wgpu::Surface<'static>,
        window: Option<Arc<winit::window::Window>>,
        viewport_id: ViewportId,
        width: u32,
        height: u32,
        resizing: bool,
    ) {
        let render_state = self
            .render_state
            .as_ref()
            .expect("install_surface called before render_state initialization");
        let alpha_mode = Self::alpha_mode(
            self.viewport_transparent(viewport_id),
            &surface,
            &render_state.adapter,
            &mut self.warned_no_transparency,
        );
        let default_config = surface
            .get_default_config(&render_state.adapter, width.max(1), height.max(1))
            .expect("The surface isn't supported by this adapter");
        // Store the fitted size, so nothing configures the window's own.
        // `render_scale` starts at 1 so that the resize below, which sets it, logs the fit once.
        let (fit_width, fit_height, _) = surface_fit(width, height, self.max_surface_side());
        self.surfaces.insert(
            viewport_id,
            SurfaceState {
                surface,
                window,
                width: fit_width,
                height: fit_height,
                window_width: width,
                window_height: height,
                render_scale: 1.0,
                alpha_mode,
                default_config,
                resizing,
                needs_reconfigure: false,
                needs_recreate: false,
            },
        );
        let Some(width) = NonZeroU32::new(width) else {
            log::debug!("The window width was zero; skipping generate textures");
            return;
        };
        let Some(height) = NonZeroU32::new(height) else {
            log::debug!("The window height was zero; skipping generate textures");
            return;
        };
        self.resize_and_generate_depth_texture_view_and_msaa_view(viewport_id, width, height);
    }

    /// Returns the maximum texture dimension supported if known
    ///
    /// This API will only return a known dimension after `set_window()` has been called
    /// at least once, since the underlying device and render state are initialized lazily
    /// once we have a window (that may determine the choice of adapter/device).
    pub fn max_texture_side(&self) -> Option<usize> {
        self.render_state
            .as_ref()
            .map(|rs| rs.device.limits().max_texture_dimension_2d as usize)
    }

    /// The largest side a surface may be configured at, or no limit
    /// before the device exists (nothing is configured then).
    fn max_surface_side(&self) -> u32 {
        self.render_state
            .as_ref()
            .map_or(u32::MAX, |rs| rs.device.limits().max_texture_dimension_2d)
    }

    fn resize_and_generate_depth_texture_view_and_msaa_view(
        &mut self,
        viewport_id: ViewportId,
        width_in_pixels: NonZeroU32,
        height_in_pixels: NonZeroU32,
    ) {
        profiling::function_scope!();

        // Configure the surface, and size the depth and MSAA textures,
        // within the device's limit; `surface_fit` keeps a non-zero side non-zero.
        let max_side = self.max_surface_side();
        let (window_width, window_height) = (width_in_pixels.get(), height_in_pixels.get());
        let (width, height, render_scale) = surface_fit(window_width, window_height, max_side);

        let render_state = self.render_state.as_ref().unwrap();
        let surface_state = self.surfaces.get_mut(&viewport_id).unwrap();

        if render_scale < 1.0 && surface_state.render_scale >= 1.0 {
            log::warn!(
                "the window is {window_width} × {window_height} pixels, more than this GPU draws \
                 ({max_side} a side): drawing it at {width} × {height} and scaling it up"
            );
        }
        surface_state.width = width;
        surface_state.height = height;
        surface_state.window_width = window_width;
        surface_state.window_height = window_height;
        surface_state.render_scale = render_scale;

        Self::configure_surface(surface_state, render_state, &self.config.surface);

        if let Some(depth_format) = self.options.depth_stencil_format {
            self.depth_texture_view.insert(
                viewport_id,
                render_state
                    .device
                    .create_texture(&wgpu::TextureDescriptor {
                        label: Some("egui_depth_texture"),
                        size: wgpu::Extent3d {
                            width,
                            height,
                            depth_or_array_layers: 1,
                        },
                        mip_level_count: 1,
                        sample_count: self.options.msaa_samples.max(1),
                        dimension: wgpu::TextureDimension::D2,
                        format: depth_format,
                        usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                            | wgpu::TextureUsages::TEXTURE_BINDING,
                        view_formats: &[depth_format],
                    })
                    .create_view(&wgpu::TextureViewDescriptor::default()),
            );
        }

        if let Some(render_state) = (self.options.msaa_samples > 1)
            .then_some(self.render_state.as_ref())
            .flatten()
        {
            let texture_format = render_state.target_format;
            self.msaa_texture_view.insert(
                viewport_id,
                render_state
                    .device
                    .create_texture(&wgpu::TextureDescriptor {
                        label: Some("egui_msaa_texture"),
                        size: wgpu::Extent3d {
                            width,
                            height,
                            depth_or_array_layers: 1,
                        },
                        mip_level_count: 1,
                        sample_count: self.options.msaa_samples.max(1),
                        dimension: wgpu::TextureDimension::D2,
                        format: texture_format,
                        usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
                        view_formats: &[texture_format],
                    })
                    .create_view(&wgpu::TextureViewDescriptor::default()),
            );
        }
    }

    /// Handles changes of the resizing state.
    ///
    /// Should be called prior to the first [`Painter::on_window_resized`] call and after the last in
    /// the chain. Used to apply platform-specific logic, e.g. OSX Metal window resize jitter fix.
    pub fn on_window_resize_state_change(&mut self, viewport_id: ViewportId, resizing: bool) {
        profiling::function_scope!();

        let Some(state) = self.surfaces.get_mut(&viewport_id) else {
            return;
        };
        if state.resizing == resizing {
            if resizing {
                log::debug!(
                    "Painter::on_window_resize_state_change() redundant call while resizing"
                );
            } else {
                log::debug!(
                    "Painter::on_window_resize_state_change() redundant call after resizing"
                );
            }
            return;
        }

        // Set before reconfiguring so macOS live resize uses the temporary latency bump above.
        state.resizing = resizing;

        // Resizing is a bit tricky on macOS.
        // It requires enabling ["present_with_transaction"](https://developer.apple.com/documentation/quartzcore/cametallayer/presentswithtransaction)
        // flag to avoid jittering during the resize. Even though resize jittering on macOS
        // is common across rendering backends, the solution for wgpu/metal is known.
        //
        // See https://github.com/emilk/egui/issues/903
        #[cfg(all(target_os = "macos", feature = "macos-window-resize-jitter-fix"))]
        {
            // SAFETY: `as_hal::<Metal>()` returns `None` unless this surface is backed by wgpu's
            // Metal backend.
            unsafe {
                if let (Some(render_state), Some(hal_surface)) = (
                    self.render_state.as_ref(),
                    state.surface.as_hal::<wgpu::hal::api::Metal>(),
                ) {
                    hal_surface
                        .render_layer()
                        .lock()
                        .setPresentsWithTransaction(resizing);

                    Self::configure_surface(state, render_state, &self.config.surface);
                }
            }
        }
    }

    pub fn on_window_resized(
        &mut self,
        viewport_id: ViewportId,
        width_in_pixels: NonZeroU32,
        height_in_pixels: NonZeroU32,
    ) {
        profiling::function_scope!();

        if self.surfaces.contains_key(&viewport_id) {
            self.resize_and_generate_depth_texture_view_and_msaa_view(
                viewport_id,
                width_in_pixels,
                height_in_pixels,
            );
        } else {
            log::warn!(
                "Ignoring window resize notification with no surface created via Painter::set_window()"
            );
        }
    }

    /// Returns the approximate number of seconds spent on vsync-waiting (if any), or `None` when
    /// nothing was presented (no surface, or no frame to present to), so the window still shows
    /// what it showed before.
    ///
    /// If `capture_data` isn't empty, a screenshot will be captured, and the callbacks are taken
    /// out of it. They are left in it when there was nothing to draw to (no surface, or one
    /// without a size), so the caller can pass them to the next paint.
    /// Completed readbacks request a repaint and are queued until [`Self::wait_for_screenshots`]
    /// calls their callbacks.
    ///
    /// The textures in [`epaint::textures::TexturesDelta::free`] are freed also when nothing was
    /// drawn. Leave out those that shapes still to be painted use, such as the shapes of the
    /// viewport whose pass shows this one.
    #[expect(clippy::too_many_arguments)]
    pub fn paint_and_update_textures(
        &mut self,
        viewport_id: ViewportId,
        pixels_per_point: f32,
        clear_color: [f32; 4],
        clipped_primitives: &[epaint::ClippedPrimitive],
        textures_delta: &mut epaint::textures::TexturesDelta,
        capture_data: &mut Vec<egui::ScreenshotCallback>,
        window: &Arc<winit::window::Window>,
    ) -> Option<f32> {
        self.paint_then_free(textures_delta, |painter, textures_delta| {
            painter.paint(
                viewport_id,
                pixels_per_point,
                clear_color,
                clipped_primitives,
                textures_delta,
                capture_data,
                window,
            )
        })
    }

    /// Runs `paint`, and frees the textures it left to free because it returned before it drew.
    fn paint_then_free<R>(
        &mut self,
        textures_delta: &mut epaint::textures::TexturesDelta,
        paint: impl FnOnce(&mut Self, &mut epaint::textures::TexturesDelta) -> R,
    ) -> R {
        let result = paint(self, textures_delta);
        self.free_textures(textures_delta);
        result
    }

    /// Frees the textures in [`epaint::textures::TexturesDelta::free`] after a pass that is not
    /// painted. See [`RenderState::free_textures`].
    pub fn free_textures(&self, textures_delta: &mut epaint::textures::TexturesDelta) {
        if let Some(render_state) = &self.render_state {
            render_state.free_textures(textures_delta);
        } else {
            // No texture was uploaded yet.
            textures_delta.discard_freed();
            textures_delta.free.clear();
        }
    }

    /// Paints for [`Self::paint_and_update_textures`]. Leaves the textures to free in
    /// `textures_delta` when it returns before it submits the drawing.
    #[expect(clippy::too_many_arguments)]
    fn paint(
        &mut self,
        viewport_id: ViewportId,
        pixels_per_point: f32,
        clear_color: [f32; 4],
        clipped_primitives: &[epaint::ClippedPrimitive],
        textures_delta: &mut epaint::textures::TexturesDelta,
        capture_data: &mut Vec<egui::ScreenshotCallback>,
        window: &Arc<winit::window::Window>,
    ) -> Option<f32> {
        profiling::function_scope!();

        /// Guard to ensure that commands are always submitted to the renderer queue
        /// so that calls to [`write_buffer()`](https://docs.rs/wgpu/latest/wgpu/struct.Queue.html#method.write_buffer)
        /// are completed even if we take a codepath which doesn't submit commands and avoids
        /// internal buffers growing indefinitely.
        ///
        /// This may happen, for example, if no output frame is resolved.
        /// See <https://github.com/emilk/egui/pull/7928> for full context.
        struct RendererQueueGuard<'q> {
            queue: &'q wgpu::Queue,
            commands_submitted: bool,
        }

        impl Drop for RendererQueueGuard<'_> {
            fn drop(&mut self) {
                // Only submit an empty command buffer array if no commands were
                // explicitly submitted.
                if !self.commands_submitted {
                    self.queue.submit([]);
                }
            }
        }

        let capture = !capture_data.is_empty();
        let mut vsync_sec = 0.0;

        // If the previous frame produced `CurrentSurfaceTexture::Lost`, the action match
        // below set `needs_recreate`. Recreate the surface now, before re-borrowing
        // `self.render_state` / `self.surfaces` for the rest of the paint.
        if self
            .surfaces
            .get(&viewport_id)
            .is_some_and(|s| s.needs_recreate)
            && let Err(err) = self.recreate_surface(viewport_id, window)
        {
            log::error!("Failed to recreate surface for {viewport_id:?}: {err}");
            return None;
        }

        // The frame is drawn at the window's size now, even when its `Resized` event is still
        // queued: while macOS resizes a window, it asks for frames before winit delivers that
        // event, and a surface of the old size would be scaled to the new one.
        let size = window.inner_size();
        if let Some(surface_state) = self.surfaces.get(&viewport_id)
            && (surface_state.window_width, surface_state.window_height)
                != (size.width, size.height)
            && let (Some(width), Some(height)) =
                (NonZeroU32::new(size.width), NonZeroU32::new(size.height))
        {
            self.resize_and_generate_depth_texture_view_and_msaa_view(viewport_id, width, height);
        }

        // An opaque window and a transparent popup can both be premultiplied. A change
        // to the viewport's transparency can therefore take effect without reconfiguration.
        let transparent = self.viewport_transparent(viewport_id);
        let render_state = self.render_state.as_mut()?;

        let mut render_queue_guard = RendererQueueGuard {
            queue: &render_state.queue,
            commands_submitted: false,
        };

        let surface_state = self.surfaces.get_mut(&viewport_id)?;
        // A surface without a size was never configured, so it has no frame to present or
        // capture. The screenshot callbacks stay in `capture_data`.
        if surface_state.width == 0 || surface_state.height == 0 {
            return None;
        }

        let keep_opaque = keep_opaque(transparent, surface_state.alpha_mode);
        let mut encoder =
            render_state
                .device
                .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("encoder"),
                });

        // Upload all resources for the GPU.
        // A surface fitted within the GPU's limit is drawn smaller.
        let screen_descriptor = renderer::ScreenDescriptor {
            size_in_pixels: [surface_state.width, surface_state.height],
            pixels_per_point: pixels_per_point * surface_state.render_scale,
        };

        let user_cmd_bufs = {
            let mut renderer = render_state.renderer.write();
            #[expect(clippy::iter_over_hash_type)] // Order doesn't matter here
            for (id, image_deltas) in textures_delta.set.drain() {
                for image_delta in image_deltas {
                    renderer.update_texture(
                        &render_state.device,
                        &render_state.queue,
                        id,
                        &image_delta,
                    );
                }
            }

            renderer.update_buffers(
                &render_state.device,
                &render_state.queue,
                &mut encoder,
                clipped_primitives,
                &screen_descriptor,
            )
        };

        if surface_state.needs_reconfigure {
            Self::configure_surface(surface_state, render_state, &self.config.surface);
            surface_state.needs_reconfigure = false;
        }

        let output_frame = {
            profiling::scope!("get_current_texture");
            // This is what vsync-waiting happens on my Mac.
            let start = web_time::Instant::now();
            let output_frame = surface_state.surface.get_current_texture();
            vsync_sec += start.elapsed().as_secs_f32();
            output_frame
        };

        // `None` when there is no frame to present to. A capture is rendered to its own
        // texture and copied back to the cpu, so it is served even then — that is how a hidden
        // window, which the compositor gives no surface texture, is screenshotted at all.
        let output_frame = match output_frame {
            wgpu::CurrentSurfaceTexture::Success(frame) => Some(frame),
            wgpu::CurrentSurfaceTexture::Suboptimal(frame) => {
                surface_state.needs_reconfigure = true;
                Some(frame)
            }
            other => {
                match (*self.config.on_surface_status)(&other) {
                    SurfaceErrorAction::Reconfigure => {
                        Self::configure_surface(surface_state, render_state, &self.config.surface);
                        self.context.request_repaint_of(viewport_id);
                    }
                    SurfaceErrorAction::RecreateSurface => {
                        // Because of ownership, I could not find an easy way to do a full recovery here,
                        // as that would involve dropping the old surface and creating a new one.
                        // For now, we defer the recreation to the beginning of the next frame (which
                        // we ensure to arrive via `request_repaint_of`). A cleaner solution would be
                        // to untangle the ownership of `RenderState`.
                        surface_state.needs_recreate = true;
                        self.context.request_repaint_of(viewport_id);
                    }
                    SurfaceErrorAction::SkipFrame => {}
                }
                if !capture {
                    return None;
                }
                None
            }
        };

        let mut capture_buffer = None;
        {
            let renderer = render_state.renderer.read();

            let target_texture = if capture {
                // The frame we would have presented decides the capture, when there is one.
                // Without it we have only the surface we configured, which is the same thing
                // as long as no resize is in flight.
                let (size, format) = match &output_frame {
                    Some(output_frame) => {
                        (output_frame.texture.size(), output_frame.texture.format())
                    }
                    None => (
                        wgpu::Extent3d {
                            width: surface_state.width,
                            height: surface_state.height,
                            depth_or_array_layers: 1,
                        },
                        render_state.target_format,
                    ),
                };
                if size.width == 0 || size.height == 0 {
                    log::warn!("Cannot capture a screenshot of a zero-sized surface");
                    return None;
                }

                let capture_state = self
                    .screen_capture_state
                    .get_or_insert_with(|| CaptureState::new(&render_state.device, size, format));
                capture_state.update(&render_state.device, size);

                &capture_state.texture
            } else if let Some(output_frame) = &output_frame {
                &output_frame.texture
            } else {
                // Unreachable: without a frame to present to, and with nothing to capture,
                // we returned above.
                return None;
            };
            let target_view = target_texture.create_view(&wgpu::TextureViewDescriptor::default());

            let (view, resolve_target) = (self.options.msaa_samples > 1)
                .then_some(self.msaa_texture_view.get(&viewport_id))
                .flatten()
                .map_or((&target_view, None), |texture_view| {
                    (texture_view, Some(&target_view))
                });

            let render_pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("egui_render"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view,
                    resolve_target,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color {
                            r: clear_color[0] as f64,
                            g: clear_color[1] as f64,
                            b: clear_color[2] as f64,
                            a: if keep_opaque {
                                1.0
                            } else {
                                clear_color[3] as f64
                            },
                        }),
                        store: wgpu::StoreOp::Store,
                    },
                    depth_slice: None,
                })],
                depth_stencil_attachment: self.depth_texture_view.get(&viewport_id).map(|view| {
                    wgpu::RenderPassDepthStencilAttachment {
                        view,
                        depth_ops: self
                            .options
                            .depth_stencil_format
                            .is_some_and(|depth_stencil_format| {
                                depth_stencil_format.has_depth_aspect()
                            })
                            .then_some(wgpu::Operations {
                                load: wgpu::LoadOp::Clear(1.0),
                                // It is very unlikely that the depth buffer is needed after egui finished rendering
                                // so no need to store it. (this can improve performance on tiling GPUs like mobile chips or Apple Silicon)
                                store: wgpu::StoreOp::Discard,
                            }),
                        stencil_ops: self
                            .options
                            .depth_stencil_format
                            .is_some_and(|depth_stencil_format| {
                                depth_stencil_format.has_stencil_aspect()
                            })
                            .then_some(wgpu::Operations {
                                load: wgpu::LoadOp::Clear(0),
                                store: wgpu::StoreOp::Discard,
                            }),
                    }
                }),
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });

            // Forgetting the pass' lifetime means that we are no longer compile-time protected from
            // runtime errors caused by accessing the parent encoder before the render pass is dropped.
            // Since we don't pass it on to the renderer, we should be perfectly safe against this mistake here!
            let mut render_pass = render_pass.forget_lifetime();
            renderer.render(&mut render_pass, clipped_primitives, &screen_descriptor);
            // egui's blending keeps the opaque clear's alpha at 1, but a paint callback can write
            // less, and the compositor would show what is behind the window there.
            if keep_opaque
                && clipped_primitives
                    .iter()
                    .any(|p| matches!(p.primitive, epaint::Primitive::Callback(_)))
            {
                let pipeline = self.opaque_alpha.get_or_insert_with(|| {
                    opaque_alpha_pipeline(
                        &render_state.device,
                        render_state.target_format,
                        &self.options,
                    )
                });
                restore_opaque_alpha(&mut render_pass, pipeline, screen_descriptor.size_in_pixels);
            }
            drop(render_pass);

            if capture && let Some(capture_state) = &mut self.screen_capture_state {
                capture_buffer = Some(capture_state.copy_textures(
                    &render_state.device,
                    output_frame.as_ref(),
                    &mut encoder,
                ));
            }
        }

        let encoded = {
            profiling::scope!("CommandEncoder::finish");
            encoder.finish()
        };

        // Submit the commands: both the main buffer and user-defined ones.
        let submission = {
            profiling::scope!("Queue::submit");
            // wgpu doesn't document where vsync can happen. Maybe here?
            let start = web_time::Instant::now();
            let submission = render_state
                .queue
                .submit(core::iter::chain(user_cmd_bufs, [encoded]));
            vsync_sec += start.elapsed().as_secs_f32();
            submission
        };

        // Ensure that the queue guard does not do unnecessary work when dropped
        render_queue_guard.commands_submitted = true;

        // Free textures marked for destruction **after** queue submit since they might still be used in the current frame.
        // Calling `wgpu::Texture::destroy` on a texture that is still in use would invalidate the command buffer(s) it is used in.
        // However, once we called `wgpu::Queue::submit`, it is up for wgpu to determine how long the underlying gpu resource has to live.
        {
            let mut renderer = render_state.renderer.write();
            #[expect(clippy::iter_over_hash_type)] // Order doesn't matter here
            for id in textures_delta.free.drain() {
                renderer.free_texture(&id);
            }
        }

        if let Some(capture_buffer) = capture_buffer
            && let Some(screen_capture_state) = &mut self.screen_capture_state
        {
            screen_capture_state.read_screen_rgba_queued(
                capture_buffer,
                core::mem::take(capture_data),
                Arc::clone(&self.completed_screenshots),
                self.context.clone(),
                Arc::clone(&self.running_readbacks),
            );
            self.pending_screenshot = Some(PendingScreenshot::Wait(submission));
        }

        let output_frame = output_frame?;
        window.pre_present_notify();

        profiling::scope!("present");
        // wgpu doesn't document where vsync can happen. Maybe here?
        let start = web_time::Instant::now();
        render_state.queue.present(output_frame);
        vsync_sec += start.elapsed().as_secs_f32();
        Some(vsync_sec)
    }

    /// Waits until the GPU has run every paint that took a screenshot since the last call, and
    /// calls every queued screenshot callback, including readbacks finished by other submissions.
    ///
    /// wgpu finishes readbacks during a later poll or submission. This waits even for a window
    /// that is not painted again, and delivers queued images even without a pending submission.
    /// Call it after the app's logic or ui code returns on every pass, since it runs the callbacks.
    ///
    /// The wait for a new screenshot's submission gives up after one second and logs a warning.
    /// While a readback is still running, the screenshot then stays pending: a repaint is
    /// requested 100 ms later, and each later call checks the device without blocking until no
    /// readback is running, and delivers each image once its readback finishes.
    /// A lost device drops the pending screenshot without polling or requesting a recheck,
    /// but completed readbacks are still delivered.
    pub fn wait_for_screenshots(&mut self) {
        if let Some(pending) = self.pending_screenshot.take()
            && let Some(render_state) = &self.render_state
            && !render_state.is_device_lost()
        {
            let result = render_state.device.poll(pending.poll_type());
            self.screenshot_poll_returned(&pending, &result);
        }
        self.deliver_screenshots();
    }

    /// Keeps what is still pending after `pending`'s poll returned `result`, and asks for a
    /// pass [`SCREENSHOT_RECHECK_INTERVAL`] later to check it again. Logs a failed poll.
    fn screenshot_poll_returned(
        &mut self,
        pending: &PendingScreenshot,
        result: &Result<wgpu::PollStatus, wgpu::PollError>,
    ) {
        if let Err(err) = result {
            log::warn!("Failed to wait for a screenshot: {err}");
        }
        let readbacks_running = Arc::strong_count(&self.running_readbacks) > 1;
        self.pending_screenshot = pending.after(result, readbacks_running);
        if self.pending_screenshot.is_some() {
            self.context
                .request_repaint_after(SCREENSHOT_RECHECK_INTERVAL);
        }
    }

    /// Calls the callbacks of every finished readback, outside the queue's lock.
    fn deliver_screenshots(&self) {
        let completed = core::mem::take(&mut *self.completed_screenshots.lock());
        for CapturedScreenshot { image, callbacks } in completed {
            for callback in callbacks {
                callback.complete(Arc::clone(&image));
            }
        }
    }

    /// Removes the surface of one viewport, whose window is gone, and keeps the others'.
    pub fn remove_surface(&mut self, viewport_id: ViewportId) {
        self.remove_surfaces(|id| id == viewport_id);
    }

    pub fn gc_viewports(&mut self, active_viewports: &ViewportIdSet) {
        self.remove_surfaces(|id| !active_viewports.contains(&id));
        self.depth_texture_view
            .retain(|id, _| active_viewports.contains(id));
        self.msaa_texture_view
            .retain(|id, _| active_viewports.contains(id));
        self.transparent
            .retain(|id, _| active_viewports.contains(id));
    }

    /// Whether the device has been lost; see [`RenderState::is_device_lost`].
    fn device_lost(&self) -> bool {
        self.render_state
            .as_ref()
            .is_some_and(RenderState::is_device_lost)
    }

    /// Removes the surfaces `remove` selects. On a lost Vulkan device they are leaked (see
    /// [`leaks_removed_surfaces`]), and their windows are hidden, since a leaked surface keeps
    /// its window open. Where winit can't hide a window (Wayland), it is minimized instead.
    fn remove_surfaces(&mut self, remove: impl FnMut(ViewportId) -> bool) {
        // `get_info` clones the adapter's strings, so it is only called on a lost device.
        let leak = self.render_state.as_ref().is_some_and(|render_state| {
            render_state.is_device_lost()
                && leaks_removed_surfaces(true, render_state.adapter.get_info().backend)
        });
        remove_surfaces(&mut self.surfaces, remove, leak, |state| {
            log::warn!("The graphics device was lost: leaking the surface of a closed window");
            if let Some(window) = &state.window {
                window.set_visible(false);
                // `is_visible` returns `None` where `set_visible` is unsupported.
                if window.is_visible().is_none() {
                    window.set_minimized(true);
                }
            }
        });
    }

    /// Waits for pending screenshots and calls finished readbacks' callbacks when the app
    /// closes. eframe calls this at the start of closing, before document teardown
    /// notifications, the final save and `App::on_exit`. A screenshot still pending (its wait
    /// timed out) gets one more wait of at most one second for all running submissions, and
    /// every finished readback's callbacks are called. Callbacks of readbacks that finish later
    /// are not called. On a lost device it does not poll, and only completed readbacks are
    /// delivered.
    pub fn finish_screenshots(&mut self) {
        if self.pending_screenshot.take().is_some()
            && let Some(render_state) = &self.render_state
            && !render_state.is_device_lost()
            && let Err(err) = render_state.device.poll(wgpu::PollType::Wait {
                submission_index: None,
                timeout: Some(SCREENSHOT_WAIT_TIMEOUT),
            })
        {
            log::warn!("Failed to wait for a screenshot before closing: {err}");
        }
        self.deliver_screenshots();
    }

    #[expect(clippy::needless_pass_by_ref_mut, clippy::unused_self)]
    pub fn destroy(&mut self) {
        // TODO(emilk): something here?
    }
}

impl Drop for Painter {
    fn drop(&mut self) {
        self.remove_surfaces(|_| true);
    }
}

/// An opaque DX12 visual can still enter independent flip and trigger variable refresh.
/// Prefer premultiplied alpha to keep it composed. HWND surfaces only advertise opaque.
fn composite_alpha_mode(
    transparent: bool,
    windows_dx12: bool,
    supported: &[wgpu::CompositeAlphaMode],
) -> wgpu::CompositeAlphaMode {
    use wgpu::CompositeAlphaMode::{Auto, PostMultiplied, PreMultiplied};

    if (transparent || windows_dx12) && supported.contains(&PreMultiplied) {
        PreMultiplied
    } else if transparent && supported.contains(&PostMultiplied) {
        PostMultiplied
    } else {
        Auto
    }
}

fn keep_opaque(transparent: bool, mode: wgpu::CompositeAlphaMode) -> bool {
    !transparent && mode == wgpu::CompositeAlphaMode::PreMultiplied
}

fn restore_opaque_alpha(
    pass: &mut wgpu::RenderPass<'_>,
    pipeline: &wgpu::RenderPipeline,
    [width, height]: [u32; 2],
) {
    // The last callback may have drawn into only part of the target.
    pass.set_viewport(0.0, 0.0, width as f32, height as f32, 0.0, 1.0);
    pass.set_scissor_rect(0, 0, width, height);
    pass.set_pipeline(pipeline);
    pass.draw(0..3, 0..1);
}

/// A full-screen triangle that writes only alpha, using the same attachments as egui.
fn opaque_alpha_pipeline(
    device: &wgpu::Device,
    format: wgpu::TextureFormat,
    options: &RendererOptions,
) -> wgpu::RenderPipeline {
    let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("egui_opaque_alpha"),
        source: wgpu::ShaderSource::Wgsl(
            "@vertex fn vs_main(@builtin(vertex_index) i: u32) -> @builtin(position) vec4<f32> {
                return vec4<f32>(f32(i & 1u) * 4.0 - 1.0, f32(i >> 1u) * 4.0 - 1.0, 0.0, 1.0);
            }
            @fragment fn fs_main() -> @location(0) vec4<f32> {
                return vec4<f32>(0.0, 0.0, 0.0, 1.0);
            }"
            .into(),
        ),
    });
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("egui_opaque_alpha"),
        layout: None,
        vertex: wgpu::VertexState {
            module: &module,
            entry_point: Some("vs_main"),
            compilation_options: wgpu::PipelineCompilationOptions::default(),
            buffers: &[],
        },
        primitive: wgpu::PrimitiveState::default(),
        depth_stencil: options
            .depth_stencil_format
            .map(|format| wgpu::DepthStencilState {
                format,
                depth_write_enabled: Some(false),
                depth_compare: Some(wgpu::CompareFunction::Always),
                stencil: wgpu::StencilState::default(),
                bias: wgpu::DepthBiasState::default(),
            }),
        multisample: wgpu::MultisampleState {
            count: options.msaa_samples.max(1),
            ..Default::default()
        },
        fragment: Some(wgpu::FragmentState {
            module: &module,
            entry_point: Some("fs_main"),
            compilation_options: wgpu::PipelineCompilationOptions::default(),
            targets: &[Some(wgpu::ColorTargetState {
                format,
                blend: None,
                write_mask: wgpu::ColorWrites::ALPHA,
            })],
        }),
        multiview_mask: None,
        cache: None,
    })
}

#[cfg(test)]
mod tests {
    use core::cell::Cell;
    use core::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;

    use egui::{ViewportId, ViewportIdMap};
    use wgpu::CompositeAlphaMode::{Auto, Inherit, Opaque, PostMultiplied, PreMultiplied};

    use super::{composite_alpha_mode, leaks_removed_surfaces, remove_surfaces, surface_fit};

    #[test]
    fn only_a_lost_vulkan_device_leaks_removed_surfaces() {
        assert!(leaks_removed_surfaces(true, wgpu::Backend::Vulkan));
        assert!(!leaks_removed_surfaces(false, wgpu::Backend::Vulkan));
        for backend in [
            wgpu::Backend::Metal,
            wgpu::Backend::Dx12,
            wgpu::Backend::Gl,
            wgpu::Backend::Noop,
        ] {
            assert!(
                !leaks_removed_surfaces(true, backend),
                "a lost {backend:?} device leaked its surfaces"
            );
        }
    }

    /// Counts its drops.
    struct Counted<'a>(&'a Cell<usize>);

    impl Drop for Counted<'_> {
        fn drop(&mut self) {
            self.0.set(self.0.get() + 1);
        }
    }

    fn two_viewports(drops: &Cell<usize>) -> (ViewportIdMap<Counted<'_>>, ViewportId) {
        let closed = ViewportId::from_hash_of("closed");
        let mut surfaces = ViewportIdMap::default();
        surfaces.insert(ViewportId::ROOT, Counted(drops));
        surfaces.insert(closed, Counted(drops));
        (surfaces, closed)
    }

    #[test]
    fn removed_surfaces_are_dropped_while_the_device_works() {
        let (drops, leaks) = (Cell::new(0), Cell::new(0));
        let (mut surfaces, closed) = two_viewports(&drops);
        let leak = |_: &Counted<'_>| leaks.set(leaks.get() + 1);
        remove_surfaces(&mut surfaces, |id| id == closed, false, leak);
        assert_eq!(drops.get(), 1, "the closed surface was not dropped");
        assert_eq!(leaks.get(), 0, "a surface was leaked");
        let ids: Vec<ViewportId> = surfaces.keys().copied().collect();
        assert_eq!(ids, [ViewportId::ROOT], "the wrong surface was removed");
    }

    #[test]
    fn removed_surfaces_of_a_lost_device_are_leaked() {
        let (drops, leaks) = (Cell::new(0), Cell::new(0));
        let (mut surfaces, closed) = two_viewports(&drops);
        let leak = |_: &Counted<'_>| leaks.set(leaks.get() + 1);
        remove_surfaces(&mut surfaces, |id| id == closed, true, leak);
        assert_eq!(drops.get(), 0, "a surface of a lost device was dropped");
        assert_eq!(leaks.get(), 1, "the closed surface was not leaked");
        let ids: Vec<ViewportId> = surfaces.keys().copied().collect();
        assert_eq!(ids, [ViewportId::ROOT], "the wrong surface was removed");

        remove_surfaces(&mut surfaces, |_| true, true, leak);
        assert_eq!(drops.get(), 0, "a surface of a lost device was dropped");
        assert_eq!(leaks.get(), 2, "the remaining surface was not leaked");
        assert!(surfaces.is_empty(), "a surface was left behind");
    }

    #[test]
    fn a_transparent_surface_takes_an_alpha_mode_with_transparency() {
        assert_eq!(
            composite_alpha_mode(true, false, &[Opaque, PostMultiplied, PreMultiplied]),
            PreMultiplied
        );
        assert_eq!(
            composite_alpha_mode(true, false, &[Opaque, PostMultiplied]),
            PostMultiplied
        );
        // Nothing with transparency: the surface stays as an opaque one would be.
        assert_eq!(composite_alpha_mode(true, false, &[Opaque, Inherit]), Auto);
        assert_eq!(
            composite_alpha_mode(false, false, &[Opaque, PreMultiplied]),
            Auto
        );
    }

    #[test]
    fn only_opaque_dx12_visuals_need_alpha_repair() {
        let visual = &[Opaque, PostMultiplied, PreMultiplied];
        assert_eq!(composite_alpha_mode(false, true, visual), PreMultiplied);
        assert_eq!(composite_alpha_mode(false, false, visual), Auto);
        assert_eq!(composite_alpha_mode(false, true, &[Opaque]), Auto);
        assert_eq!(composite_alpha_mode(false, true, &[PostMultiplied]), Auto);
        assert_eq!(
            composite_alpha_mode(true, true, &[PostMultiplied]),
            PostMultiplied
        );
        assert_eq!(composite_alpha_mode(true, true, &[Opaque]), Auto);
        assert!(!super::keep_opaque(false, Auto));
    }

    #[test]
    fn alpha_repair_follows_the_viewport_even_when_the_mode_does_not_change() {
        let popup = ViewportId::from_hash_of("popup");
        let repair = |painter: &super::Painter, id| {
            let transparent = painter.viewport_transparent(id);
            let mode = composite_alpha_mode(transparent, true, &[Opaque, PreMultiplied]);
            assert_eq!(mode, PreMultiplied);
            super::keep_opaque(transparent, mode)
        };
        for default in [false, true] {
            let mut painter = new_painter(default);
            painter.set_viewport_transparent(popup, Some(!default));
            assert_eq!(repair(&painter, popup), default);
            assert_eq!(repair(&painter, ViewportId::ROOT), !default);
            painter.set_viewport_transparent(popup, None);
            assert_eq!(repair(&painter, popup), !default);
        }
    }

    /// What a paint callback can leave behind (colour with alpha 0) comes out opaque, colour kept.
    #[test]
    fn opaque_alpha_makes_every_pixel_opaque_and_keeps_its_colour() {
        let config = crate::WgpuConfiguration::default();
        let instance = pollster::block_on(config.wgpu_setup.new_instance());
        let options = crate::RendererOptions::default();
        let state = pollster::block_on(crate::RenderState::create(
            &config, &instance, None, options,
        ))
        .expect("a wgpu adapter");
        let (device, queue) = (&state.device, &state.queue);
        let format = wgpu::TextureFormat::Rgba8Unorm;
        let size = 64; // 64 pixels × 4 bytes: a row is exactly wgpu's copy alignment.
        let extent = wgpu::Extent3d {
            width: size,
            height: size,
            depth_or_array_layers: 1,
        };
        let target = device.create_texture(&wgpu::TextureDescriptor {
            label: None,
            size: extent,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let view = target.create_view(&wgpu::TextureViewDescriptor::default());
        let readback = device.create_buffer(&wgpu::BufferDescriptor {
            label: None,
            size: u64::from(size * size * 4),
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        let pipeline = super::opaque_alpha_pipeline(device, format, &options);
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    resolve_target: None,
                    depth_slice: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color {
                            r: 0.2,
                            g: 0.6,
                            b: 0.4,
                            a: 0.0,
                        }),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                ..Default::default()
            });
            // Simulate the state left behind by a callback in a small viewport.
            pass.set_viewport(2.0, 3.0, 4.0, 5.0, 0.0, 1.0);
            pass.set_scissor_rect(2, 3, 4, 5);
            super::restore_opaque_alpha(&mut pass, &pipeline, [size, size]);
        }
        encoder.copy_texture_to_buffer(
            target.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: &readback,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(size * 4),
                    rows_per_image: None,
                },
            },
            extent,
        );
        queue.submit([encoder.finish()]);
        readback.slice(..).map_async(wgpu::MapMode::Read, |_| {});
        device
            .poll(wgpu::PollType::wait_indefinitely())
            .expect("the copy finishes");
        let pixels = readback
            .slice(..)
            .get_mapped_range()
            .expect("the buffer is mapped");
        for px in pixels.chunks_exact(4) {
            assert_eq!(px, [51, 153, 102, 255], "only alpha should change");
        }
    }

    /// A painter whose instance has no backends, so no driver is loaded.
    fn new_painter(support_transparent_backbuffer: bool) -> super::Painter {
        let mut config = crate::WgpuConfiguration::default();
        if let crate::WgpuSetup::CreateNew(create_new) = &mut config.wgpu_setup {
            create_new.instance_descriptor.backends = wgpu::Backends::empty();
        }
        let mut future = core::pin::pin!(super::Painter::new(
            egui::Context::default(),
            config,
            support_transparent_backbuffer,
            crate::RendererOptions::default(),
        ));
        let mut cx = core::task::Context::from_waker(core::task::Waker::noop());
        match future.as_mut().poll(&mut cx) {
            core::task::Poll::Ready(painter) => painter,
            core::task::Poll::Pending => panic!("Painter::new did not finish at once"),
        }
    }

    #[test]
    fn free_textures_without_a_render_state_keeps_live_images() {
        let painter = new_painter(false);
        let mut textures = epaint::textures::TextureManager::default();
        let image = egui::ColorImage::filled([1, 1], egui::Color32::WHITE);
        let live = textures.alloc("live".to_owned(), image.clone().into(), Default::default());
        let freed = textures.alloc("freed".to_owned(), image.into(), Default::default());
        textures.free(freed);
        let mut delta = textures.take_delta();

        painter.free_textures(&mut delta);

        assert!(delta.set.contains_key(&live));
        assert!(!delta.set.contains_key(&freed));
        assert!(delta.free.is_empty());
        delta.clear();
    }

    /// A painter with the noop backend's device, and no surface.
    fn painter_with_noop_device() -> super::Painter {
        let mut config = crate::WgpuConfiguration::default();
        if let crate::WgpuSetup::CreateNew(create_new) = &mut config.wgpu_setup {
            create_new.instance_descriptor = wgpu::InstanceDescriptor {
                backends: wgpu::Backends::NOOP,
                backend_options: wgpu::BackendOptions {
                    noop: wgpu::NoopBackendOptions::enabled(),
                    ..Default::default()
                },
                ..wgpu::InstanceDescriptor::new_without_display_handle()
            };
        }
        let mut painter = pollster::block_on(super::Painter::new(
            egui::Context::default(),
            config,
            false,
            crate::RendererOptions::default(),
        ));
        pollster::block_on(
            painter.init_render_state_without_surface(|_| wgpu::TextureFormat::Rgba8Unorm),
        )
        .expect("the noop backend creates a render state");
        painter
    }

    /// Each pass frees a texture that was uploaded and one that was not, and has no frame to
    /// draw. The device is lost before the last pass.
    #[test]
    fn passes_without_a_frame_leave_only_live_textures() {
        let mut painter = painter_with_noop_device();
        let render_state = painter.render_state.clone().expect("created above");
        let mut textures = epaint::textures::TextureManager::default();
        let mut pending = epaint::textures::TexturesDelta::default();
        let alloc = |textures: &mut epaint::textures::TextureManager| {
            let image = egui::ColorImage::filled([4, 4], egui::Color32::RED);
            textures.alloc("test".to_owned(), image.into(), Default::default())
        };

        let live = alloc(&mut textures);
        let mut freed = Vec::new();
        for pass in 1..=100 {
            let uploaded = alloc(&mut textures);
            pending.append(textures.take_delta());
            #[expect(clippy::iter_over_hash_type)] // Order doesn't matter here
            for (id, deltas) in pending.set.drain() {
                for delta in deltas {
                    render_state.renderer.write().update_texture(
                        &render_state.device,
                        &render_state.queue,
                        id,
                        &delta,
                    );
                }
            }
            assert!(render_state.renderer.read().texture(&uploaded).is_some());

            let not_uploaded = alloc(&mut textures);
            textures.free(uploaded);
            textures.free(not_uploaded);
            pending.append(textures.take_delta());
            if pass == 100 {
                render_state.device.destroy();
            }
            // The noop backend has no surface to paint to.
            let presented: Option<f32> = painter.paint_then_free(&mut pending, |_, _| None);
            assert!(presented.is_none());
            assert!(pending.is_empty(), "pass {pass} left {pending:?}");
            freed.extend([uploaded, not_uploaded]);
        }

        let renderer = render_state.renderer.read();
        assert!(renderer.texture(&live).is_some());
        assert!(freed.iter().all(|id| renderer.texture(id).is_none()));
    }

    /// Readbacks finished by the wait, by the recheck after a timed-out wait or by another
    /// submission request a repaint and deliver their images only when `wait_for_screenshots`
    /// runs outside the app's UI.
    #[test]
    fn waiting_for_screenshots_completes_their_readback() {
        let mut painter = painter_with_noop_device();
        let render_state = painter.render_state.clone().expect("created above");
        let mut capture = crate::capture::CaptureState::new(
            &render_state.device,
            wgpu::Extent3d {
                width: 1,
                height: 1,
                depth_or_array_layers: 1,
            },
            wgpu::TextureFormat::Rgba8Unorm,
        );

        for (finish_elsewhere, recheck) in [(false, false), (false, true), (true, false)] {
            let repaint_requested = Arc::new(AtomicBool::new(false));
            let requested = Arc::clone(&repaint_requested);
            let completed = Arc::clone(&painter.completed_screenshots);
            painter.context.set_repaint_observer(move |_| {
                assert_eq!(
                    completed.lock().len(),
                    1,
                    "the image is queued before repaint"
                );
                requested.store(true, Ordering::Relaxed);
            });
            let mut encoder = render_state
                .device
                .create_command_encoder(&Default::default());
            let buffer = capture.copy_textures(&render_state.device, None, &mut encoder);
            let submission = render_state.queue.submit([encoder.finish()]);
            let called = Arc::new(AtomicBool::new(false));
            let set = Arc::clone(&called);
            let completed = Arc::clone(&painter.completed_screenshots);
            let callback = egui::ScreenshotCallback::new(move |image| {
                assert_eq!(image.size, [1, 1]);
                assert_eq!(image.pixels.len(), 1);
                assert!(
                    completed.lock().is_empty(),
                    "callbacks run without the queue lock"
                );
                set.store(true, Ordering::Relaxed);
            });
            capture.read_screen_rgba_queued(
                buffer,
                vec![callback],
                Arc::clone(&painter.completed_screenshots),
                painter.context.clone(),
                Arc::clone(&painter.running_readbacks),
            );

            if finish_elsewhere {
                let later_submission = render_state.queue.submit([]);
                render_state
                    .device
                    .poll(wgpu::PollType::Wait {
                        submission_index: Some(later_submission),
                        timeout: None,
                    })
                    .expect("the later submission finishes the readback");
                assert_eq!(painter.completed_screenshots.lock().len(), 1);
                assert!(painter.pending_screenshot.is_none());
                assert!(
                    repaint_requested.load(Ordering::Relaxed),
                    "the finished readback did not request a repaint"
                );
            } else {
                painter.pending_screenshot = Some(if recheck {
                    super::PendingScreenshot::Recheck
                } else {
                    super::PendingScreenshot::Wait(submission)
                });
            }

            assert!(
                !called.load(Ordering::Relaxed),
                "the callback ran before the wait"
            );
            painter.wait_for_screenshots();
            assert!(
                repaint_requested.load(Ordering::Relaxed),
                "the finished readback did not request a repaint"
            );
            assert!(
                called.load(Ordering::Relaxed),
                "the callback was not completed"
            );
            assert!(painter.pending_screenshot.is_none(), "it waits only once");
            assert!(painter.completed_screenshots.lock().is_empty());
        }
    }

    /// A new screenshot's wait is bounded. After it times out, the screenshot stays pending, a
    /// later pass is requested, and that pass checks the device without blocking until no
    /// readback is running. A finished wait, a failed poll, or no running readback leaves
    /// nothing pending and requests no pass.
    #[test]
    fn a_timed_out_screenshot_wait_is_checked_again_on_a_later_pass() {
        use super::PendingScreenshot::{Recheck, Wait};

        let mut painter = painter_with_noop_device();
        let render_state = painter.render_state.clone().expect("created above");
        let delays = Arc::new(egui::mutex::Mutex::new(Vec::new()));
        let observed = Arc::clone(&delays);
        painter
            .context
            .set_repaint_observer(move |info| observed.lock().push(info.delay));

        let wait = Wait(render_state.queue.submit([]));
        assert!(
            matches!(
                wait.poll_type(),
                wgpu::PollType::Wait {
                    submission_index: Some(_),
                    timeout: Some(timeout),
                } if !timeout.is_zero()
            ),
            "a new screenshot's wait is not bounded: {:?}",
            wait.poll_type()
        );
        assert!(
            matches!(Recheck.poll_type(), wgpu::PollType::Poll),
            "a recheck blocks"
        );

        // A running readback holds a clone of `running_readbacks` until it finishes.
        let readback = Arc::clone(&painter.running_readbacks);
        for (pending, result) in [
            (&wait, Err(wgpu::PollError::Timeout)),
            (&Recheck, Ok(wgpu::PollStatus::Poll)),
            (&Recheck, Ok(wgpu::PollStatus::QueueEmpty)),
        ] {
            delays.lock().clear();
            painter.screenshot_poll_returned(pending, &result);
            assert!(
                matches!(painter.pending_screenshot, Some(Recheck)),
                "{pending:?} with {result:?} leaves {:?} pending",
                painter.pending_screenshot
            );
            assert!(
                delays.lock().iter().any(|delay| !delay.is_zero()),
                "{pending:?} with {result:?} requests no later pass: {:?}",
                delays.lock()
            );
        }

        drop(readback);
        for (readback_running, pending, result) in [
            (true, &wait, Ok(wgpu::PollStatus::WaitSucceeded)),
            (
                true,
                &wait,
                Err(wgpu::PollError::WrongSubmissionIndex(2, 1)),
            ),
            (
                true,
                &Recheck,
                Err(wgpu::PollError::WrongSubmissionIndex(2, 1)),
            ),
            (false, &wait, Err(wgpu::PollError::Timeout)),
            (false, &Recheck, Ok(wgpu::PollStatus::Poll)),
        ] {
            let running = readback_running.then(|| Arc::clone(&painter.running_readbacks));
            delays.lock().clear();
            painter.pending_screenshot = Some(Recheck);
            painter.screenshot_poll_returned(pending, &result);
            drop(running);
            assert!(
                painter.pending_screenshot.is_none(),
                "{pending:?} with {result:?} leaves {:?} pending",
                painter.pending_screenshot
            );
            assert!(
                delays.lock().is_empty(),
                "{pending:?} with {result:?} requests a pass"
            );
        }
    }

    /// A lost device skips polling unmapped readbacks while delivering already completed images.
    #[test]
    fn a_lost_device_drops_pending_screenshots_and_delivers_completed_readbacks() {
        for closing in [false, true] {
            let mut painter = painter_with_noop_device();
            let render_state = painter.render_state.clone().expect("created above");
            let delays = Arc::new(egui::mutex::Mutex::new(Vec::new()));
            let observed = Arc::clone(&delays);
            painter
                .context
                .set_repaint_observer(move |info| observed.lock().push(info.delay));

            let mut capture = crate::capture::CaptureState::new(
                &render_state.device,
                wgpu::Extent3d {
                    width: 1,
                    height: 1,
                    depth_or_array_layers: 1,
                },
                wgpu::TextureFormat::Rgba8Unorm,
            );
            let mut encoder = render_state
                .device
                .create_command_encoder(&Default::default());
            let buffer = capture.copy_textures(&render_state.device, None, &mut encoder);
            render_state.queue.submit([encoder.finish()]);
            let unmapped_called = Arc::new(AtomicBool::new(false));
            let set_unmapped = Arc::clone(&unmapped_called);
            capture.read_screen_rgba_queued(
                buffer,
                vec![egui::ScreenshotCallback::new(move |_| {
                    set_unmapped.store(true, Ordering::Relaxed);
                })],
                Arc::clone(&painter.completed_screenshots),
                painter.context.clone(),
                Arc::clone(&painter.running_readbacks),
            );

            let readback = Arc::clone(&painter.running_readbacks);
            painter.pending_screenshot = Some(super::PendingScreenshot::Recheck);
            render_state.device_lost.store(true, Ordering::Release);

            let called = Arc::new(AtomicBool::new(false));
            let set = Arc::clone(&called);
            painter
                .completed_screenshots
                .lock()
                .push(crate::capture::CapturedScreenshot {
                    image: Arc::new(egui::ColorImage::new([1, 1], vec![egui::Color32::BLACK])),
                    callbacks: vec![egui::ScreenshotCallback::new(move |_| {
                        set.store(true, Ordering::Relaxed);
                    })],
                });

            if closing {
                painter.finish_screenshots();
            } else {
                painter.wait_for_screenshots();
            }

            assert!(
                !unmapped_called.load(Ordering::Relaxed),
                "the lost device was polled and completed an unmapped readback"
            );
            assert!(painter.pending_screenshot.is_none());
            assert!(
                !delays.lock().iter().any(|delay| !delay.is_zero()),
                "a lost device requested a recheck"
            );
            assert!(called.load(Ordering::Relaxed));
            assert!(painter.completed_screenshots.lock().is_empty());
            drop(readback);
        }
    }

    /// Closing the painter while a screenshot whose wait timed out is pending waits for it once
    /// more and calls its callback.
    #[test]
    fn closing_delivers_a_pending_screenshot() {
        let mut painter = painter_with_noop_device();
        let render_state = painter.render_state.clone().expect("created above");
        let mut capture = crate::capture::CaptureState::new(
            &render_state.device,
            wgpu::Extent3d {
                width: 1,
                height: 1,
                depth_or_array_layers: 1,
            },
            wgpu::TextureFormat::Rgba8Unorm,
        );
        let mut encoder = render_state
            .device
            .create_command_encoder(&Default::default());
        let buffer = capture.copy_textures(&render_state.device, None, &mut encoder);
        render_state.queue.submit([encoder.finish()]);
        let called = Arc::new(AtomicBool::new(false));
        let set = Arc::clone(&called);
        capture.read_screen_rgba_queued(
            buffer,
            vec![egui::ScreenshotCallback::new(move |_| {
                set.store(true, Ordering::Relaxed);
            })],
            Arc::clone(&painter.completed_screenshots),
            painter.context.clone(),
            Arc::clone(&painter.running_readbacks),
        );
        painter.pending_screenshot = Some(super::PendingScreenshot::Recheck);
        assert_eq!(
            Arc::strong_count(&painter.running_readbacks),
            2,
            "the readback is not counted as running"
        );

        painter.finish_screenshots();
        assert!(
            called.load(Ordering::Relaxed),
            "the pending screenshot was dropped"
        );
        assert!(painter.pending_screenshot.is_none());
        assert_eq!(
            Arc::strong_count(&painter.running_readbacks),
            1,
            "the finished readback is still counted as running"
        );
    }

    #[test]
    fn one_viewport_is_transparent_while_the_others_are_not() {
        let popup = ViewportId::from_hash_of("popup");
        let other = ViewportId::from_hash_of("other");

        let mut painter = new_painter(false);
        painter.set_viewport_transparent(popup, Some(true));
        assert!(painter.viewport_transparent(popup));
        assert!(!painter.viewport_transparent(ViewportId::ROOT));
        assert!(!painter.viewport_transparent(other));
        painter.set_viewport_transparent(popup, None);
        assert!(!painter.viewport_transparent(popup));

        // And the other way round: an opaque window in a painter that is transparent.
        let mut painter = new_painter(true);
        painter.set_viewport_transparent(popup, Some(false));
        assert!(!painter.viewport_transparent(popup));
        assert!(painter.viewport_transparent(ViewportId::ROOT));

        // A viewport that is gone forgets its choice.
        painter.gc_viewports(&core::iter::once(ViewportId::ROOT).collect());
        assert!(painter.viewport_transparent(popup));
    }

    #[test]
    fn surface_fit_keeps_windows_within_the_limit() {
        assert_eq!(surface_fit(1920, 1080, 8192), (1920, 1080, 1.0));
        assert_eq!(surface_fit(8192, 100, 8192), (8192, 100, 1.0));

        let (w, h, scale) = surface_fit(16384, 4000, 8192);
        assert_eq!((w, h), (8192, 2000));
        assert!((scale - 0.5).abs() < 1e-6);

        // A thin side never becomes zero, and an empty side stays empty.
        assert_eq!(surface_fit(100_000, 1, 8192).1, 1);
        assert_eq!(surface_fit(100_000, 0, 8192).1, 0);
        // A zero limit is treated as one pixel.
        assert_eq!(surface_fit(10, 10, 0), (1, 1, 0.1));
    }
}
