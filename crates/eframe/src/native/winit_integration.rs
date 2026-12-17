use std::{sync::Arc, time::Instant};

use winit::{
    event_loop::ActiveEventLoop,
    window::{Window, WindowId},
};

use egui::ViewportId;
#[cfg(feature = "accesskit")]
use egui_winit::accesskit_winit;

/// Returns `true` if the window is invisible or minimized.
///
/// These windows don't receive `RedrawRequested` events on Windows,
/// so they need special handling to keep processing viewport commands.
pub fn is_invisible_or_minimized(window: &Window) -> bool {
    window.is_visible() == Some(false) || window.is_minimized() == Some(true)
}

/// Whether an immediate viewport's window is painted after its pass.
///
/// The pass runs whenever the parent's does, also while the window is minimized or occluded.
/// Nothing painted then would be shown, and some graphics drivers may not survive a present to
/// a minimized window (storytold/wordcraft#10587). A window waiting for its first paint to be
/// shown is always painted.
pub fn paints_immediate_viewport(info: &egui::ViewportInfo, show_after_first_paint: bool) -> bool {
    show_after_first_paint || info.visible() != Some(false)
}

/// Orders `ids` so each viewport comes after the viewport that owns it
/// ([`egui::ViewportBuilder::with_owner`]): windows created in this order find their owner's
/// window already created, also when both open in the same pass.
pub(crate) fn sort_owners_first(
    ids: &mut [ViewportId],
    owner_of: impl Fn(ViewportId) -> Option<ViewportId>,
) {
    let limit = ids.len();
    let depth = |id: ViewportId| {
        // Bounded, so an ownership cycle ends.
        core::iter::successors(owner_of(id), |owner| owner_of(*owner))
            .take(limit)
            .count()
    };
    ids.sort_by_cached_key(|id| depth(*id));
}

/// The window to give the window of viewport `id` as its owner
/// ([`egui::ViewportBuilder::with_owner`]); `window_of` finds a viewport's window.
pub(crate) fn owner_window(
    id: ViewportId,
    owner: Option<ViewportId>,
    window_of: impl Fn(ViewportId) -> Option<Arc<Window>>,
) -> Option<Arc<Window>> {
    let owner = owner.filter(|owner| *owner != id)?;
    let window = window_of(owner);
    if window.is_none() {
        log::debug!("Viewport {id:?} opens without an owner: {owner:?} has no window");
    }
    window
}

/// The id to remember for the owner a window was created with: Windows destroys owned windows
/// with their owner, so a window whose owner's window is no longer this one is gone too.
/// Other platforms keep no owner.
pub(crate) fn owner_window_id(owner: Option<&Window>) -> Option<WindowId> {
    owner
        .filter(|_| cfg!(target_os = "windows"))
        .map(|owner| owner.id())
}

/// On Mac, a minimized window uses up all CPU:
/// <https://github.com/emilk/egui/issues/325>
///
/// On Windows, an invisible window also uses up all CPU:
/// <https://github.com/emilk/egui/issues/7776>
pub fn sleep_if_invisible_or_minimized(window: Option<&Window>) {
    if window.is_some_and(is_invisible_or_minimized) {
        profiling::scope!("minimized_sleep");
        std::thread::sleep(core::time::Duration::from_millis(10));
    }
}

/// What [`WinitApp::run_ui_and_paint`] runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PassMode {
    /// Run [`crate::App::logic`], plus the ui and painting if the viewport is visible.
    Full,

    /// Run only [`crate::App::logic`]: no egui pass and no painting.
    ///
    /// Used when the window was asked to redraw, but the windowing system hasn't let it
    /// (e.g. a Wayland compositor withholding frame callbacks from a hidden window).
    LogicOnly,
}

/// Create an egui context, restoring it from storage if possible.
pub fn create_egui_context(storage: Option<&dyn crate::Storage>) -> egui::Context {
    profiling::function_scope!();

    pub const IS_DESKTOP: bool = cfg!(any(
        target_os = "freebsd",
        target_os = "linux",
        target_os = "macos",
        target_os = "openbsd",
        target_os = "windows",
    ));

    let egui_ctx = egui::Context::default();

    egui_ctx.set_embed_viewports(!IS_DESKTOP);

    egui_ctx.options_mut(|o| {
        // eframe supports multi-pass (Context::request_discard).
        #[expect(clippy::unwrap_used)]
        {
            o.max_passes = 2.try_into().unwrap();
        }
    });

    let memory = crate::native::epi_integration::load_egui_memory(storage).unwrap_or_default();
    egui_ctx.memory_mut(|mem| *mem = memory);

    egui_ctx
}

/// The custom even `eframe` uses with the [`winit`] event loop.
#[derive(Debug)]
pub enum UserEvent {
    /// A repaint is requested.
    RequestRepaint {
        /// What to repaint.
        viewport_id: ViewportId,

        /// When to repaint.
        when: Instant,

        /// What the cumulative pass number was when the repaint was _requested_.
        cumulative_pass_nr: u64,
    },

    /// A request related to [`accesskit`](https://accesskit.dev/).
    #[cfg(feature = "accesskit")]
    AccessKitActionRequest(accesskit_winit::Event),
}

#[cfg(feature = "accesskit")]
impl From<accesskit_winit::Event> for UserEvent {
    fn from(inner: accesskit_winit::Event) -> Self {
        Self::AccessKitActionRequest(inner)
    }
}

pub trait WinitApp {
    fn egui_ctx(&self) -> Option<&egui::Context>;

    fn window(&self, window_id: WindowId) -> Option<Arc<Window>>;

    fn window_id_from_viewport_id(&self, id: ViewportId) -> Option<WindowId>;

    /// Windows replaced since the last call, each with its replacement: the earlier windows of
    /// viewports whose window was recreated. Repaints pending for them move to the replacement.
    fn take_replaced_windows(&mut self) -> Vec<(WindowId, WindowId)> {
        Vec::new()
    }

    fn save(&mut self);

    fn save_and_destroy(&mut self);

    fn run_ui_and_paint(
        &mut self,
        event_loop: &ActiveEventLoop,
        window_id: WindowId,
        mode: PassMode,
    ) -> crate::Result<EventResult>;

    /// Only opted-in renderers have a logical root. It has no native redraw event.
    fn has_logical_root(&self) -> bool {
        false
    }

    fn run_logical_root(
        &mut self,
        _event_loop: &ActiveEventLoop,
        _mode: PassMode,
    ) -> crate::Result<EventResult> {
        Ok(EventResult::Wait)
    }

    fn suspended(&mut self, event_loop: &ActiveEventLoop) -> crate::Result<EventResult>;

    fn resumed(&mut self, event_loop: &ActiveEventLoop) -> crate::Result<EventResult>;

    fn device_event(
        &mut self,
        event_loop: &ActiveEventLoop,
        device_id: winit::event::DeviceId,
        event: winit::event::DeviceEvent,
    ) -> crate::Result<EventResult>;

    fn window_event(
        &mut self,
        event_loop: &ActiveEventLoop,
        window_id: WindowId,
        event: winit::event::WindowEvent,
    ) -> crate::Result<EventResult>;

    #[cfg(feature = "accesskit")]
    fn on_accesskit_event(&mut self, event: accesskit_winit::Event) -> crate::Result<EventResult>;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EventResult {
    Wait,

    /// Causes a synchronous repaint inside the event handler. This should only
    /// be used in special situations if the window must be repainted while
    /// handling a specific event. This occurs on Windows when handling resizes.
    ///
    /// `RepaintNow` creates a new frame synchronously, and should therefore
    /// only be used for extremely urgent repaints.
    RepaintNow(WindowId),

    /// Queues a repaint for once the event loop handles its next redraw. Exists
    /// so that multiple input events can be handled in one frame. Does not
    /// cause any delay like `RepaintNow`.
    RepaintNext(WindowId),

    RepaintAt(WindowId, Instant),

    /// Run the controller on its own deadline without manufacturing a native `WindowId`.
    RepaintLogicalRootAt(Instant, PassMode),

    /// Save, drop child surfaces, and exit even when there is no native Destroyed event.
    CloseLogicalRoot,

    /// Causes a save of the client state when the persistence feature is enabled.
    Save,

    /// Starts the process of ending eframe execution whilst allowing for proper
    /// clean up of resources.
    ///
    /// # Warning
    /// This event **must** occur before [`Exit`] to correctly exit eframe code.
    /// If in doubt, return this event.
    ///
    /// [`Exit`]: [EventResult::Exit]
    CloseRequested,

    /// The event loop will exit, now.
    /// The correct circumstance to return this event is in response to a winit "Destroyed" event.
    ///
    /// # Warning
    /// The [`CloseRequested`] **must** occur before this event to ensure that winit
    /// is able to remove any open windows. Otherwise the window(s) will remain open
    /// until the program terminates.
    ///
    /// [`CloseRequested`]: EventResult::CloseRequested
    Exit,
}

/// The viewports whose window has an active AccessKit adapter.
///
/// Each window's adapter activates and deactivates on its own, but egui builds AccessKit trees for
/// every viewport behind one flag. The flag stays on while any window is active.
#[derive(Default)]
pub(crate) struct AccessKitActivation(egui::ViewportIdSet);

impl AccessKitActivation {
    #[cfg(feature = "accesskit")]
    pub(crate) fn activate(&mut self, egui_ctx: &egui::Context, viewport_id: ViewportId) {
        self.0.insert(viewport_id);
        egui_ctx.enable_accesskit();
    }

    #[cfg(feature = "accesskit")]
    pub(crate) fn deactivate(&mut self, egui_ctx: &egui::Context, viewport_id: ViewportId) {
        self.0.remove(&viewport_id);
        if self.0.is_empty() {
            egui_ctx.disable_accesskit();
        }
    }

    /// Forget viewports that no longer exist: a destroyed window's adapter sends no deactivation.
    pub(crate) fn retain(&mut self, egui_ctx: &egui::Context, viewports: &egui::ViewportIdSet) {
        if self.0.is_empty() {
            return;
        }
        self.0.retain(|id| viewports.contains(id));
        if self.0.is_empty() {
            egui_ctx.disable_accesskit();
        }
    }
}

#[cfg(feature = "accesskit")]
pub(crate) fn on_accesskit_window_event(
    egui_winit: &mut egui_winit::State,
    activation: &mut AccessKitActivation,
    viewport_id: ViewportId,
    window_id: WindowId,
    event: &accesskit_winit::WindowEvent,
) -> EventResult {
    match event {
        accesskit_winit::WindowEvent::InitialTreeRequested => {
            activation.activate(egui_winit.egui_ctx(), viewport_id);
            // Because we can't provide the initial tree synchronously
            // (because that would require the activation handler to access
            // the same mutable state as the winit event handler), some
            // AccessKit platform adapters will use a placeholder tree
            // until we send the first tree update. To minimize the possible
            // bad effects of that workaround, repaint and send the tree
            // immediately.
            EventResult::RepaintNow(window_id)
        }
        accesskit_winit::WindowEvent::ActionRequested(request) => {
            egui_winit.on_accesskit_action_request(request.clone());
            // As a form of user input, accessibility actions should cause
            // a repaint, but not until the next regular frame.
            EventResult::RepaintNext(window_id)
        }
        accesskit_winit::WindowEvent::AccessibilityDeactivated => {
            activation.deactivate(egui_winit.egui_ctx(), viewport_id);
            // Disabling AccessKit support should have no visible effect,
            // so there's no need to repaint.
            EventResult::Wait
        }
    }
}

#[cfg(test)]
mod owner_tests {
    use super::*;

    #[test]
    fn owners_come_before_the_windows_they_own() {
        let [root, find, format, other] =
            ["root", "find", "format", "other"].map(ViewportId::from_hash_of);
        let owner_of = |id| {
            if id == format {
                Some(find)
            } else if id == find {
                Some(root)
            } else {
                None
            }
        };
        let mut ids = [format, other, find, root];
        sort_owners_first(&mut ids, owner_of);
        let at = |id| ids.iter().position(|i| *i == id);
        assert!(at(root) < at(find));
        assert!(at(find) < at(format));

        // A cycle still sorts.
        let mut cycle = [find, format];
        sort_owners_first(&mut cycle, |id| {
            Some(if id == find { format } else { find })
        });
    }
}

#[cfg(all(test, feature = "accesskit"))]
mod tests {
    use super::*;

    fn builds_tree(ctx: &egui::Context) -> bool {
        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
            ui.label("x");
        });
        output.textures_delta.clear();
        output.platform_output.accesskit_update.is_some()
    }

    #[test]
    fn accesskit_stays_on_while_any_window_is_active() {
        let ctx = egui::Context::default();
        let child = ViewportId::from_hash_of("child");
        let mut activation = AccessKitActivation::default();

        activation.activate(&ctx, ViewportId::ROOT);
        activation.activate(&ctx, child);
        activation.deactivate(&ctx, child);
        assert!(builds_tree(&ctx), "the root window is still active");

        activation.deactivate(&ctx, ViewportId::ROOT);
        assert!(!builds_tree(&ctx), "no window is active");

        activation.activate(&ctx, child);
        activation.retain(&ctx, &core::iter::once(ViewportId::ROOT).collect());
        assert!(!builds_tree(&ctx), "the only active window is gone");
    }
}
