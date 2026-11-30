//! Private, cross-platform QA fixture for the logical native root. It does not choose a fallback renderer.

#[cfg(all(
    not(target_arch = "wasm32"),
    any(feature = "glow", feature = "wgpu_no_default_features")
))]
#[expect(
    clippy::print_stderr,
    reason = "native QA uses these fixture markers without logging user text or token values"
)]
mod native {
    use std::{sync::Arc, time::Instant};

    use eframe::{App, CreationContext, Frame, NativeOptions, Renderer, RootViewportMode, egui};
    use egui::{Context, ViewportBuilder, ViewportClass, ViewportCommand, ViewportId};
    use parking_lot::Mutex;
    use winit::window::Window;

    struct Observe;

    impl eframe::ViewportHooks for Observe {
        fn window_created(&self, id: ViewportId, window: &Window) {
            eprintln!(
                "fixture created {id:?} {:?} {:?}",
                window.id(),
                window.inner_size()
            );
        }

        fn window_destroyed(&self, id: ViewportId) {
            eprintln!("fixture destroyed {id:?}");
        }
    }

    struct Document {
        id: ViewportId,
        title: &'static str,
        text: String,
        saved_text: String,
        open: bool,
        confirm_close: bool,
        focused: bool,
        rect: Option<egui::Rect>,
    }

    impl Document {
        fn new(title: &'static str) -> Self {
            Self {
                id: ViewportId::from_hash_of(title),
                title,
                text: String::new(),
                saved_text: String::new(),
                open: true,
                confirm_close: false,
                focused: false,
                rect: None,
            }
        }

        fn ui(&mut self, ui: &mut egui::Ui, class: ViewportClass, parent: &Context) {
            assert!(
                matches!(class, ViewportClass::Immediate | ViewportClass::Deferred),
                "the document must not be embedded in the controller"
            );
            ui.heading(self.title);
            let editor = ui.text_edit_singleline(&mut self.text);
            let focused = ui.input(|input| input.focused);
            if focused && !self.focused {
                editor.request_focus();
                eprintln!("fixture keyboard-enter {:?} {}", self.id, self.title);
            }
            self.focused = focused;
            if editor.changed() {
                eprintln!(
                    "fixture edit {:?}: {} chars (dirty={})",
                    self.id,
                    self.text.chars().count(),
                    self.text != self.saved_text
                );
            }
            let (close, rect) = ui.input(|input| {
                let viewport = input.viewport();
                (viewport.close_requested(), viewport.inner_rect)
            });
            if self.rect != rect {
                self.rect = rect;
                eprintln!("fixture geometry {:?} {rect:?}", self.id);
            }
            if close {
                eprintln!("fixture close requested {:?}", self.id);
                self.confirm_close = self.text != self.saved_text;
                if !self.confirm_close {
                    self.open = false;
                }
            }
            if self.confirm_close {
                ui.label("Unsaved text");
                ui.horizontal(|ui| {
                    if ui.button("Cancel").clicked() {
                        self.confirm_close = false;
                        ui.ctx().send_viewport_cmd(ViewportCommand::CancelClose);
                    }
                    if ui.button("Save and close").clicked() {
                        self.saved_text.clone_from(&self.text);
                        self.open = false;
                    }
                    if ui.button("Discard and close").clicked() {
                        self.open = false;
                    }
                });
            }
            if !self.open {
                parent.request_repaint_of(ViewportId::ROOT);
            }
        }
    }

    struct Probe {
        logical: bool,
        deferred: bool,
        reopen_once: bool,
        deadline: Option<Instant>,
        docs: Vec<Arc<Mutex<Document>>>,
        scripted_order: Option<[usize; 2]>,
        script_next: usize,
        script_when: Option<Instant>,
    }

    impl App for Probe {
        fn ui(&mut self, ui: &mut egui::Ui, frame: &mut Frame) {
            assert_eq!(
                frame.winit_window().is_none(),
                self.logical,
                "root frame handles must match its configured mode"
            );
            if !self.logical {
                ui.heading("Ordinary root control");
            }
            let root = ui.ctx().clone();
            let now = Instant::now();
            if let Some(deadline) = self.deadline {
                if now < deadline {
                    root.request_repaint_after(deadline - now);
                    return;
                }
                self.deadline = None;
                self.docs = ["Windowless QA Red", "Windowless QA Blue"]
                    .into_iter()
                    .map(|title| Arc::new(Mutex::new(Document::new(title))))
                    .collect();
                self.script_next = 0;
                self.script_when = self
                    .scripted_order
                    .map(|_| now + core::time::Duration::from_millis(220));
                eprintln!("fixture opened from the zero-document controller timer");
            }
            for doc in &self.docs {
                let (id, title) = {
                    let doc = doc.lock();
                    if !doc.open {
                        continue;
                    }
                    (doc.id, doc.title)
                };
                let builder = ViewportBuilder::default()
                    .with_title(title)
                    .with_inner_size([430.0, 270.0]);
                if self.deferred {
                    let doc = Arc::clone(doc);
                    let parent = root.clone();
                    root.show_viewport_deferred(id, builder, move |ui, class| {
                        doc.lock().ui(ui, class, &parent);
                    });
                } else {
                    let _ = root.try_show_viewport_immediate(id, builder, |ui, class| {
                        doc.lock().ui(ui, class, &root);
                    });
                }
            }
            if let (Some(order), Some(when)) = (self.scripted_order, self.script_when)
                && let Some(&next) = order.get(self.script_next)
            {
                if now >= when {
                    let id = self.docs[next].lock().id;
                    eprintln!("fixture scripted close {id:?}");
                    root.send_viewport_cmd_to(id, ViewportCommand::Close);
                    self.script_next += 1;
                    let delay = core::time::Duration::from_millis(260);
                    self.script_when = Some(now + delay);
                    root.request_repaint_after(delay);
                } else {
                    root.request_repaint_after(when - now);
                }
            }
            if self.docs.iter().all(|doc| !doc.lock().open) {
                if self.reopen_once {
                    self.reopen_once = false;
                    let wait = core::time::Duration::from_secs(2);
                    self.deadline = Some(now + wait);
                    eprintln!("fixture now zero documents; reopen scheduled");
                    root.request_repaint_after(wait);
                } else if !ui.input(|input| input.viewport().close_requested()) {
                    eprintln!("fixture explicit quit after last document");
                    root.send_viewport_cmd_to(ViewportId::ROOT, ViewportCommand::Close);
                }
            }
        }

        fn on_viewport_open_failed(&mut self, failure: &eframe::ViewportOpenFailure) {
            eprintln!(
                "fixture open failed {:?} {:?}: {}",
                failure.viewport_id, failure.stage, failure.error
            );
            if let Some(document) = self
                .docs
                .iter()
                .find(|doc| doc.lock().id == failure.viewport_id)
            {
                document.lock().open = false;
            }
        }

        fn persist_egui_memory(&self) -> bool {
            false
        }
    }

    #[cfg(feature = "glow")]
    #[expect(
        unsafe_code,
        reason = "the creation callback owns the current renderer context"
    )]
    fn log_gl_renderer(gl: &eframe::glow::Context) {
        use eframe::glow::{HasContext as _, RENDERER, VERSION};
        // SAFETY: this runs inside AppCreator while eframe's Glow context is current.
        let (renderer, version) = unsafe {
            (
                gl.get_parameter_string(RENDERER),
                gl.get_parameter_string(VERSION),
            )
        };
        eprintln!("fixture Glow renderer {renderer}; GL version {version}");
    }

    pub fn run() -> Result<(), Box<dyn core::error::Error>> {
        let mut args = std::env::args().skip(1);
        let renderer = match args.next().as_deref() {
            #[cfg(feature = "wgpu_no_default_features")]
            Some("wgpu") => Renderer::Wgpu,
            #[cfg(feature = "glow")]
            Some("glow") => Renderer::Glow,
            _ => return Err("pass an enabled renderer: wgpu or glow".into()),
        };
        let logical = match args.next().as_deref() {
            Some("windowless") => true,
            Some("windowed") => false,
            _ => return Err("pass windowless or windowed".into()),
        };
        let deferred = match args.next().as_deref() {
            Some("deferred") => true,
            Some("immediate") => false,
            _ => return Err("pass immediate or deferred".into()),
        };
        let reopen_once = args.next().as_deref() == Some("reopen");
        let scripted_order = match std::env::var("EFRAME_SCRIPTED_CLOSE_ORDER").as_deref() {
            Ok("red-first") => Some([0, 1]),
            Ok("blue-first") => Some([1, 0]),
            _ => None,
        };
        let creator = move |cc: &CreationContext<'_>| -> Result<Box<dyn App>, _> {
            assert_eq!(
                cc.winit_window().is_none(),
                logical,
                "root creation handles must match its configured mode"
            );
            #[cfg(feature = "wgpu_no_default_features")]
            if let Some(state) = &cc.wgpu_render_state {
                let adapter = state.adapter.get_info();
                eprintln!(
                    "fixture wgpu adapter {} {:?} {:?}",
                    adapter.name, adapter.backend, adapter.device_type
                );
            }
            #[cfg(feature = "glow")]
            if let Some(gl) = &cc.gl {
                log_gl_renderer(gl);
            }
            Ok(Box::new(Probe {
                logical,
                deferred,
                reopen_once,
                deadline: Some(Instant::now() + core::time::Duration::from_millis(300)),
                docs: Vec::new(),
                scripted_order,
                script_next: 0,
                script_when: None,
            }))
        };
        eframe::run_native(
            "Windowless QA",
            NativeOptions {
                renderer,
                root_viewport_mode: if logical {
                    RootViewportMode::Windowless
                } else {
                    RootViewportMode::Windowed
                },
                viewport: ViewportBuilder::default()
                    .with_title("Windowless QA Controller")
                    .with_inner_size([380.0, 200.0]),
                persist_window: false,
                viewport_hooks: Some(Arc::new(Observe)),
                ..Default::default()
            },
            Box::new(creator),
        )?;
        eprintln!("fixture exited normally");
        Ok(())
    }
}

#[cfg(all(
    not(target_arch = "wasm32"),
    any(feature = "glow", feature = "wgpu_no_default_features")
))]
fn main() -> Result<(), Box<dyn core::error::Error>> {
    native::run()
}

#[cfg(not(all(
    not(target_arch = "wasm32"),
    any(feature = "glow", feature = "wgpu_no_default_features")
)))]
fn main() {}
