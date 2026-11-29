use crate::compute::SystemComputeInfo;
use crate::renderer::encode_png_rgba;
use muxide::api::{Muxer, MuxerBuilder, VideoCodec};
use openh264::encoder::{
    BitRate, Encoder, EncoderConfig, FrameRate, FrameType, IntraFramePeriod, UsageType, VuiConfig,
};
use openh264::formats::YUVSlices;
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::PathBuf;
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipWriter};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExportFormat {
    Mp4H264,
    WebmVp9,
    AlphaPngZip,
}

pub enum VideoSink {
    Ffmpeg {
        child: std::process::Child,
        stdin: std::process::ChildStdin,
        encoder_name: String,
    },
    BuiltInH264 {
        muxer: Muxer<BufWriter<File>>,
        width: u32,
        height: u32,
        fps: u32,
        threads: usize,
        bitrate_bps: u32,
        gop_size: usize,
        pending_yuv: Vec<Vec<u8>>,
        frame_idx: usize,
    },
    AlphaZip {
        zip: ZipWriter<BufWriter<File>>,
        width: u32,
        height: u32,
        frame_count: usize,
    },
}

impl VideoSink {
    pub fn open(
        format: ExportFormat,
        out_path: PathBuf,
        width: u32,
        height: u32,
        fps: u32,
        threads: usize,
        use_gpu: bool,
        sys: &SystemComputeInfo,
    ) -> Result<(Self, String), String> {
        if format == ExportFormat::AlphaPngZip {
            let file = File::create(&out_path).map_err(|e| format!("Cannot create zip file: {e}"))?;
            let zip = ZipWriter::new(BufWriter::with_capacity(2 * 1024 * 1024, file));
            return Ok((
                VideoSink::AlphaZip {
                    zip,
                    width,
                    height,
                    frame_count: 0,
                },
                format!("Parallel PNG ZIP ({} threads)", threads),
            ));
        }

        if sys.ffmpeg_available {
            if let Some((sink, desc)) =
                try_open_ffmpeg(format, &out_path, width, height, fps, threads, use_gpu, sys)
            {
                return Ok((sink, desc));
            }
        }

        let w = (width & !1).max(2);
        let h = (height & !1).max(2);
        let bitrate_bps =
            ((w as u64) * (h as u64) * (fps as u64) / 5).clamp(4_000_000, 40_000_000) as u32;

        let file = File::create(&out_path).map_err(|e| format!("Cannot create MP4 file: {e}"))?;
        let writer = BufWriter::with_capacity(2 * 1024 * 1024, file);
        let muxer = MuxerBuilder::new(writer)
            .video(VideoCodec::H264, w, h, fps as f64)
            .build()
            .map_err(|e| format!("MP4 muxer init error: {e}"))?;

        let gop_size = (fps as usize / 2).clamp(10, 30);

        Ok((
            VideoSink::BuiltInH264 {
                muxer,
                width: w,
                height: h,
                fps,
                threads: threads.max(1),
                bitrate_bps,
                gop_size,
                pending_yuv: Vec::with_capacity(gop_size * threads.max(1)),
                frame_idx: 0,
            },
            format!(
                "Parallel Rust H.264 ({} + {} CPU threads)",
                if use_gpu { "GPU YUV" } else { "CPU YUV" },
                threads
            ),
        ))
    }

    pub fn push_yuv_batch(
        &mut self,
        yuvs: Vec<Vec<u8>>,
        pool: &rayon::ThreadPool,
    ) -> Result<(), String> {
        match self {
            VideoSink::Ffmpeg { stdin, .. } => {
                for yuv in &yuvs {
                    stdin
                        .write_all(yuv)
                        .map_err(|e| format!("FFmpeg pipe write error: {e}"))?;
                }
                Ok(())
            }
            VideoSink::BuiltInH264 {
                pending_yuv,
                gop_size,
                threads,
                ..
            } => {
                pending_yuv.extend(yuvs);
                let flush_threshold = (*gop_size) * (*threads).max(1);
                if pending_yuv.len() >= flush_threshold {
                    self.flush_h264_gops(pool, false)?;
                }
                Ok(())
            }
            VideoSink::AlphaZip { .. } => Err("AlphaZip expects RGBA frames".to_string()),
        }
    }

    fn flush_h264_gops(&mut self, pool: &rayon::ThreadPool, flush_all: bool) -> Result<(), String> {
        let VideoSink::BuiltInH264 {
            muxer,
            width,
            height,
            fps,
            bitrate_bps,
            gop_size,
            pending_yuv,
            frame_idx,
            ..
        } = self
        else {
            return Ok(());
        };

        if pending_yuv.is_empty() {
            return Ok(());
        }

        let take_count = if flush_all {
            pending_yuv.len()
        } else {
            (pending_yuv.len() / *gop_size) * (*gop_size)
        };
        if take_count == 0 {
            return Ok(());
        }

        let batch: Vec<Vec<u8>> = pending_yuv.drain(..take_count).collect();
        let w = *width as usize;
        let h = *height as usize;
        let f = *fps;
        let br = *bitrate_bps;
        let gs = *gop_size;

        let encoded_gops: Result<Vec<Vec<(Vec<u8>, bool)>>, String> = pool.install(|| {
            batch
                .par_chunks(gs)
                .map(|gop_frames| encode_gop_h264(gop_frames, w, h, f, br))
                .collect()
        });

        for gop in encoded_gops? {
            for (nal_bytes, is_key) in gop {
                if !nal_bytes.is_empty() {
                    let pts = (*frame_idx as f64) / (f as f64);
                    muxer
                        .write_video(pts, &nal_bytes, is_key)
                        .map_err(|e| format!("MP4 write error: {e}"))?;
                }
                *frame_idx += 1;
            }
        }
        Ok(())
    }

    pub fn push_rgba_batch_alpha(
        &mut self,
        frames: Vec<Vec<u8>>,
        pool: &rayon::ThreadPool,
    ) -> Result<(), String> {
        let VideoSink::AlphaZip {
            zip,
            width,
            height,
            frame_count,
        } = self
        else {
            return Err("Not an AlphaZip sink".to_string());
        };
        let w = *width;
        let h = *height;

        let pngs: Result<Vec<Vec<u8>>, String> =
            pool.install(|| frames.par_iter().map(|rgba| encode_png_rgba(rgba, w, h)).collect());

        let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
        for png_bytes in pngs? {
            *frame_count += 1;
            let name = format!("frame_{:06}.png", *frame_count);
            zip.start_file(name, opts)
                .map_err(|e| format!("ZIP entry error: {e}"))?;
            zip.write_all(&png_bytes)
                .map_err(|e| format!("ZIP write error: {e}"))?;
        }
        Ok(())
    }

    pub fn finish(mut self, pool: &rayon::ThreadPool) -> Result<(), String> {
        if let VideoSink::BuiltInH264 { .. } = &self {
            self.flush_h264_gops(pool, true)?;
        }
        match self {
            VideoSink::Ffmpeg {
                mut child,
                stdin,
                encoder_name,
            } => {
                drop(stdin);
                let status = child
                    .wait()
                    .map_err(|e| format!("FFmpeg wait error ({encoder_name}): {e}"))?;
                if !status.success() {
                    return Err(format!("FFmpeg ({encoder_name}) exited with {status}"));
                }
                Ok(())
            }
            VideoSink::BuiltInH264 { muxer, .. } => {
                muxer
                    .finish_with_stats()
                    .map_err(|e| format!("MP4 finalize error: {e}"))?;
                Ok(())
            }
            VideoSink::AlphaZip { zip, .. } => {
                zip.finish().map_err(|e| format!("ZIP finish error: {e}"))?;
                Ok(())
            }
        }
    }
}

fn encode_gop_h264(
    gop_frames: &[Vec<u8>],
    w: usize,
    h: usize,
    fps: u32,
    bitrate_bps: u32,
) -> Result<Vec<(Vec<u8>, bool)>, String> {
    let config = EncoderConfig::new()
        .bitrate(BitRate::from_bps(bitrate_bps))
        .max_frame_rate(FrameRate::from_hz(fps as f32))
        .usage_type(UsageType::CameraVideoRealTime)
        .skip_frames(false)
        .intra_frame_period(IntraFramePeriod::from_num_frames(gop_frames.len() as u32))
        .vui(VuiConfig::bt601());

    let mut encoder = Encoder::with_api_config(openh264::OpenH264API::from_source(), config)
        .map_err(|e| format!("OpenH264 init error: {e}"))?;

    let y_len = w * h;
    let uv_len = (w / 2) * (h / 2);
    let mut out = Vec::with_capacity(gop_frames.len());

    for (idx, yuv) in gop_frames.iter().enumerate() {
        if yuv.len() < y_len + uv_len * 2 {
            return Err("YUV buffer smaller than expected".to_string());
        }
        if idx == 0 {
            encoder.force_intra_frame();
        }
        let y = &yuv[..y_len];
        let u = &yuv[y_len..y_len + uv_len];
        let v = &yuv[y_len + uv_len..y_len + uv_len * 2];
        let slices = YUVSlices::new((y, u, v), (w, h), (w, w / 2, w / 2));
        let bitstream = encoder
            .encode(&slices)
            .map_err(|e| format!("H.264 encode error: {e}"))?;
        let is_key = matches!(bitstream.frame_type(), FrameType::IDR | FrameType::I) || idx == 0;
        out.push((bitstream.to_vec(), is_key));
    }
    Ok(out)
}

fn try_open_ffmpeg(
    format: ExportFormat,
    out_path: &PathBuf,
    width: u32,
    height: u32,
    fps: u32,
    threads: usize,
    use_gpu: bool,
    sys: &SystemComputeInfo,
) -> Option<(VideoSink, String)> {
    use std::process::{Command, Stdio};

    let w = (width & !1).max(2);
    let h = (height & !1).max(2);
    let size_arg = format!("{}x{}", w, h);
    let fps_arg = fps.to_string();
    let thr_arg = threads.to_string();

    let (codec_args, desc, enc_name): (Vec<&str>, String, String) = match format {
        ExportFormat::WebmVp9 => {
            if !sys.hw_encoders.iter().any(|e| e == "libvpx-vp9") {
                return None;
            }
            (
                vec![
                    "-c:v",
                    "libvpx-vp9",
                    "-b:v",
                    "0",
                    "-crf",
                    "24",
                    "-row-mt",
                    "1",
                    "-threads",
                    &thr_arg,
                    "-deadline",
                    "realtime",
                    "-cpu-used",
                    "4",
                ],
                format!("FFmpeg VP9 ({} threads)", threads),
                "libvpx-vp9".to_string(),
            )
        }
        ExportFormat::Mp4H264 => {
            if use_gpu {
                if sys.hw_encoders.iter().any(|e| e == "h264_nvenc") {
                    (
                        vec![
                            "-c:v",
                            "h264_nvenc",
                            "-preset",
                            "p4",
                            "-cq",
                            "20",
                            "-pix_fmt",
                            "yuv420p",
                        ],
                        "NVIDIA NVENC GPU Encoder".to_string(),
                        "h264_nvenc".to_string(),
                    )
                } else if sys.hw_encoders.iter().any(|e| e == "h264_videotoolbox") {
                    (
                        vec![
                            "-c:v",
                            "h264_videotoolbox",
                            "-q:v",
                            "65",
                            "-pix_fmt",
                            "yuv420p",
                        ],
                        "Apple VideoToolbox GPU Encoder".to_string(),
                        "h264_videotoolbox".to_string(),
                    )
                } else if sys.hw_encoders.iter().any(|e| e == "h264_amf") {
                    (
                        vec![
                            "-c:v",
                            "h264_amf",
                            "-quality",
                            "speed",
                            "-pix_fmt",
                            "yuv420p",
                        ],
                        "AMD AMF GPU Encoder".to_string(),
                        "h264_amf".to_string(),
                    )
                } else if sys.hw_encoders.iter().any(|e| e == "h264_qsv") {
                    (
                        vec![
                            "-c:v",
                            "h264_qsv",
                            "-preset",
                            "faster",
                            "-pix_fmt",
                            "yuv420p",
                        ],
                        "Intel QuickSync GPU Encoder".to_string(),
                        "h264_qsv".to_string(),
                    )
                } else if sys.hw_encoders.iter().any(|e| e == "libx264") {
                    (
                        vec![
                            "-c:v",
                            "libx264",
                            "-preset",
                            "veryfast",
                            "-crf",
                            "18",
                            "-threads",
                            &thr_arg,
                            "-pix_fmt",
                            "yuv420p",
                        ],
                        format!("FFmpeg x264 ({} threads)", threads),
                        "libx264".to_string(),
                    )
                } else {
                    return None;
                }
            } else if sys.hw_encoders.iter().any(|e| e == "libx264") {
                (
                    vec![
                        "-c:v",
                        "libx264",
                        "-preset",
                        "veryfast",
                        "-crf",
                        "18",
                        "-threads",
                        &thr_arg,
                        "-pix_fmt",
                        "yuv420p",
                    ],
                    format!("FFmpeg x264 ({} threads)", threads),
                    "libx264".to_string(),
                )
            } else {
                return None;
            }
        }
        ExportFormat::AlphaPngZip => return None,
    };

    let mut cmd = Command::new("ffmpeg");
    cmd.args([
        "-y",
        "-f",
        "rawvideo",
        "-pixel_format",
        "yuv420p",
        "-video_size",
        &size_arg,
        "-framerate",
        &fps_arg,
        "-i",
        "pipe:0",
    ]);
    cmd.args(&codec_args);
    if format == ExportFormat::Mp4H264 {
        cmd.args(["-movflags", "+faststart"]);
    }
    cmd.arg(out_path);
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null());

    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x08000000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }

    let mut child = cmd.spawn().ok()?;
    let stdin = child.stdin.take()?;
    Some((
        VideoSink::Ffmpeg {
            child,
            stdin,
            encoder_name: enc_name,
        },
        desc,
    ))
}
