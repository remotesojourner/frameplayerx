//! Uploads decoded video frames into sampled plane images.

use crate::dovi::DoviPlanes;
use crate::gpu::Gpu;
use crate::mem::{self, Buffer, Image};
use crate::params::FrameDesc;
use crate::q10c::{self, Converter, Picture};
use crate::{Error, Result};
use ash::vk;
use fp_media::{PixelLayout, VideoFrame};
use gpu_allocator::MemoryLocation;
use std::sync::{LazyLock, mpsc};

/// The plane images of one frame slot.
pub(crate) struct VideoPlanes {
    pub images: Vec<Image>,
    pub desc: FrameDesc,
    /// Id of the frame currently uploaded.
    pub key: Option<u64>,
    /// Upload buffer for frames the CPU can read.
    staging: Option<Buffer>,
    /// Q10C frames are copied here and converted into `images` on the GPU;
    /// a pair's right picture into the second.
    q10c: Option<Picture>,
    q10c_right: Option<Picture>,
    /// The images can be written by compute shaders.
    storage: bool,
}

fn plane_formats(layout: PixelLayout) -> Option<Vec<vk::Format>> {
    Some(match layout {
        PixelLayout::I420 { bits: 8 } => vec![vk::Format::R8_UNORM; 3],
        PixelLayout::I420 { .. } => vec![vk::Format::R16_UNORM; 3],
        PixelLayout::Nv12 => vec![vk::Format::R8_UNORM, vk::Format::R8G8_UNORM],
        PixelLayout::P010 => vec![vk::Format::R16_UNORM, vk::Format::R16G16_UNORM],
        PixelLayout::DrmPrime | PixelLayout::Q10c => return None,
    })
}

/// Mip levels below a plane's full size at most: down to a sixteenth.
const PLANE_MIPS: u32 = 5;

/// Mip levels for planes in `formats`, the largest `size` across, so
/// anti-shimmer can average a pixel spanning several texels over them
/// (scene.wgsl's `footprint_yuv`): where the GPU blits and filters every
/// format; else 1.
fn plane_mips(gpu: &Gpu, formats: &[vk::Format], (w, h): (u32, u32)) -> u32 {
    let need = vk::FormatFeatureFlags::BLIT_SRC
        | vk::FormatFeatureFlags::BLIT_DST
        | vk::FormatFeatureFlags::SAMPLED_IMAGE_FILTER_LINEAR;
    let blits = formats.iter().all(|&f| {
        // SAFETY: valid physical device.
        unsafe {
            gpu.instance
                .get_physical_device_format_properties(gpu.pdev, f)
        }
        .optimal_tiling_features
        .contains(need)
    });
    if blits {
        (32 - w.max(h).leading_zeros()).min(PLANE_MIPS)
    } else {
        1
    }
}

/// Usage plane images need for `mips` levels besides `usage`.
fn with_mips(usage: vk::ImageUsageFlags, mips: u32) -> vk::ImageUsageFlags {
    if mips > 1 {
        usage | vk::ImageUsageFlags::TRANSFER_SRC | vk::ImageUsageFlags::TRANSFER_DST
    } else {
        usage
    }
}

fn frame_key(f: &VideoFrame) -> u64 {
    f.id
}

/// Copies frames into upload memory on helper threads started once, the
/// calling thread taking a share: an 8K frame is 50 MB, several
/// milliseconds for one core, and memory bandwidth goes further.
struct Copier {
    helpers: Vec<mpsc::Sender<Part>>,
}

static COPIER: LazyLock<Copier> = LazyLock::new(|| Copier::new(3));

/// A helper's share of a copy. [`Copier::copy`] waits until every part is
/// dropped, so the memory it points at outlives it.
struct Part {
    dst: *mut u8,
    src: *const u8,
    len: usize,
    _done: mpsc::Sender<()>,
}

// SAFETY: the pointers are only used while the caller of `Copier::copy`
// waits for the part to be dropped.
unsafe impl Send for Part {}

impl Part {
    fn run(self) {
        // SAFETY: `dst` and `src` are disjoint, `len` bytes each, and live
        // until the part is dropped.
        unsafe { std::ptr::copy_nonoverlapping(self.src, self.dst, self.len) };
    }
}

impl Copier {
    fn new(helpers: usize) -> Copier {
        let helpers = (0..helpers)
            .filter_map(|i| {
                let (tx, rx) = mpsc::channel::<Part>();
                std::thread::Builder::new()
                    .name(format!("frame copy {i}"))
                    .spawn(move || rx.into_iter().for_each(Part::run))
                    .ok()
                    .map(|_| tx)
            })
            .collect();
        Copier { helpers }
    }

    /// `dst.copy_from_slice(src)`.
    fn copy(&self, dst: &mut [u8], src: &[u8]) {
        const MIN_CHUNK: usize = 1 << 20;
        if dst.len() < MIN_CHUNK * 2 || self.helpers.is_empty() {
            dst.copy_from_slice(src);
            return;
        }
        assert_eq!(
            dst.len(),
            src.len(),
            "copy between slices of different lengths"
        );
        let chunk = dst
            .len()
            .div_ceil(self.helpers.len() + 1)
            .next_multiple_of(64);
        let (done, finished) = mpsc::channel();
        let mut parts = dst.chunks_mut(chunk).zip(src.chunks(chunk));
        let own = parts.next();
        for (helper, (d, s)) in self.helpers.iter().zip(parts.by_ref()) {
            let part = Part {
                dst: d.as_mut_ptr(),
                src: s.as_ptr(),
                len: d.len(),
                _done: done.clone(),
            };
            if let Err(mpsc::SendError(part)) = helper.send(part) {
                part.run();
            }
        }
        drop(done);
        for (d, s) in parts.chain(own) {
            d.copy_from_slice(s);
        }
        // Ends once every part has been dropped, its copy done.
        while finished.recv().is_ok() {}
    }
}

impl VideoPlanes {
    /// Uploads `frame` unless it is already resident. Recreates images when
    /// the size or layout changes. Returns true when images were recreated
    /// (descriptor sets must be rewritten). A Dolby Vision picture the CPU
    /// uploads is turned into BT.2020 PQ by `dovi`, the pass and this set's
    /// index in it. With `anti_shimmer`, the planes' mip levels are filled.
    #[allow(clippy::too_many_arguments)]
    pub fn upload(
        slot: &mut Option<VideoPlanes>,
        gpu: &Gpu,
        cmd: vk::CommandBuffer,
        frame: &VideoFrame,
        garbage: &mut Vec<Image>,
        converter: Option<&Converter>,
        dovi: Option<(&mut DoviPlanes, usize)>,
        anti_shimmer: bool,
    ) -> Result<bool> {
        if frame.layout == PixelLayout::Q10c {
            return Self::upload_q10c(slot, gpu, cmd, frame, garbage, converter, anti_shimmer);
        }
        let Some(formats) = plane_formats(frame.layout) else {
            return Err(Error::Unsupported(
                "unsupported frame layout for upload".into(),
            ));
        };
        if frame.width == 0 || frame.height == 0 {
            return Ok(false);
        }
        if slot
            .as_ref()
            .is_some_and(|s| s.key == Some(frame_key(frame)))
        {
            return Ok(false);
        }
        let planes = frame.planes();
        if planes.is_empty() {
            return Ok(false);
        }
        let mut recreated = false;
        let storage = frame.dovi.is_some() && dovi.is_some();
        let needs_new = slot.as_ref().is_none_or(|s| {
            s.desc.width != frame.width
                || s.desc.height != frame.height
                || s.desc.layout != frame.layout
                || (storage && !s.storage)
        });
        if needs_new {
            if let Some(old) = slot.take() {
                old.release(gpu, garbage);
            }
            let mut images = Vec::new();
            let mips = plane_mips(gpu, &formats, (frame.width, frame.height));
            for (p, &f) in planes.iter().zip(&formats) {
                let usage = vk::ImageUsageFlags::SAMPLED
                    | vk::ImageUsageFlags::TRANSFER_DST
                    | if storage {
                        vk::ImageUsageFlags::STORAGE
                    } else {
                        vk::ImageUsageFlags::empty()
                    };
                images.push(Image::new(
                    gpu,
                    p.width,
                    p.height,
                    &[f],
                    with_mips(usage, mips),
                    mips.min(32 - p.width.max(p.height).leading_zeros()),
                    "video plane",
                )?);
            }
            let bytes: u64 = planes
                .iter()
                .map(|p| (p.stride * p.height as usize) as u64 + 4096)
                .sum::<u64>()
                .max(65536);
            let staging = Buffer::new(
                gpu,
                bytes,
                vk::BufferUsageFlags::TRANSFER_SRC,
                MemoryLocation::CpuToGpu,
                "video staging",
            )?;
            *slot = Some(VideoPlanes {
                images,
                desc: FrameDesc {
                    width: frame.width,
                    height: frame.height,
                    layout: frame.layout,
                    color: frame.color,
                    mips: false,
                },
                key: None,
                staging: Some(staging),
                q10c: None,
                q10c_right: None,
                storage,
            });
            recreated = true;
        }
        let Some(s) = slot.as_mut() else {
            return Ok(recreated);
        };
        s.desc.color = frame.color;
        let Some(staging) = s.staging.as_mut() else {
            return Ok(recreated);
        };

        // Ensure staging buffer is large enough for all planes (in case strides vary across frames)
        let mut total_bytes: usize = 0;
        for p in &planes {
            let row_len = (p.width * p.components * p.bytes_per_sample) as usize;
            let len = if p.height > 0 {
                p.stride * (p.height as usize - 1) + row_len
            } else {
                0
            };
            total_bytes = (total_bytes + len + 63) & !63;
        }
        if total_bytes as u64 > staging.size {
            let bigger = Buffer::new(
                gpu,
                (total_bytes as u64 + 65536).max(staging.size * 2),
                vk::BufferUsageFlags::TRANSFER_SRC,
                MemoryLocation::CpuToGpu,
                "video staging",
            )?;
            let mut old = std::mem::replace(staging, bigger);
            old.destroy(gpu);
        }

        // Copy every plane into staging
        let mut offset = 0usize;
        let mut regions = Vec::new();
        {
            let dst = staging.bytes();
            for p in &planes {
                let row_len = (p.width * p.components * p.bytes_per_sample) as usize;
                let texel = (p.components * p.bytes_per_sample) as usize;
                let len = if p.height > 0 {
                    p.stride * (p.height as usize - 1) + row_len
                } else {
                    0
                };
                if p.data.len() < len || offset + len > dst.len() {
                    continue;
                }
                if p.stride >= row_len && p.stride % texel == 0 {
                    COPIER.copy(&mut dst[offset..offset + len], &p.data[..len]);
                    regions.push((offset as u64, (p.stride / texel) as u32, p.width, p.height));
                    offset = (offset + len + 63) & !63;
                } else {
                    // Stride is misaligned: pack rows tightly without padding
                    let tight_len = row_len * p.height as usize;
                    if offset + tight_len <= dst.len() {
                        for y in 0..p.height as usize {
                            let src_start = y * p.stride;
                            let src_end = src_start + row_len;
                            if src_end <= p.data.len() {
                                let dst_start = offset + y * row_len;
                                dst[dst_start..dst_start + row_len]
                                    .copy_from_slice(&p.data[src_start..src_end]);
                            }
                        }
                        regions.push((offset as u64, p.width, p.width, p.height));
                        offset = (offset + tight_len + 63) & !63;
                    }
                }
            }
        }
        s.key = Some(frame_key(frame));
        for (img, (off, row_len, w, h)) in s.images.iter().zip(regions) {
            mem::barrier(
                gpu,
                cmd,
                img.image,
                mem::range(0, 1),
                vk::ImageLayout::UNDEFINED,
                vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                mem::TOP,
                mem::TRANSFER_WRITE,
            );
            let region = vk::BufferImageCopy::default()
                .buffer_offset(off)
                .buffer_row_length(row_len)
                .buffer_image_height(0)
                .image_subresource(vk::ImageSubresourceLayers {
                    aspect_mask: vk::ImageAspectFlags::COLOR,
                    mip_level: 0,
                    base_array_layer: 0,
                    layer_count: 1,
                })
                .image_extent(vk::Extent3D {
                    width: w,
                    height: h,
                    depth: 1,
                });
            // SAFETY: recording; buffer and image are valid and sized.
            unsafe {
                gpu.device.cmd_copy_buffer_to_image(
                    cmd,
                    staging.buffer,
                    img.image,
                    vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                    &[region],
                );
            };
            mem::barrier(
                gpu,
                cmd,
                img.image,
                mem::range(0, 1),
                vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
                mem::TRANSFER_WRITE,
                mem::SHADER_READ,
            );
        }
        if let (Some(d), Some((pass, index))) = (frame.dovi.as_deref(), dovi)
            && s.storage
            && pass.record(gpu, cmd, index, frame.layout, &s.images, d)
        {
            s.desc.color = crate::dovi::COLOR;
        }
        s.fill_mips(gpu, cmd, anti_shimmer);
        s.key = Some(frame_key(frame));
        Ok(recreated)
    }

    /// Fills the planes' mip levels from the frame just written to their
    /// full size, which the eye passes are next to read, while anti-shimmer
    /// is `on`; [`FrameDesc::mips`] says whether they were.
    pub(crate) fn fill_mips(&mut self, gpu: &Gpu, cmd: vk::CommandBuffer, on: bool) {
        self.desc.mips = on && self.images.iter().all(|i| i.mips > 1);
        if !self.desc.mips {
            return;
        }
        for img in &self.images {
            mem::generate_mips(
                gpu,
                cmd,
                img.image,
                (img.extent.width, img.extent.height),
                img.mips,
                (vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL, mem::SHADER_READ),
            );
        }
    }

    /// Converts a Q10C frame into P010 planes on the GPU.
    fn upload_q10c(
        slot: &mut Option<VideoPlanes>,
        gpu: &Gpu,
        cmd: vk::CommandBuffer,
        frame: &VideoFrame,
        garbage: &mut Vec<Image>,
        converter: Option<&Converter>,
        anti_shimmer: bool,
    ) -> Result<bool> {
        let Some(conv) = converter else {
            return Err(Error::Unsupported(
                "this GPU can't show 10-bit hardware-decoded (Q10C) frames".into(),
            ));
        };
        let Some(pic) = frame.q10c() else {
            return Err(Error::Unsupported("Q10C frame without its buffer".into()));
        };
        if slot
            .as_ref()
            .is_some_and(|s| s.key == Some(frame_key(frame)))
        {
            return Ok(false);
        }
        // Two views' pictures side by side, each half the frame's width.
        let right = frame.q10c_right();
        let width = if right.is_some() {
            frame.width / 2
        } else {
            frame.width
        };
        let geometry = |p: &fp_media::Q10cPicture| q10c::Geometry {
            width,
            height: frame.height,
            stride: p.stride,
            rows: p.rows,
            uv_offset: p.uv_offset,
            len: p.data.len(),
        };
        let recreated = Self::q10c_outputs(slot, gpu, frame, garbage)?;
        let Some(s) = slot.as_mut() else {
            return Ok(recreated);
        };
        for (held, pic) in [
            (&mut s.q10c, Some(&pic)),
            (&mut s.q10c_right, right.as_ref()),
        ] {
            let wanted = pic.map(geometry);
            if held.as_ref().map(|p| p.geometry) != wanted {
                // The set isn't in flight: its old picture can go at once.
                if let Some(mut old) = held.take() {
                    old.destroy(gpu);
                }
                if let Some(g) = wanted {
                    *held = Some(conv.picture(gpu, g, &s.images)?);
                }
            }
        }
        let mut pictures = Vec::with_capacity(2);
        for (held, pic, column) in [
            (s.q10c.as_mut(), Some(&pic), 0),
            (s.q10c_right.as_mut(), right.as_ref(), width),
        ] {
            if let (Some(p), Some(pic)) = (held, pic) {
                COPIER.copy(p.bytes(), pic.data);
                pictures.push((p, column));
            }
        }
        s.desc.color = if conv.record(gpu, cmd, &mut pictures, &s.images, frame.dovi.as_deref()) {
            crate::dovi::COLOR
        } else {
            frame.color
        };
        s.fill_mips(gpu, cmd, anti_shimmer);
        s.key = Some(frame_key(frame));
        Ok(recreated)
    }

    /// Makes sure the set has P010 planes for a Q10C frame the size of
    /// `frame`, which the converter writes, whether the picture is copied
    /// in or read in the decoder's buffer. True when they were recreated
    /// (descriptor sets, and conversions into them, must be redone).
    pub(crate) fn q10c_outputs(
        slot: &mut Option<VideoPlanes>,
        gpu: &Gpu,
        frame: &VideoFrame,
        garbage: &mut Vec<Image>,
    ) -> Result<bool> {
        let fits = slot.as_ref().is_some_and(|s| {
            s.desc.layout == PixelLayout::Q10c
                && (s.desc.width, s.desc.height) == (frame.width, frame.height)
        });
        if fits {
            return Ok(false);
        }
        if let Some(old) = slot.take() {
            old.release(gpu, garbage);
        }
        let formats = [vk::Format::R16_UNORM, vk::Format::R16G16_UNORM];
        let mips = plane_mips(gpu, &formats, (frame.width, frame.height));
        let usage = with_mips(
            vk::ImageUsageFlags::SAMPLED | vk::ImageUsageFlags::STORAGE,
            mips,
        );
        let (cw, ch) = (frame.width.div_ceil(2), frame.height.div_ceil(2));
        let mut images = vec![Image::new(
            gpu,
            frame.width,
            frame.height,
            &[formats[0]],
            usage,
            mips,
            "video plane",
        )?];
        match Image::new(
            gpu,
            cw,
            ch,
            &[formats[1]],
            usage,
            mips.min(32 - cw.max(ch).leading_zeros()),
            "video plane",
        ) {
            Ok(uv) => images.push(uv),
            Err(e) => {
                garbage.append(&mut images);
                return Err(e);
            }
        }
        *slot = Some(VideoPlanes {
            images,
            desc: FrameDesc {
                width: frame.width,
                height: frame.height,
                layout: frame.layout,
                color: frame.color,
                mips: false,
            },
            key: None,
            staging: None,
            q10c: None,
            q10c_right: None,
            storage: true,
        });
        Ok(true)
    }

    /// Gives up the set when it is replaced: its images to `garbage` (the
    /// frame in flight may still name them), the rest at once (the set is
    /// only replaced once the last frame reading it has finished).
    fn release(mut self, gpu: &Gpu, garbage: &mut Vec<Image>) {
        garbage.append(&mut self.images);
        if let Some(mut b) = self.staging.take() {
            b.destroy(gpu);
        }
        for mut p in self.q10c.take().into_iter().chain(self.q10c_right.take()) {
            p.destroy(gpu);
        }
    }

    pub fn destroy(&mut self, gpu: &Gpu) {
        for i in &mut self.images {
            i.destroy(gpu);
        }
        if let Some(b) = self.staging.as_mut() {
            b.destroy(gpu);
        }
        for p in self.q10c.iter_mut().chain(self.q10c_right.iter_mut()) {
            p.destroy(gpu);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn copies_like_copy_from_slice() {
        for copier in [
            Copier::new(3),
            Copier {
                helpers: Vec::new(),
            },
        ] {
            for len in [0, 100, (2 << 20) - 1, (3 << 20) + 17, 8 << 20] {
                let src: Vec<u8> = (0..len).map(|i| (i % 251) as u8).collect();
                let mut dst = vec![0u8; len];
                copier.copy(&mut dst, &src);
                assert!(dst == src, "{len} bytes");
            }
        }
    }

    #[test]
    fn a_gone_helper_leaves_its_share_to_the_caller() {
        let (tx, rx) = mpsc::channel();
        drop(rx);
        let copier = Copier { helpers: vec![tx] };
        let src: Vec<u8> = (0..4 << 20).map(|i| (i % 251) as u8).collect();
        let mut dst = vec![0u8; src.len()];
        copier.copy(&mut dst, &src);
        assert!(dst == src);
    }
}
