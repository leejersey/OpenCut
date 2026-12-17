//! Rust `wgpu` 离屏多轨 GPU 合成器与源帧内存 LRU 缓存

use crate::lut::CubeLut3D;
use crate::shaders::{COMPOSITE_WGSL, TRANSITION_WGSL};
use crate::text_raster::rasterize_text_overlay;
use crate::{GpuAdapterSummary, GpuEngineError, GpuResult};
use bytemuck::{Pod, Zeroable};
use opencut_core::{ClipFilters, ClipKind, ClipTransform, ProjectDoc};
use opencut_media_io::{decode_frame_rgba, RgbaFrame};
use std::collections::{HashMap, VecDeque};
use std::path::Path;
use std::time::Instant;

const FRAME_CACHE_CAPACITY: usize = 64;

#[repr(C)]
#[derive(Debug, Clone, Copy, Pod, Zeroable)]
struct LayerUniforms {
    transform_a: [f32; 4],
    transform_b: [f32; 4],
    color_grade: [f32; 4],
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Pod, Zeroable)]
struct TransitionUniforms {
    progress: f32,
    kind: u32,
    _pad0: u32,
    _pad1: u32,
}

#[derive(Debug, Clone)]
pub struct CompositeLayerInput {
    pub frame: RgbaFrame,
    pub transform: ClipTransform,
    pub filters: ClipFilters,
    pub lut_strength: f32,
}

#[derive(Debug, Clone)]
pub struct RenderedTimelineFrame {
    pub frame: RgbaFrame,
    pub active_layers: usize,
    pub render_ms: f64,
    pub backend: String,
}

struct FrameLruCache {
    capacity: usize,
    order: VecDeque<String>,
    map: HashMap<String, RgbaFrame>,
}

impl FrameLruCache {
    fn new(capacity: usize) -> Self {
        Self {
            capacity,
            order: VecDeque::with_capacity(capacity),
            map: HashMap::with_capacity(capacity),
        }
    }

    fn get(&mut self, key: &str) -> Option<RgbaFrame> {
        if let Some(frame) = self.map.get(key).cloned() {
            if let Some(pos) = self.order.iter().position(|k| k == key) {
                self.order.remove(pos);
            }
            self.order.push_back(key.to_string());
            return Some(frame);
        }
        None
    }

    fn insert(&mut self, key: String, frame: RgbaFrame) {
        if self.map.contains_key(&key) {
            if let Some(pos) = self.order.iter().position(|k| k == &key) {
                self.order.remove(pos);
            }
        } else if self.map.len() >= self.capacity {
            if let Some(oldest) = self.order.pop_front() {
                self.map.remove(&oldest);
            }
        }
        self.order.push_back(key.clone());
        self.map.insert(key, frame);
    }
}

pub struct GpuCompositor {
    device: wgpu::Device,
    queue: wgpu::Queue,
    adapter_summary: GpuAdapterSummary,
    composite_bgl: wgpu::BindGroupLayout,
    composite_pipeline: wgpu::RenderPipeline,
    transition_bgl: wgpu::BindGroupLayout,
    transition_pipeline: wgpu::RenderPipeline,
    linear_sampler: wgpu::Sampler,
    default_lut_view: wgpu::TextureView,
    frame_cache: FrameLruCache,
}

impl GpuCompositor {
    pub fn new() -> GpuResult<Self> {
        let instance = wgpu::Instance::new(&wgpu::InstanceDescriptor {
            backends: wgpu::Backends::PRIMARY,
            ..Default::default()
        });

        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::HighPerformance,
            compatible_surface: None,
            force_fallback_adapter: false,
        }))
        .ok_or(GpuEngineError::NoAdapter)?;

        let info = adapter.get_info();
        let limits = adapter.limits();
        let adapter_summary = GpuAdapterSummary {
            name: info.name,
            backend: format!("{:?}", info.backend),
            device_type: format!("{:?}", info.device_type),
            vendor_id: info.vendor,
            max_texture_dimension_2d: limits.max_texture_dimension_2d,
        };

        let (device, queue) = pollster::block_on(adapter.request_device(
            &wgpu::DeviceDescriptor {
                label: Some("opencut-gpu-compositor"),
                required_features: wgpu::Features::empty(),
                required_limits: wgpu::Limits::default(),
                memory_hints: wgpu::MemoryHints::Performance,
            },
            None,
        ))
        .map_err(|e| GpuEngineError::DeviceRequest(e.to_string()))?;

        let linear_sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("opencut-linear-sampler"),
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            address_mode_w: wgpu::AddressMode::ClampToEdge,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            mipmap_filter: wgpu::FilterMode::Nearest,
            ..Default::default()
        });

        let composite_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("composite-bgl"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D3,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 3,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 4,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
            ],
        });

        let composite_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("composite-wgsl"),
            source: wgpu::ShaderSource::Wgsl(COMPOSITE_WGSL.into()),
        });

        let composite_pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("composite-pl"),
            bind_group_layouts: &[&composite_bgl],
            push_constant_ranges: &[],
        });

        let composite_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("composite-pipeline"),
            layout: Some(&composite_pl),
            vertex: wgpu::VertexState {
                module: &composite_shader,
                entry_point: Some("vs_main"),
                buffers: &[],
                compilation_options: wgpu::PipelineCompilationOptions::default(),
            },
            fragment: Some(wgpu::FragmentState {
                module: &composite_shader,
                entry_point: Some("fs_main"),
                targets: &[Some(wgpu::ColorTargetState {
                    format: wgpu::TextureFormat::Rgba8Unorm,
                    blend: Some(wgpu::BlendState::ALPHA_BLENDING),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
                compilation_options: wgpu::PipelineCompilationOptions::default(),
            }),
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            multiview: None,
            cache: None,
        });

        let transition_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("transition-bgl"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 3,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
            ],
        });

        let transition_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("transition-wgsl"),
            source: wgpu::ShaderSource::Wgsl(TRANSITION_WGSL.into()),
        });

        let transition_pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("transition-pl"),
            bind_group_layouts: &[&transition_bgl],
            push_constant_ranges: &[],
        });

        let transition_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("transition-pipeline"),
            layout: Some(&transition_pl),
            vertex: wgpu::VertexState {
                module: &transition_shader,
                entry_point: Some("vs_main"),
                buffers: &[],
                compilation_options: wgpu::PipelineCompilationOptions::default(),
            },
            fragment: Some(wgpu::FragmentState {
                module: &transition_shader,
                entry_point: Some("fs_main"),
                targets: &[Some(wgpu::ColorTargetState {
                    format: wgpu::TextureFormat::Rgba8Unorm,
                    blend: Some(wgpu::BlendState::REPLACE),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
                compilation_options: wgpu::PipelineCompilationOptions::default(),
            }),
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            multiview: None,
            cache: None,
        });

        let default_lut = CubeLut3D::identity();
        let default_lut_tex = Self::upload_lut_3d(&device, &queue, &default_lut);
        let default_lut_view = default_lut_tex.create_view(&wgpu::TextureViewDescriptor::default());

        Ok(Self {
            device,
            queue,
            adapter_summary,
            composite_bgl,
            composite_pipeline,
            transition_bgl,
            transition_pipeline,
            linear_sampler,
            default_lut_view,
            frame_cache: FrameLruCache::new(FRAME_CACHE_CAPACITY),
        })
    }

    pub fn adapter_summary(&self) -> &GpuAdapterSummary {
        &self.adapter_summary
    }

    fn upload_rgba_2d(&self, frame: &RgbaFrame) -> wgpu::Texture {
        let size = wgpu::Extent3d {
            width: frame.width.max(1),
            height: frame.height.max(1),
            depth_or_array_layers: 1,
        };
        let tex = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("layer-src-tex"),
            size,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        self.queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &tex,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            &frame.data,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(frame.width * 4),
                rows_per_image: Some(frame.height),
            },
            size,
        );
        tex
    }

    fn upload_lut_3d(device: &wgpu::Device, queue: &wgpu::Queue, lut: &CubeLut3D) -> wgpu::Texture {
        let size = wgpu::Extent3d {
            width: lut.size,
            height: lut.size,
            depth_or_array_layers: lut.size,
        };
        let tex = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("lut-3d-tex"),
            size,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D3,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &tex,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            &lut.rgba8_data,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(lut.size * 4),
                rows_per_image: Some(lut.size),
            },
            size,
        );
        tex
    }

    fn readback_texture(&self, target: &wgpu::Texture, width: u32, height: u32) -> GpuResult<RgbaFrame> {
        let align = wgpu::COPY_BYTES_PER_ROW_ALIGNMENT;
        let unpadded_row = width * 4;
        let padded_row = ((unpadded_row + align - 1) / align) * align;
        let buffer_size = (padded_row as u64) * (height as u64);

        let readback = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("composite-readback"),
            size: buffer_size,
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });

        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("readback-encoder"),
            });
        encoder.copy_texture_to_buffer(
            wgpu::TexelCopyTextureInfo {
                texture: target,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            wgpu::TexelCopyBufferInfo {
                buffer: &readback,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(padded_row),
                    rows_per_image: Some(height),
                },
            },
            wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
        );
        self.queue.submit(Some(encoder.finish()));

        let slice = readback.slice(..);
        let (tx, rx) = std::sync::mpsc::channel();
        slice.map_async(wgpu::MapMode::Read, move |res| {
            let _ = tx.send(res);
        });
        self.device.poll(wgpu::Maintain::Wait);
        rx.recv()
            .map_err(|e| GpuEngineError::Readback(e.to_string()))?
            .map_err(|e| GpuEngineError::Readback(e.to_string()))?;

        let mapped = slice.get_mapped_range();
        let mut out = Vec::with_capacity((unpadded_row * height) as usize);
        for row in 0..height as usize {
            let start = row * (padded_row as usize);
            let end = start + (unpadded_row as usize);
            out.extend_from_slice(&mapped[start..end]);
        }
        drop(mapped);
        readback.unmap();

        Ok(RgbaFrame {
            width,
            height,
            data: out,
        })
    }

    /// 在 GPU 上自底向上合成多层 RGBA 图层（支持变换、基础调色与 3D LUT）
    pub fn composite_layers(
        &self,
        width: u32,
        height: u32,
        layers: &[CompositeLayerInput],
        custom_lut: Option<&CubeLut3D>,
    ) -> GpuResult<RgbaFrame> {
        let w = width.max(2);
        let h = height.max(2);
        let aspect = (w as f32) / (h as f32);

        let target = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("composite-target"),
            size: wgpu::Extent3d {
                width: w,
                height: h,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let target_view = target.create_view(&wgpu::TextureViewDescriptor::default());

        let custom_lut_tex = custom_lut.map(|lut| Self::upload_lut_3d(&self.device, &self.queue, lut));
        let custom_lut_view = custom_lut_tex
            .as_ref()
            .map(|t| t.create_view(&wgpu::TextureViewDescriptor::default()));
        let lut_view = custom_lut_view.as_ref().unwrap_or(&self.default_lut_view);

        let mut prepared = Vec::with_capacity(layers.len());
        for layer in layers {
            let src_tex = self.upload_rgba_2d(&layer.frame);
            let src_view = src_tex.create_view(&wgpu::TextureViewDescriptor::default());
            let uniforms = LayerUniforms {
                transform_a: [
                    layer.transform.x,
                    layer.transform.y,
                    layer.transform.scale_x,
                    layer.transform.scale_y,
                ],
                transform_b: [
                    layer.transform.rotation.to_radians(),
                    layer.transform.opacity,
                    aspect,
                    layer.lut_strength,
                ],
                color_grade: [
                    layer.filters.brightness,
                    layer.filters.contrast,
                    layer.filters.saturation,
                    0.0,
                ],
            };
            let ub = self.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("layer-uniform-buf"),
                size: std::mem::size_of::<LayerUniforms>() as u64,
                usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            self.queue.write_buffer(&ub, 0, bytemuck::bytes_of(&uniforms));

            let bg = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("layer-bg"),
                layout: &self.composite_bgl,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: wgpu::BindingResource::TextureView(&src_view),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: wgpu::BindingResource::Sampler(&self.linear_sampler),
                    },
                    wgpu::BindGroupEntry {
                        binding: 2,
                        resource: wgpu::BindingResource::TextureView(lut_view),
                    },
                    wgpu::BindGroupEntry {
                        binding: 3,
                        resource: wgpu::BindingResource::Sampler(&self.linear_sampler),
                    },
                    wgpu::BindGroupEntry {
                        binding: 4,
                        resource: ub.as_entire_binding(),
                    },
                ],
            });
            prepared.push((src_tex, ub, bg));
        }

        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("composite-encoder"),
            });
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("composite-pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &target_view,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color {
                            r: 0.0,
                            g: 0.0,
                            b: 0.0,
                            a: 1.0,
                        }),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
            });
            pass.set_pipeline(&self.composite_pipeline);
            for (_, _, bg) in &prepared {
                pass.set_bind_group(0, bg, &[]);
                pass.draw(0..3, 0..1);
            }
        }
        self.queue.submit(Some(encoder.finish()));
        self.readback_texture(&target, w, h)
    }

    /// 双输入 GPU 转场混合（outgoing + incoming -> RGBA）
    pub fn render_transition(
        &self,
        outgoing: &RgbaFrame,
        incoming: &RgbaFrame,
        progress: f32,
        transition_type: &str,
    ) -> GpuResult<RgbaFrame> {
        let w = outgoing.width.max(2);
        let h = outgoing.height.max(2);
        let target = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("transition-target"),
            size: wgpu::Extent3d {
                width: w,
                height: h,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let target_view = target.create_view(&wgpu::TextureViewDescriptor::default());

        let out_tex = self.upload_rgba_2d(outgoing);
        let in_tex = self.upload_rgba_2d(incoming);
        let out_view = out_tex.create_view(&wgpu::TextureViewDescriptor::default());
        let in_view = in_tex.create_view(&wgpu::TextureViewDescriptor::default());

        let kind = match transition_type {
            "wipe-left" => 1,
            "zoom-in" => 2,
            "slide-left" => 3,
            _ => 0,
        };
        let uniforms = TransitionUniforms {
            progress: progress.clamp(0.0, 1.0),
            kind,
            _pad0: 0,
            _pad1: 0,
        };
        let ub = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("transition-uniforms"),
            size: std::mem::size_of::<TransitionUniforms>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        self.queue.write_buffer(&ub, 0, bytemuck::bytes_of(&uniforms));

        let bg = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("transition-bg"),
            layout: &self.transition_bgl,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(&out_view),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::TextureView(&in_view),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: wgpu::BindingResource::Sampler(&self.linear_sampler),
                },
                wgpu::BindGroupEntry {
                    binding: 3,
                    resource: ub.as_entire_binding(),
                },
            ],
        });

        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("transition-encoder"),
            });
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("transition-pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &target_view,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
            });
            pass.set_pipeline(&self.transition_pipeline);
            pass.set_bind_group(0, &bg, &[]);
            pass.draw(0..3, 0..1);
        }
        self.queue.submit(Some(encoder.finish()));
        self.readback_texture(&target, w, h)
    }

    /// 渲染当前工程指定帧的完整多轨预览画面（带源帧内存 LRU 缓存）
    pub fn render_timeline_frame(
        &mut self,
        doc: &ProjectDoc,
        frame_index: i64,
        preview_w: u32,
        preview_h: u32,
    ) -> GpuResult<RenderedTimelineFrame> {
        let start = Instant::now();
        let tl = doc
            .timelines
            .iter()
            .find(|t| t.id == doc.active_timeline_id)
            .or_else(|| doc.timelines.first())
            .ok_or_else(|| GpuEngineError::Render("工程中不存在时间轴".into()))?;

        let asset_map: HashMap<&str, &opencut_core::MediaAsset> =
            doc.assets.iter().map(|a| (a.id.as_str(), a)).collect();

        // trackOrder 从上到下定义视觉层级，合成时需自底向上（逆序）绘制
        let mut layers: Vec<CompositeLayerInput> = Vec::new();
        for track_id in tl.track_order.iter().rev() {
            let Some(flags) = tl.tracks.get(track_id) else {
                continue;
            };
            if flags.hidden {
                continue;
            }
            for item in &tl.items {
                if &item.track_id != track_id || item.disabled {
                    continue;
                }
                if frame_index < item.start_frame
                    || frame_index >= item.start_frame + item.duration_in_frames
                {
                    continue;
                }
                match item.kind {
                    ClipKind::Video | ClipKind::Image => {
                        let Some(ref asset_id) = item.source_asset_id else {
                            continue;
                        };
                        let Some(asset) = asset_map.get(asset_id.as_str()) else {
                            continue;
                        };
                        let path_str = asset
                            .original_file_path
                            .as_deref()
                            .unwrap_or(asset.src.as_str());
                        let local_frames = (frame_index - item.start_frame) as f64;
                        let src_sec = if item.kind == ClipKind::Image {
                            0.0
                        } else {
                            ((item.src_in_frame as f64) + local_frames * item.playback_rate)
                                / (tl.fps.max(1) as f64)
                        };
                        // 量化至 33ms 槽位，拖动调色滑块时 100% 命中内存缓存
                        let bucket_ms = (src_sec * 1000.0 / 33.0).round() as i64;
                        let cache_key =
                            format!("{path_str}@{bucket_ms}@{preview_w}x{preview_h}");

                        let decoded = if let Some(cached) = self.frame_cache.get(&cache_key) {
                            cached
                        } else {
                            match decode_frame_rgba(
                                Path::new(path_str),
                                src_sec,
                                preview_w,
                                preview_h,
                            ) {
                                Ok(f) => {
                                    self.frame_cache.insert(cache_key, f.clone());
                                    f
                                }
                                Err(_) => continue,
                            }
                        };

                        layers.push(CompositeLayerInput {
                            frame: decoded,
                            transform: item.transform.clone(),
                            filters: item.filters.clone(),
                            lut_strength: 0.0,
                        });
                    }
                    ClipKind::Solid => {
                        layers.push(CompositeLayerInput {
                            frame: RgbaFrame::solid(preview_w, preview_h, [32, 42, 68, 255]),
                            transform: item.transform.clone(),
                            filters: item.filters.clone(),
                            lut_strength: 0.0,
                        });
                    }
                    ClipKind::Text => {
                        let content = item
                            .text
                            .as_deref()
                            .or(item.label.as_deref())
                            .unwrap_or("");
                        if !content.trim().is_empty() {
                            let cache_key = format!("text@{preview_w}x{preview_h}@{content}");
                            let frame = if let Some(cached) = self.frame_cache.get(&cache_key) {
                                cached
                            } else {
                                let raster = rasterize_text_overlay(preview_w, preview_h, content);
                                self.frame_cache.insert(cache_key, raster.clone());
                                raster
                            };
                            layers.push(CompositeLayerInput {
                                frame,
                                transform: item.transform.clone(),
                                filters: item.filters.clone(),
                                lut_strength: 0.0,
                            });
                        }
                    }
                    _ => {}
                }
            }
        }

        let active_layers = layers.len();
        let frame = self.composite_layers(preview_w, preview_h, &layers, None)?;
        let render_ms = start.elapsed().as_secs_f64() * 1000.0;

        Ok(RenderedTimelineFrame {
            frame,
            active_layers,
            render_ms,
            backend: self.adapter_summary.backend.clone(),
        })
    }
}
