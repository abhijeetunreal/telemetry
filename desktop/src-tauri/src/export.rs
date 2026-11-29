use crate::compute::{detect_system_compute, resolve_plan, ComputeSelection, SystemComputeInfo};
use crate::encoder::{ExportFormat, VideoSink};
use crate::renderer::{cover_scale_cpu, premul_to_straight, NativeFrameSpec, RenderEngine};
use base64::Engine;
use rayon::prelude::*;
use resvg::tiny_skia::Pixmap;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{sync_channel, SyncSender};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Instant;
use tauri::ipc::InvokeBody;
use tauri::{AppHandle, Manager, State, WebviewUrl, WebviewWindowBuilder};

pub struct FramePacket {
    pub index: Option<usize>,
    pub bytes: Vec<u8>,
}

pub struct RawPipelineHandle {
    pub tx: Option<SyncSender<FramePacket>>,
    pub worker: Option<JoinHandle<Result<FinishExportRes, String>>>,
    pub expected_len: usize,
    pub frames_queued: Arc<AtomicUsize>,
    pub frames_encoded: Arc<AtomicUsize>,
    pub out_path: PathBuf,
}

pub struct WorkerJobState {
    pub session_id: String,
    pub config_json: String,
    pub total_frames: usize,
    pub chunk_size: usize,
    pub next_frame: AtomicUsize,
    pub worker_labels: Vec<String>,
    pub temp_dirs: Vec<PathBuf>,
    pub error: Mutex<Option<String>>,
}

pub struct AppState {
    pub sys_info: SystemComputeInfo,
    pub sessions: Mutex<HashMap<String, Arc<Mutex<Option<ExportSession>>>>>,
    pub raw_pipelines: Mutex<HashMap<String, RawPipelineHandle>>,
    pub cancel_flags: Mutex<HashMap<String, Arc<AtomicBool>>>,
    pub worker_jobs: Mutex<HashMap<String, Arc<WorkerJobState>>>,
}

impl AppState {
    pub fn new() -> Self {
        Self {
            sys_info: detect_system_compute(),
            sessions: Mutex::new(HashMap::new()),
            raw_pipelines: Mutex::new(HashMap::new()),
            cancel_flags: Mutex::new(HashMap::new()),
            worker_jobs: Mutex::new(HashMap::new()),
        }
    }
}

pub struct ExportSession {
    pub engine: RenderEngine,
    pub sink: Option<VideoSink>,
    pub width: u32,
    pub height: u32,
    pub format: ExportFormat,
    pub backdrop_rgba: Vec<u8>,
    pub out_path: PathBuf,
    pub encoder_label: String,
    pub gpu_active: bool,
    pub threads: usize,
    pub started_at: Instant,
    pub frames_written: usize,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BeginExportReq {
    pub out_path: String,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub format: ExportFormat,
    pub backdrop_kind: String,
    pub scene_svg: Option<String>,
    pub bg_image_png_b64: Option<String>,
    pub font_buffers_b64: Vec<String>,
    pub compute: ComputeSelection,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BeginExportRes {
    pub session_id: String,
    pub encoder_label: String,
    pub gpu_active: bool,
    pub gpu_name: Option<String>,
    pub threads: usize,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FinishExportRes {
    pub out_path: String,
    pub size_bytes: u64,
    pub elapsed_ms: u128,
    pub frames_written: usize,
    pub encoder_label: String,
    pub gpu_active: bool,
    pub threads: usize,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExportProgressRes {
    pub frames_queued: usize,
    pub frames_encoded: usize,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StartWorkerPoolReq {
    pub session_id: String,
    pub worker_count: usize,
    pub total_frames: usize,
    pub chunk_size: Option<usize>,
    pub config_json: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkerPoolRes {
    pub job_id: String,
    pub worker_count: usize,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FrameRangeRes {
    pub start: usize,
    pub end: usize,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RawRgbaFrameItem {
    pub rgba_b64: String,
}

enum ConvertedBatch {
    Yuv(Vec<Vec<u8>>),
    Alpha(Vec<Vec<u8>>),
}

/// Spawns a 4-stage overlapped Rust pipeline:
/// Stage 1: Frame Reorderer (`BTreeMap` handles out-of-order frames from N producer processes)
/// Stage 2: Dedicated GPU Compute / Color Conversion (`wgpu` RGBA -> IYUV, or passthrough for Alpha)
/// Stage 3: Encoder Stage (`VideoSink` — Windows Hardware MF / NVENC / Parallel GOP OpenH264 / Parallel PNG)
/// Stage 4: Dedicated SSD Disk Writer Thread (inside `VideoSink`)
pub fn spawn_overlapped_raw_pipeline(
    engine: Arc<RenderEngine>,
    sink: VideoSink,
    out_path: PathBuf,
    width: u32,
    height: u32,
    format: ExportFormat,
    threads: usize,
    gpu_active: bool,
    encoder_label: String,
    cancel_flag: Arc<AtomicBool>,
) -> RawPipelineHandle {
    let expected_len = (width as usize) * (height as usize) * 4;
    let batch_cap = threads.clamp(4, 12);
    let queue_cap = (threads * 3).clamp(16, 48);

    let frames_queued = Arc::new(AtomicUsize::new(0));
    let frames_encoded = Arc::new(AtomicUsize::new(0));
    let frames_encoded_s3 = Arc::clone(&frames_encoded);

    let (tx_raw, rx_raw) = sync_channel::<FramePacket>(queue_cap);
    let (tx_stage2, rx_stage2) = sync_channel::<Vec<Vec<u8>>>(3);
    let (tx_stage3, rx_stage3) = sync_channel::<ConvertedBatch>(3);

    // Stage 1: Reorderer + batch coalescer
    let c1 = Arc::clone(&cancel_flag);
    let stage1 = std::thread::spawn(move || -> Result<(), String> {
        let mut reorder: BTreeMap<usize, Vec<u8>> = BTreeMap::new();
        let mut next_expected = 0usize;
        let mut seq_fallback = 0usize;
        let mut out_batch: Vec<Vec<u8>> = Vec::with_capacity(batch_cap);

        let drain_contiguous = |reorder: &mut BTreeMap<usize, Vec<u8>>,
                                next_expected: &mut usize,
                                out_batch: &mut Vec<Vec<u8>>,
                                tx_s2: &SyncSender<Vec<Vec<u8>>>|
         -> Result<(), String> {
            while let Some(frame) = reorder.remove(next_expected) {
                *next_expected += 1;
                out_batch.push(frame);
                if out_batch.len() >= batch_cap {
                    let chunk: Vec<Vec<u8>> = out_batch.drain(..).collect();
                    tx_s2
                        .send(chunk)
                        .map_err(|_| "Stage 2 GPU worker stopped unexpectedly".to_string())?;
                }
            }
            Ok(())
        };

        while let Ok(pkt) = rx_raw.recv() {
            if c1.load(Ordering::Relaxed) {
                return Err("cancelled".to_string());
            }
            let idx = pkt.index.unwrap_or(seq_fallback);
            seq_fallback = idx.saturating_add(1);
            reorder.insert(idx, pkt.bytes);

            while reorder.len() < batch_cap * 2 {
                match rx_raw.try_recv() {
                    Ok(more) => {
                        if c1.load(Ordering::Relaxed) {
                            return Err("cancelled".to_string());
                        }
                        let midx = more.index.unwrap_or(seq_fallback);
                        seq_fallback = midx.saturating_add(1);
                        reorder.insert(midx, more.bytes);
                    }
                    Err(_) => break,
                }
            }

            drain_contiguous(&mut reorder, &mut next_expected, &mut out_batch, &tx_stage2)?;
        }

        if c1.load(Ordering::Relaxed) {
            return Err("cancelled".to_string());
        }

        // Stream closed: flush all remaining buffered frames in exact ascending frame-index order
        drain_contiguous(&mut reorder, &mut next_expected, &mut out_batch, &tx_stage2)?;
        for (_idx, frame) in reorder {
            out_batch.push(frame);
            if out_batch.len() >= batch_cap {
                let chunk: Vec<Vec<u8>> = out_batch.drain(..).collect();
                tx_stage2
                    .send(chunk)
                    .map_err(|_| "Stage 2 GPU worker stopped unexpectedly".to_string())?;
            }
        }
        if !out_batch.is_empty() {
            tx_stage2
                .send(out_batch)
                .map_err(|_| "Stage 2 GPU worker stopped unexpectedly".to_string())?;
        }
        Ok(())
    });

    // Stage 2: Dedicated GPU color conversion thread (overlaps 100% with encoder + SSD)
    let c2 = Arc::clone(&cancel_flag);
    let eng_s2 = Arc::clone(&engine);
    let stage2 = std::thread::spawn(move || -> Result<(), String> {
        let mut stage2_err: Option<String> = None;

        while let Ok(rgba_batch) = rx_stage2.recv() {
            if c2.load(Ordering::Relaxed) {
                stage2_err = Some("cancelled".to_string());
                break;
            }
            let msg = if format == ExportFormat::AlphaPngZip {
                ConvertedBatch::Alpha(rgba_batch)
            } else if eng_s2.gpu.is_some() {
                let mut yuvs = Vec::with_capacity(rgba_batch.len());
                for rgba in &rgba_batch {
                    yuvs.push(eng_s2.rgba_to_yuv420p(rgba, width, height)?);
                }
                ConvertedBatch::Yuv(yuvs)
            } else {
                let yuvs = eng_s2.pool.install(|| {
                    rgba_batch
                        .par_iter()
                        .map(|rgba| crate::renderer::rgba_to_yuv420p_cpu(rgba, width, height))
                        .collect()
                });
                ConvertedBatch::Yuv(yuvs)
            };

            if tx_stage3.send(msg).is_err() {
                stage2_err = Some("Stage 3 encoder stopped unexpectedly".to_string());
                break;
            }
        }

        drop(rx_stage2);
        drop(tx_stage3);

        let s1_res = stage1
            .join()
            .map_err(|_| "Stage 1 reorder thread panicked".to_string())?;
        if let Some(err) = stage2_err {
            return Err(err);
        }
        s1_res
    });

    // Stage 3 (+ Stage 4 SSD writer inside VideoSink)
    let c3 = Arc::clone(&cancel_flag);
    let worker_out = out_path.clone();
    let stage3 = std::thread::spawn(move || -> Result<FinishExportRes, String> {
        let started_at = Instant::now();
        let mut sink = sink;
        let mut frames_written = 0usize;
        let mut encode_err: Option<String> = None;

        while let Ok(batch) = rx_stage3.recv() {
            if c3.load(Ordering::Relaxed) {
                encode_err = Some("cancelled".to_string());
                break;
            }
            let res = match batch {
                ConvertedBatch::Alpha(rgbas) => {
                    let n = rgbas.len();
                    sink.push_rgba_batch_alpha(rgbas, &engine.pool, width, height)
                        .map(|_| n)
                }
                ConvertedBatch::Yuv(yuvs) => {
                    let n = yuvs.len();
                    sink.push_yuv_batch(yuvs, &engine.pool).map(|_| n)
                }
            };
            match res {
                Ok(n) => {
                    frames_written += n;
                    frames_encoded_s3.store(frames_written, Ordering::Relaxed);
                }
                Err(e) => {
                    encode_err = Some(e);
                    break;
                }
            }
        }

        drop(rx_stage3);

        if let Some(err) = encode_err {
            let _ = stage2.join();
            return Err(err);
        }
        if c3.load(Ordering::Relaxed) {
            let _ = stage2.join();
            return Err("cancelled".to_string());
        }

        let s2_res = stage2
            .join()
            .map_err(|_| "Stage 2 GPU thread panicked".to_string())?;
        s2_res?;

        sink.finish(&engine.pool)?;

        let meta = std::fs::metadata(&worker_out)
            .map_err(|e| format!("Cannot read output metadata: {e}"))?;
        Ok(FinishExportRes {
            out_path: worker_out.to_string_lossy().to_string(),
            size_bytes: meta.len(),
            elapsed_ms: started_at.elapsed().as_millis(),
            frames_written,
            encoder_label,
            gpu_active,
            threads,
        })
    });

    RawPipelineHandle {
        tx: Some(tx_raw),
        worker: Some(stage3),
        expected_len,
        frames_queued,
        frames_encoded,
        out_path,
    }
}

#[tauri::command]
pub fn get_system_compute_info(state: State<'_, AppState>) -> SystemComputeInfo {
    state.sys_info.clone()
}

#[tauri::command]
pub fn resolve_compute_plan(
    state: State<'_, AppState>,
    selection: ComputeSelection,
) -> crate::compute::ResolvedComputePlan {
    resolve_plan(&state.sys_info, &selection)
}

#[tauri::command]
pub fn default_export_dir() -> String {
    if let Ok(home) = std::env::var("USERPROFILE").or_else(|_| std::env::var("HOME")) {
        let dl = PathBuf::from(&home).join("Downloads");
        if dl.exists() {
            return dl.to_string_lossy().to_string();
        }
        return home;
    }
    std::env::temp_dir().to_string_lossy().to_string()
}

#[tauri::command]
pub fn begin_export_session(
    state: State<'_, AppState>,
    req: BeginExportReq,
) -> Result<BeginExportRes, String> {
    let plan = resolve_plan(&state.sys_info, &req.compute);
    let extra_fonts: Vec<Vec<u8>> = req
        .font_buffers_b64
        .iter()
        .filter_map(|b64| base64::engine::general_purpose::STANDARD.decode(b64).ok())
        .collect();

    let engine = RenderEngine::new(plan.threads, plan.use_gpu, extra_fonts)?;
    let gpu_active = engine.gpu.is_some();

    let w = (req.width & !1).max(2);
    let h = (req.height & !1).max(2);
    let pixel_count = (w as usize) * (h as usize);
    let mut backdrop_rgba = vec![0u8; pixel_count * 4];

    match req.backdrop_kind.as_str() {
        "alpha" | "raw_stream" => {}
        "green" => {
            for px in backdrop_rgba.chunks_exact_mut(4) {
                px.copy_from_slice(&[0, 177, 64, 255]);
            }
        }
        "image" => {
            if let Some(b64) = &req.bg_image_png_b64 {
                let bytes = base64::engine::general_purpose::STANDARD
                    .decode(b64)
                    .map_err(|e| format!("Invalid background image: {e}"))?;
                let pm = Pixmap::decode_png(&bytes)
                    .map_err(|e| format!("Background PNG decode error: {e}"))?;
                let mut straight = vec![0u8; pm.data().len()];
                premul_to_straight(pm.data(), &mut straight);
                if pm.width() == w && pm.height() == h {
                    backdrop_rgba = straight;
                } else if let Some(gpu) = &engine.gpu {
                    let empty = vec![0u8; pixel_count * 4];
                    backdrop_rgba = gpu.composite_backdrop_and_overlay(
                        Some((&straight, pm.width(), pm.height())),
                        [0, 0, 0, 255],
                        &empty,
                        w,
                        h,
                    )?;
                } else {
                    cover_scale_cpu(&straight, pm.width(), pm.height(), &mut backdrop_rgba, w, h);
                }
            }
        }
        "scene" => {
            if let Some(svg) = &req.scene_svg {
                let pm = engine.rasterize_svg(svg, w, h)?;
                premul_to_straight(pm.data(), &mut backdrop_rgba);
            }
        }
        _ => {
            for px in backdrop_rgba.chunks_exact_mut(4) {
                px.copy_from_slice(&[0, 0, 0, 255]);
            }
        }
    }

    let out_path = PathBuf::from(&req.out_path);
    if let Some(parent) = out_path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }

    let (sink, encoder_label) = VideoSink::open(
        req.format,
        out_path.clone(),
        w,
        h,
        req.fps.max(1),
        plan.threads,
        gpu_active,
        &state.sys_info,
    )?;

    let session_id = format!(
        "exp_{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis())
            .unwrap_or(0)
    );

    let cancel_flag = Arc::new(AtomicBool::new(false));
    state
        .cancel_flags
        .lock()
        .map_err(|_| "Cancel lock poisoned".to_string())?
        .insert(session_id.clone(), Arc::clone(&cancel_flag));

    if req.backdrop_kind == "raw_stream" {
        let handle = spawn_overlapped_raw_pipeline(
            Arc::new(engine),
            sink,
            out_path,
            w,
            h,
            req.format,
            plan.threads,
            gpu_active,
            encoder_label.clone(),
            cancel_flag,
        );

        state
            .raw_pipelines
            .lock()
            .map_err(|_| "Pipeline lock poisoned".to_string())?
            .insert(session_id.clone(), handle);
    } else {
        let session = ExportSession {
            engine,
            sink: Some(sink),
            width: w,
            height: h,
            format: req.format,
            backdrop_rgba,
            out_path,
            encoder_label: encoder_label.clone(),
            gpu_active,
            threads: plan.threads,
            started_at: Instant::now(),
            frames_written: 0,
        };

        state
            .sessions
            .lock()
            .map_err(|_| "Session lock poisoned".to_string())?
            .insert(session_id.clone(), Arc::new(Mutex::new(Some(session))));
    }

    Ok(BeginExportRes {
        session_id,
        encoder_label,
        gpu_active,
        gpu_name: plan.gpu_name,
        threads: plan.threads,
    })
}

/// Zero-copy binary IPC endpoint supporting out-of-order multi-process frame indices via `x-frame-index`.
#[tauri::command]
pub async fn push_raw_frame(
    request: tauri::ipc::Request<'_>,
    state: State<'_, AppState>,
) -> Result<usize, String> {
    let session_id = request
        .headers()
        .get("x-session-id")
        .and_then(|v| v.to_str().ok())
        .ok_or_else(|| "Missing x-session-id header".to_string())?
        .to_string();

    let frame_index = request
        .headers()
        .get("x-frame-index")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.parse::<usize>().ok());

    let cancel = state
        .cancel_flags
        .lock()
        .map_err(|_| "Cancel lock poisoned".to_string())?
        .get(&session_id)
        .cloned()
        .ok_or_else(|| "Unknown export session".to_string())?;

    if cancel.load(Ordering::Relaxed) {
        return Err("cancelled".to_string());
    }

    let bytes = match request.body() {
        InvokeBody::Raw(b) => b.clone(),
        InvokeBody::Json(_) => return Err("Expected raw binary RGBA payload".to_string()),
    };

    let (tx, expected_len, queued_counter) = {
        let guard = state
            .raw_pipelines
            .lock()
            .map_err(|_| "Pipeline lock poisoned".to_string())?;
        let pipe = guard
            .get(&session_id)
            .ok_or_else(|| "Unknown raw pipeline session".to_string())?;
        let tx = pipe
            .tx
            .as_ref()
            .ok_or_else(|| "Pipeline already finished".to_string())?
            .clone();
        (tx, pipe.expected_len, Arc::clone(&pipe.frames_queued))
    };

    if bytes.len() != expected_len {
        return Err(format!(
            "Frame size mismatch: got {}, expected {}",
            bytes.len(),
            expected_len
        ));
    }

    tokio::task::spawn_blocking(move || {
        tx.send(FramePacket {
            index: frame_index,
            bytes,
        })
        .map_err(|_| "Export worker stopped unexpectedly".to_string())?;
        Ok(queued_counter.fetch_add(1, Ordering::Relaxed) + 1)
    })
    .await
    .map_err(|e| format!("Send task error: {e}"))?
}

#[tauri::command]
pub fn get_export_progress(
    state: State<'_, AppState>,
    session_id: String,
) -> Result<ExportProgressRes, String> {
    let guard = state
        .raw_pipelines
        .lock()
        .map_err(|_| "Pipeline lock poisoned".to_string())?;
    let pipe = guard
        .get(&session_id)
        .ok_or_else(|| "Unknown export session".to_string())?;
    Ok(ExportProgressRes {
        frames_queued: pipe.frames_queued.load(Ordering::Relaxed),
        frames_encoded: pipe.frames_encoded.load(Ordering::Relaxed),
    })
}

/// Spawns multiple hidden isolated WebView renderer processes that pull frame ranges via
/// `claim_frame_range` and stream completed frames concurrently into `push_raw_frame`.
#[tauri::command]
pub async fn start_worker_pool(
    app: AppHandle,
    state: State<'_, AppState>,
    req: StartWorkerPoolReq,
) -> Result<WorkerPoolRes, String> {
    let worker_count = req.worker_count.clamp(1, 6);
    let chunk_size = req.chunk_size.unwrap_or(6).clamp(1, 24);
    let job_id = format!("job_{}", req.session_id);

    let mut labels = Vec::with_capacity(worker_count);
    let mut temp_dirs = Vec::with_capacity(worker_count);
    for wid in 0..worker_count {
        labels.push(format!("exp-worker-{}-{}", req.session_id, wid));
        temp_dirs.push(std::env::temp_dir().join(format!("telemetry_wv_{}_{}", job_id, wid)));
    }

    let job = Arc::new(WorkerJobState {
        session_id: req.session_id.clone(),
        config_json: req.config_json,
        total_frames: req.total_frames,
        chunk_size,
        next_frame: AtomicUsize::new(0),
        worker_labels: labels.clone(),
        temp_dirs: temp_dirs.clone(),
        error: Mutex::new(None),
    });

    state
        .worker_jobs
        .lock()
        .map_err(|_| "Worker job lock poisoned".to_string())?
        .insert(job_id.clone(), job);

    for wid in 0..worker_count {
        let label = &labels[wid];
        let data_dir = &temp_dirs[wid];
        let _ = std::fs::create_dir_all(data_dir);
        let boot_json = serde_json::json!({
            "jobId": job_id,
            "wid": wid,
            "workerCount": worker_count,
        });
        let init_js = format!("window.__EXPORT_WORKER_BOOT__ = {};", boot_json);

        let build_res = WebviewWindowBuilder::new(&app, label, WebviewUrl::App("index.html".into()))
            .title("Telemetry Worker")
            .inner_size(640.0, 360.0)
            .visible(false)
            .skip_taskbar(true)
            .focused(false)
            .data_directory(data_dir.clone())
            .initialization_script(init_js)
            .build();

        if let Err(e) = build_res {
            for prev_label in &labels[..wid] {
                if let Some(w) = app.get_webview_window(prev_label) {
                    let _ = w.close();
                }
            }
            if let Ok(mut jobs) = state.worker_jobs.lock() {
                jobs.remove(&job_id);
            }
            return Err(format!("Cannot launch multi-process worker {wid}: {e}"));
        }
    }

    Ok(WorkerPoolRes {
        job_id,
        worker_count,
    })
}

#[tauri::command]
pub fn get_worker_job_config(state: State<'_, AppState>, job_id: String) -> Result<String, String> {
    let guard = state
        .worker_jobs
        .lock()
        .map_err(|_| "Worker job lock poisoned".to_string())?;
    let job = guard
        .get(&job_id)
        .ok_or_else(|| "Worker job no longer active".to_string())?;
    Ok(job.config_json.clone())
}

#[tauri::command]
pub fn claim_frame_range(
    state: State<'_, AppState>,
    job_id: String,
) -> Result<Option<FrameRangeRes>, String> {
    let job = {
        let guard = state
            .worker_jobs
            .lock()
            .map_err(|_| "Worker job lock poisoned".to_string())?;
        guard.get(&job_id).cloned()
    };
    let Some(job) = job else {
        return Ok(None);
    };

    if let Ok(err_guard) = job.error.lock() {
        if let Some(err) = err_guard.as_ref() {
            return Err(err.clone());
        }
    }

    if let Ok(flags) = state.cancel_flags.lock() {
        if flags
            .get(&job.session_id)
            .map(|f| f.load(Ordering::Relaxed))
            .unwrap_or(false)
        {
            return Ok(None);
        }
    }

    let start = job.next_frame.fetch_add(job.chunk_size, Ordering::Relaxed);
    if start >= job.total_frames {
        return Ok(None);
    }
    let end = (start + job.chunk_size).min(job.total_frames);
    Ok(Some(FrameRangeRes { start, end }))
}

#[tauri::command]
pub fn report_worker_error(
    state: State<'_, AppState>,
    job_id: String,
    error: String,
) -> Result<(), String> {
    if let Ok(guard) = state.worker_jobs.lock() {
        if let Some(job) = guard.get(&job_id) {
            if let Ok(mut e) = job.error.lock() {
                if e.is_none() {
                    *e = Some(error);
                }
            }
        }
    }
    Ok(())
}

#[tauri::command]
pub fn check_worker_error(
    state: State<'_, AppState>,
    job_id: String,
) -> Result<Option<String>, String> {
    let guard = state
        .worker_jobs
        .lock()
        .map_err(|_| "Worker job lock poisoned".to_string())?;
    let Some(job) = guard.get(&job_id) else {
        return Ok(None);
    };
    let err = job.error.lock().ok().and_then(|e| e.clone());
    Ok(err)
}

#[tauri::command]
pub fn stop_worker_pool(
    app: AppHandle,
    state: State<'_, AppState>,
    job_id: String,
) -> Result<(), String> {
    let removed = state
        .worker_jobs
        .lock()
        .map_err(|_| "Worker job lock poisoned".to_string())?
        .remove(&job_id);

    if let Some(job) = removed {
        for label in &job.worker_labels {
            if let Some(w) = app.get_webview_window(label) {
                let _ = w.close();
            }
        }
        let dirs = job.temp_dirs.clone();
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(600));
            for d in dirs {
                let _ = std::fs::remove_dir_all(d);
            }
        });
    }
    Ok(())
}

#[tauri::command]
pub async fn push_native_frames_batch(
    state: State<'_, AppState>,
    session_id: String,
    frames: Vec<NativeFrameSpec>,
) -> Result<usize, String> {
    let cancel = state
        .cancel_flags
        .lock()
        .map_err(|_| "Cancel lock poisoned".to_string())?
        .get(&session_id)
        .cloned()
        .ok_or_else(|| "Unknown export session".to_string())?;

    if cancel.load(Ordering::Relaxed) {
        return Err("cancelled".to_string());
    }

    let sess_arc = state
        .sessions
        .lock()
        .map_err(|_| "Session lock poisoned".to_string())?
        .get(&session_id)
        .cloned()
        .ok_or_else(|| "Unknown export session".to_string())?;

    tokio::task::spawn_blocking(move || {
        let mut guard = sess_arc
            .lock()
            .map_err(|_| "Session mutex poisoned".to_string())?;
        let sess = guard
            .as_mut()
            .ok_or_else(|| "Session already closed".to_string())?;

        let mut ordered = frames;
        ordered.sort_by_key(|f| f.index);
        let mut rendered_rgba = Vec::with_capacity(ordered.len());
        for spec in &ordered {
            if cancel.load(Ordering::Relaxed) {
                return Err("cancelled".to_string());
            }
            let rgba = sess.engine.render_frame_native(
                sess.width,
                sess.height,
                &sess.backdrop_rgba,
                spec,
            )?;
            rendered_rgba.push(rgba);
        }

        if sess.format == ExportFormat::AlphaPngZip {
            let count = rendered_rgba.len();
            let mut sink = sess.sink.take().ok_or("Missing sink")?;
            let res =
                sink.push_rgba_batch_alpha(rendered_rgba, &sess.engine.pool, sess.width, sess.height);
            sess.sink = Some(sink);
            res?;
            sess.frames_written += count;
        } else {
            let yuvs: Result<Vec<Vec<u8>>, String> = if sess.engine.gpu.is_some() {
                rendered_rgba
                    .iter()
                    .map(|rgba| sess.engine.rgba_to_yuv420p(rgba, sess.width, sess.height))
                    .collect()
            } else {
                let w = sess.width;
                let h = sess.height;
                Ok(sess.engine.pool.install(|| {
                    rendered_rgba
                        .par_iter()
                        .map(|rgba| crate::renderer::rgba_to_yuv420p_cpu(rgba, w, h))
                        .collect()
                }))
            };
            let yuv_list = yuvs?;
            let count = yuv_list.len();
            let mut sink = sess.sink.take().ok_or("Missing sink")?;
            let res = sink.push_yuv_batch(yuv_list, &sess.engine.pool);
            sess.sink = Some(sink);
            res?;
            sess.frames_written += count;
        }

        Ok(sess.frames_written)
    })
    .await
    .map_err(|e| format!("Worker task error: {e}"))?
}

#[tauri::command]
pub async fn push_rgba_frames_batch(
    state: State<'_, AppState>,
    session_id: String,
    frames: Vec<RawRgbaFrameItem>,
) -> Result<usize, String> {
    let cancel = state
        .cancel_flags
        .lock()
        .map_err(|_| "Cancel lock poisoned".to_string())?
        .get(&session_id)
        .cloned()
        .ok_or_else(|| "Unknown export session".to_string())?;

    if cancel.load(Ordering::Relaxed) {
        return Err("cancelled".to_string());
    }

    let sess_arc = state
        .sessions
        .lock()
        .map_err(|_| "Session lock poisoned".to_string())?
        .get(&session_id)
        .cloned()
        .ok_or_else(|| "Unknown export session".to_string())?;

    tokio::task::spawn_blocking(move || {
        let mut guard = sess_arc
            .lock()
            .map_err(|_| "Session mutex poisoned".to_string())?;
        let sess = guard
            .as_mut()
            .ok_or_else(|| "Session already closed".to_string())?;

        let expected = (sess.width as usize) * (sess.height as usize) * 4;
        let decoded: Result<Vec<Vec<u8>>, String> = sess.engine.pool.install(|| {
            frames
                .par_iter()
                .map(|f| {
                    let bytes = base64::engine::general_purpose::STANDARD
                        .decode(&f.rgba_b64)
                        .map_err(|e| format!("Frame base64 decode error: {e}"))?;
                    if bytes.len() != expected {
                        return Err(format!(
                            "Frame RGBA size mismatch: got {}, expected {}",
                            bytes.len(),
                            expected
                        ));
                    }
                    Ok(bytes)
                })
                .collect()
        });
        let rgba_list = decoded?;

        if sess.format == ExportFormat::AlphaPngZip {
            let count = rgba_list.len();
            let mut sink = sess.sink.take().ok_or("Missing sink")?;
            let res =
                sink.push_rgba_batch_alpha(rgba_list, &sess.engine.pool, sess.width, sess.height);
            sess.sink = Some(sink);
            res?;
            sess.frames_written += count;
        } else {
            let yuvs: Result<Vec<Vec<u8>>, String> = if sess.engine.gpu.is_some() {
                rgba_list
                    .iter()
                    .map(|rgba| sess.engine.rgba_to_yuv420p(rgba, sess.width, sess.height))
                    .collect()
            } else {
                let w = sess.width;
                let h = sess.height;
                Ok(sess.engine.pool.install(|| {
                    rgba_list
                        .par_iter()
                        .map(|rgba| crate::renderer::rgba_to_yuv420p_cpu(rgba, w, h))
                        .collect()
                }))
            };
            let yuv_list = yuvs?;
            let count = yuv_list.len();
            let mut sink = sess.sink.take().ok_or("Missing sink")?;
            let res = sink.push_yuv_batch(yuv_list, &sess.engine.pool);
            sess.sink = Some(sink);
            res?;
            sess.frames_written += count;
        }

        Ok(sess.frames_written)
    })
    .await
    .map_err(|e| format!("Worker task error: {e}"))?
}

#[tauri::command]
pub async fn finish_export_session(
    state: State<'_, AppState>,
    session_id: String,
) -> Result<FinishExportRes, String> {
    let raw_handle = state
        .raw_pipelines
        .lock()
        .map_err(|_| "Pipeline lock poisoned".to_string())?
        .remove(&session_id);

    if let Some(mut pipe) = raw_handle {
        let _ = state
            .cancel_flags
            .lock()
            .map(|mut m| m.remove(&session_id));
        drop(pipe.tx.take());
        let worker = pipe.worker.take().ok_or("Missing pipeline worker")?;
        return tokio::task::spawn_blocking(move || {
            worker
                .join()
                .map_err(|_| "Export worker thread panicked".to_string())?
        })
        .await
        .map_err(|e| format!("Finalize join error: {e}"))?;
    }

    let sess_arc = state
        .sessions
        .lock()
        .map_err(|_| "Session lock poisoned".to_string())?
        .remove(&session_id)
        .ok_or_else(|| "Unknown export session".to_string())?;

    let _ = state
        .cancel_flags
        .lock()
        .map(|mut m| m.remove(&session_id));

    tokio::task::spawn_blocking(move || {
        let mut guard = sess_arc
            .lock()
            .map_err(|_| "Session mutex poisoned".to_string())?;
        let mut sess = guard
            .take()
            .ok_or_else(|| "Session already finalized".to_string())?;
        let sink = sess.sink.take().ok_or("Missing sink")?;
        sink.finish(&sess.engine.pool)?;
        let meta = std::fs::metadata(&sess.out_path)
            .map_err(|e| format!("Cannot read output metadata: {e}"))?;
        Ok(FinishExportRes {
            out_path: sess.out_path.to_string_lossy().to_string(),
            size_bytes: meta.len(),
            elapsed_ms: sess.started_at.elapsed().as_millis(),
            frames_written: sess.frames_written,
            encoder_label: sess.encoder_label,
            gpu_active: sess.gpu_active,
            threads: sess.threads,
        })
    })
    .await
    .map_err(|e| format!("Finalize task error: {e}"))?
}

#[tauri::command]
pub fn cancel_export_session(state: State<'_, AppState>, session_id: String) -> Result<(), String> {
    if let Some(flag) = state
        .cancel_flags
        .lock()
        .map_err(|_| "Cancel lock poisoned".to_string())?
        .get(&session_id)
    {
        flag.store(true, Ordering::Relaxed);
    }
    if let Some(mut pipe) = state
        .raw_pipelines
        .lock()
        .map_err(|_| "Pipeline lock poisoned".to_string())?
        .remove(&session_id)
    {
        drop(pipe.tx.take());
        let path = pipe.out_path.clone();
        if let Some(w) = pipe.worker.take() {
            std::thread::spawn(move || {
                let _ = w.join();
                let _ = std::fs::remove_file(path);
            });
        }
    }
    if let Some(sess_arc) = state
        .sessions
        .lock()
        .map_err(|_| "Session lock poisoned".to_string())?
        .remove(&session_id)
    {
        if let Ok(mut guard) = sess_arc.lock() {
            if let Some(sess) = guard.take() {
                let path = sess.out_path.clone();
                drop(sess);
                let _ = std::fs::remove_file(path);
            }
        }
    }
    Ok(())
}
