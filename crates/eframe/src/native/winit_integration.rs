use std::{sync::Arc, time::Instant};

use winit::{
    event_loop::ActiveEventLoop,
    window::{Window, WindowId},
};

use egui::ViewportId;
#[cfg(feature = "accesskit")]
use egui_winit::accesskit_winit;

/// Minimum interval between repaints for invisible windows.
///
/// On Windows, invisible windows don't receive `RedrawRequested` events,
/// so we throttle their repaints to avoid busy-looping while still
/// processing viewport commands like `Visible(true)`.
/// See <https://github.com/emilk/egui/issues/7776>.
pub const INVISIBLE_WINDOW_REPAINT_INTERVAL: core::time::Duration =
    core::time::Duration::from_millis(100);

/// Returns `true` if the window is invisible or minimized.
///
/// These windows don't receive `RedrawRequested` events on Windows,
/// so they need special handling to keep processing viewport commands.
pub fn is_invisible_or_minimized(window: &Window) -> bool {
    window.is_visible() == Some(false) || window.is_minimized() == Some(true)
}

/// On Mac, a minimized window uses up all CPU:
/// <https://github.com/emilk/egui/issues/325>
///
/// On Windows, an invisible window also uses up all CPU:
/// <https://github.com/emilk/egui/issues/7776>
///
/// A root that is never shown reports itself invisible, but it is the parent of all immediate
/// child viewports, so sleeping in its pass would delay every child frame: it never sleeps.
pub fn sleep_if_invisible_or_minimized(window: Option<&Window>, never_shown: bool) {
    if window.is_some_and(is_invisible_or_minimized) && !never_shown {
        profiling::scope!("minimized_sleep");
        std::thread::sleep(core::time::Duration::from_millis(10));
    }
}

/// The soonest a repaint requested for a window may run, after the request.
///
/// Invisible and minimized windows are throttled to avoid busy-looping. A root that is never
/// shown is invisible too, but it runs the ui of its children, so it only gets a floor of about
/// one display frame: nothing paces it (it never presents), and a continuous repaint would spin.
pub fn min_repaint_delay(
    invisible_or_minimized: bool,
    never_shown: bool,
) -> Option<core::time::Duration> {
    if never_shown {
        Some(core::time::Duration::from_millis(16))
    } else if invisible_or_minimized {
        Some(INVISIBLE_WINDOW_REPAINT_INTERVAL)
    } else {
        None
    }
}

/// A viewport that is never painted can't answer screenshots or clipboard actions (they are
/// answered while painting): drop them, and say so.
pub fn drop_actions_for_never_shown(actions: &mut Vec<egui_winit::ActionRequested>) {
    if !actions.is_empty() {
        log::warn!(
            "{} action(s) (screenshot, copy, cut, paste) sent to the root viewport are dropped, \
             because `NativeOptions::never_show_root` is set: send them to a child viewport",
            actions.len()
        );
        actions.clear();
    }
}

/// Does a new window take the launcher's activation token? Not a root that is never shown, and
/// not a window the app builds hidden (it may be shown much later): the token goes to the first
/// window that is actually shown.
#[cfg(any(test, feature = "glow", feature = "wgpu_no_default_features"))]
pub fn takes_activation_token(builder_visible: Option<bool>, never_shown_root: bool) -> bool {
    !never_shown_root && builder_visible != Some(false)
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

/// What one pass over a viewport does, see [`plan_pass`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PassPlan {
    /// Run the egui pass (the ui). Without it only [`crate::App::logic`] runs.
    pub show_ui: bool,

    /// Tessellate, paint and present. For a viewport that is never shown this is always `false`.
    pub paint: bool,
}

/// What [`plan_pass`] needs to know about a viewport.
#[derive(Clone, Copy, Debug)]
pub struct ViewportState {
    /// See [`crate::NativeOptions::never_show_root`].
    pub never_shown: bool,

    /// Not hidden, or someone wants its pixels anyway (e.g. a screenshot).
    pub is_visible: bool,

    /// Is any (transitive) descendant viewport visible?
    pub descendant_visible: bool,
}

/// Decide what a pass does.
///
/// A viewport that is never shown ([`crate::NativeOptions::never_show_root`]) always runs its ui,
/// even when `mode` is [`PassMode::LogicOnly`], because its immediate child viewports run from
/// that pass: without it a child that is visible would freeze, and the first child would never
/// be created. It is never painted, because presenting a frame would map its window on Wayland.
///
/// Any other viewport runs its ui when it, or a descendant, is visible.
pub fn plan_pass(mode: PassMode, viewport: ViewportState) -> PassPlan {
    let ViewportState {
        never_shown,
        is_visible,
        descendant_visible,
    } = viewport;
    if never_shown {
        return PassPlan {
            show_ui: true,
            paint: false,
        };
    }
    PassPlan {
        show_ui: mode == PassMode::Full && (is_visible || descendant_visible),
        paint: is_visible,
    }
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

    /// Is this the root window of an app with [`crate::NativeOptions::never_show_root`]?
    fn is_never_shown(&self, window_id: WindowId) -> bool;

    fn save(&mut self);

    fn save_and_destroy(&mut self);

    fn run_ui_and_paint(
        &mut self,
        event_loop: &ActiveEventLoop,
        window_id: WindowId,
        mode: PassMode,
    ) -> crate::Result<EventResult>;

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

#[cfg(test)]
mod plan_pass_tests {
    use super::*;

    /// A viewport that is not never-shown.
    fn state(mode: PassMode, is_visible: bool, descendant_visible: bool) -> PassPlan {
        plan_pass(
            mode,
            ViewportState {
                never_shown: false,
                is_visible,
                descendant_visible,
            },
        )
    }

    #[test]
    fn a_never_shown_root_runs_its_ui_in_every_mode_and_never_paints() {
        for mode in [PassMode::Full, PassMode::LogicOnly] {
            for (visible, descendant) in
                [(false, false), (true, false), (false, true), (true, true)]
            {
                let plan = plan_pass(
                    mode,
                    ViewportState {
                        never_shown: true,
                        is_visible: visible,
                        descendant_visible: descendant,
                    },
                );
                assert!(
                    plan.show_ui && !plan.paint,
                    "{mode:?} {visible} {descendant}"
                );
            }
        }
    }

    #[test]
    fn a_never_shown_root_is_throttled_to_a_frame_not_to_the_invisible_interval() {
        let root = min_repaint_delay(true, true).unwrap();
        let hidden = min_repaint_delay(true, false).unwrap();
        assert!(root > core::time::Duration::ZERO && root < hidden);
        assert_eq!(min_repaint_delay(false, false), None);
    }

    #[test]
    fn a_window_built_hidden_leaves_the_activation_token_for_a_shown_one() {
        assert!(takes_activation_token(None, false));
        assert!(takes_activation_token(Some(true), false));
        assert!(!takes_activation_token(Some(false), false));
        assert!(!takes_activation_token(None, true));
    }

    #[test]
    fn other_viewports_are_unchanged() {
        // A hidden viewport with a visible descendant runs its ui but is not painted.
        let plan = state(PassMode::Full, false, true);
        assert!(plan.show_ui && !plan.paint);
        // A visible viewport is painted, but the logic-only fallback skips its ui.
        let plan = state(PassMode::LogicOnly, true, true);
        assert!(!plan.show_ui && plan.paint);
        // Nothing visible: nothing runs.
        let plan = state(PassMode::Full, false, false);
        assert!(!plan.show_ui && !plan.paint);
    }
}
