use core::{iter::once, time::Duration};
use std::sync::Arc;

use egui::{TextureId, TexturesDelta};
use egui_wgpu::{RenderState, ScreenDescriptor, WgpuSetup, wgpu};
use image::RgbaImage;
use web_time::Instant;

use crate::texture_to_image::texture_to_image;

/// Timeout for waiting on a graphics driver to finish rendering.
///
/// Windows will reset native drivers after 2 seconds of being stuck (known was TDR - timeout detection & recovery).
/// What we really want to protect here against is undetected errors that lead to device loss
/// and therefore infinite waits it happens occasionally on MacOS/Metal as of writing.
///
/// Software rasterizers like lavapipe have no such limit: they have no device to lose,
/// and on a busy computer they can take much longer.
const WAIT_TIMEOUT: Duration = Duration::from_secs(10);

/// The longest time that a single poll waits.
///
/// The OpenGL backend of wgpu never waits for more than 2.1 seconds, whatever the timeout is,
/// so longer waits take several polls.
const WAIT_STEP: Duration = Duration::from_secs(1);

/// Block until the device has finished the submission.
///
/// Fails with [`wgpu::PollError::Timeout`] after [`WAIT_TIMEOUT`],
/// except on a software rasterizer, which gets all the time it needs.
pub(crate) fn wait_for_submission(
    device: &wgpu::Device,
    submission_index: &wgpu::SubmissionIndex,
) -> Result<(), wgpu::PollError> {
    wait_in_steps(device.adapter_info().device_type, |timeout| {
        let start = Instant::now();
        let result = device.poll(wgpu::PollType::Wait {
            submission_index: Some(submission_index.clone()),
            timeout: Some(timeout),
        });
        (result, start.elapsed())
    })
}

/// Call `poll` with a timeout until it reports something other than a timeout.
///
/// `poll` returns its result and how long it took.
fn wait_in_steps(
    device_type: wgpu::DeviceType,
    mut poll: impl FnMut(Duration) -> (Result<wgpu::PollStatus, wgpu::PollError>, Duration),
) -> Result<(), wgpu::PollError> {
    let limit = (device_type != wgpu::DeviceType::Cpu).then_some(WAIT_TIMEOUT);
    let mut waited = Duration::ZERO;
    loop {
        let step = limit.map_or(WAIT_STEP, |limit| {
            limit.saturating_sub(waited).min(WAIT_STEP)
        });
        let (result, elapsed) = poll(step);
        match result {
            Ok(_) => return Ok(()),
            Err(wgpu::PollError::Timeout) => {}
            Err(err) => return Err(err),
        }
        waited += elapsed;

        // The OpenGL backend also reports a failed wait as a timeout, and does so at once.
        // Waiting again would fail in the same way, without an end.
        let failed = elapsed < step / 2;
        if failed || limit.is_some_and(|limit| limit <= waited) {
            return Err(wgpu::PollError::Timeout);
        }
    }
}

/// Default wgpu setup used for the wgpu renderer.
pub fn default_wgpu_setup() -> egui_wgpu::WgpuSetup {
    // No display handle needed for headless testing — we don't present to a window.
    let mut setup = egui_wgpu::WgpuSetupCreateNew::without_display_handle();

    // WebGPU not supported yet since we rely on blocking screenshots.
    setup
        .instance_descriptor
        .backends
        .remove(wgpu::Backends::BROWSER_WEBGPU);

    // Prefer software rasterizers.
    setup.native_adapter_selector = Some(Arc::new(|adapters, _surface| {
        let mut adapters = adapters.iter().collect::<Vec<_>>();

        // Adapters are already sorted by preferred backend by wgpu, but let's be explicit.
        adapters.sort_by_key(|a| match a.get_info().backend {
            wgpu::Backend::Metal => 0,
            wgpu::Backend::Vulkan => 1,
            wgpu::Backend::Dx12 => 2,
            wgpu::Backend::Gl => 4,
            wgpu::Backend::BrowserWebGpu => 6,
            wgpu::Backend::Noop => 7,
        });

        // Prefer CPU adapters, otherwise if we can't, prefer discrete GPU over integrated GPU.
        adapters.sort_by_key(|a| match a.get_info().device_type {
            wgpu::DeviceType::Cpu => 0, // CPU is the best for our purposes!
            wgpu::DeviceType::DiscreteGpu => 1,
            wgpu::DeviceType::Other
            | wgpu::DeviceType::IntegratedGpu
            | wgpu::DeviceType::VirtualGpu => 2,
        });

        adapters
            .first()
            .map(|a| (*a).clone())
            .ok_or_else(|| "No adapter found".to_owned())
    }));

    egui_wgpu::WgpuSetup::CreateNew(setup)
}

pub fn create_render_state(
    setup: WgpuSetup,
    options: egui_wgpu::RendererOptions,
) -> egui_wgpu::RenderState {
    // No display handle needed for headless testing — we don't present to a window.
    let instance = pollster::block_on(setup.new_instance());

    pollster::block_on(egui_wgpu::RenderState::create(
        &egui_wgpu::WgpuConfiguration {
            wgpu_setup: setup,
            ..Default::default()
        },
        &instance,
        None,
        options,
    ))
    .expect("Failed to create render state")
}

/// Utility to render snapshots from a [`crate::Harness`] using [`egui_wgpu`].
pub struct WgpuTestRenderer {
    render_state: RenderState,
    textures_to_free: Vec<TextureId>,
}

impl Default for WgpuTestRenderer {
    fn default() -> Self {
        Self::new()
    }
}

impl WgpuTestRenderer {
    /// Create a new [`WgpuTestRenderer`] with the default setup.
    pub fn new() -> Self {
        Self::from_setup(default_wgpu_setup())
    }

    /// Create a new [`WgpuTestRenderer`] with the given setup.
    pub fn from_setup(setup: WgpuSetup) -> Self {
        Self {
            render_state: create_render_state(setup, egui_wgpu::RendererOptions::PREDICTABLE),
            textures_to_free: Vec::new(),
        }
    }

    /// Create a new [`WgpuTestRenderer`] from an existing [`RenderState`].
    ///
    /// # Panics
    /// Panics if the [`RenderState`] has been used before.
    pub fn from_render_state(render_state: RenderState) -> Self {
        assert!(
            render_state
                .renderer
                .read()
                .texture(&egui::epaint::TextureId::Managed(0))
                .is_none(),
            "The RenderState passed in has been used before, pass in a fresh RenderState instead."
        );
        Self {
            render_state,
            textures_to_free: Vec::new(),
        }
    }

    /// Create a new [`WgpuTestRenderer`] with custom render options.
    pub fn with_render_options(options: egui_wgpu::RendererOptions) -> Self {
        Self {
            render_state: create_render_state(default_wgpu_setup(), options),
            textures_to_free: Vec::new(),
        }
    }
}

impl crate::TestRenderer for WgpuTestRenderer {
    #[cfg(feature = "eframe")]
    fn setup_eframe(&self, cc: &mut eframe::CreationContext<'_>, frame: &mut eframe::Frame) {
        cc.wgpu_render_state = Some(self.render_state.clone());
        frame.wgpu_render_state = Some(self.render_state.clone());
    }

    fn handle_delta(&mut self, delta: &mut TexturesDelta) {
        let mut renderer = self.render_state.renderer.write();
        // The new step replaces the previous step's shapes.
        for id in self.textures_to_free.drain(..) {
            renderer.free_texture(&id);
        }

        #[expect(clippy::iter_over_hash_type)] // Order doesn't matter here
        for (id, images) in delta.set.drain() {
            for image in images {
                renderer.update_texture(
                    &self.render_state.device,
                    &self.render_state.queue,
                    id,
                    &image,
                );
            }
        }

        self.textures_to_free.extend(delta.free.drain());
    }

    /// Render the [`crate::Harness`] and return the resulting image.
    fn render(
        &mut self,
        ctx: &egui::Context,
        output: &egui::FullOutput,
    ) -> Result<RgbaImage, String> {
        let mut renderer = self.render_state.renderer.write();

        let mut encoder =
            self.render_state
                .device
                .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("Egui Command Encoder"),
                });

        let size = ctx.content_rect().size() * ctx.pixels_per_point();
        let screen = ScreenDescriptor {
            pixels_per_point: ctx.pixels_per_point(),
            size_in_pixels: [size.x.round() as u32, size.y.round() as u32],
        };

        let tessellated = ctx.tessellate(output.shapes.clone(), ctx.pixels_per_point());

        let user_buffers = renderer.update_buffers(
            &self.render_state.device,
            &self.render_state.queue,
            &mut encoder,
            &tessellated,
            &screen,
        );

        let texture = self
            .render_state
            .device
            .create_texture(&wgpu::TextureDescriptor {
                label: Some("Egui Texture"),
                size: wgpu::Extent3d {
                    width: screen.size_in_pixels[0],
                    height: screen.size_in_pixels[1],
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: self.render_state.target_format,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
                view_formats: &[],
            });

        let texture_view = texture.create_view(&wgpu::TextureViewDescriptor::default());

        {
            let mut pass = encoder
                .begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("Egui Render Pass"),
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view: &texture_view,
                        resolve_target: None,
                        ops: wgpu::Operations {
                            load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                            store: wgpu::StoreOp::Store,
                        },
                        depth_slice: None,
                    })],
                    ..Default::default()
                })
                .forget_lifetime();

            renderer.render(&mut pass, &tessellated, &screen);
        }

        let submission_index = self
            .render_state
            .queue
            .submit(core::iter::chain(user_buffers, once(encoder.finish())));

        wait_for_submission(&self.render_state.device, &submission_index)
            .map_err(|err| format!("PollError: {err}"))?;

        Ok(texture_to_image(
            &self.render_state.device,
            &self.render_state.queue,
            &texture,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::wgpu::{DeviceType, PollError, PollStatus};
    use super::*;

    type Poll = (Result<PollStatus, PollError>, Duration);

    /// Runs [`wait_in_steps`] with these answers, and returns its result and the timeout of each poll.
    ///
    /// Panics if it polls again after the last answer.
    fn wait_timeouts(
        device_type: DeviceType,
        answers: impl IntoIterator<Item = Poll>,
    ) -> (Result<(), PollError>, Vec<Duration>) {
        let mut answers = answers.into_iter();
        let mut polls = vec![];
        let result = wait_in_steps(device_type, |timeout| {
            polls.push(timeout);
            answers.next().expect("polled again after the last answer")
        });
        (result, polls)
    }

    /// Like [`wait_timeouts`] for polls that all get a full step. Returns their number.
    fn wait(
        device_type: DeviceType,
        answers: impl IntoIterator<Item = Poll>,
    ) -> (Result<(), PollError>, usize) {
        let (result, polls) = wait_timeouts(device_type, answers);
        assert!(polls.iter().all(|timeout| *timeout == WAIT_STEP));
        (result, polls.len())
    }

    fn timeouts(count: usize, elapsed: Duration) -> impl Iterator<Item = Poll> {
        (0..count).map(move |_| (Err(PollError::Timeout), elapsed))
    }

    const DONE: Poll = (Ok(PollStatus::QueueEmpty), Duration::ZERO);

    #[test]
    fn a_software_rasterizer_gets_all_the_time_it_needs() {
        for elapsed in [WAIT_STEP / 2, WAIT_STEP, 2 * WAIT_TIMEOUT] {
            let answers = core::iter::chain(timeouts(1000, elapsed), [DONE]);
            let (result, polls) = wait(DeviceType::Cpu, answers);
            assert!(result.is_ok(), "{elapsed:?}: {result:?}");
            assert_eq!(polls, 1001, "{elapsed:?}");
        }
    }

    #[test]
    fn a_graphics_driver_gets_ten_seconds() {
        for device_type in [
            DeviceType::Other,
            DeviceType::IntegratedGpu,
            DeviceType::DiscreteGpu,
            DeviceType::VirtualGpu,
        ] {
            // It finishes in the last poll before the limit:
            let answers = core::iter::chain(timeouts(9, WAIT_STEP), [DONE]);
            let (result, polls) = wait(device_type, answers);
            assert!(result.is_ok(), "{device_type:?}: {result:?}");
            assert_eq!(polls, 10, "{device_type:?}");

            // It never finishes. Polls that take longer than a step count in full:
            for (seconds, expected_polls) in [(1, 10), (4, 3), (60, 1)] {
                let answers = timeouts(expected_polls, Duration::from_secs(seconds));
                let (result, polls) = wait(device_type, answers);
                assert!(
                    matches!(result, Err(PollError::Timeout)),
                    "{device_type:?}, {seconds} s: {result:?}"
                );
                assert_eq!(polls, expected_polls, "{device_type:?}, {seconds} s");
            }
        }
    }

    /// Polls that take a little longer than a step leave less than a step for the last one.
    #[test]
    fn the_last_poll_ends_at_the_limit() {
        let rest = Duration::from_millis(550);
        for last in [(Err(PollError::Timeout), rest), DONE] {
            let finishes = last.0.is_ok();
            let answers = core::iter::chain(timeouts(9, Duration::from_millis(1050)), [last]);
            let (result, polls) = wait_timeouts(DeviceType::DiscreteGpu, answers);
            assert_eq!(result.is_ok(), finishes, "{result:?}");
            assert_eq!(polls.len(), 10);
            assert_eq!(polls.last(), Some(&rest));
        }
    }

    /// The OpenGL backend reports a wait that failed as a timeout.
    #[test]
    fn a_failed_wait_is_not_repeated() {
        for device_type in [DeviceType::Cpu, DeviceType::DiscreteGpu] {
            let (result, polls) = wait(device_type, timeouts(1, Duration::ZERO));
            assert!(
                matches!(result, Err(PollError::Timeout)),
                "{device_type:?}: {result:?}"
            );
            assert_eq!(polls, 1, "{device_type:?}");

            let error = (Err(PollError::WrongSubmissionIndex(2, 1)), WAIT_STEP);
            let (result, polls) = wait(device_type, [error]);
            assert!(
                matches!(result, Err(PollError::WrongSubmissionIndex(2, 1))),
                "{device_type:?}: {result:?}"
            );
            assert_eq!(polls, 1, "{device_type:?}");
        }
    }
}
