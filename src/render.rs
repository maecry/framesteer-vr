use crate::camera::Camera;
use crate::decode::Frame;
use crate::sendcmd::{InputLayout, Stereo};
use eframe::egui;
use eframe::egui_wgpu::{self, wgpu};
use std::sync::{Arc, Mutex};

/// Latest decoded frame (w, h, rgba) waiting for the next `prepare()`.
type Pending = Arc<Mutex<Option<(u32, u32, Vec<u8>)>>>;

/// Draws the v360 flat view of the current frame on the GPU (see `preview.wgsl`).
pub struct PreviewRenderer {
    pending: Pending,
}

/// GPU resources, stored in egui_wgpu's `callback_resources`.
struct Gpu {
    pipeline: wgpu::RenderPipeline,
    bind_group_layout: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
    uniforms: wgpu::Buffer,
    format: wgpu::TextureFormat,
    texture: wgpu::Texture,
    bind_group: wgpu::BindGroup,
}

fn new_texture(device: &wgpu::Device, format: wgpu::TextureFormat, w: u32, h: u32) -> wgpu::Texture {
    device.create_texture(&wgpu::TextureDescriptor {
        label: Some("preview frame"),
        size: wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    })
}

fn bind(device: &wgpu::Device, layout: &wgpu::BindGroupLayout, uniforms: &wgpu::Buffer, sampler: &wgpu::Sampler, texture: &wgpu::Texture) -> wgpu::BindGroup {
    let view = texture.create_view(&Default::default());
    device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("preview"),
        layout,
        entries: &[
            wgpu::BindGroupEntry { binding: 0, resource: uniforms.as_entire_binding() },
            wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(&view) },
            wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::Sampler(sampler) },
        ],
    })
}

impl Gpu {

    fn write(&self, queue: &wgpu::Queue, w: u32, h: u32, rgba: &[u8]) {
        queue.write_texture(
            wgpu::TexelCopyTextureInfo { texture: &self.texture, mip_level: 0, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All },
            rgba,
            wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(4 * w), rows_per_image: Some(h) },
            wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
        );
    }
}

impl PreviewRenderer {
    /// Builds the pipeline; the WGSL is validated by naga here and panics on error.
    pub fn new(rs: &egui_wgpu::RenderState) -> Self {
        let device = &rs.device;
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("preview.wgsl"),
            source: wgpu::ShaderSource::Wgsl(concat!(include_str!("projection.wgsl"), include_str!("preview.wgsl")).into()),
        });
        let entry = |binding, ty| wgpu::BindGroupLayoutEntry { binding, visibility: wgpu::ShaderStages::FRAGMENT, ty, count: None };
        let bind_group_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("preview"),
            entries: &[
                entry(0, wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Uniform, has_dynamic_offset: false, min_binding_size: None }),
                entry(1, wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Float { filterable: true },
                    view_dimension: wgpu::TextureViewDimension::D2,
                    multisampled: false,
                }),
                entry(2, wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering)),
            ],
        });
        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("preview"),
            bind_group_layouts: &[Some(&bind_group_layout)],
            immediate_size: 0,
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("preview"),
            layout: Some(&layout),
            vertex: wgpu::VertexState { module: &shader, entry_point: Some("vs_main"), compilation_options: Default::default(), buffers: &[] },
            primitive: Default::default(),
            depth_stencil: None,
            multisample: Default::default(),
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs_main"),
                compilation_options: Default::default(),
                targets: &[Some(rs.target_format.into())],
            }),
            multiview_mask: None,
            cache: None,
        });
        // Bilinear + clamp-to-edge, like reproject_cpu.
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });
        let uniforms = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("preview uniforms"),
            size: 32,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        // Frames are sRGB-encoded bytes. egui prefers a non-sRGB target, so pass them through untouched
        // (and filter in encoded space, like ffmpeg); on an sRGB target decode them so they round-trip.
        let format = if rs.target_format.is_srgb() { wgpu::TextureFormat::Rgba8UnormSrgb } else { wgpu::TextureFormat::Rgba8Unorm };
        let texture = new_texture(device, format, 1, 1);
        let bind_group = bind(device, &bind_group_layout, &uniforms, &sampler, &texture);
        let gpu = Gpu { pipeline, bind_group_layout, sampler, uniforms, format, texture, bind_group };
        gpu.write(&rs.queue, 1, 1, &[0, 0, 0, 255]);
        rs.renderer.write().callback_resources.insert(gpu);
        PreviewRenderer { pending: Arc::new(Mutex::new(None)) }
    }

    /// Queues the frame for the GPU; the texture is re-created in `prepare()` when the size changes.
    pub fn upload(&mut self, frame: Frame) {
        *self.pending.lock().unwrap() = Some((frame.width, frame.height, frame.rgba));
    }

    pub fn paint(&self, ui: &mut egui::Ui, rect: egui::Rect, cam: Camera, layout: InputLayout, stereo: Stereo) {
        let uniforms = projection_uniforms(cam, layout, stereo, rect.width(), rect.height());
        ui.painter().add(egui_wgpu::Callback::new_paint_callback(rect, PreviewCallback { uniforms, pending: self.pending.clone() }));
    }
}

pub(crate) fn projection_uniforms(cam: Camera, layout: InputLayout, stereo: Stereo, width: f32, height: f32) -> [u8; 32] {
    let mut bytes = [0; 32];
    let values = [cam.yaw, cam.pitch, cam.roll, cam.fov, width, height];
    for (dest, value) in bytes.as_chunks_mut::<4>().0.iter_mut().zip(values) {
        *dest = value.to_le_bytes();
    }
    bytes[24..28].copy_from_slice(&(layout as u32).to_le_bytes());
    bytes[28..32].copy_from_slice(&(stereo as u32).to_le_bytes());
    bytes
}

struct PreviewCallback {
    uniforms: [u8; 32],
    pending: Pending,
}

impl egui_wgpu::CallbackTrait for PreviewCallback {
    fn prepare(&self, device: &wgpu::Device, queue: &wgpu::Queue, _sd: &egui_wgpu::ScreenDescriptor, _enc: &mut wgpu::CommandEncoder, res: &mut egui_wgpu::CallbackResources) -> Vec<wgpu::CommandBuffer> {
        let gpu: &mut Gpu = res.get_mut().unwrap();
        queue.write_buffer(&gpu.uniforms, 0, &self.uniforms);
        if let Some((w, h, rgba)) = self.pending.lock().unwrap().take() {
            if gpu.texture.size() != (wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 }) {
                gpu.texture = new_texture(device, gpu.format, w, h);
                gpu.bind_group = bind(device, &gpu.bind_group_layout, &gpu.uniforms, &gpu.sampler, &gpu.texture);
            }
            gpu.write(queue, w, h, &rgba);
        }
        Vec::new()
    }

    fn paint(&self, _info: egui::PaintCallbackInfo, rp: &mut wgpu::RenderPass<'static>, res: &egui_wgpu::CallbackResources) {
        let gpu: &Gpu = res.get().unwrap();
        rp.set_pipeline(&gpu.pipeline);
        rp.set_bind_group(0, &gpu.bind_group, &[]);
        rp.draw(0..3, 0..1);
    }
}

#[cfg(test)]
mod tests {
    #[test] fn preview_wgsl_validates() {
        use eframe::wgpu::naga;
        let source = concat!(include_str!("projection.wgsl"), include_str!("preview.wgsl"));
        let module = naga::front::wgsl::parse_str(source).unwrap_or_else(|e| panic!("{}", e.emit_to_string(source)));
        naga::valid::Validator::new(naga::valid::ValidationFlags::all(), naga::valid::Capabilities::empty())
            .validate(&module).unwrap_or_else(|e| panic!("{}", e.emit_to_string(include_str!("preview.wgsl"))));
    }
}
