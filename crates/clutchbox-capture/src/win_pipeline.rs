use crate::annexb::contains_h264_idr;
use crate::scaling::{compute_scaling_rects, PixelRect};
use crate::{CaptureCounters, CaptureHandle, CaptureInfo, CaptureOptions, MonitorInfo};
use anyhow::{anyhow, bail, Context, Result};
use clutchbox_core::config::{CaptureSourceMode, ScalingMode};
use clutchbox_core::events::GameKind;
use clutchbox_core::ring_buffer::{RamRingBuffer, VideoPacket};
use std::collections::HashSet;
use std::ffi::c_void;
use std::mem::{size_of, ManuallyDrop};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tracing::{debug, info, warn};
use windows::core::{Interface, GUID, HRESULT, PWSTR, VARIANT};
use windows::Graphics::Capture::{
    Direct3D11CaptureFramePool, GraphicsCaptureItem, GraphicsCaptureSession,
};
use windows::Graphics::DirectX::Direct3D11::IDirect3DDevice;
use windows::Graphics::DirectX::DirectXPixelFormat;
use windows::Graphics::SizeInt32;
use windows::Win32::Foundation::{CloseHandle, BOOL, HMODULE, HWND, LPARAM, RECT};
use windows::Win32::Graphics::Direct3D::{
    D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_UNKNOWN, D3D_FEATURE_LEVEL_11_0,
    D3D_FEATURE_LEVEL_11_1,
};
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Multithread, ID3D11Texture2D,
    ID3D11VideoContext, ID3D11VideoDevice, ID3D11VideoProcessor, ID3D11VideoProcessorEnumerator,
    ID3D11VideoProcessorInputView, ID3D11VideoProcessorOutputView, D3D11_BIND_RENDER_TARGET,
    D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_CREATE_DEVICE_VIDEO_SUPPORT, D3D11_SDK_VERSION,
    D3D11_TEX2D_VPIV, D3D11_TEX2D_VPOV, D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT,
    D3D11_VIDEO_COLOR, D3D11_VIDEO_COLOR_0, D3D11_VIDEO_COLOR_RGBA,
    D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE, D3D11_VIDEO_PROCESSOR_CONTENT_DESC,
    D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC, D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0,
    D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC, D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0,
    D3D11_VIDEO_PROCESSOR_STREAM, D3D11_VIDEO_USAGE_PLAYBACK_NORMAL,
    D3D11_VPIV_DIMENSION_TEXTURE2D, D3D11_VPOV_DIMENSION_TEXTURE2D,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT_NV12, DXGI_RATIONAL, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, IDXGIAdapter, IDXGIDevice, IDXGIFactory1, IDXGIOutput, IDXGIOutput1,
    IDXGIOutputDuplication, IDXGIResource, DXGI_ERROR_ACCESS_LOST, DXGI_ERROR_WAIT_TIMEOUT,
    DXGI_OUTDUPL_FRAME_INFO,
};
use windows::Win32::Media::MediaFoundation::{
    ICodecAPI, IMFActivate, IMFDXGIDeviceManager, IMFMediaEventGenerator, IMFMediaType, IMFSample,
    IMFTransform, MFCreateDXGIDeviceManager, MFCreateDXGISurfaceBuffer, MFCreateMediaType,
    MFCreateMemoryBuffer, MFCreateSample, MFMediaType_Video, MFShutdown, MFStartup, MFTEnumEx,
    MFVideoFormat_H264, MFVideoFormat_NV12, MFVideoInterlace_Progressive,
    MFSampleExtension_CleanPoint, MFT_CATEGORY_VIDEO_ENCODER, MFT_ENUM_FLAG_HARDWARE,
    MFT_ENUM_FLAG_SORTANDFILTER, MFT_ENUM_FLAG_SYNCMFT, MFT_FRIENDLY_NAME_Attribute,
    MFT_MESSAGE_COMMAND_DRAIN, MFT_MESSAGE_NOTIFY_BEGIN_STREAMING,
    MFT_MESSAGE_NOTIFY_END_OF_STREAM, MFT_MESSAGE_NOTIFY_START_OF_STREAM,
    MFT_MESSAGE_SET_D3D_MANAGER, MFT_OUTPUT_DATA_BUFFER, MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES,
    MFT_OUTPUT_STREAM_PROVIDES_SAMPLES, MFT_REGISTER_TYPE_INFO, MF_MT_AVG_BITRATE,
    MF_MT_FRAME_RATE, MF_MT_FRAME_SIZE, MF_MT_INTERLACE_MODE, MF_MT_MAJOR_TYPE,
    MF_MT_MPEG2_PROFILE, MF_MT_MPEG_SEQUENCE_HEADER, MF_MT_PIXEL_ASPECT_RATIO, MF_MT_SUBTYPE,
    MFSTARTUP_NOSOCKET, MF_TRANSFORM_ASYNC, MF_TRANSFORM_ASYNC_UNLOCK, MF_VERSION,
    MEDIA_EVENT_GENERATOR_GET_EVENT_FLAGS,
};
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::WinRT::Direct3D11::{
    CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess,
};
use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;
use windows::Win32::System::WinRT::{RoInitialize, RoUninitialize, RO_INIT_MULTITHREADED};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetWindowRect, GetWindowThreadProcessId, IsWindowVisible,
};

const NV12_POOL_SIZE: usize = 8;

// Standard Microsoft Media Foundation HRESULT / event / CodecAPI constants (mferror.h / mfobjects.h / codecapi.h).
const MF_E_NO_EVENTS_AVAILABLE: HRESULT = HRESULT(0xC00D3E8C_u32 as i32);
const MF_E_TRANSFORM_STREAM_CHANGE: HRESULT = HRESULT(0xC00D6D61_u32 as i32);
const MF_E_TRANSFORM_NEED_MORE_INPUT: HRESULT = HRESULT(0xC00D6D72_u32 as i32);
const ME_TRANSFORM_NEED_INPUT: u32 = 600;
const ME_TRANSFORM_HAVE_OUTPUT: u32 = 601;
const MF_EVENT_FLAG_NO_WAIT_VAL: u32 = 1;
const H264_PROFILE_HIGH: u32 = 100;

const CODECAPI_RATE_CONTROL_MODE: GUID = GUID::from_u128(0x1c0608e9_370c_4710_8a58_cb6181c802df);
const CODECAPI_MEAN_BITRATE: GUID = GUID::from_u128(0xf7222374_2144_4815_b550_a37f8e12ee52);
const CODECAPI_GOP_SIZE: GUID = GUID::from_u128(0x95f31b26_95a4_41aa_9303_246a7fc6eef1);
const CODECAPI_LOW_LATENCY_MODE: GUID = GUID::from_u128(0x9c27891a_ed7a_40e1_88e8_b22727a024ee);
const CODECAPI_DEFAULT_B_PICTURE_COUNT: GUID =
    GUID::from_u128(0x8d390aac_dc5c_4200_b57f_814d04babab2);

pub fn list_monitors() -> Vec<MonitorInfo> {
    let mut monitors = Vec::new();
    unsafe {
        let Ok(factory) = CreateDXGIFactory1::<IDXGIFactory1>() else {
            return monitors;
        };
        let mut global_idx = 0u32;
        let mut adapter_idx = 0u32;
        while let Ok(adapter) = factory.EnumAdapters(adapter_idx) {
            let mut output_idx = 0u32;
            while let Ok(output) = adapter.EnumOutputs(output_idx) {
                if let Ok(desc) = output.GetDesc() {
                    let end = desc
                        .DeviceName
                        .iter()
                        .position(|&c| c == 0)
                        .unwrap_or(desc.DeviceName.len());
                    let name = String::from_utf16_lossy(&desc.DeviceName[..end]);
                    let coords = desc.DesktopCoordinates;
                    let width = (coords.right - coords.left).max(0) as u32;
                    let height = (coords.bottom - coords.top).max(0) as u32;
                    let is_primary = coords.left == 0 && coords.top == 0;
                    monitors.push(MonitorInfo {
                        index: global_idx,
                        name,
                        width,
                        height,
                        is_primary,
                    });
                    global_idx += 1;
                }
                output_idx += 1;
            }
            adapter_idx += 1;
        }
    }
    monitors
}

pub fn start(
    options: CaptureOptions,
    ring_buffer: Arc<Mutex<RamRingBuffer>>,
    clock_start: Instant,
) -> Result<CaptureHandle> {
    let stop_flag = Arc::new(AtomicBool::new(false));
    let counters = Arc::new(CaptureCounters::default());
    let (init_tx, init_rx) = std::sync::mpsc::sync_channel::<Result<CaptureInfo>>(1);

    let thread_stop = Arc::clone(&stop_flag);
    let thread_counters = Arc::clone(&counters);

    let join_handle = std::thread::Builder::new()
        .name("clutchbox-capture".into())
        .spawn(move || {
            let ro_ok = unsafe { RoInitialize(RO_INIT_MULTITHREADED).is_ok() };
            let mf_ok = unsafe { MFStartup(MF_VERSION, MFSTARTUP_NOSOCKET).is_ok() };

            if !mf_ok {
                let _ = init_tx.send(Err(anyhow!("MFStartup failed")));
                if ro_ok {
                    unsafe { RoUninitialize() };
                }
                return;
            }

            match Pipeline::init(&options, &ring_buffer) {
                Ok(mut pipeline) => {
                    let info = pipeline.info.clone();
                    let _ = init_tx.send(Ok(info));
                    pipeline.run_loop(
                        &options,
                        &ring_buffer,
                        clock_start,
                        &thread_stop,
                        &thread_counters,
                    );
                    pipeline.shutdown(&ring_buffer, clock_start, &thread_counters);
                }
                Err(err) => {
                    let _ = init_tx.send(Err(err));
                }
            }

            unsafe {
                let _ = MFShutdown();
                if ro_ok {
                    RoUninitialize();
                }
            }
        })
        .context("failed to spawn clutchbox-capture thread")?;

    let info = init_rx
        .recv()
        .map_err(|_| anyhow!("capture thread terminated during initialization"))??;

    Ok(CaptureHandle {
        stop_flag,
        join_handle: Some(join_handle),
        info,
        counters,
    })
}

struct VideoScaler {
    src_w: u32,
    src_h: u32,
    vp_enum: ID3D11VideoProcessorEnumerator,
    vp: ID3D11VideoProcessor,
    nv12_textures: Vec<ID3D11Texture2D>,
    nv12_views: Vec<ID3D11VideoProcessorOutputView>,
}

impl VideoScaler {
    unsafe fn new(
        device: &ID3D11Device,
        video_device: &ID3D11VideoDevice,
        video_context: &ID3D11VideoContext,
        src_w: u32,
        src_h: u32,
        dst_w: u32,
        dst_h: u32,
        fps: u32,
        scaling: ScalingMode,
    ) -> Result<Self> {
        let content_desc = D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
            InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
            InputFrameRate: DXGI_RATIONAL {
                Numerator: fps,
                Denominator: 1,
            },
            InputWidth: src_w,
            InputHeight: src_h,
            OutputFrameRate: DXGI_RATIONAL {
                Numerator: fps,
                Denominator: 1,
            },
            OutputWidth: dst_w,
            OutputHeight: dst_h,
            Usage: D3D11_VIDEO_USAGE_PLAYBACK_NORMAL,
        };

        let vp_enum = video_device
            .CreateVideoProcessorEnumerator(&content_desc)
            .context("CreateVideoProcessorEnumerator failed")?;
        let vp = video_device
            .CreateVideoProcessor(&vp_enum, 0)
            .context("CreateVideoProcessor failed")?;

        let (src_rect, dst_rect) = compute_scaling_rects(src_w, src_h, dst_w, dst_h, scaling);
        let win_src = to_win_rect(src_rect);
        let win_dst = to_win_rect(dst_rect);
        let win_target = RECT {
            left: 0,
            top: 0,
            right: dst_w as i32,
            bottom: dst_h as i32,
        };

        video_context.VideoProcessorSetStreamFrameFormat(
            &vp,
            0,
            D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
        );
        video_context.VideoProcessorSetStreamSourceRect(&vp, 0, true, Some(&win_src));
        video_context.VideoProcessorSetStreamDestRect(&vp, 0, true, Some(&win_dst));
        video_context.VideoProcessorSetOutputTargetRect(&vp, true, Some(&win_target));

        let black = D3D11_VIDEO_COLOR {
            Anonymous: D3D11_VIDEO_COLOR_0 {
                RGBA: D3D11_VIDEO_COLOR_RGBA {
                    R: 0.0,
                    G: 0.0,
                    B: 0.0,
                    A: 1.0,
                },
            },
        };
        video_context.VideoProcessorSetOutputBackgroundColor(&vp, false, &black);

        let tex_desc = D3D11_TEXTURE2D_DESC {
            Width: dst_w,
            Height: dst_h,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_NV12,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: D3D11_BIND_RENDER_TARGET.0 as u32,
            CPUAccessFlags: 0,
            MiscFlags: 0,
        };

        let pov_desc = D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
            ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D,
            Anonymous: D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0 {
                Texture2D: D3D11_TEX2D_VPOV { MipSlice: 0 },
            },
        };

        let mut nv12_textures = Vec::with_capacity(NV12_POOL_SIZE);
        let mut nv12_views = Vec::with_capacity(NV12_POOL_SIZE);

        for _ in 0..NV12_POOL_SIZE {
            let mut tex_opt = None;
            device
                .CreateTexture2D(&tex_desc, None, Some(&mut tex_opt))
                .context("CreateTexture2D(NV12) failed")?;
            let tex = tex_opt.ok_or_else(|| anyhow!("CreateTexture2D returned None"))?;

            let mut pov_opt = None;
            video_device
                .CreateVideoProcessorOutputView(&tex, &vp_enum, &pov_desc, Some(&mut pov_opt))
                .context("CreateVideoProcessorOutputView failed")?;
            let pov = pov_opt.ok_or_else(|| anyhow!("CreateVideoProcessorOutputView returned None"))?;

            nv12_textures.push(tex);
            nv12_views.push(pov);
        }

        info!(
            src_w,
            src_h,
            dst_w,
            dst_h,
            ?scaling,
            src_rect = ?(src_rect.left, src_rect.top, src_rect.right, src_rect.bottom),
            dst_rect = ?(dst_rect.left, dst_rect.top, dst_rect.right, dst_rect.bottom),
            "Configured GPU D3D11VideoProcessor"
        );

        Ok(Self {
            src_w,
            src_h,
            vp_enum,
            vp,
            nv12_textures,
            nv12_views,
        })
    }

    unsafe fn blit_to_slot(
        &self,
        video_device: &ID3D11VideoDevice,
        video_context: &ID3D11VideoContext,
        src_tex: &ID3D11Texture2D,
        slot: usize,
        frame_idx: u32,
    ) -> Result<&ID3D11Texture2D> {
        let piv_desc = D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC {
            FourCC: 0,
            ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D,
            Anonymous: D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0 {
                Texture2D: D3D11_TEX2D_VPIV {
                    MipSlice: 0,
                    ArraySlice: 0,
                },
            },
        };

        let mut piv_opt: Option<ID3D11VideoProcessorInputView> = None;
        video_device
            .CreateVideoProcessorInputView(src_tex, &self.vp_enum, &piv_desc, Some(&mut piv_opt))
            .context("CreateVideoProcessorInputView failed")?;

        let mut streams = [D3D11_VIDEO_PROCESSOR_STREAM {
            Enable: true.into(),
            pInputSurface: ManuallyDrop::new(piv_opt),
            ..Default::default()
        }];

        let res = video_context.VideoProcessorBlt(&self.vp, &self.nv12_views[slot], frame_idx, &streams);
        ManuallyDrop::drop(&mut streams[0].pInputSurface);
        res.context("VideoProcessorBlt failed")?;

        Ok(&self.nv12_textures[slot])
    }
}

struct MfH264Encoder {
    mft: IMFTransform,
    event_gen: Option<IMFMediaEventGenerator>,
    mft_provides_samples: bool,
    output_buf_size: u32,
    need_input_credits: u32,
    _device_manager: IMFDXGIDeviceManager,
    info: CaptureInfo,
}

impl MfH264Encoder {
    unsafe fn new(
        device: &ID3D11Device,
        options: &CaptureOptions,
        ring_buffer: &Arc<Mutex<RamRingBuffer>>,
    ) -> Result<Self> {
        let mut reset_token = 0u32;
        let mut dm_opt: Option<IMFDXGIDeviceManager> = None;
        MFCreateDXGIDeviceManager(&mut reset_token, &mut dm_opt)
            .context("MFCreateDXGIDeviceManager failed")?;
        let device_manager = dm_opt.ok_or_else(|| anyhow!("MFCreateDXGIDeviceManager returned None"))?;
        device_manager
            .ResetDevice(device, reset_token)
            .context("IMFDXGIDeviceManager::ResetDevice failed")?;

        let (mft, encoder_name, hardware_accelerated) = activate_h264_encoder()?;

        let is_async = mft
            .GetAttributes()
            .and_then(|a| a.GetUINT32(&MF_TRANSFORM_ASYNC))
            .unwrap_or(0)
            != 0;
        if is_async {
            if let Ok(attrs) = mft.GetAttributes() {
                attrs
                    .SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1)
                    .context("failed to unlock async hardware MFT")?;
            }
        }

        // Bind D3D11 DXGI device manager so encoding stays zero-copy on GPU.
        if let Err(err) = mft.ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, device_manager.as_raw() as usize) {
            warn!(?err, encoder = %encoder_name, "MFT_MESSAGE_SET_D3D_MANAGER rejected; continuing with driver default");
        }

        // Configure output type (H.264) FIRST.
        let out_type: IMFMediaType = MFCreateMediaType()?;
        out_type.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        out_type.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_H264)?;
        out_type.SetUINT32(&MF_MT_AVG_BITRATE, options.bitrate_bps)?;
        out_type.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
        out_type.SetUINT64(&MF_MT_FRAME_SIZE, pack_u64(options.width, options.height))?;
        out_type.SetUINT64(&MF_MT_FRAME_RATE, pack_u64(options.fps, 1))?;
        out_type.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pack_u64(1, 1))?;
        let _ = out_type.SetUINT32(&MF_MT_MPEG2_PROFILE, H264_PROFILE_HIGH);
        mft.SetOutputType(0, &out_type, 0)
            .context("MFT SetOutputType(H.264) failed")?;

        // Configure input type (NV12) SECOND.
        let in_type: IMFMediaType = MFCreateMediaType()?;
        in_type.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        in_type.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12)?;
        in_type.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
        in_type.SetUINT64(&MF_MT_FRAME_SIZE, pack_u64(options.width, options.height))?;
        in_type.SetUINT64(&MF_MT_FRAME_RATE, pack_u64(options.fps, 1))?;
        in_type.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pack_u64(1, 1))?;
        mft.SetInputType(0, &in_type, 0)
            .context("MFT SetInputType(NV12) failed")?;

        // Best-effort ICodecAPI tuning (CBR + GOP interval + low latency + disable B-frames).
        if let Ok(codec_api) = mft.cast::<ICodecAPI>() {
            let gop_frames = options.fps.saturating_mul(options.keyframe_interval_secs.max(1));
            let v_cbr = VARIANT::from(0u32); // eAVEncCommonRateControlMode_CBR = 0
            let _ = codec_api.SetValue(&CODECAPI_RATE_CONTROL_MODE, &v_cbr);
            let v_bitrate = VARIANT::from(options.bitrate_bps);
            let _ = codec_api.SetValue(&CODECAPI_MEAN_BITRATE, &v_bitrate);
            let v_gop = VARIANT::from(gop_frames);
            let _ = codec_api.SetValue(&CODECAPI_GOP_SIZE, &v_gop);
            let v_lowlat = VARIANT::from(true);
            let _ = codec_api.SetValue(&CODECAPI_LOW_LATENCY_MODE, &v_lowlat);
            let v_bframes = VARIANT::from(0u32);
            let _ = codec_api.SetValue(&CODECAPI_DEFAULT_B_PICTURE_COUNT, &v_bframes);
        }

        if let Ok(curr_out) = mft.GetOutputCurrentType(0) {
            cache_mft_sequence_header(&curr_out, ring_buffer);
        }

        let out_info = mft.GetOutputStreamInfo(0)?;
        let provide_mask = (MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0
            | MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES.0) as u32;
        let mft_provides_samples = (out_info.dwFlags & provide_mask) != 0;
        let output_buf_size = out_info.cbSize.max(1024 * 1024);

        mft.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
        mft.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;

        let event_gen = if is_async {
            Some(mft.cast::<IMFMediaEventGenerator>().context("async MFT missing IMFMediaEventGenerator")?)
        } else {
            None
        };

        info!(
            encoder = %encoder_name,
            hardware_accelerated,
            is_async,
            mft_provides_samples,
            width = options.width,
            height = options.height,
            fps = options.fps,
            bitrate_mbps = format!("{:.1}", f64::from(options.bitrate_bps) / 1_000_000.0),
            "Media Foundation H.264 encoder initialized"
        );

        Ok(Self {
            mft,
            event_gen,
            mft_provides_samples,
            output_buf_size,
            need_input_credits: 0,
            _device_manager: device_manager,
            info: CaptureInfo {
                encoder_name,
                codec_name: "H.264".into(),
                hardware_accelerated,
            },
        })
    }

    unsafe fn submit_nv12_frame(
        &mut self,
        nv12_tex: &ID3D11Texture2D,
        pts_100ns: i64,
        dur_100ns: i64,
        ring_buffer: &Arc<Mutex<RamRingBuffer>>,
        clock_start: Instant,
        counters: &CaptureCounters,
    ) -> Result<()> {
        if self.event_gen.is_some() {
            // Drain any pending async MFT events first.
            self.poll_async_events(ring_buffer, clock_start, counters)?;

            // Poll non-blockingly for an METransformNeedInput token up to 25ms.
            let wait_deadline = Instant::now() + Duration::from_millis(25);
            while self.need_input_credits == 0 && Instant::now() < wait_deadline {
                std::thread::sleep(Duration::from_millis(1));
                self.poll_async_events(ring_buffer, clock_start, counters)?;
            }
            if self.need_input_credits == 0 {
                debug!("Encoder busy; dropping one input frame to keep live pacing");
                return Ok(());
            }
        }

        let surface_buf = MFCreateDXGISurfaceBuffer(&ID3D11Texture2D::IID, nv12_tex, 0, false)
            .context("MFCreateDXGISurfaceBuffer failed")?;
        let sample: IMFSample = MFCreateSample()?;
        sample.AddBuffer(&surface_buf)?;
        sample.SetSampleTime(pts_100ns)?;
        sample.SetSampleDuration(dur_100ns)?;

        self.mft.ProcessInput(0, &sample, 0)?;

        if self.event_gen.is_some() {
            self.need_input_credits = self.need_input_credits.saturating_sub(1);
            self.poll_async_events(ring_buffer, clock_start, counters)?;
        } else {
            self.drain_sync_outputs(ring_buffer, clock_start, counters)?;
        }

        Ok(())
    }

    unsafe fn poll_async_events(
        &mut self,
        ring_buffer: &Arc<Mutex<RamRingBuffer>>,
        clock_start: Instant,
        counters: &CaptureCounters,
    ) -> Result<()> {
        let Some(event_gen) = self.event_gen.clone() else {
            return Ok(());
        };

        let flags = MEDIA_EVENT_GENERATOR_GET_EVENT_FLAGS(MF_EVENT_FLAG_NO_WAIT_VAL);

        loop {
            match event_gen.GetEvent(flags) {
                Ok(ev) => {
                    let ev_type = ev.GetType().unwrap_or(0);
                    match ev_type {
                        ME_TRANSFORM_NEED_INPUT => {
                            self.need_input_credits = self.need_input_credits.saturating_add(1);
                        }
                        ME_TRANSFORM_HAVE_OUTPUT => {
                            // Per MF Async MFT contract, MF_E_TRANSFORM_STREAM_CHANGE requires an
                            // immediate follow-up ProcessOutput call without waiting for another event.
                            for _ in 0..4 {
                                match self.read_one_output(ring_buffer, clock_start, counters) {
                                    Ok(ReadOutputStatus::StreamChanged) => continue,
                                    Ok(
                                        ReadOutputStatus::Sample | ReadOutputStatus::NeedMoreInput,
                                    ) => break,
                                    Err(err) => {
                                        debug!(?err, "Async MFT read_one_output failed");
                                        break;
                                    }
                                }
                            }
                        }
                        _ => {}
                    }
                }
                Err(err) if err.code() == MF_E_NO_EVENTS_AVAILABLE => break,
                Err(err) => {
                    debug!(?err, "IMFMediaEventGenerator::GetEvent returned error");
                    break;
                }
            }
        }
        Ok(())
    }

    unsafe fn drain_sync_outputs(
        &mut self,
        ring_buffer: &Arc<Mutex<RamRingBuffer>>,
        clock_start: Instant,
        counters: &CaptureCounters,
    ) -> Result<()> {
        loop {
            match self.read_one_output(ring_buffer, clock_start, counters) {
                Ok(ReadOutputStatus::Sample | ReadOutputStatus::StreamChanged) => continue,
                Ok(ReadOutputStatus::NeedMoreInput) => break,
                Err(err) => return Err(err),
            }
        }
        Ok(())
    }

    unsafe fn read_one_output(
        &mut self,
        ring_buffer: &Arc<Mutex<RamRingBuffer>>,
        clock_start: Instant,
        counters: &CaptureCounters,
    ) -> Result<ReadOutputStatus> {
        let prealloc_sample = if self.mft_provides_samples {
            None
        } else {
            let s = MFCreateSample()?;
            let buf = MFCreateMemoryBuffer(self.output_buf_size)?;
            s.AddBuffer(&buf)?;
            Some(s)
        };

        let mut out_bufs = [MFT_OUTPUT_DATA_BUFFER {
            dwStreamID: 0,
            pSample: ManuallyDrop::new(prealloc_sample),
            dwStatus: 0,
            pEvents: ManuallyDrop::new(None),
        }];
        let mut status = 0u32;

        let res = self.mft.ProcessOutput(0, &mut out_bufs, &mut status);
        let sample_opt = ManuallyDrop::into_inner(std::ptr::read(&out_bufs[0].pSample));
        let _events_opt = ManuallyDrop::into_inner(std::ptr::read(&out_bufs[0].pEvents));

        match res {
            Ok(()) => {
                if let Some(sample) = sample_opt {
                    let clean_point = sample.GetUINT32(&MFSampleExtension_CleanPoint).unwrap_or(0) != 0;
                    let pts_us = sample
                        .GetSampleTime()
                        .map(|t| (t.max(0) / 10) as u64)
                        .unwrap_or_else(|_| clock_start.elapsed().as_micros() as u64);

                    let contig = sample.ConvertToContiguousBuffer()?;
                    let mut ptr: *mut u8 = std::ptr::null_mut();
                    let mut cur_len: u32 = 0;
                    contig.Lock(&mut ptr, None, Some(&mut cur_len))?;
                    let payload = if !ptr.is_null() && cur_len > 0 {
                        std::slice::from_raw_parts(ptr, cur_len as usize).to_vec()
                    } else {
                        Vec::new()
                    };
                    let _ = contig.Unlock();

                    if !payload.is_empty() {
                        let is_keyframe = clean_point || contains_h264_idr(&payload);
                        counters.packets_encoded.fetch_add(1, Ordering::Relaxed);
                        if is_keyframe {
                            counters.keyframes_encoded.fetch_add(1, Ordering::Relaxed);
                        }
                        let mut rb = ring_buffer.lock().expect("ring buffer lock poisoned");
                        rb.push_video(VideoPacket {
                            pts_us,
                            dts_us: pts_us,
                            is_keyframe,
                            payload,
                        });
                    }
                }
                Ok(ReadOutputStatus::Sample)
            }
            Err(err) if err.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
                debug!("H.264 MFT signaled MF_E_TRANSFORM_STREAM_CHANGE; renegotiating output type");
                let new_type = self
                    .mft
                    .GetOutputAvailableType(0, 0)
                    .context("MFT GetOutputAvailableType after stream change failed")?;
                self.mft
                    .SetOutputType(0, &new_type, 0)
                    .context("MFT SetOutputType after stream change failed")?;
                let out_info = self.mft.GetOutputStreamInfo(0)?;
                let provide_mask = (MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0
                    | MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES.0) as u32;
                self.mft_provides_samples = (out_info.dwFlags & provide_mask) != 0;
                self.output_buf_size = out_info.cbSize.max(1024 * 1024);
                cache_mft_sequence_header(&new_type, ring_buffer);
                Ok(ReadOutputStatus::StreamChanged)
            }
            Err(err) if err.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => {
                Ok(ReadOutputStatus::NeedMoreInput)
            }
            Err(err) => {
                debug!(?err, "MFT ProcessOutput returned non-fatal status");
                Ok(ReadOutputStatus::NeedMoreInput)
            }
        }
    }

    unsafe fn shutdown(
        &mut self,
        ring_buffer: &Arc<Mutex<RamRingBuffer>>,
        clock_start: Instant,
        counters: &CaptureCounters,
    ) {
        let _ = self.mft.ProcessMessage(MFT_MESSAGE_NOTIFY_END_OF_STREAM, 0);
        let _ = self.mft.ProcessMessage(MFT_MESSAGE_COMMAND_DRAIN, 0);

        let deadline = Instant::now() + Duration::from_millis(100);
        let mut drained = 0usize;
        while drained < 32 && Instant::now() < deadline {
            if self.event_gen.is_some() {
                let prev_packets = counters.packets_encoded.load(Ordering::Relaxed);
                let _ = self.poll_async_events(ring_buffer, clock_start, counters);
                if counters.packets_encoded.load(Ordering::Relaxed) > prev_packets {
                    drained += 1;
                    continue;
                }
                match self.read_one_output(ring_buffer, clock_start, counters) {
                    Ok(ReadOutputStatus::StreamChanged) => continue,
                    Ok(ReadOutputStatus::Sample) => {
                        drained += 1;
                    }
                    _ => {
                        std::thread::sleep(Duration::from_millis(5));
                    }
                }
            } else {
                match self.read_one_output(ring_buffer, clock_start, counters) {
                    Ok(ReadOutputStatus::StreamChanged) => continue,
                    Ok(ReadOutputStatus::Sample) => {
                        drained += 1;
                    }
                    _ => break,
                }
            }
        }
    }
}

enum ReadOutputStatus {
    Sample,
    StreamChanged,
    NeedMoreInput,
}

unsafe fn cache_mft_sequence_header(
    media_type: &IMFMediaType,
    ring_buffer: &Arc<Mutex<RamRingBuffer>>,
) {
    let Ok(blob_len) = media_type.GetBlobSize(&MF_MT_MPEG_SEQUENCE_HEADER) else {
        return;
    };
    if blob_len == 0 {
        return;
    }
    let mut blob = vec![0u8; blob_len as usize];
    let mut actual_len = blob_len;
    if media_type
        .GetBlob(&MF_MT_MPEG_SEQUENCE_HEADER, &mut blob, Some(&mut actual_len))
        .is_err()
    {
        return;
    }
    blob.truncate(actual_len as usize);
    if let Some((sps, pps)) = crate::annexb::extract_h264_sps_pps([blob.as_slice()]) {
        debug!(
            sps_len = sps.len(),
            pps_len = pps.len(),
            "Cached out-of-band H.264 SPS/PPS from MFT sequence header"
        );
        let mut rb = ring_buffer.lock().expect("ring buffer lock poisoned");
        rb.cache_sps_pps(sps, pps);
    }
}

struct WgcWindowCapturer {
    hwnd: HWND,
    winrt_device: IDirect3DDevice,
    _item: GraphicsCaptureItem,
    frame_pool: Direct3D11CaptureFramePool,
    session: GraphicsCaptureSession,
    last_size: SizeInt32,
}

impl WgcWindowCapturer {
    unsafe fn try_init(dxgi_device: &IDXGIDevice, game: GameKind) -> Result<Self> {
        let exe_name = match game {
            GameKind::Cs2 => "cs2.exe",
            GameKind::Lol => "League of Legends.exe",
        };
        let hwnd = find_game_window(exe_name)?;

        let inspectable = CreateDirect3D11DeviceFromDXGIDevice(dxgi_device)
            .context("CreateDirect3D11DeviceFromDXGIDevice failed")?;
        let winrt_device: IDirect3DDevice = inspectable
            .cast()
            .context("failed to cast WinRT IDirect3DDevice")?;

        let interop = windows::core::factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()
            .context("IGraphicsCaptureItemInterop factory failed")?;
        let item: GraphicsCaptureItem = interop
            .CreateForWindow(hwnd)
            .context("IGraphicsCaptureItemInterop::CreateForWindow failed")?;

        let item_size = item.Size().context("GraphicsCaptureItem::Size failed")?;
        let init_size = SizeInt32 {
            Width: item_size.Width.max(1),
            Height: item_size.Height.max(1),
        };

        let frame_pool = Direct3D11CaptureFramePool::CreateFreeThreaded(
            &winrt_device,
            DirectXPixelFormat::B8G8R8A8UIntNormalized,
            2,
            init_size,
        )
        .context("Direct3D11CaptureFramePool::CreateFreeThreaded failed")?;

        let session = frame_pool
            .CreateCaptureSession(&item)
            .context("Direct3D11CaptureFramePool::CreateCaptureSession failed")?;

        let _ = session.SetIsBorderRequired(false);
        let _ = session.SetIsCursorCaptureEnabled(true);
        session
            .StartCapture()
            .context("GraphicsCaptureSession::StartCapture failed")?;

        Ok(Self {
            hwnd,
            winrt_device,
            _item: item,
            frame_pool,
            session,
            last_size: init_size,
        })
    }
}

impl Drop for WgcWindowCapturer {
    fn drop(&mut self) {
        let _ = self.session.Close();
        let _ = self.frame_pool.Close();
    }
}

struct WindowSearch {
    pids: HashSet<u32>,
    best_hwnd: Option<HWND>,
    best_area: i64,
}

unsafe extern "system" fn enum_window_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
    let search = &mut *(lparam.0 as *mut WindowSearch);
    if !IsWindowVisible(hwnd).as_bool() {
        return BOOL(1);
    }

    let mut pid: u32 = 0;
    GetWindowThreadProcessId(hwnd, Some(&mut pid));
    if !search.pids.contains(&pid) {
        return BOOL(1);
    }

    let mut rect = RECT::default();
    if GetWindowRect(hwnd, &mut rect).is_ok() {
        let w = i64::from(rect.right - rect.left);
        let h = i64::from(rect.bottom - rect.top);
        if w >= 200 && h >= 200 {
            let area = w * h;
            if area > search.best_area {
                search.best_area = area;
                search.best_hwnd = Some(hwnd);
            }
        }
    }

    BOOL(1)
}

unsafe fn find_game_window(target_exe: &str) -> Result<HWND> {
    let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0)
        .context("CreateToolhelp32Snapshot failed")?;
    let mut entry = PROCESSENTRY32W {
        dwSize: size_of::<PROCESSENTRY32W>() as u32,
        ..Default::default()
    };

    let mut pids = HashSet::new();
    if Process32FirstW(snap, &mut entry).is_ok() {
        loop {
            let end = entry
                .szExeFile
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(entry.szExeFile.len());
            let exe = String::from_utf16_lossy(&entry.szExeFile[..end]);
            if exe.eq_ignore_ascii_case(target_exe) {
                pids.insert(entry.th32ProcessID);
            }
            if Process32NextW(snap, &mut entry).is_err() {
                break;
            }
        }
    }
    let _ = CloseHandle(snap);

    if pids.is_empty() {
        bail!("target process '{target_exe}' not running");
    }

    let mut search = WindowSearch {
        pids,
        best_hwnd: None,
        best_area: 0,
    };
    let _ = EnumWindows(
        Some(enum_window_proc),
        LPARAM((&mut search as *mut WindowSearch) as isize),
    );

    search
        .best_hwnd
        .ok_or_else(|| anyhow!("no visible top-level window found for '{target_exe}'"))
}

unsafe fn create_d3d11_and_duplication(
    options: &CaptureOptions,
) -> Result<(
    ID3D11Device,
    ID3D11DeviceContext,
    IDXGIDevice,
    IDXGIOutput1,
    Option<IDXGIOutputDuplication>,
    u32,
    u32,
)> {
    let factory = CreateDXGIFactory1::<IDXGIFactory1>().context("CreateDXGIFactory1 failed")?;

    let mut first_match: Option<(u32, IDXGIAdapter, IDXGIOutput)> = None;
    let mut target_match: Option<(u32, IDXGIAdapter, IDXGIOutput)> = None;

    let mut global_idx = 0u32;
    let mut adapter_idx = 0u32;
    while let Ok(adapter) = factory.EnumAdapters(adapter_idx) {
        let mut output_idx = 0u32;
        while let Ok(output) = adapter.EnumOutputs(output_idx) {
            if output.GetDesc().is_ok() {
                if first_match.is_none() {
                    first_match = Some((adapter_idx, adapter.clone(), output.clone()));
                }
                if global_idx == options.monitor_index {
                    target_match = Some((adapter_idx, adapter.clone(), output.clone()));
                    break;
                }
                global_idx += 1;
            }
            output_idx += 1;
        }
        if target_match.is_some() {
            break;
        }
        adapter_idx += 1;
    }

    let (chosen_adapter_idx, chosen_adapter, output) = match target_match {
        Some(m) => m,
        None => {
            if options.monitor_index != 0 {
                warn!(
                    monitor_index = options.monitor_index,
                    "Configured DXGI monitor_index out of range; falling back to monitor 0"
                );
            }
            first_match.ok_or_else(|| anyhow!("failed to open DXGI monitor #0"))?
        }
    };

    let feature_levels = [D3D_FEATURE_LEVEL_11_1, D3D_FEATURE_LEVEL_11_0];
    let mut device_opt: Option<ID3D11Device> = None;
    let mut context_opt: Option<ID3D11DeviceContext> = None;

    let (adapter_param, driver_type) = if chosen_adapter_idx > 0 {
        (Some(&chosen_adapter), D3D_DRIVER_TYPE_UNKNOWN)
    } else {
        (None, D3D_DRIVER_TYPE_HARDWARE)
    };

    D3D11CreateDevice(
        adapter_param,
        driver_type,
        HMODULE::default(),
        D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
        Some(&feature_levels),
        D3D11_SDK_VERSION,
        Some(&mut device_opt),
        None,
        Some(&mut context_opt),
    )
    .context("D3D11CreateDevice failed")?;

    let device = device_opt.ok_or_else(|| anyhow!("D3D11CreateDevice returned no device"))?;
    let context = context_opt.ok_or_else(|| anyhow!("D3D11CreateDevice returned no context"))?;

    if let Ok(mt) = device.cast::<ID3D11Multithread>() {
        let _ = mt.SetMultithreadProtected(true);
    }

    let dxgi_device: IDXGIDevice = device.cast()?;
    let output1: IDXGIOutput1 = output.cast()?;

    let out_desc = output1.GetDesc().ok();
    let fallback_w = out_desc
        .map(|d| (d.DesktopCoordinates.right - d.DesktopCoordinates.left).max(1) as u32)
        .unwrap_or(options.width.max(1));
    let fallback_h = out_desc
        .map(|d| (d.DesktopCoordinates.bottom - d.DesktopCoordinates.top).max(1) as u32)
        .unwrap_or(options.height.max(1));

    let prefer_wgc = is_prefer_wgc(options);

    // Never create DXGI desktop duplication in GameWindow privacy mode.
    let (dupl, src_w, src_h) = if prefer_wgc {
        (None, fallback_w, fallback_h)
    } else {
        match output1.DuplicateOutput(&device) {
            Ok(dupl) => {
                let dupl_desc = dupl.GetDesc();
                (
                    Some(dupl),
                    dupl_desc.ModeDesc.Width.max(1),
                    dupl_desc.ModeDesc.Height.max(1),
                )
            }
            Err(err) => {
                return Err(err).context("IDXGIOutput1::DuplicateOutput failed");
            }
        }
    };

    Ok((device, context, dxgi_device, output1, dupl, src_w, src_h))
}

fn is_prefer_wgc(options: &CaptureOptions) -> bool {
    options.capture_mode == CaptureSourceMode::GameWindow && options.target_game.is_some()
}

enum CaptureFrameOutcome {
    Captured(usize),
    NoNewFrame,
    ResetAndWait,
}

struct Pipeline {
    device: ID3D11Device,
    dxgi_device: IDXGIDevice,
    video_device: ID3D11VideoDevice,
    video_context: ID3D11VideoContext,
    output1: IDXGIOutput1,
    dupl: Option<IDXGIOutputDuplication>,
    wgc: Option<WgcWindowCapturer>,
    last_wgc_retry: Instant,
    scaler: VideoScaler,
    encoder: MfH264Encoder,
    info: CaptureInfo,
}

impl Pipeline {
    fn init(options: &CaptureOptions, ring_buffer: &Arc<Mutex<RamRingBuffer>>) -> Result<Self> {
        unsafe {
            let (device, context, dxgi_device, output1, dupl, dxgi_w, dxgi_h) =
                create_d3d11_and_duplication(options)?;

            let video_device: ID3D11VideoDevice = device
                .cast()
                .context("GPU driver does not expose ID3D11VideoDevice")?;
            let video_context: ID3D11VideoContext = context
                .cast()
                .context("GPU driver does not expose ID3D11VideoContext")?;

            let prefer_wgc = is_prefer_wgc(options);
            let wgc = match (options.capture_mode, options.target_game) {
                (CaptureSourceMode::GameWindow, Some(game)) => {
                    match WgcWindowCapturer::try_init(&dxgi_device, game) {
                        Ok(cap) => {
                            info!(
                                ?game,
                                width = cap.last_size.Width,
                                height = cap.last_size.Height,
                                "WGC game-window capture active (Alt-Tab desktop hidden)"
                            );
                            Some(cap)
                        }
                        Err(err) => {
                            info!(
                                ?game,
                                ?err,
                                "Waiting for game window to appear for WGC private capture"
                            );
                            None
                        }
                    }
                }
                _ => None,
            };

            if !prefer_wgc && dupl.is_none() {
                bail!("DXGI Desktop Duplication could not be initialized");
            }

            let (src_w, src_h) = if let Some(ref w) = wgc {
                (w.last_size.Width.max(1) as u32, w.last_size.Height.max(1) as u32)
            } else {
                (dxgi_w, dxgi_h)
            };

            let scaler = VideoScaler::new(
                &device,
                &video_device,
                &video_context,
                src_w,
                src_h,
                options.width,
                options.height,
                options.fps,
                options.scaling,
            )?;

            let encoder = MfH264Encoder::new(&device, options, ring_buffer)?;
            let info = encoder.info.clone();

            Ok(Self {
                device,
                dxgi_device,
                video_device,
                video_context,
                output1,
                dupl,
                wgc,
                last_wgc_retry: Instant::now(),
                scaler,
                encoder,
                info,
            })
        }
    }

    fn run_loop(
        &mut self,
        options: &CaptureOptions,
        ring_buffer: &Arc<Mutex<RamRingBuffer>>,
        clock_start: Instant,
        stop_flag: &AtomicBool,
        counters: &CaptureCounters,
    ) {
        let frame_interval = Duration::from_secs_f64(1.0 / f64::from(options.fps.max(1)));
        let dur_100ns = (10_000_000i64) / i64::from(options.fps.max(1));
        let prefer_wgc = is_prefer_wgc(options);
        let mut frame_idx: u64 = 0;
        let mut last_valid_slot: Option<usize> = None;
        let mut next_frame_at = Instant::now();

        while !stop_flag.load(Ordering::Relaxed) {
            let now = Instant::now();
            if now < next_frame_at {
                let remaining = next_frame_at - now;
                if remaining > Duration::from_micros(500) {
                    std::thread::sleep(remaining);
                    continue;
                }
            }
            next_frame_at = (next_frame_at + frame_interval).max(Instant::now());

            let slot = (frame_idx as usize) % NV12_POOL_SIZE;

            let captured_outcome = unsafe {
                self.capture_one_frame(options, slot, frame_idx as u32, &mut last_valid_slot)
            };
            let active_slot = match captured_outcome {
                Ok(CaptureFrameOutcome::Captured(s)) => {
                    last_valid_slot = Some(s);
                    Some(s)
                }
                Ok(CaptureFrameOutcome::NoNewFrame) => last_valid_slot,
                Ok(CaptureFrameOutcome::ResetAndWait) => {
                    last_valid_slot = None;
                    None
                }
                Err(err) => {
                    if prefer_wgc {
                        warn!(
                            ?err,
                            "WGC capture error; resetting window capturer and waiting for re-attach (Alt-Tab privacy preserved)"
                        );
                        self.wgc = None;
                        self.last_wgc_retry = Instant::now();
                        last_valid_slot = None;
                        None
                    } else {
                        warn!(?err, "DXGI capture error; attempting duplication recovery");
                        if self.recover_duplication(options) {
                            last_valid_slot = None;
                        }
                        last_valid_slot
                    }
                }
            };

            if let Some(s) = active_slot {
                counters.frames_captured.fetch_add(1, Ordering::Relaxed);
                let pts_100ns = (clock_start.elapsed().as_nanos() / 100) as i64;
                let nv12_tex = &self.scaler.nv12_textures[s];
                unsafe {
                    if let Err(err) = self.encoder.submit_nv12_frame(
                        nv12_tex,
                        pts_100ns,
                        dur_100ns,
                        ring_buffer,
                        clock_start,
                        counters,
                    ) {
                        warn!(?err, "Encoder frame submit failed");
                    }
                }
                frame_idx = frame_idx.wrapping_add(1);
            }
        }
    }

    unsafe fn capture_one_frame(
        &mut self,
        options: &CaptureOptions,
        slot: usize,
        frame_idx: u32,
        last_valid_slot: &mut Option<usize>,
    ) -> Result<CaptureFrameOutcome> {
        let prefer_wgc = is_prefer_wgc(options);

        if prefer_wgc {
            if let Some(wgc) = self.wgc.as_mut() {
                let mut win_rect = RECT::default();
                if GetWindowRect(wgc.hwnd, &mut win_rect).is_err() {
                    warn!("Captured game window closed or recreated; waiting for WGC re-attach (Alt-Tab privacy preserved)");
                    self.wgc = None;
                    self.last_wgc_retry = Instant::now();
                    return Ok(CaptureFrameOutcome::ResetAndWait);
                }

                match wgc.frame_pool.TryGetNextFrame() {
                    Ok(frame) => {
                        let res = (|| -> Result<CaptureFrameOutcome> {
                            let content_size = frame.ContentSize()?;
                            if content_size.Width > 0
                                && content_size.Height > 0
                                && (content_size.Width != wgc.last_size.Width
                                    || content_size.Height != wgc.last_size.Height)
                            {
                                if let Err(err) = wgc.frame_pool.Recreate(
                                    &wgc.winrt_device,
                                    DirectXPixelFormat::B8G8R8A8UIntNormalized,
                                    2,
                                    content_size,
                                ) {
                                    debug!(?err, "WGC frame_pool.Recreate failed");
                                } else {
                                    wgc.last_size = content_size;
                                }
                            }

                            let surface = frame.Surface()?;
                            let access: IDirect3DDxgiInterfaceAccess = surface.cast()?;
                            let tex: ID3D11Texture2D = access.GetInterface()?;
                            let mut desc = D3D11_TEXTURE2D_DESC::default();
                            tex.GetDesc(&mut desc);

                            let src_w = content_size.Width.min(desc.Width as i32).max(1) as u32;
                            let src_h = content_size.Height.min(desc.Height as i32).max(1) as u32;

                            if src_w != self.scaler.src_w || src_h != self.scaler.src_h {
                                self.scaler = VideoScaler::new(
                                    &self.device,
                                    &self.video_device,
                                    &self.video_context,
                                    src_w,
                                    src_h,
                                    options.width,
                                    options.height,
                                    options.fps,
                                    options.scaling,
                                )?;
                                *last_valid_slot = None;
                            }

                            self.scaler.blit_to_slot(
                                &self.video_device,
                                &self.video_context,
                                &tex,
                                slot,
                                frame_idx,
                            )?;
                            Ok(CaptureFrameOutcome::Captured(slot))
                        })();
                        let _ = frame.Close();
                        return res;
                    }
                    Err(_) => {
                        return Ok(CaptureFrameOutcome::NoNewFrame);
                    }
                }
            }

            if self.last_wgc_retry.elapsed() >= Duration::from_secs(1) {
                self.last_wgc_retry = Instant::now();
                if let Some(game) = options.target_game {
                    if let Ok(cap) = WgcWindowCapturer::try_init(&self.dxgi_device, game) {
                        info!(
                            ?game,
                            width = cap.last_size.Width,
                            height = cap.last_size.Height,
                            "WGC game-window capture attached (Alt-Tab desktop hidden)"
                        );
                        self.wgc = Some(cap);
                    }
                }
            }
            return Ok(CaptureFrameOutcome::NoNewFrame);
        }

        let Some(dupl) = self.dupl.as_ref() else {
            bail!("duplication not initialized");
        };

        let mut frame_info = DXGI_OUTDUPL_FRAME_INFO::default();
        let mut resource_opt: Option<IDXGIResource> = None;

        match dupl.AcquireNextFrame(8, &mut frame_info, &mut resource_opt) {
            Ok(()) => {
                let blit_result = (|| -> Result<CaptureFrameOutcome> {
                    if let Some(res) = resource_opt {
                        let tex: ID3D11Texture2D = res.cast()?;
                        let mut desc = D3D11_TEXTURE2D_DESC::default();
                        tex.GetDesc(&mut desc);
                        if desc.Width != self.scaler.src_w || desc.Height != self.scaler.src_h {
                            self.scaler = VideoScaler::new(
                                &self.device,
                                &self.video_device,
                                &self.video_context,
                                desc.Width.max(1),
                                desc.Height.max(1),
                                options.width,
                                options.height,
                                options.fps,
                                options.scaling,
                            )?;
                            *last_valid_slot = None;
                        }
                        self.scaler.blit_to_slot(
                            &self.video_device,
                            &self.video_context,
                            &tex,
                            slot,
                            frame_idx,
                        )?;
                        return Ok(CaptureFrameOutcome::Captured(slot));
                    }
                    Ok(CaptureFrameOutcome::NoNewFrame)
                })();
                let _ = dupl.ReleaseFrame();
                blit_result
            }
            Err(err) if err.code() == DXGI_ERROR_WAIT_TIMEOUT => Ok(CaptureFrameOutcome::NoNewFrame),
            Err(err) if err.code() == DXGI_ERROR_ACCESS_LOST => {
                bail!("DXGI_ERROR_ACCESS_LOST (display mode / fullscreen switch)")
            }
            Err(err) => Err(err.into()),
        }
    }

    fn recover_duplication(&mut self, options: &CaptureOptions) -> bool {
        let mut scaler_recreated = false;
        self.dupl = None;
        std::thread::sleep(Duration::from_millis(80));
        unsafe {
            match self.output1.DuplicateOutput(&self.device) {
                Ok(dupl) => {
                    let desc = dupl.GetDesc();
                    let src_w = desc.ModeDesc.Width.max(1);
                    let src_h = desc.ModeDesc.Height.max(1);
                    if src_w != self.scaler.src_w || src_h != self.scaler.src_h {
                        if let Ok(new_scaler) = VideoScaler::new(
                            &self.device,
                            &self.video_device,
                            &self.video_context,
                            src_w,
                            src_h,
                            options.width,
                            options.height,
                            options.fps,
                            options.scaling,
                        ) {
                            self.scaler = new_scaler;
                            scaler_recreated = true;
                        }
                    }
                    self.dupl = Some(dupl);
                    info!(src_w, src_h, "Recovered DXGI desktop duplication");
                }
                Err(err) => {
                    debug!(?err, "DuplicateOutput retry failed; will retry on next tick");
                }
            }
        }
        scaler_recreated
    }

    fn shutdown(
        &mut self,
        ring_buffer: &Arc<Mutex<RamRingBuffer>>,
        clock_start: Instant,
        counters: &CaptureCounters,
    ) {
        unsafe {
            self.encoder.shutdown(ring_buffer, clock_start, counters);
        }
    }
}

unsafe fn activate_h264_encoder() -> Result<(IMFTransform, String, bool)> {
    let out_type = MFT_REGISTER_TYPE_INFO {
        guidMajorType: MFMediaType_Video,
        guidSubtype: MFVideoFormat_H264,
    };

    // 1. Prefer Hardware MFT (NVIDIA NVENC / AMD AMF / Intel QuickSync).
    if let Some((mft, name)) = try_enum_mft(
        MFT_ENUM_FLAG_HARDWARE | MFT_ENUM_FLAG_SORTANDFILTER,
        &out_type,
    ) {
        return Ok((mft, name, true));
    }

    // 2. Fallback to software H.264 MFT (e.g. headless VM / missing driver).
    warn!("No hardware H.264 MFT found; falling back to Windows software H.264 MFT");
    if let Some((mft, name)) = try_enum_mft(
        MFT_ENUM_FLAG_SYNCMFT | MFT_ENUM_FLAG_SORTANDFILTER,
        &out_type,
    ) {
        return Ok((mft, name, false));
    }

    bail!("no Windows Media Foundation H.264 video encoder found")
}

unsafe fn try_enum_mft(
    flags: windows::Win32::Media::MediaFoundation::MFT_ENUM_FLAG,
    out_type: &MFT_REGISTER_TYPE_INFO,
) -> Option<(IMFTransform, String)> {
    let mut activates_ptr: *mut Option<IMFActivate> = std::ptr::null_mut();
    let mut count: u32 = 0;

    if MFTEnumEx(
        MFT_CATEGORY_VIDEO_ENCODER,
        flags,
        None,
        Some(out_type),
        &mut activates_ptr,
        &mut count,
    )
    .is_err()
        || count == 0
        || activates_ptr.is_null()
    {
        return None;
    }

    let slice = std::slice::from_raw_parts_mut(activates_ptr, count as usize);
    let mut result = None;

    for slot in slice.iter_mut() {
        if let Some(activate) = slot.take() {
            if result.is_none() {
                let mut pwstr = PWSTR::null();
                let mut len = 0u32;
                let name = if activate
                    .GetAllocatedString(&MFT_FRIENDLY_NAME_Attribute, &mut pwstr, &mut len)
                    .is_ok()
                {
                    let s = pwstr.to_string().unwrap_or_else(|_| "H.264 MFT".into());
                    CoTaskMemFree(Some(pwstr.0 as *const c_void));
                    s
                } else {
                    "H.264 MFT".into()
                };

                if let Ok(mft) = activate.ActivateObject::<IMFTransform>() {
                    result = Some((mft, name));
                }
            }
        }
    }

    CoTaskMemFree(Some(activates_ptr as *const c_void));
    result
}

fn pack_u64(hi: u32, lo: u32) -> u64 {
    (u64::from(hi) << 32) | u64::from(lo)
}

fn to_win_rect(r: PixelRect) -> RECT {
    RECT {
        left: r.left,
        top: r.top,
        right: r.right,
        bottom: r.bottom,
    }
}
