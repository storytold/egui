//! Private graphics bootstrap for the Windows windowless controller.

use raw_window_handle::{HasWindowHandle as _, RawWindowHandle, Win32WindowHandle};
use windows_sys::Win32::{
    Foundation::{GetLastError, SetLastError},
    UI::WindowsAndMessaging::{
        GWL_EXSTYLE, GetWindowLongW, SetWindowLongW, WS_EX_APPWINDOW, WS_EX_NOACTIVATE,
        WS_EX_TOOLWINDOW,
    },
};
use winit::{
    dpi::PhysicalSize, event_loop::ActiveEventLoop,
    platform::windows::WindowAttributesExtWindows as _, window::Window,
};

fn win32_handle(window: &Window) -> crate::Result<Win32WindowHandle> {
    match window.window_handle().map(|handle| handle.as_raw()) {
        Ok(RawWindowHandle::Win32(handle)) => Ok(handle),
        Ok(_) => Err(crate::Error::UnsupportedConfiguration(
            "Windows renderer bootstrap did not provide an HWND".to_owned(),
        )),
        Err(error) => Err(crate::Error::UnsupportedConfiguration(format!(
            "could not read the Windows renderer bootstrap handle: {error}"
        ))),
    }
}

/// Private helper only: never registered in eframe's viewport or activation maps and never shown.
#[expect(unsafe_code)]
fn bootstrap_window(event_loop: &ActiveEventLoop, title: &str) -> crate::Result<Window> {
    let window = event_loop.create_window(
        Window::default_attributes()
            .with_title(title)
            .with_inner_size(PhysicalSize::new(1_u32, 1_u32))
            .with_visible(false)
            .with_active(false)
            .with_decorations(false)
            .with_skip_taskbar(true),
    )?;
    let hwnd = win32_handle(&window)?.hwnd.get() as _;
    // `with_active(false)` controls the initial show policy, not the HWND's eligibility for
    // activation later. Keep the helper a non-activating tool window regardless of the driver.
    // SAFETY: this is our newly created, still-live HWND on the current event-loop thread.
    let result = unsafe {
        SetLastError(0);
        let style = GetWindowLongW(hwnd, GWL_EXSTYLE);
        if style == 0 && GetLastError() != 0 {
            Err(std::io::Error::last_os_error())
        } else {
            let excluded = (style | WS_EX_NOACTIVATE as i32 | WS_EX_TOOLWINDOW as i32)
                & !(WS_EX_APPWINDOW as i32);
            SetLastError(0);
            if SetWindowLongW(hwnd, GWL_EXSTYLE, excluded) == 0 && GetLastError() != 0 {
                Err(std::io::Error::last_os_error())
            } else {
                Ok(())
            }
        }
    };
    result.map_err(|error| {
        crate::Error::UnsupportedConfiguration(format!(
            "could not exclude the Windows renderer bootstrap from activation: {error}"
        ))
    })?;
    Ok(window)
}

/// Initializes the fresh painter against a surface compatible with its existing adapter policy.
/// The renderer/device stay alive; the scratch surface and its textures/HWND do not.
#[cfg(feature = "wgpu_no_default_features")]
pub(super) fn init_wgpu(
    painter: &mut egui_wgpu::winit::Painter,
    event_loop: &ActiveEventLoop,
) -> crate::Result<()> {
    let window = std::sync::Arc::new(bootstrap_window(event_loop, "eframe renderer bootstrap")?);
    pollster::block_on(painter.set_window(egui::ViewportId::ROOT, Some(window)))?;
    // The painter is fresh: there are no document surfaces or per-viewport textures to preserve.
    // The surface owns the scratch Window; collecting it drops the HWND before app creation.
    painter.gc_viewports(&egui::ViewportIdSet::default());
    Ok(())
}

/// Selects WGL with a single config that supports document windows and the controller pbuffer.
/// The caller must drop the returned bootstrap window after *all* related GL resources and config
/// clones: the WGL config retains its HDC. The bootstrap is not the logical root.
#[cfg(feature = "glow")]
#[expect(unsafe_code)]
pub(super) fn glow_config(
    event_loop: &ActiveEventLoop,
    template: glutin::config::ConfigTemplateBuilder,
) -> crate::Result<(Option<Window>, glutin::config::Config)> {
    use glutin::{
        config::ConfigSurfaceTypes,
        display::{Display, DisplayApiPreference, GetDisplayExtensions as _, GlDisplay as _},
    };
    use raw_window_handle::HasDisplayHandle as _;

    let window = bootstrap_window(event_loop, "eframe WGL bootstrap")?;
    let handle = win32_handle(&window)?;
    if handle.hinstance.is_none() {
        return Err(crate::Error::UnsupportedConfiguration(
            "WGL renderer bootstrap needs an HWND with a module handle".to_owned(),
        ));
    }
    let raw_window = RawWindowHandle::Win32(handle);
    let raw_display = event_loop.display_handle().map_err(|error| {
        crate::Error::UnsupportedConfiguration(format!("could not read the WGL display: {error}"))
    })?;
    // SAFETY: event loop and HWND are alive and this function transfers the HWND to the caller
    // alongside the selected config. WGL needs the same live bootstrap HDC through cleanup.
    let display = unsafe {
        Display::new(
            raw_display.as_raw(),
            DisplayApiPreference::Wgl(Some(raw_window)),
        )?
    };
    let Display::Wgl(wgl_display) = &display else {
        return Err(crate::Error::UnsupportedConfiguration(
            "windowless Glow on Windows requires WGL".to_owned(),
        ));
    };
    let extensions = wgl_display.extensions();
    if !extensions.contains("WGL_ARB_pixel_format") || !extensions.contains("WGL_ARB_pbuffer") {
        return Err(crate::Error::UnsupportedConfiguration(
            "windowless Glow requires WGL_ARB_pixel_format and WGL_ARB_pbuffer".to_owned(),
        ));
    }
    let required = ConfigSurfaceTypes::WINDOW | ConfigSurfaceTypes::PBUFFER;
    let template = template
        .compatible_with_native_window(raw_window)
        .with_surface_type(required)
        .build();
    // The WGL ARB query enforces both surface bits. glutin 0.32.3's WGL
    // `config_surface_types()` does not report PBUFFER, even for an ARB match.
    // SAFETY: the template references the still-live bootstrap HWND above.
    let config = unsafe { display.find_configs(template)? }
        .next()
        .ok_or_else(|| {
            crate::Error::UnsupportedConfiguration(
                "no WGL pixel format supports both a window and a pbuffer".to_owned(),
            )
        })?;
    log::debug!("Selected a WGL window+pbuffer config for the windowless Glow controller");
    Ok((Some(window), config))
}
