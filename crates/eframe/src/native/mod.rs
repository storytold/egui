mod app_icon;
mod epi_integration;
mod event_loop_context;
pub mod run;

pub mod viewport_hooks;

#[cfg(target_os = "macos")]
pub(crate) mod macos;

/// File storage which can be used by native backends.
#[cfg(feature = "persistence")]
pub mod file_storage;

pub(crate) mod winit_integration;

mod windowless_root;

#[cfg(feature = "glow")]
mod glow_integration;

#[cfg(feature = "wgpu_no_default_features")]
mod wgpu_integration;

#[cfg(any(
    target_os = "linux",
    target_os = "dragonfly",
    target_os = "freebsd",
    target_os = "netbsd",
    target_os = "openbsd"
))]
#[cfg(any(feature = "wgpu_no_default_features", feature = "glow"))]
mod windowless_linux;
#[cfg(all(
    target_os = "macos",
    any(feature = "wgpu_no_default_features", feature = "glow")
))]
mod windowless_macos;
#[cfg(all(
    target_os = "windows",
    any(feature = "wgpu_no_default_features", feature = "glow")
))]
mod windowless_windows;
