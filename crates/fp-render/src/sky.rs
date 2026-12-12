//! The aurora round a flat screen in place of a plain background
//! (shaders/sky.wgsl): drawn about 30 times a second into a small
//! panorama that the eye passes sample wherever the surroundings show, with
//! stars and a tiled floor at the play space's floor of their own (`surround`
//! in scene.wgsl). The aurora's sums run for the panorama's half a million
//! texels, not for every pixel of both eyes.

use crate::Result;
use crate::gpu::Gpu;
use crate::mem::{self, Image};
use crate::pipeline::{self, Depth, PipelineDesc, ShadingRate};
use ash::vk;
use std::time::{Duration, Instant};

/// The panorama: wide enough for the aurora's soft light, which holds
/// little detail.
const WIDTH: u32 = 1024;
const HEIGHT: u32 = 512;
const FORMAT: vk::Format = vk::Format::R16G16B16A16_SFLOAT;
/// It drifts slowly enough to be drawn only this often, about 30 times a
/// second.
const REDRAW: Duration = Duration::from_millis(33);
/// Its drift starts over after this many seconds, keeping the time precise.
const PERIOD_SECS: f32 = 10_000.0;

pub(crate) struct Sky {
    image: Image,
    layout: vk::PipelineLayout,
    pipeline: vk::Pipeline,
    started: Instant,
    /// When it was last drawn.
    drawn: Option<Instant>,
}

impl Sky {
    pub fn new(gpu: &Gpu) -> Result<Sky> {
        let mut image = Image::new(
            gpu,
            WIDTH,
            HEIGHT,
            &[FORMAT],
            vk::ImageUsageFlags::COLOR_ATTACHMENT | vk::ImageUsageFlags::SAMPLED,
            1,
            "sky",
        )?;
        let layout = match pipeline::layout(gpu, &[], 16) {
            Ok(l) => l,
            Err(e) => {
                image.destroy(gpu);
                return Err(e);
            }
        };
        let pipeline = pipeline::create(
            gpu,
            &PipelineDesc {
                spv: crate::SKY_SPV,
                fragment: c"fs_sky",
                layout,
                color_format: FORMAT,
                depth: Depth::None,
                vertex_stride: 0,
                instance_stride: 0,
                attributes: &[],
                blend: false,
                descriptor_buffer: false,
                shading_rate: ShadingRate::Unused,
            },
        );
        let pipeline = match pipeline {
            Ok(p) => p,
            Err(e) => {
                image.destroy(gpu);
                // SAFETY: just made, never used.
                unsafe { gpu.device.destroy_pipeline_layout(layout, None) };
                return Err(e);
            }
        };
        Ok(Sky {
            image,
            layout,
            pipeline,
            started: Instant::now(),
            drawn: None,
        })
    }

    /// The panorama, for the eye passes to sample.
    pub fn view(&self) -> vk::ImageView {
        self.image.views[0]
    }

    /// Readies the panorama to be sampled before it is first drawn: the eye
    /// passes bind it whether or not the aurora shows.
    pub fn prepare(&self, gpu: &Gpu, cmd: vk::CommandBuffer) {
        mem::barrier(
            gpu,
            cmd,
            self.image.image,
            mem::range(0, 1),
            vk::ImageLayout::UNDEFINED,
            vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
            mem::TOP,
            mem::SHADER_READ,
        );
    }

    /// Whether the aurora has drifted on since it was last drawn far
    /// enough to be drawn again ([`REDRAW`]): the eye pictures can't be
    /// shown again while it shows.
    pub fn due(&self, now: Instant) -> bool {
        self.drawn
            .is_none_or(|at| now.saturating_duration_since(at) >= REDRAW)
    }

    /// Draws the aurora as it is now, before the eye passes sample it, when
    /// it is [`Self::due`].
    pub fn record(&mut self, gpu: &Gpu, cmd: vk::CommandBuffer) {
        let now = Instant::now();
        if !self.due(now) {
            return;
        }
        self.drawn = Some(now);
        let image = &self.image;
        // Anything still reading the last one (earlier on the queue) is done
        // first; what it held is drawn over.
        mem::barrier(
            gpu,
            cmd,
            image.image,
            mem::range(0, 1),
            vk::ImageLayout::UNDEFINED,
            vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL,
            mem::SHADER_READ,
            mem::COLOR_WRITE,
        );
        let attachment = [vk::RenderingAttachmentInfo::default()
            .image_view(image.level0)
            .image_layout(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL)
            .load_op(vk::AttachmentLoadOp::DONT_CARE)
            .store_op(vk::AttachmentStoreOp::STORE)];
        let area = vk::Rect2D {
            offset: vk::Offset2D::default(),
            extent: image.extent,
        };
        let time = self.started.elapsed().as_secs_f32() % PERIOD_SECS;
        let push = [time, 0.0, 0.0, 0.0];
        let d = &gpu.device;
        // SAFETY: recording into the frame's command buffer with this
        // module's own pipeline, layout and image.
        unsafe {
            d.cmd_begin_rendering(
                cmd,
                &vk::RenderingInfo::default()
                    .render_area(area)
                    .layer_count(1)
                    .color_attachments(&attachment),
            );
            d.cmd_set_viewport(
                cmd,
                0,
                &[vk::Viewport {
                    width: image.extent.width as f32,
                    height: image.extent.height as f32,
                    max_depth: 1.0,
                    ..Default::default()
                }],
            );
            d.cmd_set_scissor(cmd, 0, &[area]);
            d.cmd_bind_pipeline(cmd, vk::PipelineBindPoint::GRAPHICS, self.pipeline);
            d.cmd_push_constants(
                cmd,
                self.layout,
                vk::ShaderStageFlags::VERTEX | vk::ShaderStageFlags::FRAGMENT,
                0,
                bytemuck::cast_slice(&push),
            );
            d.cmd_draw(cmd, 3, 1, 0, 0);
            d.cmd_end_rendering(cmd);
        }
        mem::barrier(
            gpu,
            cmd,
            image.image,
            mem::range(0, 1),
            vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL,
            vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
            mem::COLOR_WRITE,
            mem::SHADER_READ,
        );
    }

    pub fn destroy(&mut self, gpu: &Gpu) {
        self.image.destroy(gpu);
        // SAFETY: not in use (the renderer waits for the device first).
        unsafe {
            gpu.device.destroy_pipeline(self.pipeline, None);
            gpu.device.destroy_pipeline_layout(self.layout, None);
        }
    }
}
