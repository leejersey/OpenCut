//! Rust `wgpu` 离屏多轨 GPU 合成器与源帧内存 LRU 缓存

use crate::lut::CubeLut3D;
use crate::shaders::{COMPOSITE_WGSL, TRANSITION_WGSL};
use crate::text_raster::{rasterize_caption, rasterize_text_overlay};
use crate::{GpuAdapterSummary, GpuEngineError, GpuResult};
use bytemuck::{Pod, Zeroable};
use opencut_core::{ClipFilters, ClipKind, ClipTransform, ProjectDoc};
use opencut_media_io::{decode_frame_rgba, RgbaFrame, VideoStreamDecoder};
use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::path::Path;
use std::sync::Arc;
use std::time::Instant;

/// 静态图片 / 文字光栅化结果缓存容量（视频帧由常驻流式解码器负责，不进此缓存）
const FRAME_CACHE_CAPACITY: usize = 64;
/// 同时常驻的流式解码会话上限（每个会话一个 ffmpeg 进程）
const MAX_STREAM_DECODERS: usize = 12;

#[repr(C)]
#[derive(Debug, Clone, Copy, Pod, Zeroable)]
struct LayerUniforms {
    transform_a: [f32; 4],
    transform_b: [f32; 4],
    color_grade: [f32; 4],
    /// 输出画面上的可见矩形 (x0, y0, x1, y1)，0~1；用于擦除类转场
    clip_rect: [f32; 4],
    /// 源纹理上保留的区域 (x0, y0, x1, y1)，0~1；用于画面裁剪
    crop_rect: [f32; 4],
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
    pub frame: Arc<RgbaFrame>,
    pub transform: ClipTransform,
    pub filters: ClipFilters,
    pub lut_strength: f32,
    /// 模糊高斯 σ（输出像素）；`filters.blur` 按「时间轴分辨率像素」定义，渲染时按输出尺寸换算
    pub blur_sigma_px: f32,
    /// 输出画面上的可见矩形 (x0, y0, x1, y1)，默认全画面
    pub clip_rect: [f32; 4],
    /// 源纹理上保留的区域（画面裁剪），默认不裁
    pub crop_rect: [f32; 4],
    /// 本图层专用 3D LUT（.cube 路径）；为空时使用 composite_layers 传入的全局 LUT
    pub lut_path: Option<String>,
}

/// 全画面可见
pub const FULL_CLIP_RECT: [f32; 4] = [0.0, 0.0, 1.0, 1.0];

/// 解码帧按画布尺寸等比放入并补透明边：把「相对素材画面」的裁剪框换算成纹理坐标
pub fn content_crop_rect(
    t: &opencut_core::ClipTransform,
    src_w: Option<u32>,
    src_h: Option<u32>,
    canvas_w: u32,
    canvas_h: u32,
) -> [f32; 4] {
    let canvas_aspect = canvas_w.max(1) as f32 / canvas_h.max(1) as f32;
    let src_aspect = match (src_w, src_h) {
        (Some(w), Some(h)) if w > 0 && h > 0 => w as f32 / h as f32,
        _ => canvas_aspect,
    };
    // 素材画面在纹理中的区域
    let (cx0, cy0, cw, ch) = if src_aspect > canvas_aspect {
        let h = canvas_aspect / src_aspect;
        (0.0, (1.0 - h) / 2.0, 1.0, h)
    } else {
        let w = src_aspect / canvas_aspect;
        ((1.0 - w) / 2.0, 0.0, w, 1.0)
    };
    let [l, top, r, b] = t.crop_box();
    [cx0 + l * cw, cy0 + top * ch, cx0 + r * cw, cy0 + b * ch]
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
    map: HashMap<String, Arc<RgbaFrame>>,
}

impl FrameLruCache {
    fn new(capacity: usize) -> Self {
        Self {
            capacity,
            order: VecDeque::with_capacity(capacity),
            map: HashMap::with_capacity(capacity),
        }
    }

    fn get(&mut self, key: &str) -> Option<Arc<RgbaFrame>> {
        if let Some(frame) = self.map.get(key).cloned() {
            if let Some(pos) = self.order.iter().position(|k| k == key) {
                self.order.remove(pos);
            }
            self.order.push_back(key.to_string());
            return Some(frame);
        }
        None
    }

    fn insert(&mut self, key: String, frame: Arc<RgbaFrame>) {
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

/// 构造图层：不透明度叠乘片段淡入淡出包络（与预览 / 音频淡入淡出一致），模糊按输出尺寸换算
fn layer_input(
    item: &opencut_core::TimelineItem,
    frame_index: i64,
    frame: Arc<RgbaFrame>,
    blur_scale: f32,
) -> CompositeLayerInput {
    let local = (frame_index - item.start_frame) as f32;
    let remaining = (item.start_frame + item.duration_in_frames - frame_index) as f32;
    let mut fade = 1.0_f32;
    if item.fade_in_frames > 0 && local < item.fade_in_frames as f32 {
        fade *= (local / item.fade_in_frames as f32).clamp(0.0, 1.0);
    }
    if item.fade_out_frames > 0 && remaining < item.fade_out_frames as f32 {
        fade *= (remaining / item.fade_out_frames as f32).clamp(0.0, 1.0);
    }
    // 关键帧按片段内帧号求值（推拉缩放等动画）
    let mut transform = item.transform.at(local.max(0.0));
    transform.opacity = (transform.opacity * fade).clamp(0.0, 1.0);
    let lut_path = item
        .filters
        .lut_path
        .clone()
        .filter(|p| !p.trim().is_empty() && item.filters.lut_strength > 0.001);
    CompositeLayerInput {
        frame,
        transform,
        // 亮度 / 对比度 / 饱和度关键帧
        filters: item.filters.at(&item.transform.keyframes, local.max(0.0)),
        lut_strength: if lut_path.is_some() { item.filters.lut_strength.clamp(0.0, 1.0) } else { 0.0 },
        blur_sigma_px: item.filters.blur.max(0.0) * blur_scale,
        clip_rect: FULL_CLIP_RECT,
        crop_rect: FULL_CLIP_RECT,
        lut_path,
    }
}

/// 按转场类型与进度改写两侧图层；返回 (outgoing, incoming)，None 表示该侧此刻不绘制
fn apply_transition(
    kind: &str,
    p: f32,
    mut out_layer: CompositeLayerInput,
    mut in_layer: CompositeLayerInput,
) -> (Option<CompositeLayerInput>, Option<CompositeLayerInput>) {
    match kind {
        // 闪黑：前半段旧画面淡出到底色，后半段新画面淡入
        "dip-black" => {
            if p < 0.5 {
                out_layer.transform.opacity *= 1.0 - 2.0 * p;
                (Some(out_layer), None)
            } else {
                in_layer.transform.opacity *= 2.0 * p - 1.0;
                (None, Some(in_layer))
            }
        }
        // 左擦除：新画面从右边缘向左展开
        "wipe-left" => {
            in_layer.clip_rect = [1.0 - p, 0.0, 1.0, 1.0];
            (Some(out_layer), Some(in_layer))
        }
        // 左滑动：旧画面向左推出，新画面从右侧推入
        "slide-left" => {
            out_layer.transform.x -= p * 100.0;
            in_layer.transform.x += (1.0 - p) * 100.0;
            (Some(out_layer), Some(in_layer))
        }
        // 推近：旧画面放大推进的同时叠化到新画面
        "zoom-in" => {
            let z = 1.0 + 0.25 * p;
            out_layer.transform.scale_x *= z;
            out_layer.transform.scale_y *= z;
            in_layer.transform.opacity *= p;
            (Some(out_layer), Some(in_layer))
        }
        // 叠化（默认）：旧画面不透明，新画面不透明度 0→1 叠在上面 = 线性交叉叠化
        _ => {
            in_layer.transform.opacity *= p;
            (Some(out_layer), Some(in_layer))
        }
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
    decoders: HashMap<String, (VideoStreamDecoder, u64)>,
    decoder_clock: u64,
    /// 片段画面取不到时的记录（素材缺失 / 解码失败）：预览照常跳过该层，导出据此报错而不是静默缺画面
    decode_failures: Vec<String>,
    /// 每个文件画面流自身的时长（探测一次后缓存）：判断「文件提前结束」时用它，而不是整个文件的时长
    video_durations: HashMap<String, Option<f64>>,
    gpu_pool: RefCell<GpuResourcePool>,
    /// 按路径缓存已上传的 3D LUT；解析失败记为 None，不反复重试
    lut_cache: RefCell<HashMap<String, Option<wgpu::TextureView>>>,
}

/// 跨帧复用的 GPU 资源：合成目标纹理、回读缓冲、各图层源纹理与 uniform 缓冲
#[derive(Default)]
struct GpuResourcePool {
    target: Option<(u32, u32, wgpu::Texture)>,
    readback: Option<(u64, wgpu::Buffer)>,
    layer_textures: Vec<(u32, u32, wgpu::Texture)>,
    layer_uniforms: Vec<wgpu::Buffer>,
}

/// 打开显卡。优先用系统推荐的高性能显卡；打不开时（Windows 上的旧驱动、双显卡、远程桌面）逐个尝试其余显卡与接口，最后才用软件渲染
fn open_device(instance: &wgpu::Instance) -> GpuResult<(wgpu::Adapter, wgpu::Device, wgpu::Queue)> {
    let open = |adapter: wgpu::Adapter| {
        pollster::block_on(adapter.request_device(
            &wgpu::DeviceDescriptor {
                label: Some("opencut-gpu-compositor"),
                required_features: wgpu::Features::empty(),
                required_limits: wgpu::Limits::default(),
                memory_hints: wgpu::MemoryHints::Performance,
            },
            None,
        ))
        .map(|(device, queue)| (adapter, device, queue))
        .map_err(|e| GpuEngineError::DeviceRequest(e.to_string()))
    };
    let preferred = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
        power_preference: wgpu::PowerPreference::HighPerformance,
        compatible_surface: None,
        force_fallback_adapter: false,
    }))
    .ok_or(GpuEngineError::NoAdapter)?;
    let tried = preferred.get_info();
    let first_error = match open(preferred) {
        Ok(opened) => return Ok(opened),
        Err(e) => e,
    };
    let mut others = instance.enumerate_adapters(wgpu::Backends::PRIMARY);
    others.retain(|a| a.get_info() != tried);
    others.sort_by_key(|a| match a.get_info().device_type {
        wgpu::DeviceType::DiscreteGpu => 0,
        wgpu::DeviceType::IntegratedGpu => 1,
        wgpu::DeviceType::VirtualGpu | wgpu::DeviceType::Other => 2,
        wgpu::DeviceType::Cpu => 3,
    });
    others.into_iter().find_map(|a| open(a).ok()).ok_or(first_error)
}

impl GpuCompositor {
    pub fn new() -> GpuResult<Self> {
        let instance = wgpu::Instance::new(&wgpu::InstanceDescriptor {
            backends: wgpu::Backends::PRIMARY,
            ..Default::default()
        });

        let (adapter, device, queue) = open_device(&instance)?;
        let info = adapter.get_info();
        let adapter_summary = GpuAdapterSummary {
            name: info.name,
            backend: format!("{:?}", info.backend),
            device_type: format!("{:?}", info.device_type),
            vendor_id: info.vendor,
            max_texture_dimension_2d: adapter.limits().max_texture_dimension_2d,
        };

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
            decoders: HashMap::new(),
            decode_failures: Vec::new(),
            video_durations: HashMap::new(),
            decoder_clock: 0,
            gpu_pool: RefCell::new(GpuResourcePool::default()),
            lut_cache: RefCell::new(HashMap::new()),
        })
    }

    pub fn adapter_summary(&self) -> &GpuAdapterSummary {
        &self.adapter_summary
    }

    fn upload_rgba_2d(&self, frame: &RgbaFrame) -> wgpu::Texture {
        let tex = self.create_layer_texture(frame.width, frame.height);
        self.write_rgba_2d(&tex, frame);
        tex
    }

    fn create_layer_texture(&self, width: u32, height: u32) -> wgpu::Texture {
        let size = wgpu::Extent3d {
            width: width.max(1),
            height: height.max(1),
            depth_or_array_layers: 1,
        };
        self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("layer-src-tex"),
            size,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        })
    }

    fn write_rgba_2d(&self, tex: &wgpu::Texture, frame: &RgbaFrame) {
        let size = wgpu::Extent3d {
            width: frame.width.max(1),
            height: frame.height.max(1),
            depth_or_array_layers: 1,
        };
        self.queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: tex,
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

        let readback = {
            let mut pool = self.gpu_pool.borrow_mut();
            match pool.readback {
                Some((size, ref buf)) if size == buffer_size => buf.clone(),
                _ => {
                    let buf = self.device.create_buffer(&wgpu::BufferDescriptor {
                        label: Some("composite-readback"),
                        size: buffer_size,
                        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
                        mapped_at_creation: false,
                    });
                    pool.readback = Some((buffer_size, buf.clone()));
                    buf
                }
            }
        };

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
        let out = if padded_row == unpadded_row {
            mapped.to_vec()
        } else {
            let mut out = Vec::with_capacity((unpadded_row * height) as usize);
            for row in 0..height as usize {
                let start = row * (padded_row as usize);
                let end = start + (unpadded_row as usize);
                out.extend_from_slice(&mapped[start..end]);
            }
            out
        };
        drop(mapped);
        readback.unmap();

        Ok(RgbaFrame {
            width,
            height,
            data: out,
        })
    }

    fn create_target_texture(&self, label: &str, w: u32, h: u32) -> wgpu::Texture {
        self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some(label),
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
        })
    }

    /// 按图层序号复用源纹理（尺寸一致时）与 uniform 缓冲，避免逐帧分配 GPU 资源
    fn pooled_layer_resources(&self, idx: usize, frame: &RgbaFrame) -> (wgpu::Texture, wgpu::Buffer) {
        let mut pool = self.gpu_pool.borrow_mut();
        let (fw, fh) = (frame.width.max(1), frame.height.max(1));
        if pool.layer_textures.len() <= idx {
            let tex = self.create_layer_texture(fw, fh);
            pool.layer_textures.push((fw, fh, tex));
        } else if pool.layer_textures[idx].0 != fw || pool.layer_textures[idx].1 != fh {
            pool.layer_textures[idx] = (fw, fh, self.create_layer_texture(fw, fh));
        }
        while pool.layer_uniforms.len() <= idx {
            let ub = self.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("layer-uniform-buf"),
                size: std::mem::size_of::<LayerUniforms>() as u64,
                usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            pool.layer_uniforms.push(ub);
        }
        (pool.layer_textures[idx].2.clone(), pool.layer_uniforms[idx].clone())
    }

    /// 取（或新建）某片段的常驻流式解码器，超出上限时淘汰最久未用的会话
    fn stream_frame(
        &mut self,
        key: &str,
        path: &Path,
        src_sec: f64,
        w: u32,
        h: u32,
        grid_fps: f64,
        duration_sec: Option<f64>,
    ) -> Result<Arc<RgbaFrame>, String> {
        self.decoder_clock += 1;
        let clock = self.decoder_clock;
        if !self.decoders.contains_key(key) {
            if self.decoders.len() >= MAX_STREAM_DECODERS {
                if let Some(oldest) = self
                    .decoders
                    .iter()
                    .min_by_key(|(_, (_, used))| *used)
                    .map(|(k, _)| k.clone())
                {
                    self.decoders.remove(&oldest);
                }
            }
            self.decoders.insert(
                key.to_string(),
                (VideoStreamDecoder::new(path, w, h, grid_fps).with_expected_duration(duration_sec), clock),
            );
        }
        let entry = self.decoders.get_mut(key).ok_or("解码会话创建失败")?;
        entry.1 = clock;
        entry.0.frame_at(src_sec).map_err(|e| e.to_string())
    }

    /// 预览不读取这份记录，只保留最近的少量条目
    fn record_decode_failure(&mut self, msg: String) {
        if self.decode_failures.len() < 32 {
            self.decode_failures.push(msg);
        }
    }

    /// 取出并清空画面缺失记录（导出每帧检查）
    pub fn take_decode_failures(&mut self) -> Vec<String> {
        std::mem::take(&mut self.decode_failures)
    }

    /// 释放全部流式解码会话（导出结束 / 工程切换时调用）
    pub fn release_decoders(&mut self) {
        self.decoders.clear();
    }

    /// 取（并缓存）某个 .cube 文件对应的 3D LUT 纹理视图
    fn lut_view_for(&self, path: &str) -> Option<wgpu::TextureView> {
        if let Some(cached) = self.lut_cache.borrow().get(path) {
            return cached.clone();
        }
        let view = std::fs::read_to_string(path)
            .ok()
            .and_then(|text| CubeLut3D::parse_cube(&text).ok())
            .map(|lut| {
                Self::upload_lut_3d(&self.device, &self.queue, &lut)
                    .create_view(&wgpu::TextureViewDescriptor::default())
            });
        self.lut_cache.borrow_mut().insert(path.to_string(), view.clone());
        view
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

        let target = {
            let mut pool = self.gpu_pool.borrow_mut();
            match pool.target {
                Some((tw, th, ref tex)) if tw == w && th == h => tex.clone(),
                _ => {
                    let tex = self.create_target_texture("composite-target", w, h);
                    pool.target = Some((w, h, tex.clone()));
                    tex
                }
            }
        };
        let target_view = target.create_view(&wgpu::TextureViewDescriptor::default());

        let custom_lut_tex = custom_lut.map(|lut| Self::upload_lut_3d(&self.device, &self.queue, lut));
        let custom_lut_view = custom_lut_tex
            .as_ref()
            .map(|t| t.create_view(&wgpu::TextureViewDescriptor::default()));
        let lut_view = custom_lut_view.as_ref().unwrap_or(&self.default_lut_view);

        let mut prepared = Vec::with_capacity(layers.len());
        for (layer_idx, layer) in layers.iter().enumerate() {
            let (src_tex, ub) = self.pooled_layer_resources(layer_idx, &layer.frame);
            self.write_rgba_2d(&src_tex, &layer.frame);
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
                    layer.blur_sigma_px,
                ],
                clip_rect: layer.clip_rect,
                crop_rect: layer.crop_rect,
            };
            let layer_lut_view = layer.lut_path.as_deref().and_then(|p| self.lut_view_for(p));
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
                        resource: wgpu::BindingResource::TextureView(layer_lut_view.as_ref().unwrap_or(lut_view)),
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
        let target = self.create_target_texture("transition-target", w, h);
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

    /// 生成某片段在 `frame_index` 处的图层（视频走常驻流式解码；图片 / 文字走缓存）。
    /// `frame_index` 可以落在片段时长之外（转场需要使用源素材在切点外的余量）。
    #[allow(clippy::too_many_arguments)]
    fn layer_for_item(
        &mut self,
        asset_map: &HashMap<&str, &opencut_core::MediaAsset>,
        tl_fps: u32,
        item: &opencut_core::TimelineItem,
        frame_index: i64,
        preview_w: u32,
        preview_h: u32,
        blur_scale: f32,
        caption_style: &opencut_core::CaptionStyle,
    ) -> Option<CompositeLayerInput> {
        // 淡入淡出包络按片段内的帧计算（转场越界部分沿用边缘值）
        let fade_frame = frame_index.clamp(item.start_frame, item.start_frame + item.duration_in_frames - 1);
        match item.kind {
            ClipKind::Video | ClipKind::Image => {
                // 只记录片段时长内的缺失（转场借用切点外的余量取不到时不算错误）
                let in_clip = frame_index >= item.start_frame && frame_index < item.start_frame + item.duration_in_frames;
                let label = item.label.clone().filter(|l| !l.trim().is_empty()).unwrap_or_else(|| item.id.clone());
                let Some(asset) = item.source_asset_id.as_deref().and_then(|id| asset_map.get(id)) else {
                    if in_clip {
                        self.record_decode_failure(format!("片段「{label}」引用的素材不存在"));
                    }
                    return None;
                };
                let path_str = asset.original_file_path.as_deref().unwrap_or(asset.src.as_str());
                let decoded = if item.kind == ClipKind::Image {
                    let cache_key = format!("img@{path_str}@{preview_w}x{preview_h}");
                    match self.frame_cache.get(&cache_key) {
                        Some(cached) => cached,
                        None => match decode_frame_rgba(Path::new(path_str), 0.0, preview_w, preview_h) {
                            Ok(f) => {
                                let f = Arc::new(f);
                                self.frame_cache.insert(cache_key, f.clone());
                                f
                            }
                            Err(e) => {
                                if in_clip {
                                    self.record_decode_failure(format!("图片「{}」读取失败：{e}", asset.name));
                                }
                                return None;
                            }
                        },
                    }
                } else {
                    // 精确到时间轴帧网格（60fps 工程每帧都是独立画面）
                    let grid_fps = tl_fps.max(1) as f64;
                    let local_frames = (frame_index - item.start_frame) as f64;
                    let src_sec =
                        ((item.src_in_frame as f64) + opencut_core::SpeedMap::new(item).src_offset(local_frames)).max(0.0) / grid_fps;
                    // 按片段 ID 建会话：同一素材的画中画 / 多段并存时互不抢占解码位置；
                    // 键里带路径：素材切换到剪辑代理（或删掉代理换回原片）时重建会话
                    let decoder_key = format!("{}@{path_str}@{preview_w}x{preview_h}@{grid_fps}", item.id);
                    let video_duration = *self
                        .video_durations
                        .entry(path_str.to_string())
                        .or_insert_with(|| opencut_media_io::probe_media_file(Path::new(path_str)).ok().and_then(|p| p.video_duration_sec));
                    match self.stream_frame(&decoder_key, Path::new(path_str), src_sec, preview_w, preview_h, grid_fps, video_duration) {
                        Ok(f) => f,
                        Err(e) => {
                            // 素材最后一两帧取不到（时长取整误差）不算错误
                            let near_end = video_duration.or(asset.duration_sec).is_some_and(|d| src_sec >= d - 2.0 / grid_fps);
                            if in_clip && !near_end {
                                self.record_decode_failure(format!(
                                    "视频「{}」在源素材 {:.2}s 处解码失败：{e}",
                                    asset.name, src_sec
                                ));
                            }
                            return None;
                        }
                    }
                };
                let mut layer = layer_input(item, fade_frame, decoded, blur_scale);
                if item.transform.has_crop() {
                    layer.crop_rect = content_crop_rect(&item.transform, asset.width, asset.height, preview_w, preview_h);
                }
                Some(layer)
            }
            ClipKind::Solid => Some(layer_input(
                item,
                fade_frame,
                Arc::new(RgbaFrame::solid(preview_w, preview_h, [32, 42, 68, 255])),
                blur_scale,
            )),
            ClipKind::Text => {
                let content = item.text.as_deref().or(item.label.as_deref()).unwrap_or("");
                if content.trim().is_empty() {
                    return None;
                }
                // C1 字幕轨使用时间轴字幕样式；其他文字层沿用默认样式
                let is_caption = item.track_id == "C1";
                let style_key = if is_caption {
                    format!("{caption_style:?}")
                } else {
                    String::new()
                };
                let cache_key = format!("text@{preview_w}x{preview_h}@{style_key}@{content}");
                let frame = match self.frame_cache.get(&cache_key) {
                    Some(cached) => cached,
                    None => {
                        let raster = Arc::new(if is_caption {
                            rasterize_caption(preview_w, preview_h, content, caption_style)
                        } else {
                            rasterize_text_overlay(preview_w, preview_h, content)
                        });
                        self.frame_cache.insert(cache_key, raster.clone());
                        raster
                    }
                };
                Some(layer_input(item, fade_frame, frame, blur_scale))
            }
            _ => None,
        }
    }

    /// 渲染当前工程指定帧的完整多轨预览画面（含转场、逐片段 LUT）
    pub fn render_timeline_frame(
        &mut self,
        doc: &ProjectDoc,
        frame_index: i64,
        preview_w: u32,
        preview_h: u32,
    ) -> GpuResult<RenderedTimelineFrame> {
        let start = Instant::now();
        // 复合片段展开成虚拟片段后再合成
        let flat = opencut_core::compound::flatten_active(doc);
        let doc = flat.as_ref().unwrap_or(doc);
        let tl = doc
            .timelines
            .iter()
            .find(|t| t.id == doc.active_timeline_id)
            .or_else(|| doc.timelines.first())
            .ok_or_else(|| GpuEngineError::Render("工程中不存在时间轴".into()))?;

        let asset_map: HashMap<&str, &opencut_core::MediaAsset> =
            doc.assets.iter().map(|a| (a.id.as_str(), a)).collect();
        // filters.blur 以时间轴分辨率像素定义，按输出尺寸换算
        let blur_scale = preview_w as f32 / tl.width.max(1) as f32;
        let transitions = tl.resolved_transitions();

        // trackOrder 从上到下定义视觉层级，合成时需自底向上（逆序）绘制
        let mut layers: Vec<CompositeLayerInput> = Vec::new();
        for track_id in tl.track_order.iter().rev() {
            let Some(flags) = tl.tracks.get(track_id) else {
                continue;
            };
            if flags.hidden {
                continue;
            }

            // 本轨此刻处于转场时间窗：用两侧片段（含切点外余量）按转场类型合成
            if let Some(tr) = transitions
                .iter()
                .find(|t| &t.outgoing.track_id == track_id && t.contains(frame_index))
            {
                let out_layer = self.layer_for_item(
                    &asset_map, tl.fps, tr.outgoing, frame_index, preview_w, preview_h, blur_scale, &tl.caption_style,
                );
                let in_layer = self.layer_for_item(
                    &asset_map, tl.fps, tr.incoming, frame_index, preview_w, preview_h, blur_scale, &tl.caption_style,
                );
                match (out_layer, in_layer) {
                    (Some(o), Some(i)) => {
                        let (o, i) = apply_transition(&tr.transition.r#type, tr.progress(frame_index), o, i);
                        layers.extend(o);
                        layers.extend(i);
                    }
                    (o, i) => {
                        layers.extend(o);
                        layers.extend(i);
                    }
                }
                // 同轨其他片段与转场时间窗不重叠，无需再处理
                continue;
            }

            for item in &tl.items {
                if &item.track_id != track_id || item.disabled {
                    continue;
                }
                if frame_index < item.start_frame || frame_index >= item.start_frame + item.duration_in_frames {
                    continue;
                }
                if let Some(layer) =
                    self.layer_for_item(&asset_map, tl.fps, item, frame_index, preview_w, preview_h, blur_scale, &tl.caption_style)
                {
                    layers.push(layer);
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
