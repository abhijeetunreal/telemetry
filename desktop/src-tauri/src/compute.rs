use serde::{Deserialize, Serialize};
use sysinfo::System;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GpuAdapterInfo {
    pub name: String,
    pub vendor: String,
    pub backend: String,
    pub device_type: String,
    pub is_hardware: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ComputePresetOption {
    pub id: String,
    pub label: String,
    pub description: String,
    pub threads: usize,
    pub use_gpu: bool,
    pub recommended: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SystemComputeInfo {
    pub os: String,
    pub arch: String,
    pub cpu_brand: String,
    pub physical_cores: usize,
    pub logical_threads: usize,
    pub total_memory_mb: u64,
    pub available_memory_mb: u64,
    pub gpu: Option<GpuAdapterInfo>,
    pub all_gpus: Vec<GpuAdapterInfo>,
    pub ffmpeg_available: bool,
    pub hw_encoders: Vec<String>,
    pub best_profile_id: String,
    pub best_encoder_label: String,
    pub presets: Vec<ComputePresetOption>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ComputeSelection {
    pub profile: String,
    pub custom_threads: Option<usize>,
    pub force_gpu: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResolvedComputePlan {
    pub profile: String,
    pub label: String,
    pub threads: usize,
    pub use_gpu: bool,
    pub gpu_name: Option<String>,
    pub gpu_backend: Option<String>,
    pub encoder_backend: String,
}

fn vendor_name(id: u32) -> String {
    match id {
        0x10DE => "NVIDIA".to_string(),
        0x1002 | 0x1022 => "AMD".to_string(),
        0x8086 => "Intel".to_string(),
        0x106B => "Apple".to_string(),
        0x5143 => "Qualcomm".to_string(),
        0x13B5 => "ARM".to_string(),
        0x1414 => "Microsoft".to_string(),
        0x10005 | 0x1AE0 => "Google".to_string(),
        other => format!("0x{:04X}", other),
    }
}

fn device_type_rank(dt: wgpu::DeviceType) -> u8 {
    match dt {
        wgpu::DeviceType::DiscreteGpu => 4,
        wgpu::DeviceType::IntegratedGpu => 3,
        wgpu::DeviceType::VirtualGpu => 2,
        wgpu::DeviceType::Other => 1,
        wgpu::DeviceType::Cpu => 0,
    }
}

fn device_type_str(dt: wgpu::DeviceType) -> &'static str {
    match dt {
        wgpu::DeviceType::DiscreteGpu => "Discrete GPU",
        wgpu::DeviceType::IntegratedGpu => "Integrated GPU",
        wgpu::DeviceType::VirtualGpu => "Virtual GPU",
        wgpu::DeviceType::Cpu => "Software / CPU",
        wgpu::DeviceType::Other => "GPU",
    }
}

fn backend_str(b: wgpu::Backend) -> &'static str {
    match b {
        wgpu::Backend::Dx12 => "DirectX 12",
        wgpu::Backend::Vulkan => "Vulkan",
        wgpu::Backend::Metal => "Metal",
        wgpu::Backend::Gl => "OpenGL",
        wgpu::Backend::BrowserWebGpu => "WebGPU",
        wgpu::Backend::Noop => "None",
    }
}

fn backend_rank(b: wgpu::Backend) -> u8 {
    match b {
        wgpu::Backend::Metal => 5,
        wgpu::Backend::Dx12 => 4,
        wgpu::Backend::Vulkan => 3,
        wgpu::Backend::Gl => 1,
        _ => 0,
    }
}

pub fn probe_gpus() -> Vec<GpuAdapterInfo> {
    let instance = wgpu::Instance::default();

    let raw_adapters = pollster::block_on(instance.enumerate_adapters(wgpu::Backends::all()));
    let mut adapters: Vec<(u8, u8, GpuAdapterInfo)> = raw_adapters
        .into_iter()
        .map(|adapter| {
            let info = adapter.get_info();
            let is_hw = matches!(
                info.device_type,
                wgpu::DeviceType::DiscreteGpu | wgpu::DeviceType::IntegratedGpu
            );
            let rank_dt = device_type_rank(info.device_type);
            let rank_bk = backend_rank(info.backend);
            (
                rank_dt,
                rank_bk,
                GpuAdapterInfo {
                    name: info.name,
                    vendor: vendor_name(info.vendor),
                    backend: backend_str(info.backend).to_string(),
                    device_type: device_type_str(info.device_type).to_string(),
                    is_hardware: is_hw,
                },
            )
        })
        .collect();

    adapters.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)));

    // Deduplicate by GPU name keeping highest-ranked backend
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    for (_, _, g) in adapters {
        if seen.insert(g.name.clone()) {
            out.push(g);
        }
    }
    out
}

#[cfg(not(any(target_os = "ios", target_os = "android")))]
pub fn probe_ffmpeg_encoders() -> (bool, Vec<String>) {
    use std::process::Command;
    let Ok(out) = Command::new("ffmpeg")
        .args(["-hide_banner", "-encoders"])
        .output()
    else {
        return (false, Vec::new());
    };
    if !out.status.success() {
        return (false, Vec::new());
    }
    let stdout = String::from_utf8_lossy(&out.stdout);
    let candidates = [
        "h264_nvenc",
        "hevc_nvenc",
        "h264_amf",
        "h264_qsv",
        "h264_videotoolbox",
        "h264_vaapi",
        "libx264",
        "libvpx-vp9",
    ];
    let mut found = Vec::new();
    for c in candidates {
        if stdout.contains(c) {
            found.push(c.to_string());
        }
    }
    (true, found)
}

#[cfg(any(target_os = "ios", target_os = "android"))]
pub fn probe_ffmpeg_encoders() -> (bool, Vec<String>) {
    (false, Vec::new())
}

pub fn detect_system_compute() -> SystemComputeInfo {
    let logical_threads = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1);

    let (cpu_brand, total_memory_mb, available_memory_mb, sys_threads) =
        if let Ok(mut sys) = System::new_all() {
            sys.refresh_all();
            let brand = sys
                .cpus()
                .first()
                .map(|c| c.brand().trim().to_string())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| format!("{} CPU", std::env::consts::ARCH));
            (
                brand,
                sys.total_memory() / (1024 * 1024),
                sys.available_memory() / (1024 * 1024),
                sys.cpus().len().max(1),
            )
        } else {
            (
                format!("{} CPU", std::env::consts::ARCH),
                0,
                0,
                logical_threads,
            )
        };

    let logical_threads = logical_threads.max(sys_threads);
    let physical_cores = System::physical_core_count().unwrap_or(logical_threads);

    let all_gpus = probe_gpus();
    let best_gpu = all_gpus.iter().find(|g| g.is_hardware).cloned().or_else(|| all_gpus.first().cloned());
    let has_hw_gpu = best_gpu.as_ref().map(|g| g.is_hardware).unwrap_or(false);

    let (ffmpeg_available, hw_encoders) = probe_ffmpeg_encoders();

    #[cfg(target_os = "windows")]
    let mf_hw = has_hw_gpu && crate::mf_encoder::has_hardware_h264_mft();
    #[cfg(not(target_os = "windows"))]
    let mf_hw = false;

    let best_encoder_label = if let Some(hw) = hw_encoders.iter().find(|e| {
        matches!(
            e.as_str(),
            "h264_nvenc" | "h264_videotoolbox" | "h264_amf" | "h264_qsv" | "h264_vaapi"
        )
    }) {
        format!("Hardware GPU ({})", hw)
    } else if mf_hw {
        let vendor = best_gpu
            .as_ref()
            .filter(|g| g.is_hardware)
            .map(|g| g.vendor.as_str())
            .unwrap_or("GPU");
        format!("Hardware GPU ({vendor} Media Foundation H.264)")
    } else if ffmpeg_available && hw_encoders.iter().any(|e| e == "libx264") {
        "Native Multi-Core (x264)".to_string()
    } else {
        "Built-in Rust H.264 + GPU Compute".to_string()
    };

    let turbo_threads = logical_threads.max(1);
    let auto_threads = if logical_threads > 4 {
        logical_threads - 1
    } else {
        logical_threads
    };
    let high_threads = ((logical_threads as f64) * 0.75).round().max(1.0) as usize;
    let balanced_threads = (logical_threads / 2).max(1);
    let eco_threads = (logical_threads / 4).max(1).min(2.max(logical_threads / 4));

    let best_profile_id = if has_hw_gpu && logical_threads >= 4 {
        "auto".to_string()
    } else if has_hw_gpu {
        "turbo".to_string()
    } else {
        "cpu_only".to_string()
    };

    let gpu_tag = best_gpu
        .as_ref()
        .filter(|g| g.is_hardware)
        .map(|g| format!("{} ({})", g.name, g.backend))
        .unwrap_or_else(|| "CPU Compute".to_string());

    let presets = vec![
        ComputePresetOption {
            id: "auto".to_string(),
            label: format!(
                "Auto · Best ({} + {} threads)",
                if has_hw_gpu { "GPU" } else { "CPU" },
                auto_threads
            ),
            description: format!("Recommended for this device: {} with {} worker threads", gpu_tag, auto_threads),
            threads: auto_threads,
            use_gpu: has_hw_gpu,
            recommended: true,
        },
        ComputePresetOption {
            id: "turbo".to_string(),
            label: format!(
                "Maximum · {} + {} threads (100%)",
                if has_hw_gpu { "GPU" } else { "CPU" },
                turbo_threads
            ),
            description: "Unlocks 100% of CPU threads and full GPU acceleration for fastest exports".to_string(),
            threads: turbo_threads,
            use_gpu: has_hw_gpu,
            recommended: false,
        },
        ComputePresetOption {
            id: "high".to_string(),
            label: format!(
                "High · {} + {} threads (75%)",
                if has_hw_gpu { "GPU" } else { "CPU" },
                high_threads
            ),
            description: "Fast exports while leaving headroom for other apps".to_string(),
            threads: high_threads,
            use_gpu: has_hw_gpu,
            recommended: false,
        },
        ComputePresetOption {
            id: "balanced".to_string(),
            label: format!("Balanced · {} threads (50%)", balanced_threads),
            description: "Moderate CPU & thermal usage".to_string(),
            threads: balanced_threads,
            use_gpu: has_hw_gpu,
            recommended: false,
        },
        ComputePresetOption {
            id: "eco".to_string(),
            label: format!("Eco · {} threads (Quiet)", eco_threads),
            description: "Low fan noise and battery-friendly background export".to_string(),
            threads: eco_threads,
            use_gpu: false,
            recommended: false,
        },
        ComputePresetOption {
            id: "cpu_only".to_string(),
            label: format!("CPU Only · {} threads (No GPU)", turbo_threads),
            description: "Pure multi-core Rust CPU rendering without GPU shaders".to_string(),
            threads: turbo_threads,
            use_gpu: false,
            recommended: false,
        },
    ];

    SystemComputeInfo {
        os: std::env::consts::OS.to_string(),
        arch: std::env::consts::ARCH.to_string(),
        cpu_brand,
        physical_cores,
        logical_threads,
        total_memory_mb,
        available_memory_mb,
        gpu: best_gpu,
        all_gpus,
        ffmpeg_available,
        hw_encoders,
        best_profile_id,
        best_encoder_label,
        presets,
    }
}

pub fn resolve_plan(sys: &SystemComputeInfo, sel: &ComputeSelection) -> ResolvedComputePlan {
    let preset = sys
        .presets
        .iter()
        .find(|p| p.id == sel.profile)
        .or_else(|| sys.presets.first());

    let (base_threads, base_gpu, label) = if let Some(p) = preset {
        (p.threads, p.use_gpu, p.label.clone())
    } else {
        (sys.logical_threads.max(1), false, "Default".to_string())
    };

    let threads = sel
        .custom_threads
        .map(|t| t.clamp(1, sys.logical_threads.max(1)))
        .unwrap_or(base_threads);
    let has_hw_gpu = sys.gpu.as_ref().map(|g| g.is_hardware).unwrap_or(false);
    let use_gpu = sel.force_gpu.unwrap_or(base_gpu) && has_hw_gpu;

    ResolvedComputePlan {
        profile: sel.profile.clone(),
        label,
        threads,
        use_gpu,
        gpu_name: if use_gpu {
            sys.gpu.as_ref().map(|g| g.name.clone())
        } else {
            None
        },
        gpu_backend: if use_gpu {
            sys.gpu.as_ref().map(|g| g.backend.clone())
        } else {
            None
        },
        encoder_backend: sys.best_encoder_label.clone(),
    }
}
