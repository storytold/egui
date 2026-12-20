use core::num::NonZeroU32;
use std::{io, sync::Arc};

use egui::{Event, Key, OutputCommand, ViewportId, epaint::mutex::Mutex};
use raw_window_handle::{HasWindowHandle as _, RawWindowHandle};
use windows_sys::Win32::UI::{
    Input::KeyboardAndMouse::{MAPVK_VK_TO_VSC, MapVirtualKeyW, VK_A, VK_V},
    WindowsAndMessaging::{PostMessageW, WM_KEYDOWN, WM_KEYUP},
};
use winit::{
    application::ApplicationHandler,
    event::WindowEvent,
    event_loop::{ActiveEventLoop, EventLoop, EventLoopProxy},
    platform::windows::EventLoopBuilderExtWindows as _,
    window::{Window, WindowId},
};

use crate::{
    NativeKeyToken, State, WindowsClipboardOutput, WindowsClipboardPublication,
    WindowsClipboardPublisher,
};

#[test]
fn native_key_tokens_are_captured_before_the_viewport_takes_its_input() {
    let event_loop = EventLoop::with_user_event()
        .with_any_thread(true)
        .build()
        .expect("create the Windows test event loop");
    let document = ViewportId::from_hash_of("document");
    let mut probe = Probe {
        proxy: event_loop.create_proxy(),
        document,
        input: Vec::new(),
        observations: Vec::new(),
        sequence: 10,
        done: false,
    };
    event_loop
        .run_app(&mut probe)
        .expect("run the native key fixture");
    assert!(probe.done, "the drain event checks both windows");
    assert_eq!(
        probe.observations,
        [
            (ViewportId::ROOT, Key::V, 10),
            (document, Key::A, 20),
            (ViewportId::ROOT, Key::V, 30)
        ],
        "each key press captures its sequence and viewport before either window drains"
    );
}

struct Probe {
    proxy: EventLoopProxy<()>,
    document: ViewportId,
    input: Vec<(Window, State)>,
    observations: Vec<(ViewportId, Key, u64)>,
    sequence: u64,
    done: bool,
}

impl ApplicationHandler<()> for Probe {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        for viewport in [ViewportId::ROOT, self.document] {
            let window = event_loop
                .create_window(Window::default_attributes().with_visible(false))
                .expect("create a hidden test window");
            let mut state = State::new(
                egui::Context::default(),
                viewport,
                event_loop,
                None,
                None,
                None,
            );
            state.set_clipboard_shortcuts(false);
            self.input.push((window, state));
        }

        let root = &self.input[0].0;
        let child = &self.input[1].0;
        post_key(root, VK_V, KeyMessage::Press);
        post_key(child, VK_A, KeyMessage::Press);
        post_key(root, VK_V, KeyMessage::Repeat);
        post_key(root, VK_V, KeyMessage::Release);
        post_key(child, VK_A, KeyMessage::Release);
        self.proxy.send_event(()).expect("enqueue the input drain");
    }

    fn window_event(
        &mut self,
        _event_loop: &ActiveEventLoop,
        window_id: WindowId,
        event: WindowEvent,
    ) {
        let Some((window, state)) = self
            .input
            .iter_mut()
            .find(|(window, _)| window.id() == window_id)
        else {
            return;
        };
        let _ = state.on_window_event_with_key_capture(window, &event, |viewport, event| {
            let Event::Key {
                physical_key: Some(key @ (Key::V | Key::A)),
                pressed: true,
                ..
            } = event
            else {
                return None;
            };
            let token = self.sequence;
            self.sequence += 10;
            self.observations.push((viewport, *key, token));
            Some(token)
        });
    }

    fn user_event(&mut self, event_loop: &ActiveEventLoop, (): ()) {
        assert_eq!(
            self.sequence, 40,
            "both windows deliver key presses before the input is taken"
        );
        self.sequence = 100;
        let (root, root_state) = &mut self.input[0];
        assert_keys(root, root_state, &[(Key::V, 10), (Key::V, 30)]);
        let (child, child_state) = &mut self.input[1];
        let child_token = assert_keys(child, child_state, &[(Key::A, 20)])
            .pop()
            .expect("the child key has a token");
        assert_clipboard_publication(child, child_state, self.document, child_token.token);
        self.done = true;
        event_loop.exit();
    }
}

fn assert_keys(window: &Window, state: &mut State, expected: &[(Key, u64)]) -> Vec<NativeKeyToken> {
    let (input, tokens) = state.take_egui_input_with_key_tokens(window);
    let keys: Vec<_> = tokens
        .iter()
        .map(|NativeKeyToken { event_index, token }| {
            let Event::Key {
                physical_key: Some(key),
                pressed: true,
                ..
            } = input.events[*event_index]
            else {
                panic!("token {token} points to another event");
            };
            (key, *token)
        })
        .collect();
    assert_eq!(
        keys, expected,
        "the batch retains the tokens captured before the drain"
    );
    let (_, drained) = state.take_egui_input_with_key_tokens(window);
    assert!(
        drained.is_empty(),
        "the next drain cannot return a consumed token"
    );
    tokens
}

fn assert_clipboard_publication(
    window: &Window,
    state: &mut State,
    viewport: ViewportId,
    key: u64,
) {
    let publisher = Arc::new(PublicationProbe::default());
    let clipboard_publisher = Arc::clone(&publisher);
    state.set_windows_clipboard_publisher(Some(clipboard_publisher));
    state.handle_platform_output(
        window,
        egui::PlatformOutput {
            commands: vec![
                OutputCommand::CopyText("earlier selection".to_owned()),
                OutputCommand::CopyText(format!("selection for key {key}")),
            ],
            ..Default::default()
        },
    );

    assert_eq!(
        *publisher.attempts.lock(),
        [(viewport, window.id(), "selection for key 20".to_owned())],
        "only the final copy for the child's key reaches the publisher"
    );
    assert_eq!(
        *publisher.receipts.lock(),
        [(viewport, sample_publication())],
        "the publisher reports the receipt for that viewport"
    );
}

fn sample_publication() -> WindowsClipboardPublication {
    WindowsClipboardPublication {
        sequence: NonZeroU32::new(112).expect("the fixture sequence is nonzero"),
        owner: Some(43),
        formats: vec![13],
    }
}

#[derive(Default)]
struct PublicationProbe {
    attempts: Mutex<Vec<(ViewportId, WindowId, String)>>,
    receipts: Mutex<Vec<(ViewportId, WindowsClipboardPublication)>>,
}

impl WindowsClipboardPublisher for PublicationProbe {
    fn publish(
        &self,
        window: &Window,
        viewport: ViewportId,
        output: WindowsClipboardOutput<'_>,
    ) -> io::Result<WindowsClipboardPublication> {
        let WindowsClipboardOutput::Text(text) = output else {
            panic!("the fixture publishes text");
        };
        self.attempts
            .lock()
            .push((viewport, window.id(), text.to_owned()));
        Ok(sample_publication())
    }

    fn publication_finished(
        &self,
        viewport: ViewportId,
        result: io::Result<WindowsClipboardPublication>,
    ) {
        let publication = result.expect("the fixture publishes successfully");
        self.receipts.lock().push((viewport, publication));
    }
}

#[derive(Clone, Copy)]
enum KeyMessage {
    Press,
    Repeat,
    Release,
}

fn post_key(window: &Window, key: u16, action: KeyMessage) {
    let raw = window
        .window_handle()
        .expect("get the test window handle")
        .as_raw();
    let RawWindowHandle::Win32(raw) = raw else {
        panic!("expected a Windows window handle");
    };
    // SAFETY: `key` is a Windows virtual key constant.
    #[expect(unsafe_code, reason = "Windows virtual key to scan-code lookup")]
    let scan = unsafe { MapVirtualKeyW(u32::from(key), MAPVK_VK_TO_VSC) };
    let (message, transition) = match action {
        KeyMessage::Press => (WM_KEYDOWN, 0),
        KeyMessage::Repeat => (WM_KEYDOWN, 1 << 30),
        KeyMessage::Release => (WM_KEYUP, 3 << 30),
    };
    let key_data = transition | (scan << 16) | 1;
    // SAFETY: The test owns this window and posts a key message with scalar arguments.
    #[expect(unsafe_code, reason = "post a native key event to a test window")]
    let success = unsafe {
        PostMessageW(
            raw.hwnd.get() as _,
            message,
            usize::from(key),
            key_data as isize,
        )
    };
    assert_ne!(success, 0, "post a keyboard message to the test window");
}
