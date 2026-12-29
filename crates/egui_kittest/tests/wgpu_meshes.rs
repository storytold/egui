#![cfg(feature = "wgpu")]

use egui::{Color32, Mesh, Pos2, Rect, Vec2};
use egui_kittest::{Harness, wgpu::default_wgpu_setup};
use egui_wgpu::{WgpuSetup, WgpuSetupExisting, wgpu};

const CELL: usize = 4;
const COLUMNS: usize = 64;
const ROWS: usize = 48;
const SIZE: Vec2 = Vec2::new((COLUMNS * CELL) as f32, (ROWS * CELL) as f32);

/// Fills the window with white squares in meshes of changing lengths, a draw call each.
fn meshes_of_changing_lengths(ui: &egui::Ui) {
    let mut squares = 0..COLUMNS * ROWS;
    for i in 0.. {
        let mut mesh = Mesh::default();
        for square in squares.by_ref().take(i * 37 % 60 + 1) {
            let cell = Vec2::new((square % COLUMNS) as f32, (square / COLUMNS) as f32);
            mesh.add_colored_rect(
                Rect::from_min_size((cell * CELL as f32).to_pos2(), Vec2::splat(CELL as f32)),
                Color32::WHITE,
            );
        }
        if mesh.is_empty() {
            break;
        }
        // Meshes with the same clip rectangle would become one.
        let clip = Rect::from_min_size(Pos2::ZERO, SIZE).expand(i as f32 + 1.0);
        ui.ctx()
            .layer_painter(ui.layer_id())
            .with_clip_rect(clip)
            .add(mesh);
    }
}

/// Some AMD integrated graphics lose the last triangles of an indexed draw, so this looks at every
/// adapter of the machine, not only at the software one that the other tests use.
#[test]
fn every_adapter_draws_every_triangle_of_every_mesh() {
    let WgpuSetup::CreateNew(setup) = default_wgpu_setup() else {
        unreachable!("the default setup makes a new device");
    };
    let instance = wgpu::Instance::new(setup.instance_descriptor);
    let adapters = pollster::block_on(instance.enumerate_adapters(wgpu::Backends::PRIMARY));
    for adapter in adapters {
        let info = adapter.get_info();
        let descriptor = (setup.device_descriptor)(&adapter);
        let (device, queue) =
            pollster::block_on(adapter.request_device(&descriptor)).expect("a device");
        let mut harness = Harness::builder()
            .with_size(SIZE)
            .wgpu_setup(WgpuSetup::Existing(WgpuSetupExisting {
                instance: instance.clone(),
                adapter,
                device,
                queue,
            }))
            .build_ui(|ui| meshes_of_changing_lengths(ui));
        let image = harness.render().expect("rendered");
        let missing = image.pixels().filter(|pixel| pixel.0 != [255; 4]).count();
        assert_eq!(missing, 0, "pixels missing on {info:?}");
    }
}
