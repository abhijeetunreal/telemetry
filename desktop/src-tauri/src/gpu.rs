use bytemuck::{Pod, Zeroable};
use std::sync::Mutex;
use wgpu::util::DeviceExt;

#[repr(C)]
#[derive(Copy, Clone, Pod, Zeroable)]
struct YuvParams {
    width: u32,
    height: u32,
    y_words: u32,
    uv_words: u32,
}

#[repr(C)]
#[derive(Copy, Clone, Pod, Zeroable)]
struct CompositeParams {
    bg_w: u32,
    bg_h: u32,
    dst_w: u32,
    dst_h: u32,
    has_bg: u32,
    solid_r: u32,
    solid_g: u32,
    solid_b: u32,
    solid_a: u32,
    _pad0: u32,
    _pad1: u32,
    _pad2: u32,
}

#[repr(C)]
#[derive(Copy, Clone, Pod, Zeroable)]
struct GlassParams {
    frame_w: u32,
    frame_h: u32,
    box_x: i32,
    box_y: i32,
    box_w: u32,
    box_h: u32,
    radius: f32,
    blur_radius: u32,
    bg_r: f32,
    bg_g: f32,
    bg_b: f32,
    bg_a: f32,
    border_r: f32,
    border_g: f32,
    border_b: f32,
    border_a: f32,
    border_width: f32,
    mode: u32, // 1 = solid, 2 = glass, 3 = outline
    _pad0: u32,
    _pad1: u32,
}

#[derive(Debug, Clone)]
pub struct GlassBoxSpec {
    pub x: i32,
    pub y: i32,
    pub w: u32,
    pub h: u32,
    pub radius: f32,
    pub blur_radius: u32,
    pub bg_rgba: [f32; 4],
    pub border_rgba: [f32; 4],
    pub border_width: f32,
    pub mode: u32,
}

const WGSL_COMPOSITE: &str = r#"
struct Params {
    bg_w: u32,
    bg_h: u32,
    dst_w: u32,
    dst_h: u32,
    has_bg: u32,
    solid_r: u32,
    solid_g: u32,
    solid_b: u32,
    solid_a: u32,
    _pad0: u32,
    _pad1: u32,
    _pad2: u32,
};

@group(0) @binding(0) var<uniform> params: Params;
@group(0) @binding(1) var<storage, read> bg_buf: array<u32>;
@group(0) @binding(2) var<storage, read> fg_buf: array<u32>;
@group(0) @binding(3) var<storage, read_write> out_buf: array<u32>;

fn unpack_rgba(v: u32) -> vec4<f32> {
    return vec4<f32>(
        f32(v & 255u) / 255.0,
        f32((v >> 8u) & 255u) / 255.0,
        f32((v >> 16u) & 255u) / 255.0,
        f32((v >> 24u) & 255u) / 255.0
    );
}

fn pack_rgba(c: vec4<f32>) -> u32 {
    let r = u32(clamp(round(c.r * 255.0), 0.0, 255.0));
    let g = u32(clamp(round(c.g * 255.0), 0.0, 255.0));
    let b = u32(clamp(round(c.b * 255.0), 0.0, 255.0));
    let a = u32(clamp(round(c.a * 255.0), 0.0, 255.0));
    return r | (g << 8u) | (b << 16u) | (a << 24u);
}

fn sample_bg_bilinear(u: f32, v: f32) -> vec4<f32> {
    let fx = clamp(u * f32(params.bg_w) - 0.5, 0.0, f32(params.bg_w - 1u));
    let fy = clamp(v * f32(params.bg_h) - 0.5, 0.0, f32(params.bg_h - 1u));
    let x0 = u32(floor(fx));
    let y0 = u32(floor(fy));
    let x1 = min(x0 + 1u, params.bg_w - 1u);
    let y1 = min(y0 + 1u, params.bg_h - 1u);
    let tx = fx - f32(x0);
    let ty = fy - f32(y0);

    let c00 = unpack_rgba(bg_buf[y0 * params.bg_w + x0]);
    let c10 = unpack_rgba(bg_buf[y0 * params.bg_w + x1]);
    let c01 = unpack_rgba(bg_buf[y1 * params.bg_w + x0]);
    let c11 = unpack_rgba(bg_buf[y1 * params.bg_w + x1]);

    return mix(mix(c00, c10, tx), mix(c01, c11, tx), ty);
}

@compute @workgroup_size(16, 16, 1)
fn main(@builtin(global_invocation_id) gid: vec3<u32>) {
    if (gid.x >= params.dst_w || gid.y >= params.dst_h) {
        return;
    }
    let idx = gid.y * params.dst_w + gid.x;
    var base = vec4<f32>(
        f32(params.solid_r) / 255.0,
        f32(params.solid_g) / 255.0,
        f32(params.solid_b) / 255.0,
        f32(params.solid_a) / 255.0
    );

    if (params.has_bg != 0u && params.bg_w > 0u && params.bg_h > 0u) {
        let sx = f32(params.dst_w) / f32(params.bg_w);
        let sy = f32(params.dst_h) / f32(params.bg_h);
        let k = max(sx, sy);
        let dw = f32(params.bg_w) * k;
        let dh = f32(params.bg_h) * k;
        let ox = (f32(params.dst_w) - dw) * 0.5;
        let oy = (f32(params.dst_h) - dh) * 0.5;
        let u = (f32(gid.x) + 0.5 - ox) / dw;
        let v = (f32(gid.y) + 0.5 - oy) / dh;
        base = sample_bg_bilinear(u, v);
    }

    let fg = unpack_rgba(fg_buf[idx]);
    // Standard straight-alpha over
    let out_a = fg.a + base.a * (1.0 - fg.a);
    var out_rgb = fg.rgb * fg.a + base.rgb * base.a * (1.0 - fg.a);
    if (out_a > 0.0001) {
        out_rgb = out_rgb / out_a;
    }
    out_buf[idx] = pack_rgba(vec4<f32>(out_rgb, out_a));
}
"#;

const WGSL_GLASS_BOX: &str = r#"
struct GlassParams {
    frame_w: u32,
    frame_h: u32,
    box_x: i32,
    box_y: i32,
    box_w: u32,
    box_h: u32,
    radius: f32,
    blur_radius: u32,
    bg_r: f32,
    bg_g: f32,
    bg_b: f32,
    bg_a: f32,
    border_r: f32,
    border_g: f32,
    border_b: f32,
    border_a: f32,
    border_width: f32,
    mode: u32,
    _pad0: u32,
    _pad1: u32,
};

@group(0) @binding(0) var<uniform> p: GlassParams;
@group(0) @binding(1) var<storage, read> src_buf: array<u32>;
@group(0) @binding(2) var<storage, read_write> dst_buf: array<u32>;

fn unpack_rgba(v: u32) -> vec4<f32> {
    return vec4<f32>(
        f32(v & 255u) / 255.0,
        f32((v >> 8u) & 255u) / 255.0,
        f32((v >> 16u) & 255u) / 255.0,
        f32((v >> 24u) & 255u) / 255.0
    );
}

fn pack_rgba(c: vec4<f32>) -> u32 {
    let r = u32(clamp(round(c.r * 255.0), 0.0, 255.0));
    let g = u32(clamp(round(c.g * 255.0), 0.0, 255.0));
    let b = u32(clamp(round(c.b * 255.0), 0.0, 255.0));
    let a = u32(clamp(round(c.a * 255.0), 0.0, 255.0));
    return r | (g << 8u) | (b << 16u) | (a << 24u);
}

fn sd_rounded_box(pt: vec2<f32>, half_sz: vec2<f32>, r: f32) -> f32 {
    let rad = min(r, min(half_sz.x, half_sz.y));
    let q = abs(pt) - (half_sz - vec2<f32>(rad, rad));
    return length(max(q, vec2<f32>(0.0, 0.0))) + min(max(q.x, q.y), 0.0) - rad;
}

@compute @workgroup_size(16, 16, 1)
fn main(@builtin(global_invocation_id) gid: vec3<u32>) {
    if (gid.x >= p.box_w || gid.y >= p.box_h) {
        return;
    }
    let fx = p.box_x + i32(gid.x);
    let fy = p.box_y + i32(gid.y);
    if (fx < 0 || fy < 0 || fx >= i32(p.frame_w) || fy >= i32(p.frame_h)) {
        return;
    }

    let half_sz = vec2<f32>(f32(p.box_w) * 0.5, f32(p.box_h) * 0.5);
    let pt = vec2<f32>(f32(gid.x) + 0.5, f32(gid.y) + 0.5) - half_sz;
    let d = sd_rounded_box(pt, half_sz, p.radius);
    let mask = 1.0 - smoothstep(-0.75, 0.75, d);
    if (mask <= 0.001) {
        return;
    }

    let fidx = u32(fy) * p.frame_w + u32(fx);
    var base = unpack_rgba(src_buf[fidx]);

    // Mode 2: glass backdrop blur + saturate(1.3)
    if (p.mode == 2u && p.blur_radius > 0u) {
        let br = i32(min(p.blur_radius, 18u));
        let step_px = max(1, br / 5);
        var acc = vec4<f32>(0.0);
        var wsum = 0.0;
        let sigma2 = max(1.0, f32(br * br) * 0.45);
        var dy = -br;
        loop {
            if (dy > br) { break; }
            var dx = -br;
            loop {
                if (dx > br) { break; }
                let sx = clamp(fx + dx, 0, i32(p.frame_w) - 1);
                let sy = clamp(fy + dy, 0, i32(p.frame_h) - 1);
                let w = exp(-f32(dx * dx + dy * dy) / sigma2);
                acc = acc + unpack_rgba(src_buf[u32(sy) * p.frame_w + u32(sx)]) * w;
                wsum = wsum + w;
                dx = dx + step_px;
            }
            dy = dy + step_px;
        }
        if (wsum > 0.0) {
            base = acc / wsum;
            let lum = dot(base.rgb, vec3<f32>(0.2126, 0.7152, 0.0722));
            base = vec4<f32>(clamp(mix(vec3<f32>(lum), base.rgb, 1.3), vec3<f32>(0.0), vec3<f32>(1.0)), base.a);
        }
    }

    // Apply box fill color
    let fill_a = p.bg_a * mask;
    var out_a = fill_a + base.a * (1.0 - fill_a);
    var out_rgb = vec3<f32>(p.bg_r, p.bg_g, p.bg_b) * fill_a + base.rgb * base.a * (1.0 - fill_a);
    if (out_a > 0.0001) {
        out_rgb = out_rgb / out_a;
    }

    // Apply inner border if glass (1px) or outline (2px)
    if (p.border_width > 0.0 && p.border_a > 0.0) {
        let inner = smoothstep(-p.border_width - 0.6, -p.border_width + 0.6, d) * mask;
        let ba = p.border_a * inner;
        let na = ba + out_a * (1.0 - ba);
        var nrgb = vec3<f32>(p.border_r, p.border_g, p.border_b) * ba + out_rgb * out_a * (1.0 - ba);
        if (na > 0.0001) {
            nrgb = nrgb / na;
        }
        out_rgb = nrgb;
        out_a = na;
    }

    dst_buf[fidx] = pack_rgba(vec4<f32>(out_rgb, out_a));
}
"#;

const WGSL_RGBA_TO_YUV: &str = r#"
struct Params {
    width: u32,
    height: u32,
    y_words: u32,
    uv_words: u32,
};

@group(0) @binding(0) var<uniform> p: Params;
@group(0) @binding(1) var<storage, read> rgba_buf: array<u32>;
@group(0) @binding(2) var<storage, read_write> yuv_buf: array<u32>;

fn luma_at(idx: u32) -> u32 {
    if (idx >= p.width * p.height) {
        return 16u;
    }
    let c = rgba_buf[idx];
    let r = f32(c & 255u);
    let g = f32((c >> 8u) & 255u);
    let b = f32((c >> 16u) & 255u);
    // BT.601 studio range matching standard video encoders
    let y = 16.0 + 0.257 * r + 0.504 * g + 0.098 * b;
    return u32(clamp(round(y), 16.0, 235.0));
}

fn chroma_at(bidx: u32, is_v: bool) -> u32 {
    let cw = p.width / 2u;
    let ch = p.height / 2u;
    if (bidx >= cw * ch) {
        return 128u;
    }
    let bx = bidx % cw;
    let by = bidx / cw;
    let x0 = bx * 2u;
    let y0 = by * 2u;

    var r = 0.0;
    var g = 0.0;
    var b = 0.0;
    for (var dy = 0u; dy < 2u; dy = dy + 1u) {
        for (var dx = 0u; dx < 2u; dx = dx + 1u) {
            let c = rgba_buf[(y0 + dy) * p.width + (x0 + dx)];
            r = r + f32(c & 255u);
            g = g + f32((c >> 8u) & 255u);
            b = b + f32((c >> 16u) & 255u);
        }
    }
    r = r * 0.25;
    g = g * 0.25;
    b = b * 0.25;
    if (is_v) {
        let v = 128.0 + 0.439 * r - 0.368 * g - 0.071 * b;
        return u32(clamp(round(v), 16.0, 240.0));
    } else {
        let u = 128.0 - 0.148 * r - 0.291 * g + 0.439 * b;
        return u32(clamp(round(u), 16.0, 240.0));
    }
}

@compute @workgroup_size(256, 1, 1)
fn main(@builtin(global_invocation_id) gid: vec3<u32>) {
    let widx = gid.x;
    let total_words = p.y_words + p.uv_words * 2u;
    if (widx >= total_words) {
        return;
    }
    if (widx < p.y_words) {
        let base = widx * 4u;
        let b0 = luma_at(base);
        let b1 = luma_at(base + 1u);
        let b2 = luma_at(base + 2u);
        let b3 = luma_at(base + 3u);
        yuv_buf[widx] = b0 | (b1 << 8u) | (b2 << 16u) | (b3 << 24u);
    } else if (widx < p.y_words + p.uv_words) {
        let base = (widx - p.y_words) * 4u;
        let b0 = chroma_at(base, false);
        let b1 = chroma_at(base + 1u, false);
        let b2 = chroma_at(base + 2u, false);
        let b3 = chroma_at(base + 3u, false);
        yuv_buf[widx] = b0 | (b1 << 8u) | (b2 << 16u) | (b3 << 24u);
    } else {
        let base = (widx - p.y_words - p.uv_words) * 4u;
        let b0 = chroma_at(base, true);
        let b1 = chroma_at(base + 1u, true);
        let b2 = chroma_at(base + 2u, true);
        let b3 = chroma_at(base + 3u, true);
        yuv_buf[widx] = b0 | (b1 << 8u) | (b2 << 16u) | (b3 << 24u);
    }
}
"#;

struct YuvScratch {
    width: u32,
    height: u32,
    y_len: usize,
    uv_len: usize,
    y_word_bytes: usize,
    uv_word_bytes: usize,
    out_bytes: usize,
    total_words: u32,
    in_buf: wgpu::Buffer,
    out_buf: wgpu::Buffer,
    read_buf: wgpu::Buffer,
    bind_group: wgpu::BindGroup,
}

pub struct GpuContext {
    device: wgpu::Device,
    queue: wgpu::Queue,
    composite_pipeline: wgpu::ComputePipeline,
    composite_bgl: wgpu::BindGroupLayout,
    glass_pipeline: wgpu::ComputePipeline,
    glass_bgl: wgpu::BindGroupLayout,
    yuv_pipeline: wgpu::ComputePipeline,
    yuv_bgl: wgpu::BindGroupLayout,
    yuv_scratch: Mutex<Option<YuvScratch>>,
}

impl GpuContext {
    pub fn try_new() -> Option<Self> {
        pollster::block_on(Self::new_async())
    }

    async fn new_async() -> Option<Self> {
        let instance = wgpu::Instance::default();
        let adapter = instance
            .request_adapter(&wgpu::RequestAdapterOptions {
                power_preference: wgpu::PowerPreference::HighPerformance,
                ..Default::default()
            })
            .await
            .ok()?;

        let (device, queue) = adapter
            .request_device(&wgpu::DeviceDescriptor {
                label: Some("TelemetryStudioGPU"),
                required_features: wgpu::Features::empty(),
                required_limits: wgpu::Limits::downlevel_defaults().using_resolution(adapter.limits()),
                memory_hints: wgpu::MemoryHints::Performance,
                ..Default::default()
            })
            .await
            .ok()?;

        let comp_mod = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("CompositeShader"),
            source: wgpu::ShaderSource::Wgsl(WGSL_COMPOSITE.into()),
        });
        let composite_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("CompositeBGL"),
            entries: &[
                bgl_uniform(0),
                bgl_storage(1, true),
                bgl_storage(2, true),
                bgl_storage(3, false),
            ],
        });
        let comp_pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("CompositePL"),
            bind_group_layouts: &[Some(&composite_bgl)],
            immediate_size: 0,
        });
        let composite_pipeline = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: Some("CompositePipeline"),
            layout: Some(&comp_pl),
            module: &comp_mod,
            entry_point: Some("main"),
            compilation_options: Default::default(),
            cache: None,
        });

        let glass_mod = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("GlassShader"),
            source: wgpu::ShaderSource::Wgsl(WGSL_GLASS_BOX.into()),
        });
        let glass_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("GlassBGL"),
            entries: &[
                bgl_uniform(0),
                bgl_storage(1, true),
                bgl_storage(2, false),
            ],
        });
        let glass_pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("GlassPL"),
            bind_group_layouts: &[Some(&glass_bgl)],
            immediate_size: 0,
        });
        let glass_pipeline = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: Some("GlassPipeline"),
            layout: Some(&glass_pl),
            module: &glass_mod,
            entry_point: Some("main"),
            compilation_options: Default::default(),
            cache: None,
        });

        let yuv_mod = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("YuvShader"),
            source: wgpu::ShaderSource::Wgsl(WGSL_RGBA_TO_YUV.into()),
        });
        let yuv_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("YuvBGL"),
            entries: &[
                bgl_uniform(0),
                bgl_storage(1, true),
                bgl_storage(2, false),
            ],
        });
        let yuv_pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("YuvPL"),
            bind_group_layouts: &[Some(&yuv_bgl)],
            immediate_size: 0,
        });
        let yuv_pipeline = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: Some("YuvPipeline"),
            layout: Some(&yuv_pl),
            module: &yuv_mod,
            entry_point: Some("main"),
            compilation_options: Default::default(),
            cache: None,
        });

        Some(Self {
            device,
            queue,
            composite_pipeline,
            composite_bgl,
            glass_pipeline,
            glass_bgl,
            yuv_pipeline,
            yuv_bgl,
            yuv_scratch: Mutex::new(None),
        })
    }

    pub fn composite_backdrop_and_overlay(
        &self,
        bg_rgba: Option<(&[u8], u32, u32)>,
        solid_bg: [u8; 4],
        overlay_rgba: &[u8],
        dst_w: u32,
        dst_h: u32,
    ) -> Result<Vec<u8>, String> {
        let out_bytes = (dst_w as usize) * (dst_h as usize) * 4;
        if overlay_rgba.len() != out_bytes {
            return Err("Overlay buffer size mismatch".to_string());
        }

        let (has_bg, bg_w, bg_h, bg_slice): (u32, u32, u32, &[u8]) = match bg_rgba {
            Some((b, w, h)) if !b.is_empty() && w > 0 && h > 0 => (1, w, h, b),
            _ => (0, 1, 1, &[0u8; 4]),
        };

        let params = CompositeParams {
            bg_w,
            bg_h,
            dst_w,
            dst_h,
            has_bg,
            solid_r: solid_bg[0] as u32,
            solid_g: solid_bg[1] as u32,
            solid_b: solid_bg[2] as u32,
            solid_a: solid_bg[3] as u32,
            _pad0: 0,
            _pad1: 0,
            _pad2: 0,
        };

        let u_buf = self
            .device
            .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("CompParams"),
                contents: bytemuck::bytes_of(&params),
                usage: wgpu::BufferUsages::UNIFORM,
            });
        let bg_buf = self
            .device
            .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("CompBg"),
                contents: bg_slice,
                usage: wgpu::BufferUsages::STORAGE,
            });
        let fg_buf = self
            .device
            .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("CompFg"),
                contents: overlay_rgba,
                usage: wgpu::BufferUsages::STORAGE,
            });
        let out_buf = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("CompOut"),
            size: out_bytes as u64,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC,
            mapped_at_creation: false,
        });
        let read_buf = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("CompRead"),
            size: out_bytes as u64,
            usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        let bind_group = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("CompBG"),
            layout: &self.composite_bgl,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: u_buf.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: bg_buf.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: fg_buf.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 3,
                    resource: out_buf.as_entire_binding(),
                },
            ],
        });

        let mut enc = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("CompEnc"),
            });
        {
            let mut pass = enc.begin_compute_pass(&wgpu::ComputePassDescriptor {
                label: Some("CompPass"),
                timestamp_writes: None,
            });
            pass.set_pipeline(&self.composite_pipeline);
            pass.set_bind_group(0, &bind_group, &[]);
            pass.dispatch_workgroups(dst_w.div_ceil(16), dst_h.div_ceil(16), 1);
        }
        enc.copy_buffer_to_buffer(&out_buf, 0, &read_buf, 0, out_bytes as u64);
        self.queue.submit(Some(enc.finish()));

        self.read_buffer_bytes(&read_buf, out_bytes)
    }

    pub fn apply_glass_boxes(
        &self,
        frame_rgba: &mut [u8],
        frame_w: u32,
        frame_h: u32,
        boxes: &[GlassBoxSpec],
    ) -> Result<(), String> {
        if boxes.is_empty() {
            return Ok(());
        }
        let total_bytes = (frame_w as usize) * (frame_h as usize) * 4;
        if frame_rgba.len() != total_bytes {
            return Err("Frame buffer size mismatch".to_string());
        }

        let src_buf = self
            .device
            .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("GlassSrc"),
                contents: frame_rgba,
                usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
            });
        let dst_buf = self
            .device
            .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("GlassDst"),
                contents: frame_rgba,
                usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC,
            });
        let read_buf = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("GlassRead"),
            size: total_bytes as u64,
            usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        for b in boxes {
            if b.w == 0 || b.h == 0 || b.mode == 0 {
                continue;
            }
            let params = GlassParams {
                frame_w,
                frame_h,
                box_x: b.x,
                box_y: b.y,
                box_w: b.w,
                box_h: b.h,
                radius: b.radius,
                blur_radius: b.blur_radius,
                bg_r: b.bg_rgba[0],
                bg_g: b.bg_rgba[1],
                bg_b: b.bg_rgba[2],
                bg_a: b.bg_rgba[3],
                border_r: b.border_rgba[0],
                border_g: b.border_rgba[1],
                border_b: b.border_rgba[2],
                border_a: b.border_rgba[3],
                border_width: b.border_width,
                mode: b.mode,
                _pad0: 0,
                _pad1: 0,
            };
            let u_buf = self
                .device
                .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                    label: Some("GlassParams"),
                    contents: bytemuck::bytes_of(&params),
                    usage: wgpu::BufferUsages::UNIFORM,
                });
            let bg = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("GlassBG"),
                layout: &self.glass_bgl,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: u_buf.as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: src_buf.as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 2,
                        resource: dst_buf.as_entire_binding(),
                    },
                ],
            });
            let mut enc = self
                .device
                .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("GlassEnc"),
                });
            {
                let mut pass = enc.begin_compute_pass(&wgpu::ComputePassDescriptor {
                    label: Some("GlassPass"),
                    timestamp_writes: None,
                });
                pass.set_pipeline(&self.glass_pipeline);
                pass.set_bind_group(0, &bg, &[]);
                pass.dispatch_workgroups(b.w.div_ceil(16), b.h.div_ceil(16), 1);
            }
            enc.copy_buffer_to_buffer(&dst_buf, 0, &src_buf, 0, total_bytes as u64);
            self.queue.submit(Some(enc.finish()));
        }

        let mut enc = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("GlassCopyOut"),
            });
        enc.copy_buffer_to_buffer(&dst_buf, 0, &read_buf, 0, total_bytes as u64);
        self.queue.submit(Some(enc.finish()));

        let out = self.read_buffer_bytes(&read_buf, total_bytes)?;
        frame_rgba.copy_from_slice(&out);
        Ok(())
    }

    pub fn rgba_to_yuv420p(&self, rgba: &[u8], width: u32, height: u32) -> Result<Vec<u8>, String> {
        let mut guard = self
            .yuv_scratch
            .lock()
            .map_err(|_| "GPU scratch lock poisoned".to_string())?;

        let need_alloc = match guard.as_ref() {
            Some(s) => s.width != width || s.height != height,
            None => true,
        };

        if need_alloc {
            let y_len = (width as usize) * (height as usize);
            let uv_len = ((width / 2) as usize) * ((height / 2) as usize);
            let y_words = y_len.div_ceil(4) as u32;
            let uv_words = uv_len.div_ceil(4) as u32;
            let total_words = y_words + uv_words * 2;
            let out_bytes = (total_words as usize) * 4;
            let in_bytes = (width as u64) * (height as u64) * 4;

            let params = YuvParams {
                width,
                height,
                y_words,
                uv_words,
            };
            let u_buf = self
                .device
                .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                    label: Some("YuvParams"),
                    contents: bytemuck::bytes_of(&params),
                    usage: wgpu::BufferUsages::UNIFORM,
                });
            let in_buf = self.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("YuvIn"),
                size: in_bytes,
                usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            let out_buf = self.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("YuvOut"),
                size: out_bytes as u64,
                usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC,
                mapped_at_creation: false,
            });
            let read_buf = self.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("YuvRead"),
                size: out_bytes as u64,
                usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            let bind_group = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("YuvBG"),
                layout: &self.yuv_bgl,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: u_buf.as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: in_buf.as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 2,
                        resource: out_buf.as_entire_binding(),
                    },
                ],
            });
            *guard = Some(YuvScratch {
                width,
                height,
                y_len,
                uv_len,
                y_word_bytes: (y_words as usize) * 4,
                uv_word_bytes: (uv_words as usize) * 4,
                out_bytes,
                total_words,
                in_buf,
                out_buf,
                read_buf,
                bind_group,
            });
        }

        let s = guard.as_ref().expect("scratch initialized");
        let expected_in = (width as usize) * (height as usize) * 4;
        if rgba.len() != expected_in {
            return Err(format!("RGBA input size mismatch: {} vs {}", rgba.len(), expected_in));
        }

        self.queue.write_buffer(&s.in_buf, 0, rgba);

        let mut enc = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("YuvEnc"),
            });
        {
            let mut pass = enc.begin_compute_pass(&wgpu::ComputePassDescriptor {
                label: Some("YuvPass"),
                timestamp_writes: None,
            });
            pass.set_pipeline(&self.yuv_pipeline);
            pass.set_bind_group(0, &s.bind_group, &[]);
            pass.dispatch_workgroups(s.total_words.div_ceil(256), 1, 1);
        }
        enc.copy_buffer_to_buffer(&s.out_buf, 0, &s.read_buf, 0, s.out_bytes as u64);
        self.queue.submit(Some(enc.finish()));

        let raw = self.read_buffer_bytes(&s.read_buf, s.out_bytes)?;

        let mut packed = Vec::with_capacity(s.y_len + s.uv_len * 2);
        packed.extend_from_slice(&raw[..s.y_len]);
        packed.extend_from_slice(&raw[s.y_word_bytes..s.y_word_bytes + s.uv_len]);
        packed.extend_from_slice(
            &raw[s.y_word_bytes + s.uv_word_bytes..s.y_word_bytes + s.uv_word_bytes + s.uv_len],
        );
        Ok(packed)
    }

    fn read_buffer_bytes(&self, buf: &wgpu::Buffer, expected: usize) -> Result<Vec<u8>, String> {
        let slice = buf.slice(..);
        let (tx, rx) = std::sync::mpsc::channel();
        slice.map_async(wgpu::MapMode::Read, move |res| {
            let _ = tx.send(res);
        });
        let _ = self.device.poll(wgpu::PollType::Wait {
            submission_index: None,
            timeout: None,
        });
        rx.recv()
            .map_err(|e| format!("GPU map recv error: {e}"))?
            .map_err(|e| format!("GPU map error: {e:?}"))?;
        let data = slice
            .get_mapped_range()
            .map_err(|e| format!("GPU map range error: {e:?}"))?;
        let out = data[..expected].to_vec();
        drop(data);
        buf.unmap();
        Ok(out)
    }
}

fn bgl_uniform(binding: u32) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility: wgpu::ShaderStages::COMPUTE,
        ty: wgpu::BindingType::Buffer {
            ty: wgpu::BufferBindingType::Uniform,
            has_dynamic_offset: false,
            min_binding_size: None,
        },
        count: None,
    }
}

fn bgl_storage(binding: u32, read_only: bool) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility: wgpu::ShaderStages::COMPUTE,
        ty: wgpu::BindingType::Buffer {
            ty: wgpu::BufferBindingType::Storage { read_only },
            has_dynamic_offset: false,
            min_binding_size: None,
        },
        count: None,
    }
}
