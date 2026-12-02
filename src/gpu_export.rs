use crate::path::Path as CameraPath;
use crate::probe::VideoInfo;
use crate::render::projection_uniforms;
use crate::sendcmd::{InputLayout, Stereo};
use anyhow::{bail, ensure, Context, Result};
use eframe::wgpu;
use std::io::{ErrorKind, Read, Write};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

pub(crate) const GPU_BILINEAR: &str = "gpu-linear";
/// Decoded frames buffered ahead of the GPU (each is width × height × 1.5 bytes).
const PREFETCH: usize = 2;
const SHADER: &str = concat!(
    include_str!("projection.wgsl"),
    include_str!("gpu_export.wgsl")
);

pub(crate) struct GpuProjection {
    device: wgpu::Device,
    queue: wgpu::Queue,
    pipeline: wgpu::ComputePipeline,
    bind: wgpu::BindGroup,
    input: [wgpu::Texture; 3],
    uniforms: wgpu::Buffer,
    output: wgpu::Buffer,
    readback: wgpu::Buffer,
    width: u32,
    height: u32,
    groups: u32,
    layout: InputLayout,
    stereo: Stereo,
}

impl GpuProjection {
    pub(crate) fn new(
        info: &VideoInfo,
        width: u32,
        height: u32,
        layout: InputLayout,
        stereo: Stereo,
    ) -> Result<Self> {
        ensure!(
            matches!(info.gpu.pixel_format.as_deref(), Some("yuv420p" | "yuvj420p"))
                && !matches!(info.gpu.colors[3].as_deref(), Some("smpte2084" | "arib-std-b67"))
                && !info.gpu.has_display_transform,
            "GPU projection supports 8-bit SDR 4:2:0 without rotation or mirroring metadata. Select a CPU projection for this video."
        );
        ensure!(
            info.width >= 4
                && info.height >= 4
                && info.width.is_multiple_of(2)
                && info.height.is_multiple_of(2)
                && (stereo != Stereo::SideBySide || info.width.is_multiple_of(4))
                && (stereo != Stereo::TopBottom || info.height.is_multiple_of(4)),
            "GPU projection requires even-sized source planes and stereo eye boundaries."
        );
        ensure!(
            width >= 4 && height >= 4 && width.is_multiple_of(4) && height.is_multiple_of(4),
            "GPU projection requires output width and height divisible by four."
        );
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::HighPerformance,
            ..Default::default()
        }))
        .context("No GPU adapter is available for projection")?;
        ensure!(
            adapter.get_info().device_type != wgpu::DeviceType::Cpu,
            "GPU projection needs a hardware adapter. Select a CPU projection on this machine."
        );
        let limits = wgpu::Limits::default().using_resolution(adapter.limits());
        ensure!(
            width.max(height).max(info.width).max(info.height) <= limits.max_texture_dimension_2d,
            "Video dimensions exceed the GPU projection limits."
        );
        let output_bytes = u64::from(width) * u64::from(height) * 3 / 2;
        let groups = (output_bytes / 4).div_ceil(64);
        ensure!(
            output_bytes <= limits.max_storage_buffer_binding_size
                && output_bytes <= limits.max_buffer_size
                && groups <= u64::from(limits.max_compute_workgroups_per_dimension),
            "Video dimensions exceed the GPU projection limits."
        );
        let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
            required_limits: limits,
            ..Default::default()
        }))
        .context("Could not open the GPU projection device")?;
        let validation = device.push_error_scope(wgpu::ErrorFilter::Validation);
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("GPU video projection"),
            source: wgpu::ShaderSource::Wgsl(SHADER.into()),
        });
        let pipeline = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: Some("GPU video projection"),
            layout: None,
            module: &module,
            entry_point: Some("project"),
            compilation_options: Default::default(),
            cache: None,
        });
        let input = [1, 2, 2].map(|factor| {
            device.create_texture(&wgpu::TextureDescriptor {
                label: None,
                size: wgpu::Extent3d {
                    width: info.width / factor,
                    height: info.height / factor,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::R8Unorm,
                usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                view_formats: &[],
            })
        });
        let views = input
            .each_ref()
            .map(|plane| plane.create_view(&Default::default()));
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });
        let buffer = |size, usage| {
            device.create_buffer(&wgpu::BufferDescriptor {
                label: None,
                size,
                usage,
                mapped_at_creation: false,
            })
        };
        let uniforms = buffer(
            48,
            wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        );
        let output = buffer(
            output_bytes,
            wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC,
        );
        let readback = buffer(
            output_bytes,
            wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        );
        let entries = [
            uniforms.as_entire_binding(),
            wgpu::BindingResource::TextureView(&views[0]),
            wgpu::BindingResource::TextureView(&views[1]),
            wgpu::BindingResource::TextureView(&views[2]),
            wgpu::BindingResource::Sampler(&sampler),
            output.as_entire_binding(),
        ];
        let bindings: [_; 6] = std::array::from_fn(|i| wgpu::BindGroupEntry {
            binding: i as u32,
            resource: entries[i].clone(),
        });
        let bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: None,
            layout: &pipeline.get_bind_group_layout(0),
            entries: &bindings,
        });
        if let Some(error) = pollster::block_on(validation.pop()) {
            bail!("GPU projection setup failed: {error}");
        }
        Ok(Self {
            device,
            queue,
            pipeline,
            bind,
            input,
            uniforms,
            output,
            readback,
            width,
            height,
            groups: groups as u32,
            layout,
            stereo,
        })
    }

    pub(crate) fn run(
        self,
        mut decoded: impl Read + Send + 'static,
        mut encoder: impl Write,
        info: &VideoInfo,
        path: &CameraPath,
        projected: &AtomicU64,
    ) -> Result<()> {
        let frame_len = info.width as usize * info.height as usize * 3 / 2;
        // Decode ahead on another thread so FFmpeg keeps decoding while the GPU and encoder work.
        let (send, frames) = std::sync::mpsc::sync_channel::<Result<Option<Vec<u8>>>>(PREFETCH);
        let (give_back, reuse) = std::sync::mpsc::channel::<Vec<u8>>();
        std::thread::spawn(move || loop {
            let mut frame = reuse.try_recv().unwrap_or_else(|_| vec![0; frame_len]);
            let read = read_frame(&mut decoded, &mut frame).map(|more| more.then_some(frame));
            let more = matches!(read, Ok(Some(_)));
            if send.send(read).is_err() || !more { break; }
        });
        let mut params = [0; 48];
        let black: f32 = if info.gpu.colors[0].as_deref() == Some("pc")
            || info.gpu.pixel_format.as_deref() == Some("yuvj420p")
        {
            0.0
        } else {
            16.0 / 255.0
        };
        params[32..36].copy_from_slice(&black.to_le_bytes());
        let mut n = 0u64;
        loop {
            let frame = frames.recv().map_err(|_| anyhow::anyhow!("The frame reader stopped unexpectedly"))??;
            let Some(frame) = frame else {
                ensure!(n > 0, "The source decoder produced no video frames.");
                return Ok(());
            };
            let mut planes = frame.as_slice();
            for texture in &self.input {
                let size = texture.size();
                let (bytes, rest) = planes.split_at(size.width as usize * size.height as usize);
                self.queue.write_texture(
                    wgpu::TexelCopyTextureInfo {
                        texture,
                        mip_level: 0,
                        origin: wgpu::Origin3d::ZERO,
                        aspect: wgpu::TextureAspect::All,
                    },
                    bytes,
                    wgpu::TexelCopyBufferLayout {
                        offset: 0,
                        bytes_per_row: Some(size.width),
                        rows_per_image: Some(size.height),
                    },
                    size,
                );
                planes = rest;
            }
            let _ = give_back.send(frame);
            let cam = path.sample(n as f64 / info.fps).clamped();
            params[..32].copy_from_slice(&projection_uniforms(
                cam,
                self.layout,
                self.stereo,
                self.width as f32,
                self.height as f32,
            ));
            self.queue.write_buffer(&self.uniforms, 0, &params);
            let mut commands = self.device.create_command_encoder(&Default::default());
            {
                let mut pass = commands.begin_compute_pass(&Default::default());
                pass.set_pipeline(&self.pipeline);
                pass.set_bind_group(0, &self.bind, &[]);
                pass.dispatch_workgroups(self.groups, 1, 1);
            }
            commands.copy_buffer_to_buffer(
                &self.output,
                0,
                &self.readback,
                0,
                Some(self.output.size()),
            );
            let submission = self.queue.submit([commands.finish()]);
            let (tx, rx) = std::sync::mpsc::sync_channel(1);
            let bytes = self.readback.slice(..);
            bytes.map_async(wgpu::MapMode::Read, move |status| {
                let _ = tx.send(status);
            });
            self.device
                .poll(wgpu::PollType::Wait {
                    submission_index: Some(submission),
                    timeout: Some(Duration::from_secs(10)),
                })
                .context("Waiting for GPU projection")?;
            rx.recv_timeout(Duration::from_secs(1))
                .context("Waiting for GPU readback")??;
            let view = bytes
                .get_mapped_range()
                .context("Reading the projected frame from GPU memory")?;
            let result = encoder.write_all(&view);
            drop(view);
            self.readback.unmap();
            result.context("Sending a projected frame to the encoder")?;
            n += 1;
            projected.store(n, Ordering::Relaxed);
        }
    }
}

/// Fills `frame` with the next raw frame; `false` on a clean end of stream.
fn read_frame(decoded: &mut impl Read, frame: &mut [u8]) -> Result<bool> {
    // Distinguish clean EOF from a truncated raw frame.
    loop {
        match decoded.read(&mut frame[..1]) {
            Ok(0) => return Ok(false),
            Ok(_) => break,
            Err(e) if e.kind() == ErrorKind::Interrupted => {}
            Err(e) => return Err(e).context("Reading a decoded frame"),
        }
    }
    decoded.read_exact(&mut frame[1..]).context("Reading the rest of a decoded frame")?;
    Ok(true)
}

#[cfg(test)]
#[test]
fn export_shader_validates() {
    use wgpu::naga;
    let module = naga::front::wgsl::parse_str(SHADER)
        .unwrap_or_else(|error| panic!("{}", error.emit_to_string(SHADER)));
    naga::valid::Validator::new(
        naga::valid::ValidationFlags::all(),
        naga::valid::Capabilities::empty(),
    )
    .validate(&module)
    .unwrap();
}
