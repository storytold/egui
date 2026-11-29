#![expect(rustdoc::missing_crate_level_docs)] // it's an example

use eframe::egui;

fn main() -> eframe::Result {
    env_logger::init(); // Log to stderr (if you run with `RUST_LOG=debug`).
    let options = eframe::NativeOptions {
        // `NEVER_SHOW_ROOT=0` shows the root as a third window, to compare resizing.
        never_show_root: std::env::var("NEVER_SHOW_ROOT").map_or(true, |v| v != "0"),
        // `GLOW=1` runs the glow renderer instead of wgpu.
        renderer: if std::env::var_os("GLOW").is_some() {
            eframe::Renderer::Glow
        } else {
            eframe::Renderer::Wgpu
        },
        ..Default::default()
    };
    eframe::run_native(
        "Never shown root",
        options,
        Box::new(|_cc| {
            Ok(Box::new(MyApp {
                windows: vec![(1, String::new()), (2, String::new())],
            }))
        }),
    )
}

struct MyApp {
    /// Open windows: an id and the text typed in it.
    windows: Vec<(u32, String)>,
}

impl eframe::App for MyApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        // The root is never painted, but this runs, and runs the children below.
        let ctx = ui.ctx().clone();
        let mut closed = vec![];
        for (id, text) in &mut self.windows {
            ctx.show_viewport_immediate(
                egui::ViewportId::from_hash_of(*id),
                egui::ViewportBuilder::default()
                    .with_title(format!("Window {id}"))
                    .with_inner_size([320.0, 200.0]),
                |ui, _class| {
                    egui::CentralPanel::default().show(ui, |ui| {
                        ui.label(format!("Window {id}: type here, resize, or close me"));
                        if std::env::var_os("ANIMATE").is_some() {
                            // A child that repaints every frame, to check the CPU stays bounded.
                            ui.spinner();
                            ui.request_repaint();
                        }
                        let edit =
                            ui.add_sized(ui.available_size(), egui::TextEdit::multiline(text));
                        if ui.memory(|m| m.focused().is_none()) {
                            edit.request_focus();
                        }
                    });
                    if ui.input(|i| i.viewport().close_requested()) {
                        closed.push(*id);
                    }
                },
            );
        }
        self.windows.retain(|(id, _)| !closed.contains(id));
        if self.windows.is_empty() {
            ctx.send_viewport_cmd_to(egui::ViewportId::ROOT, egui::ViewportCommand::Close);
        }
    }
}
