use core::time::Duration;
use std::time::Instant;

use winit::{
    application::ApplicationHandler,
    error::EventLoopError,
    event_loop::{ActiveEventLoop, ControlFlow, EventLoop},
    window::WindowId,
};

use ahash::HashMap;

use super::winit_integration::{UserEvent, WinitApp};
use crate::{
    Result, epi,
    native::{
        event_loop_context,
        winit_integration::{EventResult, PassMode, is_invisible_or_minimized},
    },
};

/// Minimum interval between repaints for invisible windows.
///
/// On Windows, invisible windows don't receive `RedrawRequested` events,
/// so we throttle their repaints to avoid busy-looping while still
/// processing viewport commands like `Visible(true)`.
/// See <https://github.com/emilk/egui/issues/7776>.
const INVISIBLE_WINDOW_REPAINT_INTERVAL: Duration = Duration::from_millis(100);

/// How long to wait for a requested `RedrawRequested` before running the app logic anyway.
///
/// On Wayland, `RedrawRequested` waits for the compositor's frame callback, and compositors
/// may withhold those from a window that isn't shown (e.g. one covered by a fullscreen window),
/// without telling us that it is occluded. Nothing we paint would be shown, and presenting could
/// block, so until the compositor asks for a frame again we only run [`crate::App::logic`].
/// See <https://github.com/emilk/egui/issues/5136>.
const MISSED_REDRAW_TIMEOUT: Duration = Duration::from_millis(250);

// ----------------------------------------------------------------------------
fn create_event_loop(native_options: &mut epi::NativeOptions) -> Result<EventLoop<UserEvent>> {
    #[cfg(target_os = "android")]
    use winit::platform::android::EventLoopBuilderExtAndroid as _;

    profiling::function_scope!();
    let mut builder = winit::event_loop::EventLoop::with_user_event();

    #[cfg(target_os = "android")]
    let mut builder =
        builder.with_android_app(native_options.android_app.take().ok_or_else(|| {
            crate::Error::AppCreation(Box::from(
                "`NativeOptions` is missing required `android_app`",
            ))
        })?);

    if let Some(hook) = core::mem::take(&mut native_options.event_loop_builder) {
        hook(&mut builder);
    }

    profiling::scope!("EventLoopBuilder::build");
    Ok(builder.build()?)
}

/// Access a thread-local event loop.
///
/// We reuse the event-loop so we can support closing and opening an eframe window
/// multiple times. This is just a limitation of winit.
#[cfg(not(target_os = "ios"))]
fn with_event_loop<R>(
    mut native_options: epi::NativeOptions,
    f: impl FnOnce(&mut EventLoop<UserEvent>, epi::NativeOptions) -> R,
) -> Result<R> {
    thread_local!(static EVENT_LOOP: core::cell::RefCell<Option<EventLoop<UserEvent>>> = const { core::cell::RefCell::new(None) });

    EVENT_LOOP.with(|event_loop| {
        // Since we want to reference NativeOptions when creating the EventLoop we can't
        // do that as part of the lazy thread local storage initialization and so we instead
        // create the event loop lazily here
        let mut event_loop_lock = event_loop.borrow_mut();
        let event_loop = if let Some(event_loop) = &mut *event_loop_lock {
            event_loop
        } else {
            event_loop_lock.insert(create_event_loop(&mut native_options)?)
        };
        Ok(f(event_loop, native_options))
    })
}

/// Wraps a [`WinitApp`] to implement [`ApplicationHandler`]. This handles redrawing, exit states, and
/// some events, but otherwise forwards events to the [`WinitApp`].
struct WinitAppWrapper<T: WinitApp> {
    windows_next_repaint_times: HashMap<WindowId, Instant>,

    /// Windows we asked to redraw, and when to give up waiting for their `RedrawRequested`.
    windows_redraw_deadlines: HashMap<WindowId, Instant>,
    logical_root_deadline: super::windowless_root::RootDeadline,

    /// Windows a `RepaintNow` just painted (a resize, on Windows) and the inner size they were painted at, until their
    /// next event: the `RedrawRequested` of the `WM_PAINT` that follows shows nothing new.
    windows_painted_now: HashMap<WindowId, winit::dpi::PhysicalSize<u32>>,

    winit_app: T,
    return_result: Result<(), crate::Error>,
    run_and_return: bool,
}

impl<T: WinitApp> WinitAppWrapper<T> {
    fn new(winit_app: T, run_and_return: bool) -> Self {
        Self {
            windows_next_repaint_times: HashMap::default(),
            windows_redraw_deadlines: HashMap::default(),
            logical_root_deadline: Default::default(),
            windows_painted_now: HashMap::default(),
            winit_app,
            return_result: Ok(()),
            run_and_return,
        }
    }

    /// Logs an error that ends the run, and keeps it if it is the first one: later errors, from
    /// events handled before the event loop stops, can follow from it.
    fn record_error(&mut self, err: crate::Error) {
        log::error!("Exiting because of error: {err}");
        if self.return_result.is_ok() {
            self.return_result = Err(err);
        }
    }

    /// The error of a run whose event loop failed with `err`: the eframe error that came before it,
    /// if there is one, otherwise `err`.
    fn event_loop_error(self, err: EventLoopError) -> crate::Error {
        if let Err(first_error) = self.return_result {
            log::error!("winit event loop returned an error: {err}");
            first_error
        } else {
            err.into()
        }
    }

    /// The exit code of a process that ends with this run: 1 after an error, otherwise 0.
    fn exit_code(&self) -> i32 {
        i32::from(self.return_result.is_err())
    }

    fn handle_event_result(
        &mut self,
        event_loop: &ActiveEventLoop,
        event_result: Result<EventResult>,
    ) {
        self.handle_event_result_inner(
            event_loop,
            event_result,
            #[cfg(target_os = "windows")]
            false,
        );
    }

    fn handle_event_result_inner(
        &mut self,
        event_loop: &ActiveEventLoop,
        event_result: Result<EventResult>,
        #[cfg(target_os = "windows")] native_repaint: bool,
    ) {
        let mut exit = false;
        let mut save = false;

        log::trace!("event_result: {event_result:?}");

        let mut event_result = event_result;

        if cfg!(target_os = "windows")
            && let Ok(EventResult::RepaintNow(window_id)) = event_result
        {
            log::trace!("RepaintNow of {window_id:?}");
            let painted_at = Instant::now();
            // Fix flickering on Windows, see https://github.com/emilk/egui/pull/2280
            event_result = self
                .winit_app
                .run_ui_and_paint(event_loop, window_id, PassMode::Full);
            // That paint was the window's repaint, and any repaint that was due by then: leave
            // none of those behind, or `check_redraw_requests` paints the window a second time
            // with no new input (twice per `WM_SIZE` while the window is resized). A repaint
            // scheduled for later stays; one the paint asks for comes back in its result or
            // through the repaint callback.
            if self
                .windows_next_repaint_times
                .get(&window_id)
                .is_some_and(|due| *due <= painted_at)
            {
                self.windows_next_repaint_times.remove(&window_id);
            }
            if let Some(window) = self.winit_app.window(window_id) {
                self.windows_painted_now
                    .insert(window_id, window.inner_size());
            }
        }

        #[cfg(target_os = "windows")]
        if native_repaint {
            event_result = paint_due_logical_root_from_native_callback(
                event_result,
                &mut self.logical_root_deadline,
                Instant::now(),
                || self.winit_app.run_logical_root(event_loop, PassMode::Full),
            );
        }

        let combined_result = event_result.map(|event_result| match event_result {
            EventResult::Wait => {
                event_loop.set_control_flow(ControlFlow::Wait);
                event_result
            }
            EventResult::RepaintNow(window_id) => {
                log::trace!("RepaintNow of {window_id:?}");
                self.windows_next_repaint_times
                    .insert(window_id, Instant::now());
                event_result
            }
            EventResult::RepaintNext(window_id) => {
                log::trace!("RepaintNext of {window_id:?}");
                self.windows_next_repaint_times
                    .insert(window_id, Instant::now());
                event_result
            }
            EventResult::RepaintAt(window_id, repaint_time) => {
                self.windows_next_repaint_times.insert(
                    window_id,
                    self.windows_next_repaint_times
                        .get(&window_id)
                        .map_or(repaint_time, |last| (*last).min(repaint_time)),
                );
                event_result
            }
            EventResult::RepaintLogicalRootAt(when, mode) => {
                self.logical_root_deadline.schedule(when, mode);
                event_result
            }
            EventResult::CloseLogicalRoot => {
                self.winit_app.save_and_destroy();
                exit = true;
                event_result
            }
            EventResult::Save => {
                save = true;
                event_result
            }
            EventResult::Exit => {
                exit = true;
                event_result
            }
            EventResult::CloseRequested => {
                // The windows need to be dropped whilst the event loop is running to allow for proper cleanup.
                self.winit_app.save_and_destroy();
                event_result
            }
        });

        if let Err(err) = combined_result {
            self.record_error(err);
            exit = true;
        }

        if save {
            log::debug!("Received an EventResult::Save - saving app state");
            self.winit_app.save();
        }

        if exit {
            if self.run_and_return {
                log::debug!("Asking to exit event loop…");
                event_loop.exit();
            } else {
                log::debug!("Quitting - saving app state…");
                self.winit_app.save_and_destroy();

                let code = self.exit_code();
                log::debug!("Exiting with return code {code}");

                std::process::exit(code);
            }
        }

        self.check_redraw_requests(event_loop);
    }

    /// Paints `window_id` for its `RedrawRequested`, unless it is the system's repaint (`WM_PAINT`) of a window a
    /// `RepaintNow` just painted at this size, with nothing asked or due and no event since: the window already shows
    /// that frame, and painting it again would run the app twice for every `WM_SIZE` of a resize.
    fn redraw(&mut self, event_loop: &ActiveEventLoop, window_id: WindowId) -> Result<EventResult> {
        let asked = self.windows_redraw_deadlines.remove(&window_id).is_some();
        let painted_at = self.windows_painted_now.remove(&window_id);
        let due = self
            .windows_next_repaint_times
            .get(&window_id)
            .is_some_and(|due| *due <= Instant::now());
        let size = self
            .winit_app
            .window(window_id)
            .map(|window| window.inner_size());
        if !asked && !due && painted_at.is_some() && painted_at == size {
            #[cfg(target_os = "windows")]
            return Ok(after_skipping_document_redraw(
                &self.logical_root_deadline,
                Instant::now(),
            ));
            #[cfg(not(target_os = "windows"))]
            return Ok(EventResult::Wait);
        }
        let result = self
            .winit_app
            .run_ui_and_paint(event_loop, window_id, PassMode::Full);
        // A window only its parent paints (an immediate viewport) asks for that paint at once
        // while macOS resizes it: it runs now, inside the resize.
        #[cfg(target_os = "macos")]
        if let Ok(EventResult::RepaintNow(parent)) = result
            && parent != window_id
        {
            return self
                .winit_app
                .run_ui_and_paint(event_loop, parent, PassMode::Full);
        }
        result
    }

    fn check_redraw_requests(&mut self, event_loop: &ActiveEventLoop) {
        let now = Instant::now();

        let replaced = self.winit_app.take_replaced_windows();
        if !replaced.is_empty() {
            carry_over_repaints(
                &mut self.windows_next_repaint_times,
                &mut self.windows_redraw_deadlines,
                &replaced,
                now,
            );
            for (old, _) in &replaced {
                self.windows_painted_now.remove(old);
            }
        }

        let mut invisible_window_ids = Vec::new();

        self.windows_next_repaint_times
            .retain(|window_id, repaint_time| {
                if now < *repaint_time {
                    return true; // not yet ready
                }

                if let Some(window) = self.winit_app.window(*window_id) {
                    // On Windows, invisible windows don't receive RedrawRequested
                    // events, so pending viewport commands (e.g. Visible(true)) would
                    // never be processed. We collect these windows to paint them
                    // directly below.
                    // See: https://github.com/emilk/egui/issues/5229
                    if is_invisible_or_minimized(&window) {
                        invisible_window_ids.push(*window_id);
                    } else {
                        log::trace!("request_redraw for {window_id:?}");
                        // Don't switch to `ControlFlow::Poll` here. `request_redraw`
                        // is enough to wake the event loop, and on Wayland the
                        // `RedrawRequested` event is only delivered once the
                        // compositor sends a frame callback. Polling in the meantime
                        // busy-loops a whole CPU core.
                        // See https://github.com/emilk/egui/issues/8326.
                        window.request_redraw();
                        self.windows_redraw_deadlines
                            .entry(*window_id)
                            .or_insert(now + MISSED_REDRAW_TIMEOUT);
                    }
                } else {
                    log::trace!("No window found for {window_id:?}");
                }
                false
            });

        // Paint invisible windows directly, since they won't receive
        // RedrawRequested events on Windows. This ensures that viewport
        // commands like Visible(true) are still processed.
        for window_id in &invisible_window_ids {
            let event_result =
                self.winit_app
                    .run_ui_and_paint(event_loop, *window_id, PassMode::Full);
            self.handle_event_result(event_loop, event_result);
        }

        // Throttle any already-scheduled repaints for invisible windows
        // to avoid busy-looping. If no repaint was requested by the app,
        // the window will simply sleep.
        // See: https://github.com/emilk/egui/issues/7776
        if !invisible_window_ids.is_empty() {
            throttle_invisible_repaints(
                &mut self.windows_next_repaint_times,
                &invisible_window_ids,
                Instant::now() + INVISIBLE_WINDOW_REPAINT_INTERVAL,
            );
        }

        // Keep the app logic running for windows whose `RedrawRequested` is overdue,
        // e.g. because the compositor withholds frame callbacks from a hidden window.
        let overdue_window_ids: Vec<WindowId> = self
            .windows_redraw_deadlines
            .iter()
            .filter(|(_, deadline)| **deadline <= now)
            .map(|(window_id, _)| *window_id)
            .collect();
        for window_id in overdue_window_ids {
            // `handle_event_result` re-enters `check_redraw_requests`, which may already
            // have handled this window, so only run it if the deadline is still there:
            if self.windows_redraw_deadlines.remove(&window_id).is_some() {
                log::trace!("RedrawRequested is overdue for {window_id:?}: running logic only");
                let event_result =
                    self.winit_app
                        .run_ui_and_paint(event_loop, window_id, PassMode::LogicOnly);
                self.handle_event_result(event_loop, event_result);
            }
        }

        // Always set an explicit, sleeping control flow. Previously we only set
        // `WaitUntil` when a repaint was already scheduled, which meant that a
        // `ControlFlow::Poll` set earlier was never undone once the last timed
        // repaint had been consumed, leaving the loop spinning.
        // See https://github.com/emilk/egui/issues/8326.
        let window_repaint_times = core::iter::chain(
            self.windows_next_repaint_times.values(),
            self.windows_redraw_deadlines.values(),
        );
        let next_repaint_time = core::iter::chain(
            window_repaint_times.copied(),
            self.logical_root_deadline.next(),
        )
        .min();
        event_loop.set_control_flow(match next_repaint_time {
            Some(next_repaint_time) => ControlFlow::WaitUntil(next_repaint_time),
            None => ControlFlow::Wait,
        });
    }
}

impl<T: WinitApp> ApplicationHandler<UserEvent> for WinitAppWrapper<T> {
    fn suspended(&mut self, event_loop: &ActiveEventLoop) {
        profiling::scope!("Event::Suspended");

        event_loop_context::with_event_loop_context(event_loop, move || {
            let event_result = self.winit_app.suspended(event_loop);
            self.handle_event_result(event_loop, event_result);
        });
    }

    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        profiling::scope!("Event::Resumed");

        // Nb: Make sure this guard is dropped after this function returns.
        event_loop_context::with_event_loop_context(event_loop, move || {
            let event_result = self.winit_app.resumed(event_loop);
            self.handle_event_result(event_loop, event_result);
        });
    }

    fn exiting(&mut self, event_loop: &ActiveEventLoop) {
        // On Mac, Cmd-Q we get here and then `run_app_on_demand` doesn't return (despite its name),
        // so we need to save state now:
        log::debug!("Received Event::LoopExiting - saving app state…");
        event_loop_context::with_event_loop_context(event_loop, move || {
            self.winit_app.save_and_destroy();
        });
    }

    fn device_event(
        &mut self,
        event_loop: &ActiveEventLoop,
        device_id: winit::event::DeviceId,
        event: winit::event::DeviceEvent,
    ) {
        profiling::function_scope!(egui_winit::short_device_event_description(&event));

        // Nb: Make sure this guard is dropped after this function returns.
        event_loop_context::with_event_loop_context(event_loop, move || {
            let event_result = self.winit_app.device_event(event_loop, device_id, event);
            self.handle_event_result(event_loop, event_result);
        });
    }

    fn user_event(&mut self, event_loop: &ActiveEventLoop, event: UserEvent) {
        profiling::function_scope!(match &event {
            UserEvent::RequestRepaint { .. } => "UserEvent::RequestRepaint",
            #[cfg(feature = "accesskit")]
            UserEvent::AccessKitActionRequest(_) => "UserEvent::AccessKitActionRequest",
        });

        event_loop_context::with_event_loop_context(event_loop, move || {
            let event_result = match event {
                UserEvent::RequestRepaint {
                    when,
                    cumulative_pass_nr,
                    viewport_id,
                } => {
                    let current_pass_nr = self
                        .winit_app
                        .egui_ctx()
                        .map_or(0, |ctx| ctx.cumulative_pass_nr_for(viewport_id));
                    if current_pass_nr == cumulative_pass_nr
                        || current_pass_nr == cumulative_pass_nr + 1
                    {
                        log::trace!("UserEvent::RequestRepaint scheduling repaint at {when:?}");
                        if viewport_id == egui::ViewportId::ROOT
                            && self.winit_app.has_logical_root()
                        {
                            Ok(EventResult::RepaintLogicalRootAt(when, PassMode::Full))
                        } else if let Some(window_id) =
                            self.winit_app.window_id_from_viewport_id(viewport_id)
                        {
                            // Throttle repaints for invisible windows to prevent
                            // high CPU usage on Windows.
                            // See: https://github.com/emilk/egui/issues/7776
                            let when = if let Some(window) = self.winit_app.window(window_id)
                                && is_invisible_or_minimized(&window)
                            {
                                when.max(Instant::now() + INVISIBLE_WINDOW_REPAINT_INTERVAL)
                            } else {
                                when
                            };
                            Ok(EventResult::RepaintAt(window_id, when))
                        } else {
                            Ok(EventResult::Wait)
                        }
                    } else {
                        log::trace!("Got outdated UserEvent::RequestRepaint");
                        Ok(EventResult::Wait) // old request - we've already repainted
                    }
                }
                #[cfg(feature = "accesskit")]
                UserEvent::AccessKitActionRequest(request) => {
                    self.winit_app.on_accesskit_event(request)
                }
            };
            self.handle_event_result(event_loop, event_result);
        });
    }

    fn new_events(&mut self, event_loop: &ActiveEventLoop, cause: winit::event::StartCause) {
        if let winit::event::StartCause::ResumeTimeReached { .. } = cause {
            log::trace!("Woke up to check next_repaint_time");
        }

        self.check_redraw_requests(event_loop);
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        if let Some(mode) = self.logical_root_deadline.take_due(Instant::now()) {
            event_loop_context::with_event_loop_context(event_loop, || {
                let result = self.winit_app.run_logical_root(event_loop, mode);
                self.handle_event_result(event_loop, result);
            });
        }
    }

    fn window_event(
        &mut self,
        event_loop: &ActiveEventLoop,
        window_id: WindowId,
        event: winit::event::WindowEvent,
    ) {
        profiling::function_scope!(egui_winit::short_window_event_description(&event));

        // Nb: Make sure this guard is dropped after this function returns.
        event_loop_context::with_event_loop_context(event_loop, move || {
            #[cfg(target_os = "windows")]
            let native_repaint = matches!(
                event,
                winit::event::WindowEvent::Resized(_) | winit::event::WindowEvent::RedrawRequested
            );
            let event_result = if matches!(event, winit::event::WindowEvent::RedrawRequested) {
                self.redraw(event_loop, window_id)
            } else {
                self.windows_painted_now.remove(&window_id);
                self.winit_app.window_event(event_loop, window_id, event)
            };

            self.handle_event_result_inner(
                event_loop,
                event_result,
                #[cfg(target_os = "windows")]
                native_repaint,
            );
        });
    }
}

// Skipping an already-painted native document must not strand independently due root work
// in the native Windows resize loop, where `AboutToWait` cannot service it.
#[cfg(any(target_os = "windows", test))]
fn after_skipping_document_redraw(
    deadline: &super::windowless_root::RootDeadline,
    now: Instant,
) -> EventResult {
    deadline.due_full_at(now).map_or(EventResult::Wait, |when| {
        EventResult::RepaintLogicalRootAt(when, PassMode::Full)
    })
}

// During Windows' native move/size loop, WM_SIZE/WM_PAINT can call us but AboutToWait
// cannot. An immediate child has no native parent to repaint: run its logical root
// inline, after the renderer has handed off and released its borrow.
#[cfg(any(target_os = "windows", test))]
fn paint_due_logical_root_from_native_callback(
    event_result: Result<EventResult>,
    deadline: &mut super::windowless_root::RootDeadline,
    now: Instant,
    paint: impl FnOnce() -> Result<EventResult>,
) -> Result<EventResult> {
    match event_result {
        Ok(EventResult::RepaintLogicalRootAt(when, PassMode::Full)) if when <= now => {
            // The full pass also satisfies any already-due root logic. Don't insert an
            // immediate deadline first: that would overwrite a distinct future full pass.
            let _ = deadline.take_due(now);
            paint()
        }
        other => other,
    }
}

// ----------------------------------------------------------------------------

/// The documents a logical (windowless) root still publishes when its app has accepted quitting.
///
/// A renderer's teardown calls this once, after [`EventResult::CloseLogicalRoot`], while it
/// borrows its own state. A document is published once eframe reported its window through
/// [`crate::ViewportHooks::window_created`], which is exactly when it enters
/// `viewport_from_window`; rejected candidates never do, and pruned documents already left it
/// together with their `window_destroyed` call. Taking the entries out of that map makes a repeated
/// call return nothing, so each document is reported at most once. Returns nothing (and leaves the
/// map untouched) for an ordinary windowed root or a quit the app did not accept.
///
/// The documents come back in `viewport_order`; report them with [`notify_documents_destroyed`]
/// after releasing the renderer borrow.
#[cfg(any(feature = "glow", feature = "wgpu_no_default_features"))]
pub(super) fn take_quit_documents<W, S: core::hash::BuildHasher>(
    logical_root: bool,
    quit_accepted: bool,
    viewport_order: impl IntoIterator<Item = egui::ViewportId>,
    viewport_from_window: &mut std::collections::HashMap<W, egui::ViewportId, S>,
) -> Vec<egui::ViewportId> {
    if !logical_root || !quit_accepted {
        return Vec::new();
    }
    let mut published = std::collections::BTreeSet::new();
    viewport_from_window.retain(|_, id| {
        if *id == egui::ViewportId::ROOT {
            return true;
        }
        published.insert(*id);
        false
    });
    viewport_order
        .into_iter()
        .filter(|id| *id != egui::ViewportId::ROOT && published.contains(id))
        .collect()
}

/// Calls [`crate::ViewportHooks::window_destroyed`] for each document, in order.
///
/// Call with no renderer state borrowed, before the app's exit callbacks and before any document
/// window or surface is dropped, so hooks see the same order as an ordinary document close.
#[cfg(any(feature = "glow", feature = "wgpu_no_default_features"))]
pub(super) fn notify_documents_destroyed(documents: Vec<egui::ViewportId>) {
    for id in documents {
        super::viewport_hooks::with(|hooks| hooks.window_destroyed(id));
    }
}

/// Where eframe sends a native event from a window.
#[cfg(any(feature = "glow", feature = "wgpu_no_default_features"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum WindowRoute {
    /// To this viewport.
    Viewport(egui::ViewportId),

    /// Nowhere specific: eframe doesn't route this window.
    Unknown,

    /// Nowhere: an earlier window of a viewport whose window has since been dropped or replaced,
    /// as when a builder change recreates it. The app may still hold that window (see
    /// [`crate::ViewportHooks::window_attached`]), but its events must not reach the viewport.
    Retired,
}

/// Where a native event from `window_id` goes.
///
/// `current_window` gives a viewport's current window: `None` if the viewport is gone (its route
/// is then kept as before), `Some(None)` while it has no window.
#[cfg(any(feature = "glow", feature = "wgpu_no_default_features"))]
pub(super) fn window_route<S: core::hash::BuildHasher>(
    viewport_from_window: &std::collections::HashMap<WindowId, egui::ViewportId, S>,
    window_id: WindowId,
    current_window: impl FnOnce(egui::ViewportId) -> Option<Option<WindowId>>,
) -> WindowRoute {
    let Some(&viewport_id) = viewport_from_window.get(&window_id) else {
        return WindowRoute::Unknown;
    };
    match current_window(viewport_id) {
        Some(current) if current != Some(window_id) => WindowRoute::Retired,
        _ => WindowRoute::Viewport(viewport_id),
    }
}

/// Routes `window_id`, a viewport's newly installed window, to `viewport_id`.
///
/// Drops the routes of the viewport's earlier windows: until now they kept marking a viewport
/// whose window is being recreated as published. Each dropped window is recorded in `replaced`
/// with its replacement, so repaints already scheduled for it can move to the new window (see
/// [`carry_over_repaints`]). Returns the window's previous route.
#[cfg(any(feature = "glow", feature = "wgpu_no_default_features"))]
pub(super) fn route_window<S: core::hash::BuildHasher>(
    viewport_from_window: &mut std::collections::HashMap<WindowId, egui::ViewportId, S>,
    window_id: WindowId,
    viewport_id: egui::ViewportId,
    replaced: &mut Vec<(WindowId, WindowId)>,
) -> Option<egui::ViewportId> {
    let previous = viewport_from_window.insert(window_id, viewport_id);
    if previous != Some(viewport_id) {
        viewport_from_window.retain(|window, viewport| {
            let earlier = *viewport == viewport_id && *window != window_id;
            if earlier {
                replaced.push((*window, window_id));
            }
            !earlier
        });
    }
    previous
}

/// Delays any already-scheduled repaint for invisible windows to at least `earliest`, while
/// leaving later timers and windows with no scheduled repaint untouched.
///
/// See <https://github.com/emilk/egui/issues/7776>.
fn throttle_invisible_repaints<S: core::hash::BuildHasher>(
    repaint_times: &mut std::collections::HashMap<WindowId, Instant, S>,
    invisible_window_ids: &[WindowId],
    earliest: Instant,
) {
    for window_id in invisible_window_ids {
        repaint_times
            .entry(*window_id)
            .and_modify(|t| *t = (*t).max(earliest));
    }
}

/// Moves the repaints pending for each replaced window to its replacement.
///
/// A repaint scheduled for a viewport's window (say by `request_repaint_after`) is keyed by that
/// window. When a builder change recreates the window, the old one no longer routes anywhere, so
/// without this the repaint would be dropped, and the new window, hidden until its first paint,
/// could stay hidden. A scheduled time moves as it is, the earlier of two winning. A redraw
/// already requested from the old window (the `redraw_deadlines` watchdog) was never asked of the
/// new one, so it becomes a full repaint due `now` instead.
fn carry_over_repaints<S: core::hash::BuildHasher, T: core::hash::BuildHasher>(
    repaint_times: &mut std::collections::HashMap<WindowId, Instant, S>,
    redraw_deadlines: &mut std::collections::HashMap<WindowId, Instant, T>,
    replaced: &[(WindowId, WindowId)],
    now: Instant,
) {
    for &(old, new) in replaced {
        let mut due = repaint_times.remove(&old);
        if redraw_deadlines.remove(&old).is_some() {
            due = Some(due.map_or(now, |due| due.min(now)));
        }
        if let Some(due) = due {
            repaint_times
                .entry(new)
                .and_modify(|current| *current = (*current).min(due))
                .or_insert(due);
        }
    }
}

#[cfg(not(target_os = "ios"))]
fn run_and_return(event_loop: &mut EventLoop<UserEvent>, winit_app: impl WinitApp) -> Result {
    use winit::platform::run_on_demand::EventLoopExtRunOnDemand as _;

    log::trace!("Entering the winit event loop (run_app_on_demand)…");

    let mut app = WinitAppWrapper::new(winit_app, true);
    if let Err(err) = event_loop.run_app_on_demand(&mut app) {
        return Err(app.event_loop_error(err));
    }
    log::debug!("eframe window closed");
    app.return_result
}

fn run_and_exit(event_loop: EventLoop<UserEvent>, winit_app: impl WinitApp) -> Result {
    log::trace!("Entering the winit event loop (run_app)…");

    // When to repaint what window
    let mut app = WinitAppWrapper::new(winit_app, false);
    event_loop
        .run_app(&mut app)
        .map_err(|err| app.event_loop_error(err))?;

    log::debug!("winit event loop unexpectedly returned");
    Ok(())
}

// ----------------------------------------------------------------------------

#[cfg(feature = "glow")]
pub fn run_glow(
    app_name: &str,
    mut native_options: epi::NativeOptions,
    egui_ctx: Option<egui::Context>,
    app_creator: epi::AppCreator<'_>,
) -> Result {
    use super::glow_integration::GlowWinitApp;

    #[cfg(not(target_os = "ios"))]
    if native_options.run_and_return {
        return with_event_loop(native_options, |event_loop, native_options| {
            let glow_eframe =
                GlowWinitApp::new(event_loop, app_name, native_options, egui_ctx, app_creator);
            run_and_return(event_loop, glow_eframe)
        })?;
    }

    let event_loop = create_event_loop(&mut native_options)?;
    let glow_eframe =
        GlowWinitApp::new(&event_loop, app_name, native_options, egui_ctx, app_creator);
    run_and_exit(event_loop, glow_eframe)
}

#[cfg(feature = "glow")]
pub fn create_glow<'a>(
    app_name: &str,
    native_options: epi::NativeOptions,
    app_creator: epi::AppCreator<'a>,
    event_loop: &EventLoop<UserEvent>,
) -> impl EframeHandler + 'a {
    use super::glow_integration::GlowWinitApp;

    let glow_eframe = GlowWinitApp::new(event_loop, app_name, native_options, None, app_creator);
    WinitAppWrapper::new(glow_eframe, true)
}

// ----------------------------------------------------------------------------

#[cfg(feature = "wgpu_no_default_features")]
pub fn run_wgpu(
    app_name: &str,
    mut native_options: epi::NativeOptions,
    egui_ctx: Option<egui::Context>,
    app_creator: epi::AppCreator<'_>,
) -> Result {
    use super::wgpu_integration::WgpuWinitApp;

    #[cfg(not(target_os = "ios"))]
    if native_options.run_and_return {
        return with_event_loop(native_options, |event_loop, native_options| {
            let wgpu_eframe =
                WgpuWinitApp::new(event_loop, app_name, native_options, egui_ctx, app_creator);
            run_and_return(event_loop, wgpu_eframe)
        })?;
    }

    let event_loop = create_event_loop(&mut native_options)?;
    let wgpu_eframe =
        WgpuWinitApp::new(&event_loop, app_name, native_options, egui_ctx, app_creator);
    run_and_exit(event_loop, wgpu_eframe)
}

#[cfg(feature = "wgpu_no_default_features")]
pub fn create_wgpu<'a>(
    app_name: &str,
    native_options: epi::NativeOptions,
    app_creator: epi::AppCreator<'a>,
    event_loop: &EventLoop<UserEvent>,
) -> impl EframeHandler + 'a {
    use super::wgpu_integration::WgpuWinitApp;

    let wgpu_eframe = WgpuWinitApp::new(event_loop, app_name, native_options, None, app_creator);
    WinitAppWrapper::new(wgpu_eframe, true)
}

// ----------------------------------------------------------------------------

/// What [`EframeWinitApplication`] needs of the application it runs.
pub trait EframeHandler: ApplicationHandler<UserEvent> {
    /// Takes the error that ended the run, if there is one.
    fn take_error(&mut self) -> Option<crate::Error>;
}

impl<T: WinitApp> EframeHandler for WinitAppWrapper<T> {
    fn take_error(&mut self) -> Option<crate::Error> {
        core::mem::replace(&mut self.return_result, Ok(())).err()
    }
}

/// A proxy to the eframe application that implements [`ApplicationHandler`].
///
/// This can be run directly on your own [`EventLoop`] by itself or with other
/// windows you manage outside of eframe.
///
/// An eframe error, such as a window or a renderer that could not be created, makes the event
/// loop exit (except on iOS, where it cannot exit). The event loop itself does not report the
/// error: [`Self::take_error`] returns it.
pub struct EframeWinitApplication<'a> {
    wrapper: Box<dyn EframeHandler + 'a>,
    control_flow: ControlFlow,
}

impl ApplicationHandler<UserEvent> for EframeWinitApplication<'_> {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        self.wrapper.resumed(event_loop);
    }

    fn window_event(
        &mut self,
        event_loop: &ActiveEventLoop,
        window_id: winit::window::WindowId,
        event: winit::event::WindowEvent,
    ) {
        self.wrapper.window_event(event_loop, window_id, event);
    }

    fn new_events(&mut self, event_loop: &ActiveEventLoop, cause: winit::event::StartCause) {
        self.wrapper.new_events(event_loop, cause);
    }

    fn user_event(&mut self, event_loop: &ActiveEventLoop, event: UserEvent) {
        self.wrapper.user_event(event_loop, event);
    }

    fn device_event(
        &mut self,
        event_loop: &ActiveEventLoop,
        device_id: winit::event::DeviceId,
        event: winit::event::DeviceEvent,
    ) {
        self.wrapper.device_event(event_loop, device_id, event);
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        self.wrapper.about_to_wait(event_loop);
        self.control_flow = event_loop.control_flow();
    }

    fn suspended(&mut self, event_loop: &ActiveEventLoop) {
        self.wrapper.suspended(event_loop);
    }

    fn exiting(&mut self, event_loop: &ActiveEventLoop) {
        self.wrapper.exiting(event_loop);
    }

    fn memory_warning(&mut self, event_loop: &ActiveEventLoop) {
        self.wrapper.memory_warning(event_loop);
    }
}

impl<'a> EframeWinitApplication<'a> {
    pub(crate) fn new<T: EframeHandler + 'a>(app: T) -> Self {
        Self {
            wrapper: Box::new(app),
            control_flow: ControlFlow::default(),
        }
    }

    /// Takes the eframe error that ended the run.
    ///
    /// Call it after the event loop has returned, or after `pump_eframe_app` has returned
    /// `EframePumpStatus::Exit`. The exit code there is 0 also after an eframe error.
    ///
    /// On iOS the event loop does not return. There, an [`ApplicationHandler`] of your own that
    /// forwards the events to this application can call it after each event.
    ///
    /// Returns `None` when the run ended without an eframe error, and when the error was already
    /// taken. If there were several errors since the last call, this is the first one; all of them
    /// are logged.
    ///
    /// Errors of the event loop itself are not included: the event loop returns them, or
    /// `pump_eframe_app` returns an exit code other than 0.
    pub fn take_error(&mut self) -> Option<crate::Error> {
        self.wrapper.take_error()
    }

    /// Pump the `EventLoop` to check for and dispatch pending events to this application.
    ///
    /// Returns either the exit code for the application or the final state of the [`ControlFlow`]
    /// after all events have been dispatched in this iteration. The exit code does not tell
    /// whether an eframe error ended the run: [`Self::take_error`] does.
    ///
    /// This is useful when your [`EventLoop`] is not the main event loop for your application.
    /// See the `external_eventloop_async` example.
    #[cfg(not(target_os = "ios"))]
    pub fn pump_eframe_app(
        &mut self,
        event_loop: &mut EventLoop<UserEvent>,
        timeout: Option<core::time::Duration>,
    ) -> EframePumpStatus {
        use winit::platform::pump_events::{EventLoopExtPumpEvents as _, PumpStatus};

        match event_loop.pump_app_events(timeout, self) {
            PumpStatus::Continue => EframePumpStatus::Continue(self.control_flow),
            PumpStatus::Exit(code) => EframePumpStatus::Exit(code),
        }
    }
}

/// Either an exit code or a [`ControlFlow`] from the [`ActiveEventLoop`].
///
/// The result of [`EframeWinitApplication::pump_eframe_app`].
#[cfg(not(target_os = "ios"))]
pub enum EframePumpStatus {
    /// The final state of the [`ControlFlow`] after all events have been dispatched
    ///
    /// Callers should perform the action that is appropriate for the [`ControlFlow`] value.
    Continue(ControlFlow),

    /// The exit code of the event loop for the application
    ///
    /// It is 0 also after an eframe error, see [`EframeWinitApplication::take_error`].
    Exit(i32),
}

#[cfg(test)]
#[cfg(any(feature = "glow", feature = "wgpu_no_default_features"))]
mod tests {
    use std::collections::HashMap;

    use egui::ViewportId;

    use super::{Duration, EventResult, Instant, PassMode};
    use super::{EframeHandler as _, EframeWinitApplication, WinitAppWrapper};
    use super::{
        WindowRoute, after_skipping_document_redraw, carry_over_repaints,
        paint_due_logical_root_from_native_callback, route_window, take_quit_documents,
        throttle_invisible_repaints, window_route,
    };
    use crate::native::{windowless_root::RootDeadline, winit_integration::WinitApp};
    use winit::window::WindowId;

    /// A [`WinitApp`] without windows. Its run ends at the start.
    #[derive(Clone, Copy, Default)]
    struct NoWindows {
        /// The error that ends the run, if one does.
        start_error: Option<&'static str>,
    }

    impl WinitApp for NoWindows {
        fn egui_ctx(&self) -> Option<&egui::Context> {
            None
        }

        fn window(&self, _: WindowId) -> Option<std::sync::Arc<winit::window::Window>> {
            None
        }

        fn window_id_from_viewport_id(&self, _: ViewportId) -> Option<WindowId> {
            None
        }

        fn save(&mut self) {}

        fn save_and_destroy(&mut self) {}

        fn run_ui_and_paint(
            &mut self,
            _: &winit::event_loop::ActiveEventLoop,
            _: WindowId,
            _: PassMode,
        ) -> crate::Result<EventResult> {
            Ok(EventResult::Wait)
        }

        fn suspended(
            &mut self,
            _: &winit::event_loop::ActiveEventLoop,
        ) -> crate::Result<EventResult> {
            Ok(EventResult::Wait)
        }

        fn resumed(
            &mut self,
            _: &winit::event_loop::ActiveEventLoop,
        ) -> crate::Result<EventResult> {
            match self.start_error {
                Some(reason) => Err(crate::Error::UnsupportedConfiguration(reason.to_owned())),
                None => Ok(EventResult::Exit),
            }
        }

        fn device_event(
            &mut self,
            _: &winit::event_loop::ActiveEventLoop,
            _: winit::event::DeviceId,
            _: winit::event::DeviceEvent,
        ) -> crate::Result<EventResult> {
            Ok(EventResult::Wait)
        }

        fn window_event(
            &mut self,
            _: &winit::event_loop::ActiveEventLoop,
            _: WindowId,
            _: winit::event::WindowEvent,
        ) -> crate::Result<EventResult> {
            Ok(EventResult::Wait)
        }

        #[cfg(feature = "accesskit")]
        fn on_accesskit_event(
            &mut self,
            _: egui_winit::accesskit_winit::Event,
        ) -> crate::Result<EventResult> {
            Ok(EventResult::Wait)
        }
    }

    #[test]
    fn an_event_loop_error_returns_the_recorded_error_if_present() {
        use winit::error::EventLoopError;

        let app = WinitAppWrapper::new(NoWindows::default(), true);
        let error = app.event_loop_error(EventLoopError::ExitFailure(2));
        assert!(
            matches!(
                &error,
                crate::Error::WinitEventLoop(EventLoopError::ExitFailure(2))
            ),
            "{error:?}"
        );

        let mut app = WinitAppWrapper::new(NoWindows::default(), true);
        app.record_error(crate::Error::UnsupportedConfiguration(
            "the renderer".to_owned(),
        ));
        let error = app.event_loop_error(EventLoopError::ExitFailure(2));
        assert!(
            matches!(&error, crate::Error::UnsupportedConfiguration(reason) if reason == "the renderer"),
            "{error:?}"
        );
    }

    #[test]
    fn the_first_error_of_a_run_on_an_external_event_loop_can_be_taken_once() {
        let mut wrapper = WinitAppWrapper::new(NoWindows::default(), true);
        assert_eq!(wrapper.exit_code(), 0);
        for reason in ["the renderer", "what followed from it"] {
            wrapper.record_error(crate::Error::UnsupportedConfiguration(reason.to_owned()));
        }
        assert_eq!(wrapper.exit_code(), 1, "an error is no success");

        let error = wrapper.take_error();
        assert!(
            matches!(&error, Some(crate::Error::UnsupportedConfiguration(reason)) if reason == "the renderer"),
            "{error:?}"
        );
        assert!(
            wrapper.take_error().is_none(),
            "the error was already taken"
        );

        wrapper.record_error(crate::Error::UnsupportedConfiguration(
            "a new error".to_owned(),
        ));
        let mut app = EframeWinitApplication::new(wrapper);
        let error = app.take_error();
        assert!(
            matches!(&error, Some(crate::Error::UnsupportedConfiguration(reason)) if reason == "a new error"),
            "{error:?}"
        );
    }

    #[test]
    fn a_run_without_an_error_has_none_to_take() {
        let mut app = EframeWinitApplication::new(WinitAppWrapper::new(NoWindows::default(), true));
        assert!(app.take_error().is_none());
    }

    /// The start fails in a real event loop. `run_and_return` returns the error, `take_error` does
    /// after the event loop was pumped and after it was run, and a process that ends with the run
    /// (a child process of this test) has exit code 1. It has exit code 0 without an error.
    #[cfg(all(target_os = "linux", feature = "x11"))]
    #[test]
    #[ignore = "requires an X11 display, for example `xvfb-run`"]
    fn a_failed_start_ends_the_event_loop_with_its_error() -> crate::Result {
        use winit::platform::x11::EventLoopBuilderExtX11 as _;

        const CHILD: &str = "EFRAME_FAILED_START_CHILD";
        // The test harness exits with 0 if no test runs and 101 if a test fails.
        const ERROR_CHECKED: i32 = 42;

        #[track_caller]
        fn assert_no_renderer(error: Option<&crate::Error>) {
            assert!(
                matches!(error, Some(crate::Error::UnsupportedConfiguration(reason)) if reason == "no renderer"),
                "{error:?}"
            );
        }

        // X11 retains the exit code, so each case needs its own process and event loop.
        let Some(child) = std::env::var_os(CHILD) else {
            let test_exe = std::env::current_exe().expect("this test's path");
            for (child, code) in [
                ("run_and_return", ERROR_CHECKED),
                ("pump", ERROR_CHECKED),
                ("run_app", ERROR_CHECKED),
                ("fails", 1),
                ("ends", 0),
            ] {
                let status = std::process::Command::new(&test_exe)
                    .args([
                        "--exact",
                        "native::run::tests::a_failed_start_ends_the_event_loop_with_its_error",
                        "--ignored",
                    ])
                    .env(CHILD, child)
                    .status()
                    .expect("the child process starts");
                assert_eq!(status.code(), Some(code), "the child {child}");
            }
            return Ok(());
        };

        let mut event_loop = winit::event_loop::EventLoop::<super::UserEvent>::with_user_event()
            .with_x11()
            .with_any_thread(true)
            .build()?;
        let failing = NoWindows {
            start_error: Some("no renderer"),
        };

        match child.to_str().expect("a UTF-8 child case") {
            "run_and_return" => {
                let result = super::run_and_return(&mut event_loop, failing);
                assert_no_renderer(result.as_ref().err());
            }
            "pump" => {
                let mut app = EframeWinitApplication::new(WinitAppWrapper::new(failing, true));
                let status = app.pump_eframe_app(&mut event_loop, Some(Duration::ZERO));
                assert!(matches!(status, super::EframePumpStatus::Exit(0)));
                assert_no_renderer(app.take_error().as_ref());
            }
            "run_app" => {
                let mut app = EframeWinitApplication::new(WinitAppWrapper::new(failing, true));
                event_loop.run_app(&mut app)?;
                assert_no_renderer(app.take_error().as_ref());
            }
            "fails" | "ends" => {
                let app = if child == "fails" {
                    failing
                } else {
                    NoWindows::default()
                };
                super::run_and_exit(event_loop, app)?;
                unreachable!("the process ends with the run");
            }
            _ => panic!("unknown child case {child:?}"),
        }
        #[expect(clippy::exit)]
        std::process::exit(ERROR_CHECKED);
    }

    #[test]
    fn native_full_document_repaint_runs_inline_and_consumes_only_due_root_work() {
        let now = Instant::now();
        let later = now + Duration::from_secs(1);
        let due = || Ok(EventResult::RepaintLogicalRootAt(now, PassMode::Full));
        let mut deadline = RootDeadline::default();
        deadline.schedule(now, PassMode::LogicOnly);
        deadline.schedule(later, PassMode::Full);
        let mut painted = false;
        let result = paint_due_logical_root_from_native_callback(due(), &mut deadline, now, || {
            painted = true;
            Ok(EventResult::CloseLogicalRoot)
        });
        assert!(
            painted,
            "the native callback must run the full pass before returning"
        );
        assert!(matches!(result, Ok(EventResult::CloseLogicalRoot)));
        assert_eq!(
            deadline.take_due(now),
            None,
            "no duplicate logic tick is left behind"
        );
        assert_eq!(deadline.take_due(later), Some(PassMode::Full));

        deadline.schedule(now, PassMode::Full);
        let result = paint_due_logical_root_from_native_callback(due(), &mut deadline, now, || {
            Ok(EventResult::Wait)
        });
        assert!(matches!(result, Ok(EventResult::Wait)));
        assert_eq!(
            deadline.take_due(now),
            None,
            "no duplicate full tick is left behind"
        );
    }

    #[test]
    fn skipped_duplicate_document_redraw_still_dispatches_an_independent_due_full_root_pass() {
        let now = Instant::now();
        let later = now + Duration::from_secs(1);
        let mut deadline = RootDeadline::default();
        deadline.schedule(now, PassMode::LogicOnly);
        deadline.schedule(later, PassMode::Full);
        assert!(matches!(
            after_skipping_document_redraw(&deadline, now),
            EventResult::Wait
        ));
        assert_eq!(deadline.take_due(now), Some(PassMode::LogicOnly));

        deadline.schedule(now, PassMode::Full);
        deadline.schedule(later, PassMode::LogicOnly);
        let skipped = after_skipping_document_redraw(&deadline, now);
        let result =
            paint_due_logical_root_from_native_callback(Ok(skipped), &mut deadline, now, || {
                Ok(EventResult::CloseLogicalRoot)
            });
        assert!(matches!(result, Ok(EventResult::CloseLogicalRoot)));
        assert!(matches!(
            after_skipping_document_redraw(&deadline, now),
            EventResult::Wait
        ));
        assert_eq!(deadline.take_due(later), Some(PassMode::LogicOnly));
    }

    #[test]
    fn native_logical_repaint_leaves_undue_and_logic_only_work_to_the_scheduler() {
        let now = Instant::now();
        let later = now + Duration::from_secs(1);
        let mut deadline = RootDeadline::default();
        deadline.schedule(now, PassMode::LogicOnly);
        for (when, mode) in [(later, PassMode::Full), (now, PassMode::LogicOnly)] {
            let result = paint_due_logical_root_from_native_callback(
                Ok(EventResult::RepaintLogicalRootAt(when, mode)),
                &mut deadline,
                now,
                || panic!("a non-due or logic-only event must not paint inline"),
            );
            assert!(
                matches!(result, Ok(EventResult::RepaintLogicalRootAt(at, pass)) if at == when && pass == mode)
            );
        }
        assert_eq!(deadline.take_due(now), Some(PassMode::LogicOnly));
    }

    #[test]
    fn accepted_logical_quit_reports_each_published_document_once() {
        let red = ViewportId::from_hash_of("red document");
        let blue = ViewportId::from_hash_of("blue document");
        let rejected = ViewportId::from_hash_of("rejected candidate");
        let pruned = ViewportId::from_hash_of("pruned document");
        let order = [ViewportId::ROOT, red, rejected, blue];
        // Window keys are opaque to the helper. The rejected candidate never got a window, and a
        // stale entry for a document that is no longer a viewport must not be reported either.
        let mut published = HashMap::from([(1_u32, blue), (2, red), (3, pruned)]);

        assert!(
            take_quit_documents(false, true, order, &mut published).is_empty(),
            "an ordinary windowed root keeps its shutdown unchanged"
        );
        assert!(
            take_quit_documents(true, false, order, &mut published).is_empty(),
            "a quit the app has not accepted reports nothing"
        );
        assert_eq!(
            published.len(),
            3,
            "unaccepted calls leave the map untouched"
        );

        assert_eq!(
            take_quit_documents(true, true, order, &mut published),
            vec![red, blue],
            "published documents come back once each, in viewport order"
        );
        assert!(
            take_quit_documents(true, true, order, &mut published).is_empty(),
            "a repeated teardown reports nothing again"
        );
    }

    /// A builder change recreates a document's window while the app still holds the old one.
    #[test]
    fn a_recreated_windows_old_route_never_reaches_its_replacement() {
        let document = ViewportId::from_hash_of("document");
        let sibling = ViewportId::from_hash_of("sibling");
        let (old, new, other) = (WindowId::from(1), WindowId::from(2), WindowId::from(3));
        let mut routes = HashMap::new();
        let mut replaced = Vec::new();
        assert_eq!(
            route_window(&mut routes, old, document, &mut replaced),
            None,
            "first window"
        );
        assert_eq!(
            route_window(&mut routes, other, sibling, &mut replaced),
            None,
            "a sibling window"
        );
        assert_eq!(
            route_window(&mut routes, old, document, &mut replaced),
            Some(document),
            "installing the same window again is not a new route"
        );

        // Recreating: the document has no window yet, and its old route still marks it published.
        let mut current = Some(None::<WindowId>);
        assert_eq!(
            window_route(&routes, old, |_| current),
            WindowRoute::Retired,
            "the held old window's events (a close request, say) go nowhere"
        );
        assert!(routes.values().any(|id| *id == document), "still published");

        // The replacement is installed: the old route goes, the sibling's stays.
        assert_eq!(
            route_window(&mut routes, new, document, &mut replaced),
            None,
            "a new route"
        );
        current = Some(Some(new));
        assert_eq!(
            window_route(&routes, new, |_| current),
            WindowRoute::Viewport(document)
        );
        assert_eq!(
            window_route(&routes, old, |_| current),
            WindowRoute::Unknown,
            "the old window no longer routes anywhere"
        );
        assert_eq!(
            routes.get(&other),
            Some(&sibling),
            "other viewports keep their routes"
        );
        assert_eq!(routes.len(), 2, "no stale routes accumulate: {routes:?}");
        assert_eq!(
            replaced,
            [(old, new)],
            "and the replaced window is reported once"
        );
    }

    #[test]
    fn routes_of_current_and_unknown_windows_are_unchanged() {
        let root = ViewportId::ROOT;
        let window = WindowId::from(1);
        let mut routes = HashMap::new();
        let mut replaced = Vec::new();
        route_window(&mut routes, window, root, &mut replaced);
        assert_eq!(
            window_route(&routes, window, |_| Some(Some(window))),
            WindowRoute::Viewport(root)
        );
        assert_eq!(
            window_route(&routes, window, |_| None),
            WindowRoute::Viewport(root),
            "a route to a viewport eframe no longer has behaves as before"
        );
        assert_eq!(
            window_route(&routes, WindowId::from(9), |_| None),
            WindowRoute::Unknown
        );
    }

    /// A repaint scheduled for a deferred viewport's window must survive a builder change that
    /// recreates the window, or the new window, hidden until its first paint, may never show.
    #[test]
    fn pending_repaints_move_to_the_replacement_window() {
        let (old, new, other) = (WindowId::from(1), WindowId::from(2), WindowId::from(3));
        let now = Instant::now();
        let later = now + Duration::from_millis(500);
        let no_deadlines = HashMap::<WindowId, Instant>::new;

        let mut pending = HashMap::from([(old, later), (other, now)]);
        carry_over_repaints(&mut pending, &mut no_deadlines(), &[(old, new)], now);
        assert_eq!(
            pending.get(&new),
            Some(&later),
            "the old window's repaint moves over"
        );
        assert!(!pending.contains_key(&old), "and leaves the old window");
        assert_eq!(pending.get(&other), Some(&now), "other windows keep theirs");

        // The replacement may already have its own; the earlier one wins.
        let mut pending = HashMap::from([(old, now), (new, later)]);
        carry_over_repaints(&mut pending, &mut no_deadlines(), &[(old, new)], now);
        assert_eq!(pending, HashMap::from([(new, now)]));

        // Two recreations before the next check: the repaint follows both.
        let newest = WindowId::from(4);
        let mut pending = HashMap::from([(old, later)]);
        carry_over_repaints(
            &mut pending,
            &mut no_deadlines(),
            &[(old, new), (new, newest)],
            now,
        );
        assert_eq!(pending, HashMap::from([(newest, later)]));
    }

    /// The old window was already asked to redraw (only its watchdog is left) when the window was
    /// recreated: that request never reaches the new window, so it must become a full repaint
    /// due now, not a watchdog on the new window that would only run the logic.
    #[test]
    fn a_redraw_asked_of_the_old_window_becomes_a_due_repaint_of_the_new_one() {
        let (old, new, other) = (WindowId::from(1), WindowId::from(2), WindowId::from(3));
        let now = Instant::now();
        let watchdog = now + Duration::from_millis(250);
        let later = now + Duration::from_millis(500);

        let mut pending = HashMap::new();
        let mut deadlines = HashMap::from([(old, watchdog), (other, watchdog)]);
        carry_over_repaints(&mut pending, &mut deadlines, &[(old, new)], now);
        assert_eq!(
            pending,
            HashMap::from([(new, now)]),
            "a full repaint, due now"
        );
        assert_eq!(
            deadlines,
            HashMap::from([(other, watchdog)]),
            "no watchdog for a redraw the new window was never asked for"
        );

        // Also when a later repaint was scheduled for either window.
        let mut pending = HashMap::from([(old, later), (new, later)]);
        let mut deadlines = HashMap::from([(old, watchdog)]);
        carry_over_repaints(&mut pending, &mut deadlines, &[(old, new)], now);
        assert_eq!(pending, HashMap::from([(new, now)]));
        assert!(deadlines.is_empty());
    }

    #[test]
    fn a_recreation_reports_each_replaced_window_once() {
        let document = ViewportId::from_hash_of("document");
        let (first, second) = (WindowId::from(1), WindowId::from(2));
        let mut routes = HashMap::new();
        let mut replaced = Vec::new();
        route_window(&mut routes, first, document, &mut replaced);
        route_window(&mut routes, first, document, &mut replaced);
        assert!(
            replaced.is_empty(),
            "a first or repeated install replaces nothing"
        );
        route_window(&mut routes, second, document, &mut replaced);
        route_window(&mut routes, second, document, &mut replaced);
        assert_eq!(replaced, [(first, second)]);
    }

    #[test]
    fn throttling_invisible_windows_delays_immediate_repaints_without_pulling_later_timers_earlier()
    {
        let (immediate, idle_timer, sleeping, visible) = (
            WindowId::from(1),
            WindowId::from(2),
            WindowId::from(3),
            WindowId::from(4),
        );
        let now = Instant::now();
        let earliest = now + Duration::from_millis(100);
        let later = now + Duration::from_secs(30);

        let mut pending = HashMap::from([(immediate, now), (idle_timer, later), (visible, now)]);
        throttle_invisible_repaints(&mut pending, &[immediate, idle_timer, sleeping], earliest);

        assert_eq!(
            pending.get(&immediate),
            Some(&earliest),
            "immediate repaints on invisible windows must be delayed to the throttle interval"
        );
        assert_eq!(
            pending.get(&idle_timer),
            Some(&later),
            "later timers must not be pulled earlier to the throttle interval"
        );
        assert!(
            !pending.contains_key(&sleeping),
            "invisible windows with no scheduled repaint must stay asleep"
        );
        assert_eq!(
            pending.get(&visible),
            Some(&now),
            "visible windows must not be throttled"
        );
    }
}
