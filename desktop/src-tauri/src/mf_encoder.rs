#![cfg(target_os = "windows")]

use std::path::PathBuf;
use std::sync::mpsc::{sync_channel, SyncSender};
use std::thread::JoinHandle;
use windows::core::HSTRING;
use windows::Win32::Foundation::RPC_E_CHANGED_MODE;
use windows::Win32::Media::MediaFoundation::{
    IMFAttributes, IMFSample, IMFSinkWriter, MFCreateAttributes, MFCreateMediaType,
    MFCreateMemoryBuffer, MFCreateSample, MFCreateSinkWriterFromURL, MFMediaType_Video,
    MFShutdown, MFStartup, MFTEnumEx, MFVideoFormat_H264, MFVideoFormat_IYUV,
    MFVideoInterlace_Progressive, MFT_CATEGORY_VIDEO_ENCODER, MFT_ENUM_FLAG_HARDWARE,
    MFT_REGISTER_TYPE_INFO, MF_MT_AVG_BITRATE, MF_MT_FRAME_RATE, MF_MT_FRAME_SIZE,
    MF_MT_INTERLACE_MODE, MF_MT_MAJOR_TYPE, MF_MT_PIXEL_ASPECT_RATIO, MF_MT_SAMPLE_SIZE,
    MF_MT_SUBTYPE, MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, MF_SINK_WRITER_DISABLE_THROTTLING,
    MF_VERSION,
};
use windows::Win32::System::Com::{CoInitializeEx, CoTaskMemFree, CoUninitialize, COINIT_MULTITHREADED};

struct ComGuard {
    should_uninit: bool,
}

impl ComGuard {
    fn init_mta() -> Result<Self, String> {
        let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        if hr == RPC_E_CHANGED_MODE {
            return Ok(Self {
                should_uninit: false,
            });
        }
        if hr.is_err() {
            return Err(format!("COM init failed: 0x{:08X}", hr.0 as u32));
        }
        Ok(Self {
            should_uninit: true,
        })
    }
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.should_uninit {
            unsafe { CoUninitialize() };
        }
    }
}

struct MfGuard;

impl MfGuard {
    fn startup() -> Result<Self, String> {
        unsafe { MFStartup(MF_VERSION, 0) }
            .map_err(|e| format!("MFStartup failed: {e}"))?;
        Ok(Self)
    }
}

impl Drop for MfGuard {
    fn drop(&mut self) {
        let _ = unsafe { MFShutdown() };
    }
}

/// Checks whether at least one hardware-accelerated H.264 Media Foundation encoder MFT is installed
/// (e.g., NVIDIA NVENC, AMD AMF, or Intel QuickSync).
pub fn has_hardware_h264_mft() -> bool {
    let Ok(_com) = ComGuard::init_mta() else {
        return false;
    };
    let Ok(_mf) = MfGuard::startup() else {
        return false;
    };

    let out_info = MFT_REGISTER_TYPE_INFO {
        guidMajorType: MFMediaType_Video,
        guidSubtype: MFVideoFormat_H264,
    };

    let mut activates = std::ptr::null_mut();
    let mut count: u32 = 0;

    let res = unsafe {
        MFTEnumEx(
            MFT_CATEGORY_VIDEO_ENCODER,
            MFT_ENUM_FLAG_HARDWARE,
            None,
            Some(&out_info),
            &mut activates,
            &mut count,
        )
    };

    if !activates.is_null() {
        unsafe {
            let slice = std::slice::from_raw_parts_mut(activates, count as usize);
            for slot in slice {
                drop(slot.take());
            }
            CoTaskMemFree(Some(activates as *const _));
        }
    }

    res.is_ok() && count > 0
}

#[inline]
fn pack_u32_pair(hi: u32, lo: u32) -> u64 {
    ((hi as u64) << 32) | (lo as u64)
}

/// Dedicated background Media Foundation Hardware H.264 encoder + MP4 writer.
/// COM / IMFSinkWriter lives exclusively on a single dedicated OS thread so hardware encoding
/// and disk flushing overlap 100% with frame rendering and GPU color conversion.
pub struct MfH264Sink {
    tx: Option<SyncSender<Vec<u8>>>,
    worker: Option<JoinHandle<Result<(), String>>>,
}

impl MfH264Sink {
    pub fn open(
        out_path: PathBuf,
        width: u32,
        height: u32,
        fps: u32,
        bitrate_bps: u32,
    ) -> Result<Self, String> {
        let w = (width & !1).max(2);
        let h = (height & !1).max(2);
        let fps = fps.max(1);
        let expected_iyuv = (w as usize) * (h as usize) * 3 / 2;

        let (init_tx, init_rx) = sync_channel::<Result<(), String>>(1);
        let (frame_tx, frame_rx) = sync_channel::<Vec<u8>>(8);
        let worker_path = out_path.clone();

        let worker = std::thread::spawn(move || -> Result<(), String> {
            let _com = match ComGuard::init_mta() {
                Ok(g) => g,
                Err(e) => {
                    let _ = init_tx.send(Err(e.clone()));
                    return Err(e);
                }
            };
            let _mf = match MfGuard::startup() {
                Ok(g) => g,
                Err(e) => {
                    let _ = init_tx.send(Err(e.clone()));
                    return Err(e);
                }
            };

            let setup = (|| -> Result<(IMFSinkWriter, u32), String> {
                let mut attrs: Option<IMFAttributes> = None;
                unsafe { MFCreateAttributes(&mut attrs, 2) }
                    .map_err(|e| format!("MFCreateAttributes failed: {e}"))?;
                let attrs = attrs.ok_or_else(|| "Missing MF attributes".to_string())?;
                unsafe {
                    let _ = attrs.SetUINT32(&MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, 1);
                    let _ = attrs.SetUINT32(&MF_SINK_WRITER_DISABLE_THROTTLING, 1);
                }

                let url = HSTRING::from(worker_path.to_string_lossy().as_ref());
                let writer = unsafe { MFCreateSinkWriterFromURL(&url, None, &attrs) }
                    .map_err(|e| format!("MFCreateSinkWriterFromURL failed: {e}"))?;

                let out_type = unsafe { MFCreateMediaType() }
                    .map_err(|e| format!("MFCreateMediaType (out) failed: {e}"))?;
                unsafe {
                    out_type
                        .SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)
                        .map_err(|e| format!("MF out major type: {e}"))?;
                    out_type
                        .SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_H264)
                        .map_err(|e| format!("MF out subtype: {e}"))?;
                    out_type
                        .SetUINT32(&MF_MT_AVG_BITRATE, bitrate_bps)
                        .map_err(|e| format!("MF out bitrate: {e}"))?;
                    out_type
                        .SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)
                        .map_err(|e| format!("MF out interlace: {e}"))?;
                    out_type
                        .SetUINT64(&MF_MT_FRAME_SIZE, pack_u32_pair(w, h))
                        .map_err(|e| format!("MF out frame size: {e}"))?;
                    out_type
                        .SetUINT64(&MF_MT_FRAME_RATE, pack_u32_pair(fps, 1))
                        .map_err(|e| format!("MF out frame rate: {e}"))?;
                    out_type
                        .SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pack_u32_pair(1, 1))
                        .map_err(|e| format!("MF out PAR: {e}"))?;
                }

                let stream_idx = unsafe { writer.AddStream(&out_type) }
                    .map_err(|e| format!("MF AddStream failed: {e}"))?;

                let in_type = unsafe { MFCreateMediaType() }
                    .map_err(|e| format!("MFCreateMediaType (in) failed: {e}"))?;
                unsafe {
                    in_type
                        .SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)
                        .map_err(|e| format!("MF in major type: {e}"))?;
                    in_type
                        .SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_IYUV)
                        .map_err(|e| format!("MF in subtype: {e}"))?;
                    in_type
                        .SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)
                        .map_err(|e| format!("MF in interlace: {e}"))?;
                    in_type
                        .SetUINT64(&MF_MT_FRAME_SIZE, pack_u32_pair(w, h))
                        .map_err(|e| format!("MF in frame size: {e}"))?;
                    in_type
                        .SetUINT64(&MF_MT_FRAME_RATE, pack_u32_pair(fps, 1))
                        .map_err(|e| format!("MF in frame rate: {e}"))?;
                    in_type
                        .SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pack_u32_pair(1, 1))
                        .map_err(|e| format!("MF in PAR: {e}"))?;
                    let _ = in_type.SetUINT32(&MF_MT_SAMPLE_SIZE, expected_iyuv as u32);
                }

                unsafe { writer.SetInputMediaType(stream_idx, &in_type, None) }
                    .map_err(|e| format!("MF SetInputMediaType failed: {e}"))?;
                unsafe { writer.BeginWriting() }
                    .map_err(|e| format!("MF BeginWriting failed: {e}"))?;

                Ok((writer, stream_idx))
            })();

            let (writer, stream_idx) = match setup {
                Ok(v) => {
                    let _ = init_tx.send(Ok(()));
                    v
                }
                Err(e) => {
                    let _ = init_tx.send(Err(e.clone()));
                    return Err(e);
                }
            };

            // Media Foundation timestamps are in 100-nanosecond units (10_000_000 / sec)
            let frame_duration_hns = 10_000_000i64 / (fps as i64);
            let mut frame_index: i64 = 0;

            while let Ok(yuv) = frame_rx.recv() {
                if yuv.len() < expected_iyuv {
                    return Err(format!(
                        "MF IYUV size mismatch: got {}, expected {}",
                        yuv.len(),
                        expected_iyuv
                    ));
                }

                let buf = unsafe { MFCreateMemoryBuffer(expected_iyuv as u32) }
                    .map_err(|e| format!("MFCreateMemoryBuffer failed: {e}"))?;

                let mut ptr: *mut u8 = std::ptr::null_mut();
                unsafe { buf.Lock(&mut ptr, None, None) }
                    .map_err(|e| format!("MF buffer lock failed: {e}"))?;
                unsafe {
                    std::ptr::copy_nonoverlapping(yuv.as_ptr(), ptr, expected_iyuv);
                    let _ = buf.Unlock();
                    buf.SetCurrentLength(expected_iyuv as u32)
                        .map_err(|e| format!("MF SetCurrentLength failed: {e}"))?;
                }

                let sample: IMFSample = unsafe { MFCreateSample() }
                    .map_err(|e| format!("MFCreateSample failed: {e}"))?;
                let pts = (frame_index * 10_000_000i64) / (fps as i64);
                unsafe {
                    sample
                        .AddBuffer(&buf)
                        .map_err(|e| format!("MF AddBuffer failed: {e}"))?;
                    sample
                        .SetSampleTime(pts)
                        .map_err(|e| format!("MF SetSampleTime failed: {e}"))?;
                    sample
                        .SetSampleDuration(frame_duration_hns)
                        .map_err(|e| format!("MF SetSampleDuration failed: {e}"))?;
                    writer
                        .WriteSample(stream_idx, &sample)
                        .map_err(|e| format!("MF WriteSample failed: {e}"))?;
                }
                frame_index += 1;
            }

            unsafe { writer.Finalize() }.map_err(|e| format!("MF Finalize failed: {e}"))?;
            Ok(())
        });

        match init_rx.recv() {
            Ok(Ok(())) => Ok(Self {
                tx: Some(frame_tx),
                worker: Some(worker),
            }),
            Ok(Err(e)) => {
                let _ = worker.join();
                let _ = std::fs::remove_file(&out_path);
                Err(e)
            }
            Err(_) => {
                let _ = worker.join();
                let _ = std::fs::remove_file(&out_path);
                Err("MF encoder worker exited before init".to_string())
            }
        }
    }

    pub fn push_yuv_batch(&mut self, yuvs: Vec<Vec<u8>>) -> Result<(), String> {
        let tx = self
            .tx
            .as_ref()
            .ok_or_else(|| "MF sink already closed".to_string())?;
        for yuv in yuvs {
            tx.send(yuv)
                .map_err(|_| "MF hardware encoder thread stopped".to_string())?;
        }
        Ok(())
    }

    pub fn finish(mut self) -> Result<(), String> {
        drop(self.tx.take());
        if let Some(worker) = self.worker.take() {
            worker
                .join()
                .map_err(|_| "MF hardware encoder thread panicked".to_string())??;
        }
        Ok(())
    }
}
