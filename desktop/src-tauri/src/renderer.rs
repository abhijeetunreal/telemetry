use crate::gpu::{GlassBoxSpec, GpuContext};
use base64::Engine;
use rayon::prelude::*;
use resvg::tiny_skia::{self, Pixmap, PixmapPaint, Transform};
use resvg::usvg;
use serde::Deserialize;
use std::sync::Arc;

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WidgetLayerSpec {
    pub x: i32,
    pub y: i32,
    pub w: u32,
    pub h: u32,
    pub op: f32,
    pub bg: String,      // "none" | "glass" | "solid" | "outline"
    pub bgc: String,     // "#0b0d12"
    pub bga: f32,        // 0..1
    pub rad: f32,        // px
    pub blur: f32,       // px
    pub ac: String,      // "#8ab4ff"
    pub shadow: bool,
    pub svg: String,
    pub canvas_png_b64: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NativeFrameSpec {
    pub index: usize,
    pub layers: Vec<WidgetLayerSpec>,
    pub video_frame_rgba_b64: Option<String>,
    pub video_frame_w: Option<u32>,
    pub video_frame_h: Option<u32>,
}

pub struct RenderEngine {
    pub fontdb: Arc<usvg::fontdb::Database>,
    pub pool: rayon::ThreadPool,
    pub gpu: Option<GpuContext>,
}

impl RenderEngine {
    pub fn new(threads: usize, use_gpu: bool, extra_fonts: Vec<Vec<u8>>) -> Result<Self, String> {
        let mut db = usvg::fontdb::Database::new();
        db.load_system_fonts();
        for font_bytes in extra_fonts {
            db.load_font_data(font_bytes);
        }

        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(threads.max(1))
            .build()
            .map_err(|e| format!("Failed to create thread pool: {e}"))?;

        let gpu = if use_gpu { GpuContext::try_new() } else { None };

        Ok(Self {
            fontdb: Arc::new(db),
            pool,
            gpu,
        })
    }

    pub fn rasterize_svg(&self, svg: &str, width: u32, height: u32) -> Result<Pixmap, String> {
        let mut opt = usvg::Options::default();
        opt.fontdb = Arc::clone(&self.fontdb);
        let tree = usvg::Tree::from_str(svg, &opt).map_err(|e| format!("SVG parse error: {e}"))?;
        let mut pixmap = Pixmap::new(width.max(1), height.max(1))
            .ok_or_else(|| "Failed to allocate Pixmap".to_string())?;
        let sz = tree.size();
        let sx = (width as f32) / sz.width().max(1.0);
        let sy = (height as f32) / sz.height().max(1.0);
        resvg::render(&tree, Transform::from_scale(sx, sy), &mut pixmap.as_mut());
        Ok(pixmap)
    }

    pub fn render_frame_native(
        &self,
        width: u32,
        height: u32,
        base_backdrop: &[u8],
        spec: &NativeFrameSpec,
    ) -> Result<Vec<u8>, String> {
        let pixel_count = (width as usize) * (height as usize);
        let mut frame = vec![0u8; pixel_count * 4];

        // 1. Backdrop (either GPU cover-scaled video frame or pre-rendered scene/image/solid/alpha)
        if let (Some(b64), Some(vw), Some(vh)) = (
            &spec.video_frame_rgba_b64,
            spec.video_frame_w,
            spec.video_frame_h,
        ) {
            if let Ok(raw_bg) = base64::engine::general_purpose::STANDARD.decode(b64) {
                let empty_overlay = vec![0u8; pixel_count * 4];
                if let Some(gpu) = &self.gpu {
                    frame = gpu.composite_backdrop_and_overlay(
                        Some((&raw_bg, vw, vh)),
                        [0, 0, 0, 255],
                        &empty_overlay,
                        width,
                        height,
                    )?;
                } else {
                    cover_scale_cpu(&raw_bg, vw, vh, &mut frame, width, height);
                }
            }
        } else if base_backdrop.len() == frame.len() {
            frame.copy_from_slice(base_backdrop);
        }

        // 2. Rasterize all widget SVGs and decode any canvas overlays in parallel across CPU threads
        struct RasterizedWidget {
            x: i32,
            y: i32,
            w: u32,
            h: u32,
            op: f32,
            shadow: bool,
            bg_box: Option<GlassBoxSpec>,
            canvas_pm: Option<Pixmap>,
            svg_pm: Option<Pixmap>,
        }

        let db = Arc::clone(&self.fontdb);
        let rasterized: Vec<RasterizedWidget> = self.pool.install(|| {
            spec.layers
                .par_iter()
                .map(|layer| {
                    let bg_box = make_glass_spec(layer);
                    let canvas_pm = layer.canvas_png_b64.as_ref().and_then(|b64| {
                        let bytes = base64::engine::general_purpose::STANDARD.decode(b64).ok()?;
                        Pixmap::decode_png(&bytes).ok()
                    });
                    let svg_pm = if !layer.svg.is_empty() && layer.w > 0 && layer.h > 0 {
                        let mut opt = usvg::Options::default();
                        opt.fontdb = Arc::clone(&db);
                        usvg::Tree::from_str(&layer.svg, &opt).ok().and_then(|tree| {
                            let mut pm = Pixmap::new(layer.w, layer.h)?;
                            let sz = tree.size();
                            let sx = (layer.w as f32) / sz.width().max(1.0);
                            let sy = (layer.h as f32) / sz.height().max(1.0);
                            resvg::render(&tree, Transform::from_scale(sx, sy), &mut pm.as_mut());
                            Some(pm)
                        })
                    } else {
                        None
                    };
                    RasterizedWidget {
                        x: layer.x,
                        y: layer.y,
                        w: layer.w,
                        h: layer.h,
                        op: layer.op.clamp(0.0, 1.0),
                        shadow: layer.shadow,
                        bg_box,
                        canvas_pm,
                        svg_pm,
                    }
                })
                .collect()
        });

        // 3. Apply glassmorphism / solid / outline widget backgrounds (GPU if available, else CPU)
        let boxes: Vec<GlassBoxSpec> = rasterized
            .iter()
            .filter_map(|rw| rw.bg_box.clone())
            .collect();

        if !boxes.is_empty() {
            if let Some(gpu) = &self.gpu {
                gpu.apply_glass_boxes(&mut frame, width, height, &boxes)?;
            } else {
                apply_boxes_cpu(&mut frame, width, height, &boxes);
            }
        }

        // 4. Composite rasterized SVG & canvas layers onto frame using tiny-skia (SIMD)
        // Convert straight frame -> premultiplied pixmap, composite, then unpremultiply
        let mut canvas_pm = Pixmap::new(width, height)
            .ok_or_else(|| "Failed to allocate output Pixmap".to_string())?;
        straight_to_premul(&frame, canvas_pm.data_mut());

        for rw in &rasterized {
            if rw.op <= 0.001 {
                continue;
            }
            let paint = PixmapPaint {
                opacity: rw.op,
                blend_mode: tiny_skia::BlendMode::SourceOver,
                quality: tiny_skia::FilterQuality::Bilinear,
            };
            if let Some(cpm) = &rw.canvas_pm {
                let sx = (rw.w as f32) / (cpm.width().max(1) as f32);
                let sy = (rw.h as f32) / (cpm.height().max(1) as f32);
                canvas_pm.draw_pixmap(
                    0,
                    0,
                    cpm.as_ref(),
                    &paint,
                    Transform::from_translate(rw.x as f32, rw.y as f32)
                        .pre_scale(sx, sy),
                    None,
                );
            }
            if let Some(spm) = &rw.svg_pm {
                if rw.shadow {
                    let mut sh_pm = Pixmap::new(spm.width(), spm.height());
                    if let Some(ref mut sh) = sh_pm {
                        for (dst, src) in sh.data_mut().chunks_exact_mut(4).zip(spm.data().chunks_exact(4)) {
                            let a = ((src[3] as u16 * 153) / 255) as u8; // ~0.6 opacity black shadow
                            dst[0] = 0;
                            dst[1] = 0;
                            dst[2] = 0;
                            dst[3] = a;
                        }
                        canvas_pm.draw_pixmap(
                            rw.x,
                            rw.y + 2,
                            sh.as_ref(),
                            &paint,
                            Transform::identity(),
                            None,
                        );
                    }
                }
                canvas_pm.draw_pixmap(
                    rw.x,
                    rw.y,
                    spm.as_ref(),
                    &paint,
                    Transform::identity(),
                    None,
                );
            }
        }

        premul_to_straight(canvas_pm.data(), &mut frame);
        Ok(frame)
    }

    pub fn rgba_to_yuv420p(&self, rgba: &[u8], width: u32, height: u32) -> Result<Vec<u8>, String> {
        if let Some(gpu) = &self.gpu {
            return gpu.rgba_to_yuv420p(rgba, width, height);
        }
        Ok(self.pool.install(|| rgba_to_yuv420p_cpu(rgba, width, height)))
    }
}

fn parse_hex_rgb(hex: &str) -> [f32; 3] {
    let s = hex.trim().trim_start_matches('#');
    if s.len() == 6 {
        if let (Ok(r), Ok(g), Ok(b)) = (
            u8::from_str_radix(&s[0..2], 16),
            u8::from_str_radix(&s[2..4], 16),
            u8::from_str_radix(&s[4..6], 16),
        ) {
            return [r as f32 / 255.0, g as f32 / 255.0, b as f32 / 255.0];
        }
    }
    [0.0, 0.0, 0.0]
}

fn make_glass_spec(layer: &WidgetLayerSpec) -> Option<GlassBoxSpec> {
    let mode = match layer.bg.as_str() {
        "solid" => 1u32,
        "glass" => 2u32,
        "outline" => 3u32,
        _ => return None,
    };
    let [r, g, b] = parse_hex_rgb(&layer.bgc);
    let a = (layer.bga * layer.op).clamp(0.0, 1.0);
    let (border_rgba, border_width) = match mode {
        2 => ([1.0, 1.0, 1.0, 0.12 * layer.op], 1.0),
        3 => {
            let [ar, ag, ab] = parse_hex_rgb(&layer.ac);
            ([ar, ag, ab, layer.op], 2.0)
        }
        _ => ([0.0, 0.0, 0.0, 0.0], 0.0),
    };
    Some(GlassBoxSpec {
        x: layer.x,
        y: layer.y,
        w: layer.w,
        h: layer.h,
        radius: layer.rad,
        blur_radius: layer.blur.max(0.0).round() as u32,
        bg_rgba: [r, g, b, a],
        border_rgba,
        border_width,
        mode,
    })
}

fn apply_boxes_cpu(frame: &mut [u8], fw: u32, fh: u32, boxes: &[GlassBoxSpec]) {
    for b in boxes {
        let half_w = b.w as f32 * 0.5;
        let half_h = b.h as f32 * 0.5;
        let rad = b.radius.min(half_w).min(half_h);
        for ly in 0..b.h {
            let fy = b.y + ly as i32;
            if fy < 0 || fy >= fh as i32 {
                continue;
            }
            for lx in 0..b.w {
                let fx = b.x + lx as i32;
                if fx < 0 || fx >= fw as i32 {
                    continue;
                }
                let px = (lx as f32 + 0.5) - half_w;
                let py = (ly as f32 + 0.5) - half_h;
                let qx = px.abs() - (half_w - rad);
                let qy = py.abs() - (half_h - rad);
                let d = qx.max(0.0).hypot(qy.max(0.0)) + qx.max(qy).min(0.0) - rad;
                if d > 0.75 {
                    continue;
                }
                let mask = (0.75 - d).clamp(0.0, 1.5) / 1.5;
                let idx = ((fy as u32 * fw + fx as u32) * 4) as usize;
                let br = frame[idx] as f32 / 255.0;
                let bg = frame[idx + 1] as f32 / 255.0;
                let bb = frame[idx + 2] as f32 / 255.0;
                let ba = frame[idx + 3] as f32 / 255.0;

                let fa = b.bg_rgba[3] * mask;
                let oa = fa + ba * (1.0 - fa);
                let (mut or, mut og, mut ob) = (
                    b.bg_rgba[0] * fa + br * ba * (1.0 - fa),
                    b.bg_rgba[1] * fa + bg * ba * (1.0 - fa),
                    b.bg_rgba[2] * fa + bb * ba * (1.0 - fa),
                );
                if oa > 0.0001 {
                    or /= oa;
                    og /= oa;
                    ob /= oa;
                }
                frame[idx] = (or * 255.0).round().clamp(0.0, 255.0) as u8;
                frame[idx + 1] = (og * 255.0).round().clamp(0.0, 255.0) as u8;
                frame[idx + 2] = (ob * 255.0).round().clamp(0.0, 255.0) as u8;
                frame[idx + 3] = (oa * 255.0).round().clamp(0.0, 255.0) as u8;
            }
        }
    }
}

pub fn cover_scale_cpu(src: &[u8], sw: u32, sh: u32, dst: &mut [u8], dw: u32, dh: u32) {
    if sw == 0 || sh == 0 || dw == 0 || dh == 0 {
        return;
    }
    let sx = dw as f32 / sw as f32;
    let sy = dh as f32 / sh as f32;
    let k = sx.max(sy);
    let rw = sw as f32 * k;
    let rh = sh as f32 * k;
    let ox = (dw as f32 - rw) * 0.5;
    let oy = (dh as f32 - rh) * 0.5;

    dst.par_chunks_mut((dw as usize) * 4)
        .enumerate()
        .for_each(|(y, row)| {
            let v = ((y as f32 + 0.5 - oy) / rh).clamp(0.0, 1.0);
            let sy_i = ((v * (sh as f32 - 1.0)).round() as u32).min(sh - 1);
            for x in 0..dw {
                let u = ((x as f32 + 0.5 - ox) / rw).clamp(0.0, 1.0);
                let sx_i = ((u * (sw as f32 - 1.0)).round() as u32).min(sw - 1);
                let sidx = ((sy_i * sw + sx_i) * 4) as usize;
                let didx = (x * 4) as usize;
                row[didx..didx + 4].copy_from_slice(&src[sidx..sidx + 4]);
            }
        });
}

pub fn straight_to_premul(straight: &[u8], premul: &mut [u8]) {
    premul
        .par_chunks_exact_mut(4)
        .zip(straight.par_chunks_exact(4))
        .for_each(|(d, s)| {
            let a = s[3] as u16;
            if a == 255 {
                d.copy_from_slice(s);
            } else if a == 0 {
                d.fill(0);
            } else {
                d[0] = ((s[0] as u16 * a + 127) / 255) as u8;
                d[1] = ((s[1] as u16 * a + 127) / 255) as u8;
                d[2] = ((s[2] as u16 * a + 127) / 255) as u8;
                d[3] = s[3];
            }
        });
}

pub fn premul_to_straight(premul: &[u8], straight: &mut [u8]) {
    straight
        .par_chunks_exact_mut(4)
        .zip(premul.par_chunks_exact(4))
        .for_each(|(d, s)| {
            let a = s[3] as u32;
            if a == 255 {
                d.copy_from_slice(s);
            } else if a == 0 {
                d.fill(0);
            } else {
                d[0] = ((s[0] as u32 * 255 + (a / 2)) / a).min(255) as u8;
                d[1] = ((s[1] as u32 * 255 + (a / 2)) / a).min(255) as u8;
                d[2] = ((s[2] as u32 * 255 + (a / 2)) / a).min(255) as u8;
                d[3] = s[3];
            }
        });
}

pub fn rgba_to_yuv420p_cpu(rgba: &[u8], width: u32, height: u32) -> Vec<u8> {
    let w = width as usize;
    let h = height as usize;
    let y_len = w * h;
    let cw = w / 2;
    let ch = h / 2;
    let uv_len = cw * ch;

    let mut out = vec![0u8; y_len + uv_len * 2];
    let (y_plane, uv_planes) = out.split_at_mut(y_len);
    let (u_plane, v_plane) = uv_planes.split_at_mut(uv_len);

    y_plane
        .par_chunks_exact_mut(w)
        .enumerate()
        .for_each(|(y, y_row)| {
            let src_row = &rgba[y * w * 4..(y + 1) * w * 4];
            for x in 0..w {
                let p = &src_row[x * 4..x * 4 + 4];
                let r = p[0] as i32;
                let g = p[1] as i32;
                let b = p[2] as i32;
                let luma = ((66 * r + 129 * g + 25 * b + 128) >> 8) + 16;
                y_row[x] = luma.clamp(16, 235) as u8;
            }
        });

    u_plane
        .par_chunks_exact_mut(cw)
        .zip(v_plane.par_chunks_exact_mut(cw))
        .enumerate()
        .for_each(|(by, (u_row, v_row))| {
            let r0 = &rgba[(by * 2) * w * 4..(by * 2 + 1) * w * 4];
            let r1 = &rgba[(by * 2 + 1) * w * 4..(by * 2 + 2) * w * 4];
            for bx in 0..cw {
                let x0 = bx * 8;
                let r = (r0[x0] as i32 + r0[x0 + 4] as i32 + r1[x0] as i32 + r1[x0 + 4] as i32) >> 2;
                let g = (r0[x0 + 1] as i32 + r0[x0 + 5] as i32 + r1[x0 + 1] as i32 + r1[x0 + 5] as i32) >> 2;
                let b = (r0[x0 + 2] as i32 + r0[x0 + 6] as i32 + r1[x0 + 2] as i32 + r1[x0 + 6] as i32) >> 2;
                let u = ((-38 * r - 74 * g + 112 * b + 128) >> 8) + 128;
                let v = ((112 * r - 94 * g - 18 * b + 128) >> 8) + 128;
                u_row[bx] = u.clamp(16, 240) as u8;
                v_row[bx] = v.clamp(16, 240) as u8;
            }
        });

    out
}

pub fn encode_png_rgba(rgba: &[u8], width: u32, height: u32) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    {
        let mut enc = png::Encoder::new(&mut out, width, height);
        enc.set_color(png::ColorType::Rgba);
        enc.set_depth(png::BitDepth::Eight);
        enc.set_compression(png::Compression::Fast);
        let mut writer = enc.write_header().map_err(|e| format!("PNG header error: {e}"))?;
        writer
            .write_image_data(rgba)
            .map_err(|e| format!("PNG write error: {e}"))?;
    }
    Ok(out)
}
