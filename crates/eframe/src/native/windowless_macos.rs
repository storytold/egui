//! macOS renderer bootstrap for a windowless root.
//!
//! Renderer-only: this module prepares renderer state and returns. It never registers a window
//! with eframe's viewport maps or hooks, never installs a surface, and never chooses a renderer,
//! backend, adapter, visibility policy or fallback on the caller's behalf.

use winit::event_loop::ActiveEventLoop;

/// Prepares the painter's device and render state before the app is constructed.
///
/// Metal adapter and device selection in [`egui_wgpu::winit::Painter`] happens when it is first
/// given a surface, so a private, hidden, inactive, undecorated 1×1 window is created for that,
/// kept out of the Window menu, and removed again before returning. The painter's configured
/// backend and adapter selector are used unchanged.
///
/// Must be called on a painter with no surfaces yet: removing the bootstrap surface clears the
/// painter's surface map.
///
/// On return the painter has render state and no surface, and the bootstrap window is gone.
#[cfg(feature = "wgpu_no_default_features")]
pub(super) fn init_wgpu(
    painter: &mut egui_wgpu::winit::Painter,
    event_loop: &ActiveEventLoop,
) -> crate::Result<()> {
    use std::sync::Arc;

    let attributes = winit::window::Window::default_attributes()
        .with_title("eframe renderer bootstrap")
        .with_inner_size(winit::dpi::PhysicalSize::new(1_u32, 1_u32))
        .with_visible(false)
        .with_active(false)
        .with_decorations(false)
        .with_resizable(false);
    let window = Arc::new(
        event_loop
            .create_window(attributes)
            .map_err(crate::Error::Winit)?,
    );
    exclude_from_window_menu(&window);

    let selected =
        pollster::block_on(painter.set_window(egui::ViewportId::ROOT, Some(Arc::clone(&window))));
    // Remove the bootstrap surface whether or not device selection succeeded, so no surface
    // (and no reference to the bootstrap window) outlives this function.
    let cleared = pollster::block_on(painter.set_window(egui::ViewportId::ROOT, None));
    drop(window);

    selected.map_err(crate::Error::Wgpu)?;
    cleared.map_err(crate::Error::Wgpu)?;
    debug_assert!(
        painter.render_state().is_some(),
        "selecting a device for a surface must create render state"
    );
    Ok(())
}

/// Creates a CGL display and picks a config for a windowless Glow renderer.
///
/// No helper window is needed on macOS, so the returned window is always `None`. The template is
/// used as given: if no config matches it, this is an error rather than a silently relaxed
/// template. Callers create the shared resource context and any surfaceless/pbuffer target.
#[cfg(feature = "glow")]
#[expect(unsafe_code)]
pub(super) fn glow_config(
    event_loop: &ActiveEventLoop,
    template: glutin::config::ConfigTemplateBuilder,
) -> crate::Result<(Option<winit::window::Window>, glutin::config::Config)> {
    use glutin::display::GlDisplay as _;
    use raw_window_handle::HasDisplayHandle as _;

    let raw_display = event_loop
        .display_handle()
        .map_err(|err| {
            crate::Error::UnsupportedConfiguration(format!("no display handle for CGL: {err}"))
        })?
        .as_raw();
    // SAFETY: the display handle comes from the live event loop, which outlives this call and
    // every GL object the caller creates from the returned config.
    let display = unsafe {
        glutin::display::Display::new(raw_display, glutin::display::DisplayApiPreference::Cgl)
    }
    .map_err(crate::Error::Glutin)?;

    let built = template.build();
    // SAFETY: the template names no native window, so no window must outlive the query.
    let config = unsafe { display.find_configs(built.clone()) }
        .map_err(crate::Error::Glutin)?
        .next();
    match config {
        Some(config) => Ok((None, config)),
        None => Err(crate::Error::NoGlutinConfigs(
            built,
            "no CGL config matches the windowless renderer template".into(),
        )),
    }
}

/// Keeps the private Metal bootstrap window out of the Window menu while it exists.
#[cfg(feature = "wgpu_no_default_features")]
#[expect(unsafe_code)]
fn exclude_from_window_menu(window: &winit::window::Window) {
    use raw_window_handle::{HasWindowHandle as _, RawWindowHandle};

    let Ok(handle) = window.window_handle() else {
        return;
    };
    let RawWindowHandle::AppKit(handle) = handle.as_raw() else {
        return;
    };
    // SAFETY: winit's AppKit handle points at the window's live content view, and this runs on
    // the main thread inside the event loop.
    let view = unsafe { &*handle.ns_view.as_ptr().cast::<objc2_app_kit::NSView>() };
    if let Some(ns_window) = view.window() {
        ns_window.setExcludedFromWindowsMenu(true);
    }
}
