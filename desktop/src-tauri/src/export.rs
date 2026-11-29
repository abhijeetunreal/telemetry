use crate::compute::{detect_system_compute, resolve_plan, ComputeSelection, SystemComputeInfo};
use crate::encoder::{ExportFormat, VideoSink};
use crate::renderer::{cover_scale_cpu, premul_to_straight, NativeFrameSpec, RenderEngine};
use base64::Engine;
use rayon::prelude::*;
use resvg::tiny_skia::Pixmap;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{sync_channel, SyncSender};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Instant;
use tauri::ipc::InvokeBody;
use tauri::State;

pub struct AppState {
    pub sys_info: SystemComputeInfo,
    pub sessions: Mutex<HashMap<String, Arc<Mutex<Option<ExportSession>>>>>,
    pub raw_pipelines: Mutex<HashMap<String, RawPipelineHandle>>,
    pub cancel_flags: Mutex<HashMap<String, Arc<AtomicBool>>>,
}

impl AppState {
    pub fn new() -> Self {
        Self {
            sys_info: detect_system_compute(),
            sessions: Mutex::new(HashMap::new()),
            raw_pipelines: Mutex::new(HashMap::new()),
            cancel_flags: Mutex::new(HashMap::new()),
        }
    }
}

pub struct RawPipelineHandle {
    pub tx: Option<SyncSender<Vec<u8>>>,
    pub worker: Option<JoinHandle<Result<FinishExportRes, String>>>,
    pub frames_queued: Arc<AtomicUsize>,
    pub out_path: PathBuf,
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

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RawRgbaFrameItem {
    pub rgba_b64: String,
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
        "alpha" => {}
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

    // Spawn dedicated background Rust pipeline worker for zero-copy raw frame streaming
    if req.backdrop_kind == "raw_stream" {
        let queue_cap = (plan.threads * 2).clamp(8, 32);
        let (tx, rx) = sync_channel::<Vec<u8>>(queue_cap);
        let frames_queued = Arc::new(AtomicUsize::new(0));
        let worker_cancel = cancel_flag;
        let worker_out = out_path.clone();
        let worker_label = encoder_label.clone();
        let worker_threads = plan.threads;
        let worker_format = req.format;

        let worker = std::thread::spawn(move || -> Result<FinishExportRes, String> {
            let started_at = Instant::now();
            let mut sink = sink;
            let mut frames_written = 0usize;
            let expected_len = (w as usize) * (h as usize) * 4;
            let batch_cap = worker_threads.clamp(4, 16);
            let mut batch: Vec<Vec<u8>> = Vec::with_capacity(batch_cap);

            let flush_batch = |batch: &mut Vec<Vec<u8>>,
                               sink: &mut VideoSink,
                               written: &mut usize|
             -> Result<(), String> {
                if batch.is_empty() {
                    return Ok(());
                }
                let drained: Vec<Vec<u8>> = batch.drain(..).collect();
                let n = drained.len();
                if worker_format == ExportFormat::AlphaPngZip {
                    sink.push_rgba_batch_alpha(drained, &engine.pool)?;
                } else {
                    let yuvs: Result<Vec<Vec<u8>>, String> = if engine.gpu.is_some() {
                        drained
                            .iter()
                            .map(|rgba| engine.rgba_to_yuv420p(rgba, w, h))
                            .collect()
                    } else {
                        Ok(engine.pool.install(|| {
                            drained
                                .par_iter()
                                .map(|rgba| crate::renderer::rgba_to_yuv420p_cpu(rgba, w, h))
                                .collect()
                        }))
                    };
                    sink.push_yuv_batch(yuvs?, &engine.pool)?;
                }
                *written += n;
                Ok(())
            };

            while let Ok(frame) = rx.recv() {
                if worker_cancel.load(Ordering::Relaxed) {
                    return Err("cancelled".to_string());
                }
                if frame.len() != expected_len {
                    return Err(format!(
                        "Frame size mismatch: got {}, expected {}",
                        frame.len(),
                        expected_len
                    ));
                }
                batch.push(frame);
                while batch.len() < batch_cap {
                    match rx.try_recv() {
                        Ok(more) => {
                            if more.len() == expected_len {
                                batch.push(more);
                            }
                        }
                        Err(_) => break,
                    }
                }
                flush_batch(&mut batch, &mut sink, &mut frames_written)?;
            }

            if worker_cancel.load(Ordering::Relaxed) {
                return Err("cancelled".to_string());
            }
            flush_batch(&mut batch, &mut sink, &mut frames_written)?;
            sink.finish(&engine.pool)?;

            let meta = std::fs::metadata(&worker_out)
                .map_err(|e| format!("Cannot read output metadata: {e}"))?;
            Ok(FinishExportRes {
                out_path: worker_out.to_string_lossy().to_string(),
                size_bytes: meta.len(),
                elapsed_ms: started_at.elapsed().as_millis(),
                frames_written,
                encoder_label: worker_label,
                gpu_active,
                threads: worker_threads,
            })
        });

        state
            .raw_pipelines
            .lock()
            .map_err(|_| "Pipeline lock poisoned".to_string())?
            .insert(
                session_id.clone(),
                RawPipelineHandle {
                    tx: Some(tx),
                    worker: Some(worker),
                    frames_queued,
                    out_path,
                },
            );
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

/// Zero-copy binary IPC endpoint: receives raw RGBA `Uint8Array` bytes directly without base64 or JSON.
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

    let (tx, queued_counter) = {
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
        (tx, Arc::clone(&pipe.frames_queued))
    };

    tokio::task::spawn_blocking(move || {
        tx.send(bytes)
            .map_err(|_| "Export worker stopped unexpectedly".to_string())?;
        Ok(queued_counter.fetch_add(1, Ordering::Relaxed) + 1)
    })
    .await
    .map_err(|e| format!("Send task error: {e}"))?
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
            let res = sink.push_rgba_batch_alpha(rendered_rgba, &sess.engine.pool);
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
            let res = sink.push_rgba_batch_alpha(rgba_list, &sess.engine.pool);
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
