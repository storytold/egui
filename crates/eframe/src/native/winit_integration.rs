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

fn is_clipboard_action(action: &egui_winit::ActionRequested) -> bool {
    match action {
        egui_winit::ActionRequested::Cut
        | egui_winit::ActionRequested::Copy
        | egui_winit::ActionRequested::Paste => true,
        egui_winit::ActionRequested::Screenshot(_)
        | egui_winit::ActionRequested::PaintWhileHidden => false,
    }
}

/// Takes the clipboard requests (`Cut`, `Copy`, `Paste`) out of `actions` in order,
/// leaving paint requests (`Screenshot`, `PaintWhileHidden`) untouched.
pub(crate) fn take_clipboard_actions(
    actions: &mut Vec<egui_winit::ActionRequested>,
) -> Vec<egui_winit::ActionRequested> {
    if !actions.iter().any(is_clipboard_action) {
        return Vec::new();
    }
    let mut clipboard = Vec::new();
    let mut remaining = Vec::with_capacity(actions.len());
    for action in actions.drain(..) {
        if is_clipboard_action(&action) {
            clipboard.push(action);
        } else {
            remaining.push(action);
        }
    }
    *actions = remaining;
    clipboard
}

/// Which viewport to repaint so a queued clipboard event is delivered on the next pass: an
/// immediate viewport has no redraw loop of its own and is rendered by its parent.
pub(crate) fn clipboard_repaint_target(
    ids: egui::ViewportIdPair,
    class: egui::ViewportClass,
) -> ViewportId {
    if class == egui::ViewportClass::Immediate {
        ids.parent
    } else {
        ids.this
    }
}

/// Dispatches every clipboard request (`Cut`, `Copy`, `Paste`) in `actions` to `egui_winit`
/// and leaves paint requests (`Screenshot`, `PaintWhileHidden`) in `actions`.
///
/// Returns whether any clipboard request was dispatched.
pub(crate) fn run_clipboard_actions(
    actions: &mut Vec<egui_winit::ActionRequested>,
    egui_winit: &mut egui_winit::State,
    window: &Window,
) -> bool {
    let clipboard = take_clipboard_actions(actions);
    if clipboard.is_empty() {
        return false;
    }
    for action in clipboard {
        match action {
            egui_winit::ActionRequested::Cut => egui_winit.request_cut(window),
            egui_winit::ActionRequested::Copy => egui_winit.request_copy(window),
            egui_winit::ActionRequested::Paste => {
                // On Wayland this starts the bounded asynchronous paste bridge
                // instead of a blocking `clipboard_text()`/image read.
                egui_winit.request_paste(window);
            }
            egui_winit::ActionRequested::Screenshot(_)
            | egui_winit::ActionRequested::PaintWhileHidden => {}
        }
    }
    true
}

/// Whether any viewport names an owner (`owners` gives each viewport's), on Windows, the only
/// platform with owned windows. Otherwise no window is orphaned and the order in which windows
/// are created doesn't matter.
pub(crate) fn has_owned_windows(mut owners: impl Iterator<Item = Option<ViewportId>>) -> bool {
    cfg!(target_os = "windows") && owners.any(|owner| owner.is_some())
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

/// The owner a window was created with ([`egui::ViewportBuilder::with_owner`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum CreatedOwner<W> {
    /// No owner to wait for: none was asked for, the platform has no owned windows, the owners
    /// form a cycle, or the owner's window had no handle.
    #[default]
    None,

    /// The owner had no window. The window is created again once the owner has one.
    Waiting,

    /// Owned by this window of the owner. Windows destroys owned windows with their owner, so
    /// the window is gone once the owner's window is another or none.
    Window(W),
}

impl<W: Copy> CreatedOwner<W> {
    pub(crate) fn window(self) -> Option<W> {
        match self {
            Self::Window(owner) => Some(owner),
            Self::None | Self::Waiting => None,
        }
    }

    pub(crate) fn map<V>(self, f: impl FnOnce(W) -> V) -> CreatedOwner<V> {
        match self {
            Self::None => CreatedOwner::None,
            Self::Waiting => CreatedOwner::Waiting,
            Self::Window(owner) => CreatedOwner::Window(f(owner)),
        }
    }
}

/// The owner to create the window of viewport `id` with; `owner_of` gives a viewport's owner
/// and `window_of` its window. The root window has no owner. An owner in `orphans` counts as
/// having no window: Windows destroyed its window, which is still to be dropped.
///
/// A viewport that has a window gets [`CreatedOwner::None`]: no window is created for it, and
/// backends ask on every window event, so a cycle of owners is reported only when it matters.
pub(crate) fn resolve_owner(
    id: ViewportId,
    orphans: &[ViewportId],
    owner_of: impl Fn(ViewportId) -> Option<ViewportId>,
    window_of: impl Fn(ViewportId) -> Option<Arc<Window>>,
) -> CreatedOwner<egui_winit::OwnerHandle> {
    if id == ViewportId::ROOT {
        return CreatedOwner::None;
    }
    let Some(owner) = owner_of(id) else {
        return CreatedOwner::None;
    };
    if !cfg!(target_os = "windows") || window_of(id).is_some() {
        return CreatedOwner::None;
    }
    if owns_itself(id, &owner_of) {
        log::warn!("Viewport {id:?} opens without an owner: its owners form a cycle");
        return CreatedOwner::None;
    }
    let Some(window) = window_of(owner).filter(|_| !orphans.contains(&owner)) else {
        log::debug!("Viewport {id:?} opens without an owner until {owner:?} has a window");
        return CreatedOwner::Waiting;
    };
    egui_winit::OwnerHandle::new(&window).map_or(CreatedOwner::None, CreatedOwner::Window)
}

/// Whether the chain of owners from `id` leads back to `id`.
fn owns_itself(id: ViewportId, owner_of: impl Fn(ViewportId) -> Option<ViewportId>) -> bool {
    let mut seen = egui::ViewportIdSet::default();
    let mut next = owner_of(id);
    while let Some(owner) = next {
        if owner == id {
            return true;
        }
        if !seen.insert(owner) {
            return false; // a cycle that doesn't pass through `id`
        }
        next = owner_of(owner);
    }
    false
}

/// A viewport window's owner, and the lock a modal window keeps on it.
#[derive(Default)]
pub(crate) struct WindowOwnership {
    created_with: CreatedOwner<egui_winit::OwnerHandle>,
    disabled_owner: Option<egui_winit::DisabledOwner>,
}

impl WindowOwnership {
    /// For a window just created with `owner`. A modal window disables its owner only once
    /// [`Self::set_shown`] says it is shown.
    pub(crate) fn new(owner: CreatedOwner<egui_winit::OwnerHandle>) -> Self {
        Self {
            created_with: owner,
            disabled_owner: None,
        }
    }

    /// Keeps the owner of a modal window ([`egui::ViewportBuilder::with_modal`]) disabled while
    /// the window is shown, and enables it while the window is hidden, so a hidden modal window
    /// leaves its owner usable. Backends call this when they first show the window and whenever
    /// a command changes its visibility, before hiding it.
    pub(crate) fn set_shown(&mut self, builder: &egui::ViewportBuilder, shown: bool) {
        if !shown {
            self.disabled_owner = None;
        } else if self.disabled_owner.is_none()
            && let Some(owner) = self.created_with.window()
        {
            self.disabled_owner = egui_winit::DisabledOwner::new(builder, owner);
        }
    }

    pub(crate) fn created_with(&self) -> CreatedOwner<WindowId> {
        self.created_with.map(|owner| owner.window_id())
    }
}

/// What [`orphaned_windows`] knows of a viewport.
pub(crate) struct OwnerLink<W> {
    /// The viewport's window.
    pub window: Option<W>,

    /// The viewport its builder names as owner.
    pub owner: Option<ViewportId>,

    pub created_with: CreatedOwner<W>,
}

/// The viewports whose windows must be dropped and created again: Windows destroyed them with
/// their owner's window, directly or through a chain of owners, or they wait for an owner that
/// now has a window.
pub(crate) fn orphaned_windows<W: Copy + PartialEq>(
    links: &std::collections::HashMap<ViewportId, OwnerLink<W>>,
) -> Vec<ViewportId> {
    let mut orphans: Vec<ViewportId> = Vec::new();
    loop {
        let found: Vec<ViewportId> = links
            .iter()
            .filter(|(id, link)| {
                if link.window.is_none() || orphans.contains(id) {
                    return false;
                }
                // An orphan's window is going away, and with it every window it owns.
                let owner_window = link
                    .owner
                    .filter(|owner| !orphans.contains(owner))
                    .and_then(|owner| links.get(&owner)?.window);
                match link.created_with {
                    CreatedOwner::None => false,
                    CreatedOwner::Waiting => owner_window.is_some(),
                    CreatedOwner::Window(created_with) => owner_window != Some(created_with),
                }
            })
            .map(|(id, _)| *id)
            .collect();
        if found.is_empty() {
            return orphans;
        }
        orphans.extend(found);
    }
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

    #[test]
    fn windows_destroyed_with_their_owner_are_created_again() {
        let [root, find, format, other, waiting] =
            ["root", "find", "format", "other", "waiting"].map(ViewportId::from_hash_of);
        let link = |window, owner, created_with| OwnerLink {
            window: Some(window),
            owner,
            created_with,
        };
        // `root` has a new window (1); `find` was owned by its old one (0), and `format` by
        // `find`'s window. `waiting` opened before `find` had a window.
        let mut links = std::collections::HashMap::from([
            (root, link(1, None, CreatedOwner::None)),
            (find, link(2, Some(root), CreatedOwner::Window(0))),
            (format, link(3, Some(find), CreatedOwner::Window(2))),
            (other, link(4, Some(root), CreatedOwner::Window(1))),
            (waiting, link(5, Some(find), CreatedOwner::Waiting)),
        ]);
        let orphans = orphaned_windows(&links);
        assert!(orphans.contains(&find));
        assert!(orphans.contains(&format), "owned through a chain of two");
        assert!(!orphans.contains(&root) && !orphans.contains(&other));

        // Once `find` has a window again, the window waiting for it is created again with it.
        links.insert(find, link(6, Some(root), CreatedOwner::Window(1)));
        links.insert(format, link(7, Some(find), CreatedOwner::Window(6)));
        assert_eq!(orphaned_windows(&links), vec![waiting]);
    }

    #[test]
    fn an_ownership_cycle_is_found() {
        let [a, b, c] = ["a", "b", "c"].map(ViewportId::from_hash_of);
        let owner_of = |id| Some(if id == a { b } else { a });
        assert!(owns_itself(a, owner_of));
        // `c` hangs off the cycle without being in it.
        assert!(!owns_itself(c, |id| if id == c {
            Some(a)
        } else {
            owner_of(id)
        }));
    }

    #[test]
    fn clipboard_actions_are_taken_in_order_leaving_paint_requests() {
        let shot = egui::ScreenshotCallback::new(|_| {});
        let mut actions = vec![
            egui_winit::ActionRequested::Screenshot(shot.clone()),
            egui_winit::ActionRequested::Cut,
            egui_winit::ActionRequested::PaintWhileHidden,
            egui_winit::ActionRequested::Copy,
            egui_winit::ActionRequested::Paste,
        ];

        let clipboard = take_clipboard_actions(&mut actions);
        assert!(
            matches!(
                clipboard.as_slice(),
                [
                    egui_winit::ActionRequested::Cut,
                    egui_winit::ActionRequested::Copy,
                    egui_winit::ActionRequested::Paste,
                ]
            ),
            "clipboard actions kept their order: {clipboard:?}"
        );
        assert!(
            matches!(
                actions.as_slice(),
                [
                    egui_winit::ActionRequested::Screenshot(cb),
                    egui_winit::ActionRequested::PaintWhileHidden,
                ] if cb == &shot
            ),
            "paint requests stayed untouched: {actions:?}"
        );
        assert!(take_clipboard_actions(&mut actions).is_empty());
    }

    #[test]
    fn clipboard_repaint_targets_parent_for_immediate_viewports() {
        let parent = ViewportId::from_hash_of("parent");
        let child = ViewportId::from_hash_of("child");
        let ids = egui::ViewportIdPair::from_self_and_parent(child, parent);

        assert_eq!(
            clipboard_repaint_target(ids, egui::ViewportClass::Immediate),
            parent
        );
        assert_eq!(
            clipboard_repaint_target(ids, egui::ViewportClass::Deferred),
            child
        );
        assert_eq!(
            clipboard_repaint_target(egui::ViewportIdPair::ROOT, egui::ViewportClass::Root),
            ViewportId::ROOT
        );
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
