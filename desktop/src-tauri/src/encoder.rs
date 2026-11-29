use crate::compute::SystemComputeInfo;
#[cfg(target_os = "windows")]
use crate::mf_encoder::{has_hardware_h264_mft, MfH264Sink};
use crate::renderer::encode_png_rgba;
use muxide::api::{MuxerBuilder, VideoCodec};
use openh264::encoder::{
    BitRate, Encoder, EncoderConfig, FrameRate, FrameType, IntraFramePeriod, UsageType, VuiConfig,
};
use openh264::formats::YUVSlices;
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::PathBuf;
use std::sync::mpsc::{sync_channel, SyncSender};
use std::thread::JoinHandle;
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
        tx: Option<SyncSender<Vec<Vec<u8>>>>,
        writer_thread: Option<JoinHandle<Result<(), String>>>,
        encoder_name: String,
    },
    #[cfg(target_os = "windows")]
    MfHardware {
        mf: MfH264Sink,
    },
    BuiltInH264 {
        tx: Option<SyncSender<Vec<Vec<(Vec<u8>, bool)>>>>,
        writer_thread: Option<JoinHandle<Result<(), String>>>,
        width: u32,
        height: u32,
        fps: u32,
        threads: usize,
        bitrate_bps: u32,
        gop_size: usize,
        pending_yuv: Vec<Vec<u8>>,
    },
    AlphaZip {
        tx: Option<SyncSender<Vec<Vec<u8>>>>,
        writer_thread: Option<JoinHandle<Result<(), String>>>,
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
            let (tx, rx) = sync_channel::<Vec<Vec<u8>>>(4);
            let writer_thread = std::thread::spawn(move || -> Result<(), String> {
                let mut zip = ZipWriter::new(BufWriter::with_capacity(4 * 1024 * 1024, file));
                let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
                let mut frame_count = 0usize;
                while let Ok(pngs) = rx.recv() {
                    for png_bytes in pngs {
                        frame_count += 1;
                        let name = format!("frame_{:06}.png", frame_count);
                        zip.start_file(name, opts)
                            .map_err(|e| format!("ZIP entry error: {e}"))?;
                        zip.write_all(&png_bytes)
                            .map_err(|e| format!("ZIP write error: {e}"))?;
                    }
                }
                zip.finish().map_err(|e| format!("ZIP finish error: {e}"))?;
                Ok(())
            });
            return Ok((
                VideoSink::AlphaZip {
                    tx: Some(tx),
                    writer_thread: Some(writer_thread),
                },
                format!("Parallel PNG ZIP ({} threads + SSD Writer)", threads),
            ));
        }

        let ffmpeg_has_hw = sys.hw_encoders.iter().any(|e| {
            matches!(
                e.as_str(),
                "h264_nvenc" | "h264_videotoolbox" | "h264_amf" | "h264_qsv" | "h264_vaapi"
            )
        });

        // If FFmpeg has an explicit hardware encoder (or format is WebM VP9, or CPU mode), use FFmpeg first
        if sys.ffmpeg_available && (format == ExportFormat::WebmVp9 || !use_gpu || ffmpeg_has_hw) {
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

        // Native Windows Media Foundation Hardware H.264 (RTX NVENC / AMD AMF / Intel QSV — zero external binary)
        #[cfg(target_os = "windows")]
        if format == ExportFormat::Mp4H264 && use_gpu && has_hardware_h264_mft() {
            if let Ok(mf) = MfH264Sink::open(out_path.clone(), w, h, fps.max(1), bitrate_bps) {
                let vendor = sys
                    .gpu
                    .as_ref()
                    .filter(|g| g.is_hardware)
                    .map(|g| g.vendor.as_str())
                    .unwrap_or("GPU");
                return Ok((
                    VideoSink::MfHardware { mf },
                    format!("Windows Hardware H.264 ({vendor} MF Pipeline)"),
                ));
            }
        }

        // Remaining FFmpeg fallback (e.g. libx264 when MF hardware wasn't available)
        if sys.ffmpeg_available {
            if let Some((sink, desc)) =
                try_open_ffmpeg(format, &out_path, width, height, fps, threads, use_gpu, sys)
            {
                return Ok((sink, desc));
            }
        }

        let file = File::create(&out_path).map_err(|e| format!("Cannot create MP4 file: {e}"))?;
        let writer = BufWriter::with_capacity(4 * 1024 * 1024, file);
        let mut muxer = MuxerBuilder::new(writer)
            .video(VideoCodec::H264, w, h, fps as f64)
            .build()
            .map_err(|e| format!("MP4 muxer init error: {e}"))?;

        let (tx, rx) = sync_channel::<Vec<Vec<(Vec<u8>, bool)>>>(4);
        let f = fps.max(1) as f64;
        let writer_thread = std::thread::spawn(move || -> Result<(), String> {
            let mut frame_idx = 0usize;
            while let Ok(encoded_gops) = rx.recv() {
                for gop in encoded_gops {
                    for (nal_bytes, is_key) in gop {
                        if !nal_bytes.is_empty() {
                            let pts = (frame_idx as f64) / f;
                            muxer
                                .write_video(pts, &nal_bytes, is_key)
                                .map_err(|e| format!("MP4 write error: {e}"))?;
                        }
                        frame_idx += 1;
                    }
                }
            }
            muxer
                .finish_with_stats()
                .map_err(|e| format!("MP4 finalize error: {e}"))?;
            Ok(())
        });

        let gop_size = (fps as usize / 2).clamp(10, 30);

        Ok((
            VideoSink::BuiltInH264 {
                tx: Some(tx),
                writer_thread: Some(writer_thread),
                width: w,
                height: h,
                fps,
                threads: threads.max(1),
                bitrate_bps,
                gop_size,
                pending_yuv: Vec::with_capacity(gop_size * threads.max(1)),
            },
            format!(
                "Parallel Rust H.264 ({} + {} CPU threads + SSD Writer)",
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
            VideoSink::Ffmpeg { tx, .. } => {
                tx.as_ref()
                    .ok_or_else(|| "FFmpeg writer closed".to_string())?
                    .send(yuvs)
                    .map_err(|_| "FFmpeg pipe writer thread stopped".to_string())?;
                Ok(())
            }
            #[cfg(target_os = "windows")]
            VideoSink::MfHardware { mf } => mf.push_yuv_batch(yuvs),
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
            tx,
            width,
            height,
            fps,
            bitrate_bps,
            gop_size,
            pending_yuv,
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

        tx.as_ref()
            .ok_or_else(|| "SSD writer closed".to_string())?
            .send(encoded_gops?)
            .map_err(|_| "SSD writer thread stopped unexpectedly".to_string())?;
        Ok(())
    }

    pub fn push_rgba_batch_alpha(
        &mut self,
        frames: Vec<Vec<u8>>,
        pool: &rayon::ThreadPool,
        width: u32,
        height: u32,
    ) -> Result<(), String> {
        let VideoSink::AlphaZip { tx, .. } = self else {
            return Err("Not an AlphaZip sink".to_string());
        };

        let pngs: Result<Vec<Vec<u8>>, String> = pool.install(|| {
            frames
                .par_iter()
                .map(|rgba| encode_png_rgba(rgba, width, height))
                .collect()
        });

        tx.as_ref()
            .ok_or_else(|| "ZIP SSD writer closed".to_string())?
            .send(pngs?)
            .map_err(|_| "ZIP SSD writer thread stopped unexpectedly".to_string())?;
        Ok(())
    }

    pub fn finish(mut self, pool: &rayon::ThreadPool) -> Result<(), String> {
        if let VideoSink::BuiltInH264 { .. } = &self {
            self.flush_h264_gops(pool, true)?;
        }
        match self {
            VideoSink::Ffmpeg {
                mut child,
                mut tx,
                mut writer_thread,
                encoder_name,
            } => {
                drop(tx.take());
                if let Some(wt) = writer_thread.take() {
                    wt.join()
                        .map_err(|_| format!("FFmpeg writer thread panicked ({encoder_name})"))??;
                }
                let status = child
                    .wait()
                    .map_err(|e| format!("FFmpeg wait error ({encoder_name}): {e}"))?;
                if !status.success() {
                    return Err(format!("FFmpeg ({encoder_name}) exited with {status}"));
                }
                Ok(())
            }
            #[cfg(target_os = "windows")]
            VideoSink::MfHardware { mf } => mf.finish(),
            VideoSink::BuiltInH264 {
                mut tx,
                mut writer_thread,
                ..
            } => {
                drop(tx.take());
                if let Some(wt) = writer_thread.take() {
                    wt.join()
                        .map_err(|_| "MP4 SSD writer thread panicked".to_string())??;
                }
                Ok(())
            }
            VideoSink::AlphaZip {
                mut tx,
                mut writer_thread,
            } => {
                drop(tx.take());
                if let Some(wt) = writer_thread.take() {
                    wt.join()
                        .map_err(|_| "ZIP SSD writer thread panicked".to_string())??;
                }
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
    let mut stdin = child.stdin.take()?;
    let (tx, rx) = sync_channel::<Vec<Vec<u8>>>(4);
    let writer_thread = std::thread::spawn(move || -> Result<(), String> {
        while let Ok(yuvs) = rx.recv() {
            for yuv in &yuvs {
                stdin
                    .write_all(yuv)
                    .map_err(|e| format!("FFmpeg pipe write error: {e}"))?;
            }
        }
        Ok(())
    });
    Some((
        VideoSink::Ffmpeg {
            child,
            tx: Some(tx),
            writer_thread: Some(writer_thread),
            encoder_name: enc_name,
        },
        desc,
    ))
}
