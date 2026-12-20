//! Linux/BSD bootstrap for a windowless eframe root (Wayland only).
//!
//! On Wayland every winit window is an `xdg_toplevel` from the moment it is created, and
//! `set_visible` cannot hide it, so a renderer may not use a scratch window: the shell could list
//! it, and it would take the launcher's activation token. Both renderers are therefore set up from
//! the event loop's `wl_display` alone, before the app exists and before any document window:
//!
//! - wgpu: the device is created with no surface ([`init_wgpu`]); each document window is attached
//!   with a compatibility check ([`attach_wgpu_window`]).
//! - Glow: an EGL display and config are chosen with no window ([`glow_config`]); the shared
//!   context is bound with no surface (`EGL_KHR_surfaceless_context`, [`make_current_surfaceless`]).
//!
//! X11 and `XWayland` are rejected explicitly. Nothing here changes the display server, renderer,
//! backend or adapter the caller configured, and nothing falls back to another strategy.

use raw_window_handle::{HasDisplayHandle as _, RawDisplayHandle};
use winit::event_loop::ActiveEventLoop;

/// The error for a session or driver this bootstrap does not support.
fn unsupported(reason: &str) -> crate::Error {
    crate::Error::UnsupportedConfiguration(format!("windowless root: {reason}"))
}

/// Whether this is a display the windowless bootstrap supports: Wayland only.
fn is_supported_display(display: &RawDisplayHandle) -> bool {
    matches!(display, RawDisplayHandle::Wayland(_))
}

/// The event loop's Wayland display, or an error for any other session (X11, `XWayland`).
///
/// Decided from the backend winit actually connected to, never from environment variables.
fn wayland_display(event_loop: &ActiveEventLoop) -> crate::Result<RawDisplayHandle> {
    let display = event_loop
        .display_handle()
        .map_err(|err| unsupported(&format!("the event loop has no display handle: {err}")))?
        .as_raw();
    if is_supported_display(&display) {
        Ok(display)
    } else {
        Err(unsupported(
            "on Linux/BSD it requires a Wayland session; X11 and XWayland are not supported",
        ))
    }
}

// ----------------------------------------------------------------------------
// wgpu

/// The render target format for a device created before any surface exists.
///
/// Vulkan: every Wayland compositor accepts `ARGB8888` buffers, which Vulkan's Wayland WSI
/// exposes as `B8G8R8A8`. wgpu's GL backend offers RGBA surface formats only.
/// [`attach_wgpu_window`] verifies the choice against each real window.
#[cfg(feature = "wgpu_no_default_features")]
fn wgpu_target_format(adapter: &egui_wgpu::wgpu::AdapterInfo) -> egui_wgpu::wgpu::TextureFormat {
    target_format_for_backend(adapter.backend)
}

#[cfg(feature = "wgpu_no_default_features")]
fn target_format_for_backend(backend: egui_wgpu::wgpu::Backend) -> egui_wgpu::wgpu::TextureFormat {
    use egui_wgpu::wgpu::{Backend, TextureFormat};
    match backend {
        Backend::Gl => TextureFormat::Rgba8Unorm,
        _ => TextureFormat::Bgra8Unorm,
    }
}

/// Prepares the wgpu device for a windowless root, creating no window and no surface.
///
/// Uses the painter's configured instance (including the event loop's display handle),
/// backends, power preference and adapter selector unchanged.
#[cfg(feature = "wgpu_no_default_features")]
pub(super) fn init_wgpu(
    painter: &mut egui_wgpu::winit::Painter,
    event_loop: &ActiveEventLoop,
) -> crate::Result<()> {
    wayland_display(event_loop)?;
    pollster::block_on(painter.init_render_state_without_surface(wgpu_target_format))?;
    if let Some(render_state) = painter.render_state() {
        let info = render_state.adapter.get_info();
        log::debug!(
            "windowless root: surface-free wgpu device on {:?} {:?} ({}), target {:?}",
            info.backend,
            info.device_type,
            info.name,
            render_state.target_format
        );
    }
    Ok(())
}

/// Attaches a document window to the surface-free device, checking compatibility first.
///
/// Returns an error for that document, rather than a panic, when the chosen adapter cannot
/// present to the window in the chosen format; nothing is kept for `viewport_id` then.
#[cfg(feature = "wgpu_no_default_features")]
pub(super) fn attach_wgpu_window(
    painter: &mut egui_wgpu::winit::Painter,
    viewport_id: egui::ViewportId,
    window: &std::sync::Arc<winit::window::Window>,
) -> crate::Result<()> {
    pollster::block_on(painter.set_window_checked(viewport_id, std::sync::Arc::clone(window)))
        .map_err(crate::Error::from)
}

// ----------------------------------------------------------------------------
// Glow

/// The EGL display extension that lets the shared context be current with no surface.
#[cfg(feature = "glow")]
const SURFACELESS_EXTENSION: &str = "EGL_KHR_surfaceless_context";

/// Creates an EGL display from the event loop's Wayland connection and chooses a config,
/// without any window. Returns no helper window.
///
/// Requires `EGL_KHR_surfaceless_context`: the controller keeps the shared context current with
/// no surface between document frames. The config is chosen like eframe's windowed path (the
/// first config matching the caller's template), restricted to window surfaces.
#[cfg(feature = "glow")]
#[expect(unsafe_code)]
pub(super) fn glow_config(
    event_loop: &ActiveEventLoop,
    template: glutin::config::ConfigTemplateBuilder,
) -> crate::Result<(Option<winit::window::Window>, glutin::config::Config)> {
    use glutin::display::{
        Display, DisplayApiPreference, GetDisplayExtensions as _, GlDisplay as _,
    };

    let raw_display = wayland_display(event_loop)?;
    // SAFETY: the Wayland connection belongs to the event loop, which outlives all GL objects.
    let display = unsafe { Display::new(raw_display, DisplayApiPreference::Egl)? };
    #[allow(
        clippy::allow_attributes,
        unreachable_patterns,
        clippy::match_wildcard_for_single_variants,
        reason = "glutin enables different display backends per target and feature set"
    )]
    let surfaceless = match &display {
        Display::Egl(egl) => egl.extensions().contains(SURFACELESS_EXTENSION),
        _ => false,
    };
    log::debug!(
        "windowless root: EGL display {}; {SURFACELESS_EXTENSION}={surfaceless}",
        display.version_string()
    );
    if !surfaceless {
        return Err(unsupported(
            "Glow on Wayland requires the EGL_KHR_surfaceless_context extension",
        ));
    }

    let template = template.with_surface_type(glutin::config::ConfigSurfaceTypes::WINDOW);
    // SAFETY: the template names no native window.
    let config = unsafe { display.find_configs(template.clone().build()) }
        .map_err(|err| crate::Error::NoGlutinConfigs(template.clone().build(), Box::new(err)))?
        .next()
        .ok_or_else(|| {
            crate::Error::NoGlutinConfigs(
                template.build(),
                "no EGL config for a windowless root".into(),
            )
        })?;
    Ok((None, config))
}

/// Makes the shared context current with no draw or read surface.
///
/// For the controller's passes between document frames. An OpenGL ES context also needs
/// `GL_OES_surfaceless_context`; without it EGL refuses with `EGL_BAD_MATCH`, which is returned
/// as an error, never replaced by another target.
#[cfg(feature = "glow")]
pub(super) fn make_current_surfaceless(
    current: &mut Option<glutin::context::PossiblyCurrentContext>,
    not_current: &mut Option<glutin::context::NotCurrentContext>,
) -> crate::Result<()> {
    use glutin::context::{NotCurrentContext, PossiblyCurrentContext};

    let not_egl = || unsupported("Glow on Wayland requires an EGL context");
    if let Some(context) = current.as_ref() {
        #[allow(
            clippy::allow_attributes,
            unreachable_patterns,
            clippy::match_wildcard_for_single_variants,
            reason = "glutin enables different display backends per target and feature set"
        )]
        match context {
            PossiblyCurrentContext::Egl(context) => context.make_current_surfaceless()?,
            _ => return Err(not_egl()),
        }
    } else if let Some(context) = not_current.take() {
        #[allow(
            clippy::allow_attributes,
            unreachable_patterns,
            clippy::match_wildcard_for_single_variants,
            reason = "glutin enables different display backends per target and feature set"
        )]
        let context = match context {
            NotCurrentContext::Egl(context) => context.make_current_surfaceless()?,
            other => {
                *not_current = Some(other);
                return Err(not_egl());
            }
        };
        *current = Some(PossiblyCurrentContext::Egl(context));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_wayland_displays_are_supported() {
        let wayland = raw_window_handle::WaylandDisplayHandle::new(core::ptr::NonNull::dangling());
        assert!(is_supported_display(&RawDisplayHandle::Wayland(wayland)));
        let xlib = raw_window_handle::XlibDisplayHandle::new(None, 0);
        assert!(!is_supported_display(&RawDisplayHandle::Xlib(xlib)));
        let xcb = raw_window_handle::XcbDisplayHandle::new(None, 0);
        assert!(!is_supported_display(&RawDisplayHandle::Xcb(xcb)));
    }

    #[cfg(feature = "wgpu_no_default_features")]
    #[test]
    fn target_format_matches_the_backend() {
        use egui_wgpu::wgpu::{Backend, TextureFormat};
        assert_eq!(
            target_format_for_backend(Backend::Vulkan),
            TextureFormat::Bgra8Unorm
        );
        assert_eq!(
            target_format_for_backend(Backend::Gl),
            TextureFormat::Rgba8Unorm
        );
    }
}
