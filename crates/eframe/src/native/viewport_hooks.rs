//! Per-viewport native window and raw-input hooks.
//!
//! eframe exposes the root window's handles through [`crate::CreationContext`] only, and runs
//! [`crate::App::raw_input_hook`] for the root and deferred viewports but not for immediate ones.
//! Integrations that need every viewport's native window (for example to match Wayland surfaces
//! named by a protocol the windowing layer doesn't implement) or that must add input to every
//! viewport before egui processes it can set [`crate::NativeOptions::viewport_hooks`].

use core::num::NonZeroU64;
use core::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Weak};

pub use egui_winit::NativeKeyToken;
use parking_lot::RwLock;
use winit::window::{Window, WindowId};

/// Callbacks eframe makes for every viewport. All methods have empty defaults.
///
/// They run on the event loop thread, inside eframe's frame handling: keep them short and don't
/// call back into eframe or block.
pub trait ViewportHooks: Send + Sync {
    /// eframe created the native window of `viewport` (root, deferred or immediate).
    fn window_created(&self, _viewport: egui::ViewportId, _window: &winit::window::Window) {}

    /// eframe dropped `viewport`; its window is about to be (or has been) destroyed.
    fn window_destroyed(&self, _viewport: egui::ViewportId) {}

    /// eframe finished attaching a native window to `key.viewport_id()`.
    ///
    /// Unlike [`Self::window_created`], this runs only once the window is the viewport's window:
    /// its renderer surface is attached and eframe routes the window's events to the viewport.
    /// The windowless logical root and document windows that failed to open are never attached.
    /// A windowed root's window is.
    ///
    /// Each attachment has its own [`ViewportWindowKey`], also when eframe recreates the window of
    /// the same viewport, and is followed by exactly one [`Self::window_detached`] with the same
    /// key, sent to this same hooks instance. Both run on the event-loop thread.
    ///
    /// eframe keeps no strong reference to the window on your behalf. Upgrading `window` keeps the
    /// [`Window`] object alive until you drop that reference, also after
    /// [`Self::window_detached`]: eframe then stops painting the window and routing its events and
    /// drops its own references. On desktop platforms winit destroys the native window only when
    /// the [`Window`] is dropped, so a window you hold stays valid and can stay on screen, unpainted.
    ///
    /// Holding the [`Window`] does not stop the platform or the event loop from invalidating what
    /// it refers to. The event loop and its display connection end when the loop exits, whoever
    /// holds the window, and on some platforms (Wayland, for one) the raw handles depend on them.
    /// On Android the native window goes away when the app is suspended, although the [`Window`]
    /// object remains. Upgrade and drop on the event-loop thread, hold the reference only while a
    /// native operation needs the window, and have any use of its raw handles, also on other
    /// threads, finish before the event loop exits or the platform takes the window away. A failed
    /// upgrade means this window is gone; it is not permission to use some other window.
    fn window_attached(&self, _key: ViewportWindowKey, _window: Weak<Window>) {}

    /// The window attached under `key` stopped being its viewport's window.
    ///
    /// Sent once per [`Self::window_attached`], before or as eframe drops its own references to
    /// the window: when the viewport closes, when eframe recreates its window (before the new
    /// window is attached), when the app suspends, and at shutdown. Forget only the attachment
    /// with this exact key: a newer attachment of the same viewport has a different key.
    ///
    /// It may run while eframe is handling the viewport list; like the other hooks it must not
    /// call back into eframe.
    ///
    /// For an immediate viewport, this and [`Self::window_attached`] can run inside the app's own
    /// call that shows the viewport, such as [`egui::Context::show_viewport_immediate`]: don't
    /// take a lock in them that the app holds around that call.
    fn window_detached(&self, _key: ViewportWindowKey) {}

    /// Invoked for a translated native key press before eframe takes the viewport's input.
    /// Return a token for [`Self::raw_input_with_key_tokens`] or `None` to skip this key.
    /// Keys consumed by the window integration and keys from discarded input batches have no
    /// token delivered to the input hook.
    fn capture_key_token(
        &self,
        _viewport: egui::ViewportId,
        _window: &Window,
        _event: &egui::Event,
    ) -> Option<u64> {
        None
    }

    /// The raw input of one viewport (`raw_input.viewport_id`), before egui processes it. Runs for
    /// root, deferred and immediate viewports, before [`crate::App::raw_input_hook`].
    fn raw_input(&self, _ctx: &egui::Context, _raw_input: &mut egui::RawInput) {}

    /// The viewport's raw input and the newly captured key tokens indexed into its events.
    /// By default, calls [`Self::raw_input`]. An override that edits events reads their tokens
    /// before changing their positions.
    fn raw_input_with_key_tokens(
        &self,
        ctx: &egui::Context,
        raw_input: &mut egui::RawInput,
        _tokens: &[NativeKeyToken],
    ) {
        self.raw_input(ctx, raw_input);
    }

    /// Returns the publisher for a new Windows viewport's regular clipboard output.
    /// eframe uses its existing clipboard writer when this returns `None`.
    #[cfg(target_os = "windows")]
    fn windows_clipboard_publisher(&self) -> Option<Arc<dyn crate::WindowsClipboardPublisher>> {
        None
    }
}

static HOOKS: RwLock<Option<Arc<dyn ViewportHooks>>> = RwLock::new(None);

pub(crate) fn install(hooks: Option<Arc<dyn ViewportHooks>>) {
    *HOOKS.write() = hooks;
}

pub(crate) fn installed() -> Option<Arc<dyn ViewportHooks>> {
    HOOKS.read().clone()
}

pub(crate) fn with(f: impl FnOnce(&dyn ViewportHooks)) {
    if let Some(hooks) = installed() {
        f(&*hooks);
    }
}

#[cfg(target_os = "windows")]
pub(crate) fn install_windows_clipboard_publisher(state: &mut egui_winit::State) {
    with(|hooks| state.set_windows_clipboard_publisher(hooks.windows_clipboard_publisher()));
}

// ----------------------------------------------------------------------------

/// Identifies one attachment of a native window to a viewport, see
/// [`ViewportHooks::window_attached`].
///
/// Two keys are equal only if they name the same attachment. The incarnation is unique for the
/// life of the process, unlike [`WindowId`], which a platform may reuse for a later window.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ViewportWindowKey {
    viewport_id: egui::ViewportId,
    window_id: WindowId,
    incarnation: NonZeroU64,
}

impl ViewportWindowKey {
    /// The viewport the window was attached to.
    pub fn viewport_id(&self) -> egui::ViewportId {
        self.viewport_id
    }

    /// The window's winit ID at the time it was attached.
    pub fn window_id(&self) -> WindowId {
        self.window_id
    }

    /// A process-unique number for this attachment, increasing with each new one.
    pub fn incarnation(&self) -> NonZeroU64 {
        self.incarnation
    }
}

fn next_incarnation() -> NonZeroU64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    // Starts at one and would take centuries of window creation to wrap.
    NonZeroU64::new(NEXT.fetch_add(1, Ordering::Relaxed)).unwrap_or(NonZeroU64::MAX)
}

/// The window type an [`Attachment`] reports. Only [`Window`] outside of tests.
pub(crate) trait AttachedWindow {
    fn attached_window_id(&self) -> WindowId;
}

impl AttachedWindow for Window {
    fn attached_window_id(&self) -> WindowId {
        self.id()
    }
}

/// The receiver of attach and detach notifications. Only [`ViewportHooks`] outside of tests.
pub(crate) trait AttachmentHooks<W> {
    fn attached(&self, key: ViewportWindowKey, window: Weak<W>);

    fn detached(&self, key: ViewportWindowKey);
}

impl AttachmentHooks<Window> for dyn ViewportHooks {
    fn attached(&self, key: ViewportWindowKey, window: Weak<Window>) {
        self.window_attached(key, window);
    }

    fn detached(&self, key: ViewportWindowKey) {
        self.window_detached(key);
    }
}

/// eframe's record that it reported a viewport's window as attached.
///
/// Dropping it reports the detach, exactly once, to the hooks instance that saw the attach, even
/// if different hooks have been installed since. It holds only a [`Weak`] reference, which pins
/// the window's allocation (not the window), so pointer identity tells whether a viewport still
/// has the attached window.
pub(crate) struct Attachment<W, H: ?Sized + AttachmentHooks<W>> {
    key: ViewportWindowKey,
    window: Weak<W>,
    hooks: Arc<H>,
}

impl<W, H: ?Sized + AttachmentHooks<W>> Attachment<W, H> {
    /// Makes `slot` describe `window`, the current window of `viewport_id`.
    ///
    /// Does nothing if `slot` already holds this exact window. Otherwise detaches what `slot`
    /// held, then attaches `window` (if any) with a new key to the hooks `hooks` returns (if any).
    /// Call it once the window is fully installed in the viewport, and with `None` before eframe
    /// drops the viewport's window.
    pub(crate) fn sync(
        slot: &mut Option<Self>,
        viewport_id: egui::ViewportId,
        window: Option<&Arc<W>>,
        hooks: impl FnOnce() -> Option<Arc<H>>,
    ) where
        W: AttachedWindow,
    {
        if let (Some(attachment), Some(window)) = (slot.as_ref(), window)
            && attachment.key.viewport_id == viewport_id
            && core::ptr::eq(attachment.window.as_ptr(), Arc::as_ptr(window))
        {
            return;
        }
        // Detach first, so the hooks never see two attachments of one viewport at once.
        *slot = None;
        let (Some(window), Some(hooks)) = (window, hooks()) else {
            return;
        };
        let key = ViewportWindowKey {
            viewport_id,
            window_id: window.attached_window_id(),
            incarnation: next_incarnation(),
        };
        let weak = Arc::downgrade(window);
        hooks.attached(key, Weak::clone(&weak));
        *slot = Some(Self {
            key,
            window: weak,
            hooks,
        });
    }
}

impl<W, H: ?Sized + AttachmentHooks<W>> Drop for Attachment<W, H> {
    fn drop(&mut self) {
        self.hooks.detached(self.key);
    }
}

/// eframe's record of a reported native window attachment.
pub(crate) type WindowAttachment = Attachment<Window, dyn ViewportHooks>;

/// Reports `window` as the attached window of `viewport_id` to the installed hooks, see
/// [`Attachment::sync`].
pub(crate) fn sync_window(
    slot: &mut Option<WindowAttachment>,
    viewport_id: egui::ViewportId,
    window: Option<&Arc<Window>>,
) {
    Attachment::sync(slot, viewport_id, window, || HOOKS.read().clone());
}

#[cfg(test)]
mod tests {
    use core::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    struct CountRawInput(AtomicUsize);

    impl ViewportHooks for CountRawInput {
        fn raw_input(&self, _ctx: &egui::Context, raw_input: &mut egui::RawInput) {
            self.0.fetch_add(1, Ordering::Relaxed);
            raw_input.focused = false;
        }
    }

    #[test]
    fn installed_hooks_run_until_replaced() {
        let hooks = Arc::new(CountRawInput(AtomicUsize::new(0)));
        let options = crate::NativeOptions {
            viewport_hooks: Some(Arc::clone(&hooks) as Arc<dyn ViewportHooks>),
            ..Default::default()
        };
        install(options.clone().viewport_hooks);

        let ctx = egui::Context::default();
        let mut raw_input = egui::RawInput::default();
        with(|h| h.raw_input_with_key_tokens(&ctx, &mut raw_input, &[]));
        assert_eq!(hooks.0.load(Ordering::Relaxed), 1);
        assert!(!raw_input.focused, "the hook can change the input");

        install(None);
        with(|h| h.raw_input(&ctx, &mut raw_input));
        assert_eq!(hooks.0.load(Ordering::Relaxed), 1);
    }

    // The attachment logic, with stand-ins for winit windows and for the installed hooks.

    struct FakeWindow(WindowId);

    impl AttachedWindow for FakeWindow {
        fn attached_window_id(&self) -> WindowId {
            self.0
        }
    }

    fn fake_window(id: u64) -> Arc<FakeWindow> {
        Arc::new(FakeWindow(WindowId::from(id)))
    }

    #[derive(Clone, Debug, PartialEq, Eq)]
    enum Notice {
        Attached(ViewportWindowKey),
        Detached(ViewportWindowKey),
    }

    /// Records notices and keeps the registry an app would keep: removes only on an exact key.
    #[derive(Default)]
    struct Recorder {
        notices: parking_lot::Mutex<Vec<Notice>>,
        live: parking_lot::Mutex<
            std::collections::HashMap<egui::ViewportId, (ViewportWindowKey, Weak<FakeWindow>)>,
        >,
    }

    impl AttachmentHooks<FakeWindow> for Recorder {
        fn attached(&self, key: ViewportWindowKey, window: Weak<FakeWindow>) {
            self.notices.lock().push(Notice::Attached(key));
            self.live.lock().insert(key.viewport_id(), (key, window));
        }

        fn detached(&self, key: ViewportWindowKey) {
            self.notices.lock().push(Notice::Detached(key));
            let mut live = self.live.lock();
            if live
                .get(&key.viewport_id())
                .is_some_and(|(live, _)| *live == key)
            {
                live.remove(&key.viewport_id());
            }
        }
    }

    impl Recorder {
        fn take(&self) -> Vec<Notice> {
            core::mem::take(&mut *self.notices.lock())
        }

        /// What an app resolves at dialog time for the key it pinned.
        fn resolve(&self, key: ViewportWindowKey) -> Option<Arc<FakeWindow>> {
            let live = self.live.lock();
            let (live_key, window) = live.get(&key.viewport_id())?;
            (*live_key == key).then(|| window.upgrade()).flatten()
        }
    }

    type FakeAttachment = Attachment<FakeWindow, Recorder>;

    fn document() -> egui::ViewportId {
        egui::ViewportId::from_hash_of("document")
    }

    fn sync(
        slot: &mut Option<FakeAttachment>,
        id: egui::ViewportId,
        window: Option<&Arc<FakeWindow>>,
        hooks: &Arc<Recorder>,
    ) {
        Attachment::sync(slot, id, window, || Some(Arc::clone(hooks)));
    }

    fn attached_key(notices: &[Notice]) -> ViewportWindowKey {
        match notices {
            [Notice::Attached(key)] => *key,
            other => panic!("expected one attach, got {other:?}"),
        }
    }

    #[test]
    fn attach_reports_the_installed_window_once() {
        let hooks = Arc::new(Recorder::default());
        let window = fake_window(7);
        let mut slot = None;

        sync(&mut slot, document(), Some(&window), &hooks);
        let key = attached_key(&hooks.take());
        assert_eq!(key.viewport_id(), document(), "keyed by the exact viewport");
        assert_eq!(
            key.window_id(),
            WindowId::from(7),
            "and by the window it got"
        );
        let resolved = hooks.resolve(key).expect("the live window resolves");
        assert!(Arc::ptr_eq(&resolved, &window), "to the very same window");
        drop(resolved);

        sync(&mut slot, document(), Some(&window), &hooks);
        assert_eq!(
            hooks.take(),
            [],
            "syncing the same window again reports nothing"
        );
        assert_eq!(
            Arc::strong_count(&window),
            1,
            "eframe's record keeps no strong reference to the window"
        );
    }

    #[test]
    fn detach_reports_the_exact_key_once() {
        let hooks = Arc::new(Recorder::default());
        let window = fake_window(7);
        let mut slot = None;
        sync(&mut slot, document(), Some(&window), &hooks);
        let key = attached_key(&hooks.take());

        sync(&mut slot, document(), None, &hooks);
        assert_eq!(
            hooks.take(),
            [Notice::Detached(key)],
            "detached with the same key"
        );
        assert!(
            hooks.resolve(key).is_none(),
            "a detached key no longer resolves"
        );

        sync(&mut slot, document(), None, &hooks);
        drop(slot);
        assert_eq!(hooks.take(), [], "never detached twice");
    }

    #[test]
    fn dropping_the_viewport_detaches_once() {
        let hooks = Arc::new(Recorder::default());
        let window = fake_window(7);
        let mut slot = None;
        sync(&mut slot, document(), Some(&window), &hooks);
        let key = attached_key(&hooks.take());

        drop(slot);
        assert_eq!(
            hooks.take(),
            [Notice::Detached(key)],
            "teardown detaches once"
        );
    }

    #[test]
    fn recreation_detaches_the_old_key_before_attaching_a_new_one() {
        let hooks = Arc::new(Recorder::default());
        let old = fake_window(7);
        let mut slot = None;
        sync(&mut slot, document(), Some(&old), &hooks);
        let old_key = attached_key(&hooks.take());

        // Something else (here: a renderer resource) still holds the old window, and the
        // platform reuses its window ID for the new one.
        let still_held = Arc::clone(&old);
        drop(old);
        let new = fake_window(7);
        sync(&mut slot, document(), Some(&new), &hooks);

        let notices = hooks.take();
        let [Notice::Detached(detached), Notice::Attached(new_key)] = notices.as_slice() else {
            panic!("expected detach then attach, got {notices:?}");
        };
        assert_eq!(*detached, old_key, "the old attachment is detached first");
        assert_ne!(*new_key, old_key, "the new window has a new key");
        assert_eq!(
            new_key.window_id(),
            old_key.window_id(),
            "despite a reused ID"
        );
        assert!(
            new_key.incarnation() > old_key.incarnation(),
            "incarnations increase"
        );

        assert!(
            hooks.resolve(old_key).is_none(),
            "the old key stays invalid although its window can still be upgraded"
        );
        let resolved = hooks.resolve(*new_key).expect("the new key resolves");
        assert!(Arc::ptr_eq(&resolved, &new), "to the new window");
        assert!(!Arc::ptr_eq(&resolved, &still_held), "never the old one");

        // A late detach of the old key must not remove the newer attachment.
        hooks.detached(old_key);
        assert!(
            hooks.resolve(*new_key).is_some(),
            "old detach can't remove the new attach"
        );
    }

    #[test]
    fn a_stale_weak_fails_after_the_window_is_destroyed() {
        let hooks = Arc::new(Recorder::default());
        let window = fake_window(7);
        let mut slot = None;
        sync(&mut slot, document(), Some(&window), &hooks);
        let key = attached_key(&hooks.take());
        let weak = Weak::clone(&hooks.live.lock()[&document()].1);

        sync(&mut slot, document(), None, &hooks);
        drop(window);
        assert!(
            weak.upgrade().is_none(),
            "the weak can't revive a destroyed window"
        );
        assert!(hooks.resolve(key).is_none(), "nor does the key resolve");
    }

    #[test]
    fn reopening_the_same_viewport_gets_a_new_key() {
        let hooks = Arc::new(Recorder::default());
        let mut slot = None;
        let first = fake_window(7);
        sync(&mut slot, document(), Some(&first), &hooks);
        let first_key = attached_key(&hooks.take());
        drop(slot); // pruned
        drop(first);
        assert_eq!(
            hooks.take(),
            [Notice::Detached(first_key)],
            "pruning detaches"
        );

        let mut slot = None; // reopened
        let second = fake_window(7);
        sync(&mut slot, document(), Some(&second), &hooks);
        let second_key = attached_key(&hooks.take());
        assert_eq!(
            second_key.viewport_id(),
            first_key.viewport_id(),
            "same viewport"
        );
        assert_ne!(second_key, first_key, "a different attachment");
        assert!(
            hooks.resolve(first_key).is_none(),
            "the earlier key stays stale"
        );
    }

    #[test]
    fn detach_goes_to_the_hooks_that_saw_the_attach() {
        let first_hooks = Arc::new(Recorder::default());
        let later_hooks = Arc::new(Recorder::default());
        let mut slot = None;
        let window = fake_window(7);
        sync(&mut slot, document(), Some(&window), &first_hooks);
        let key = attached_key(&first_hooks.take());

        // Different hooks are installed now; this window stays attached to the first.
        sync(&mut slot, document(), Some(&window), &later_hooks);
        assert_eq!(later_hooks.take(), [], "no attach to the later hooks");

        let replacement = fake_window(8);
        sync(&mut slot, document(), Some(&replacement), &later_hooks);
        assert_eq!(
            first_hooks.take(),
            [Notice::Detached(key)],
            "detached where attached"
        );
        let new_key = attached_key(&later_hooks.take());

        drop(slot);
        assert_eq!(first_hooks.take(), [], "the first hooks hear nothing more");
        assert_eq!(
            later_hooks.take(),
            [Notice::Detached(new_key)],
            "the later ones do"
        );
    }

    #[test]
    fn nothing_is_attached_without_hooks_or_without_a_window() {
        let hooks = Arc::new(Recorder::default());
        let window = fake_window(7);
        let mut slot: Option<FakeAttachment> = None;

        Attachment::sync(&mut slot, document(), Some(&window), || None);
        assert!(slot.is_none(), "no hooks installed, nothing to report to");

        sync(&mut slot, egui::ViewportId::ROOT, None, &hooks);
        assert!(slot.is_none(), "a logical root has no window to attach");
        assert_eq!(hooks.take(), [], "and nothing is reported");

        // Hooks installed later still see the window at its next sync.
        sync(&mut slot, document(), Some(&window), &hooks);
        attached_key(&hooks.take());
    }

    #[test]
    fn moving_a_window_to_another_viewport_is_a_new_attachment() {
        let hooks = Arc::new(Recorder::default());
        let window = fake_window(7);
        let mut slot = None;
        sync(&mut slot, document(), Some(&window), &hooks);
        let key = attached_key(&hooks.take());

        sync(&mut slot, egui::ViewportId::ROOT, Some(&window), &hooks);
        let notices = hooks.take();
        assert_eq!(notices.len(), 2, "detach and attach: {notices:?}");
        assert_eq!(
            notices[0],
            Notice::Detached(key),
            "the old viewport's key goes first"
        );
        let Notice::Attached(root_key) = notices[1] else {
            panic!("expected an attach, got {notices:?}");
        };
        assert_eq!(
            root_key.viewport_id(),
            egui::ViewportId::ROOT,
            "keyed by the new viewport"
        );
    }

    // Registry and `Arc` semantics with a stand-in window: no native surface or display here. The
    // native close-while-held case is `native_fixtures::lease_across_close` in the wgpu integration.
    #[test]
    fn a_held_window_outlives_its_detach_until_released() {
        let hooks = Arc::new(Recorder::default());
        let other = egui::ViewportId::from_hash_of("other document");
        let (window, peer) = (fake_window(7), fake_window(8));
        let (mut slot, mut peer_slot) = (None, None);
        sync(&mut slot, document(), Some(&window), &hooks);
        let key = attached_key(&hooks.take());
        sync(&mut peer_slot, other, Some(&peer), &hooks);
        let peer_key = attached_key(&hooks.take());

        // A dialog parented to the document holds the window it resolved for its whole run.
        let lease = hooks.resolve(key).expect("resolved when the dialog opens");
        let weak = Arc::downgrade(&lease);

        // The document closes while the dialog is open: eframe detaches and drops its window.
        drop(slot);
        drop(window);
        assert_eq!(
            hooks.take(),
            [Notice::Detached(key)],
            "closing detaches once"
        );
        assert!(
            hooks.resolve(key).is_none(),
            "the answer's key no longer resolves"
        );
        assert!(
            weak.upgrade().is_some(),
            "but the held window stays valid for the dialog"
        );
        let peer_now = hooks
            .resolve(peer_key)
            .expect("other documents are unaffected");
        assert!(Arc::ptr_eq(&peer_now, &peer), "including their window");
        drop(peer_now);

        // Reopening the document attaches a different window under a new key.
        let mut slot = None;
        let reopened = fake_window(7);
        sync(&mut slot, document(), Some(&reopened), &hooks);
        let reopened_key = attached_key(&hooks.take());
        assert_ne!(
            reopened_key, key,
            "the old dialog's key never matches the reopened one"
        );
        assert!(!Arc::ptr_eq(&lease, &reopened), "nor does its window");

        // Releasing the lease destroys the old window; nothing else kept it alive.
        drop(lease);
        assert!(weak.upgrade().is_none(), "released windows are destroyed");
        assert_eq!(hooks.take(), [], "releasing reports nothing more");
        drop((slot, peer_slot));
    }
}
