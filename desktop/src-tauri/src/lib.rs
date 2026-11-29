mod compute;
mod encoder;
mod export;
mod gpu;
mod renderer;

use export::{
    begin_export_session, cancel_export_session, default_export_dir, finish_export_session,
    get_system_compute_info, push_native_frames_batch, push_raw_frame, push_rgba_frames_batch,
    resolve_compute_plan, AppState,
};

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_opener::init())
        .manage(AppState::new())
        .invoke_handler(tauri::generate_handler![
            get_system_compute_info,
            resolve_compute_plan,
            default_export_dir,
            begin_export_session,
            push_raw_frame,
            push_native_frames_batch,
            push_rgba_frames_batch,
            finish_export_session,
            cancel_export_session
        ])
        .run(tauri::generate_context!())
        .expect("error while running Telemetry Studio");
}

#[cfg(test)]
mod tests {
    use super::*;
    use compute::{detect_system_compute, resolve_plan, ComputeSelection};
    use encoder::{ExportFormat, VideoSink};
    use renderer::{NativeFrameSpec, RenderEngine, WidgetLayerSpec};

    #[test]
    fn compute_detection_and_presets_work() {
        let info = detect_system_compute();
        assert!(info.logical_threads >= 1);
        assert!(info.physical_cores >= 1);
        assert!(!info.presets.is_empty());
        assert!(info.presets.iter().any(|p| p.id == "auto" && p.recommended));

        let plan = resolve_plan(
            &info,
            &ComputeSelection {
                profile: "auto".to_string(),
                custom_threads: None,
                force_gpu: None,
            },
        );
        assert!(plan.threads >= 1);
    }

    #[test]
    fn native_render_and_mp4_encode_e2e() {
        let info = detect_system_compute();
        let engine = RenderEngine::new(2, true, Vec::new()).expect("RenderEngine init");
        let w = 320u32;
        let h = 180u32;
        let scene_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 320 180"><rect width="320" height="180" fill="#18254a"/></svg>"##;
        let pm = engine.rasterize_svg(scene_svg, w, h).expect("scene rasterize");
        let mut backdrop = vec![0u8; (w * h * 4) as usize];
        renderer::premul_to_straight(pm.data(), &mut backdrop);

        let spec = NativeFrameSpec {
            index: 0,
            layers: vec![WidgetLayerSpec {
                x: 20,
                y: 20,
                w: 120,
                h: 60,
                op: 1.0,
                bg: "glass".to_string(),
                bgc: "#0b0d12".to_string(),
                bga: 0.45,
                rad: 12.0,
                blur: 6.0,
                ac: "#8ab4ff".to_string(),
                shadow: true,
                svg: r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 120 60"><rect x="10" y="10" width="100" height="40" rx="8" fill="#8ab4ff"/></svg>"##.to_string(),
                canvas_png_b64: None,
            }],
            video_frame_rgba_b64: None,
            video_frame_w: None,
            video_frame_h: None,
        };

        let out_mp4 = std::env::temp_dir().join("telemetry_studio_test.mp4");
        let _ = std::fs::remove_file(&out_mp4);

        let (mut sink, _label) = VideoSink::open(
            ExportFormat::Mp4H264,
            out_mp4.clone(),
            w,
            h,
            30,
            2,
            engine.gpu.is_some(),
            &info,
        )
        .expect("VideoSink::open MP4");

        for _ in 0..4 {
            let rgba = engine
                .render_frame_native(w, h, &backdrop, &spec)
                .expect("render_frame_native");
            assert_eq!(rgba.len(), (w * h * 4) as usize);
            let yuv = engine
                .rgba_to_yuv420p(&rgba, w, h)
                .expect("rgba_to_yuv420p");
            sink.push_yuv_batch(vec![yuv], &engine.pool)
                .expect("push_yuv_batch");
        }
        sink.finish(&engine.pool).expect("finish MP4");

        let meta = std::fs::metadata(&out_mp4).expect("MP4 output exists");
        assert!(meta.len() > 256);
        let _ = std::fs::remove_file(&out_mp4);
    }

    #[test]
    fn alpha_png_zip_encode_e2e() {
        let info = detect_system_compute();
        let engine = RenderEngine::new(2, false, Vec::new()).expect("RenderEngine CPU");
        let w = 64u32;
        let h = 64u32;
        let out_zip = std::env::temp_dir().join("telemetry_studio_test_alpha.zip");
        let _ = std::fs::remove_file(&out_zip);

        let (mut sink, _label) = VideoSink::open(
            ExportFormat::AlphaPngZip,
            out_zip.clone(),
            w,
            h,
            30,
            2,
            false,
            &info,
        )
        .expect("VideoSink::open AlphaZip");

        let frame = vec![255u8; (w * h * 4) as usize];
        sink.push_rgba_batch_alpha(vec![frame.clone(), frame], &engine.pool)
            .expect("push_rgba_batch_alpha");
        sink.finish(&engine.pool).expect("finish ZIP");

        let meta = std::fs::metadata(&out_zip).expect("ZIP output exists");
        assert!(meta.len() > 100);
        let _ = std::fs::remove_file(&out_zip);
    }
}
