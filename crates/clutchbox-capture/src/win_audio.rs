use crate::audio::{snap_mf_aac_bytes_per_sec, HypeContext, TRACK_COMMS, TRACK_GAME, TRACK_MIC};
use crate::audio_dsp::{
    convert_to_48k_stereo_i16, PcmInputFormat, SampleFormat, TARGET_CHANNELS, TARGET_SAMPLE_RATE,
};
use anyhow::{anyhow, bail, Context, Result};
use clutchbox_core::config::AudioConfig;
use clutchbox_core::events::{EventKind, GameEvent, GameKind};
use clutchbox_core::ring_buffer::{AudioPacket, RamRingBuffer};
use std::collections::HashSet;
use std::ffi::c_void;
use std::mem::{size_of, ManuallyDrop};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use tracing::{debug, info, warn};
use windows::core::{implement, Interface, GUID, HRESULT, PROPVARIANT};
use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName;
use windows::Win32::Foundation::{
    CloseHandle, E_ACCESSDENIED, E_FAIL, E_INVALIDARG, E_NOINTERFACE, E_NOTIMPL,
};
use windows::Win32::Media::Audio::{
    ActivateAudioInterfaceAsync, eCapture, eCommunications, eConsole, eRender, IAudioCaptureClient,
    IAudioClient, IActivateAudioInterfaceAsyncOperation, IActivateAudioInterfaceCompletionHandler,
    IActivateAudioInterfaceCompletionHandler_Impl, IMMDevice, IMMDeviceEnumerator,
    MMDeviceEnumerator, AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_SHAREMODE_SHARED,
    AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM, AUDCLNT_STREAMFLAGS_LOOPBACK,
    AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY, AUDIOCLIENT_ACTIVATION_PARAMS,
    AUDIOCLIENT_ACTIVATION_PARAMS_0, AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK,
    AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS, DEVICE_STATE_ACTIVE,
    PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE, VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK,
    WAVEFORMATEX, WAVEFORMATEXTENSIBLE, WAVE_FORMAT_PCM,
};
use windows::Win32::Media::KernelStreaming::WAVE_FORMAT_EXTENSIBLE;
use windows::Win32::Media::MediaFoundation::{
    IMFActivate, IMFMediaType, IMFSample, IMFTransform, MFCreateMediaType, MFCreateMemoryBuffer,
    MFCreateSample, MFMediaType_Audio, MFShutdown, MFStartup, MFTEnumEx, MFAudioFormat_AAC,
    MFAudioFormat_PCM, MFT_CATEGORY_AUDIO_ENCODER, MFT_ENUM_FLAG_SORTANDFILTER,
    MFT_ENUM_FLAG_SYNCMFT, MFT_MESSAGE_COMMAND_DRAIN, MFT_MESSAGE_COMMAND_FLUSH,
    MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, MFT_MESSAGE_NOTIFY_END_OF_STREAM,
    MFT_MESSAGE_NOTIFY_START_OF_STREAM, MFT_OUTPUT_DATA_BUFFER,
    MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES, MFT_OUTPUT_STREAM_PROVIDES_SAMPLES,
    MFT_REGISTER_TYPE_INFO, MF_MT_AAC_PAYLOAD_TYPE, MF_MT_AUDIO_AVG_BYTES_PER_SECOND,
    MF_MT_AUDIO_BITS_PER_SAMPLE, MF_MT_AUDIO_BLOCK_ALIGNMENT, MF_MT_AUDIO_NUM_CHANNELS,
    MF_MT_AUDIO_SAMPLES_PER_SECOND, MF_MT_MAJOR_TYPE, MF_MT_SUBTYPE, MFSTARTUP_NOSOCKET,
    MF_VERSION,
};
use windows::Win32::Media::Multimedia::WAVE_FORMAT_IEEE_FLOAT;
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, IAgileObject,
    IAgileObject_Impl, CLSCTX_ALL, COINIT_MULTITHREADED, STGM_READ,
};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
};

const MF_E_TRANSFORM_NEED_MORE_INPUT: HRESULT = HRESULT(0xC00D6D72_u32 as i32);
const ERROR_NOT_SUPPORTED_HR: HRESULT = HRESULT(0x80070032_u32 as i32);
const ERROR_NOT_FOUND_HR: HRESULT = HRESULT(0x80070490_u32 as i32);
const SUBTYPE_PCM: GUID = GUID::from_u128(0x00000001_0000_0010_8000_00aa00389b71);
const SUBTYPE_IEEE_FLOAT: GUID = GUID::from_u128(0x00000003_0000_0010_8000_00aa00389b71);
const AAC_FRAME_SAMPLES: usize = 1024;
const AAC_FRAME_DURATION_US: u64 = 21_333;
const AAC_CHUNK_I16_LEN: usize = AAC_FRAME_SAMPLES * (TARGET_CHANNELS as usize);

/// Exact Windows x86_64 C ABI layout for a stack-backed `VT_BLOB` `PROPVARIANT` (vt = 65).
/// Avoids `PropVariantClear` touching stack memory and works cleanly across windows-rs versions.
#[repr(C)]
struct RawBlobPropVariant {
    vt: u16,
    reserved1: u16,
    reserved2: u16,
    reserved3: u16,
    cb_size: u32,
    _pad: u32,
    p_blob_data: *mut u8,
}

#[derive(Clone)]
enum AudioSourceKind {
    ProcessLoopback { exe_name: String, fallback_system: bool },
    SystemLoopback,
    Microphone { preferred_name: Option<String> },
}

pub(crate) fn spawn_audio_threads(
    config: &AudioConfig,
    game: Option<GameKind>,
    ring_buffer: Arc<Mutex<RamRingBuffer>>,
    clock_start: Instant,
    stop_flag: Arc<AtomicBool>,
    hype_ctx: Option<HypeContext>,
) -> Vec<JoinHandle<()>> {
    let mut handles = Vec::new();
    let bitrate_bytes_sec = snap_mf_aac_bytes_per_sec(config.track_bitrate_kbps);

    if config.game_track_enabled {
        let source = match game {
            Some(GameKind::Cs2) => AudioSourceKind::ProcessLoopback {
                exe_name: "cs2.exe".into(),
                fallback_system: true,
            },
            Some(GameKind::Lol) => AudioSourceKind::ProcessLoopback {
                exe_name: "League of Legends.exe".into(),
                fallback_system: true,
            },
            None => AudioSourceKind::SystemLoopback,
        };
        spawn_one_track(
            &mut handles,
            "clutchbox-audio-game",
            TRACK_GAME,
            source,
            bitrate_bytes_sec,
            Arc::clone(&ring_buffer),
            clock_start,
            Arc::clone(&stop_flag),
            None,
        );
    }

    if config.comms_track_enabled && !config.comms_process_name.trim().is_empty() {
        spawn_one_track(
            &mut handles,
            "clutchbox-audio-comms",
            TRACK_COMMS,
            AudioSourceKind::ProcessLoopback {
                exe_name: config.comms_process_name.clone(),
                fallback_system: false,
            },
            bitrate_bytes_sec,
            Arc::clone(&ring_buffer),
            clock_start,
            Arc::clone(&stop_flag),
            hype_ctx.clone(),
        );
    }

    if config.mic_track_enabled {
        spawn_one_track(
            &mut handles,
            "clutchbox-audio-mic",
            TRACK_MIC,
            AudioSourceKind::Microphone {
                preferred_name: config.mic_device_name.clone(),
            },
            bitrate_bytes_sec,
            ring_buffer,
            clock_start,
            stop_flag,
            hype_ctx,
        );
    }

    handles
}

#[allow(clippy::too_many_arguments)]
fn spawn_one_track(
    handles: &mut Vec<JoinHandle<()>>,
    thread_name: &str,
    track_id: u8,
    source: AudioSourceKind,
    bitrate_bytes_sec: u32,
    ring_buffer: Arc<Mutex<RamRingBuffer>>,
    clock_start: Instant,
    stop_flag: Arc<AtomicBool>,
    hype_ctx: Option<HypeContext>,
) {
    let name = thread_name.to_string();
    if let Ok(h) = std::thread::Builder::new().name(name.clone()).spawn(move || {
        let com_ok = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).is_ok() };
        let mf_ok = unsafe { MFStartup(MF_VERSION, MFSTARTUP_NOSOCKET).is_ok() };
        if !mf_ok {
            warn!(track = %name, "MFStartup failed on audio thread");
            if com_ok {
                unsafe { CoUninitialize() };
            }
            return;
        }

        run_track_supervisor(
            &name,
            track_id,
            &source,
            bitrate_bytes_sec,
            &ring_buffer,
            clock_start,
            &stop_flag,
            hype_ctx.as_ref(),
        );

        unsafe {
            let _ = MFShutdown();
            if com_ok {
                CoUninitialize();
            }
        }
    }) {
        handles.push(h);
    }
}

#[allow(clippy::too_many_arguments)]
fn run_track_supervisor(
    track_name: &str,
    track_id: u8,
    source: &AudioSourceKind,
    bitrate_bytes_sec: u32,
    ring_buffer: &Arc<Mutex<RamRingBuffer>>,
    clock_start: Instant,
    stop_flag: &AtomicBool,
    hype_ctx: Option<&HypeContext>,
) {
    let encoder = match unsafe { MfAacEncoder::new(bitrate_bytes_sec) } {
        Ok(enc) => enc,
        Err(err) => {
            warn!(track = track_name, ?err, "Failed to initialize MF AAC encoder");
            return;
        }
    };

    let mut pcm_accum: Vec<i16> = Vec::with_capacity(AAC_CHUNK_I16_LEN * 4);
    let mut hype_f32_buf: Vec<f32> = Vec::with_capacity(AAC_CHUNK_I16_LEN * 2);
    let mut last_emitted_pts_us: Option<u64> = None;

    while !stop_flag.load(Ordering::Relaxed) {
        let open_res: Result<(IAudioClient, IAudioCaptureClient, PcmInputFormat, Option<u32>, bool)> =
            match source {
                AudioSourceKind::ProcessLoopback {
                    exe_name,
                    fallback_system,
                } => {
                    if let Some(pid) = find_root_pid_by_exe(exe_name) {
                        match unsafe { open_process_loopback(pid) } {
                            Ok((c, cap, fmt)) => {
                                info!(track = track_name, exe = %exe_name, pid, "WASAPI Process Loopback attached");
                                Ok((c, cap, fmt, Some(pid), false))
                            }
                            Err(err) => {
                                warn!(track = track_name, exe = %exe_name, pid, ?err, "Process Loopback failed");
                                if *fallback_system && is_unsupported_os_error(&err) {
                                    warn!(track = track_name, "Process Loopback unsupported on OS; falling back to system loopback");
                                    unsafe { open_system_loopback() }
                                        .map(|(c, cap, fmt)| (c, cap, fmt, None, true))
                                } else {
                                    Err(err)
                                }
                            }
                        }
                    } else {
                        // Target process not running yet: wait quietly and retry (never leak system audio).
                        sleep_interruptible(Duration::from_secs(2), stop_flag);
                        continue;
                    }
                }
                AudioSourceKind::SystemLoopback => unsafe { open_system_loopback() }
                    .map(|(c, cap, fmt)| (c, cap, fmt, None, false)),
                AudioSourceKind::Microphone { preferred_name } => {
                    unsafe { open_microphone(preferred_name.as_deref()) }
                        .map(|(c, cap, fmt)| (c, cap, fmt, None, false))
                }
            };

        let (audio_client, capture_client, pcm_fmt, attached_pid, os_unsupported) = match open_res {
            Ok(v) => v,
            Err(err) => {
                warn!(track = track_name, ?err, "Could not open WASAPI stream; retrying in 3s");
                sleep_interruptible(Duration::from_secs(3), stop_flag);
                continue;
            }
        };

        info!(
            track = track_name,
            track_id,
            rate = pcm_fmt.sample_rate,
            channels = pcm_fmt.channels,
            fmt = ?pcm_fmt.sample_format,
            "WASAPI audio capture active"
        );

        unsafe {
            if let Err(err) = audio_client.Start() {
                warn!(track = track_name, ?err, "IAudioClient::Start failed");
                sleep_interruptible(Duration::from_secs(2), stop_flag);
                continue;
            }
        }

        let min_next_pts = last_emitted_pts_us.map_or(0, |p| p.saturating_add(AAC_FRAME_DURATION_US));
        let mut stream_start_us = (clock_start.elapsed().as_micros() as u64).max(min_next_pts);
        let mut stream_samples_emitted: u64 = 0;
        let mut last_pid_check = Instant::now();

        while !stop_flag.load(Ordering::Relaxed) {
            if attached_pid.is_some()
                && !os_unsupported
                && last_pid_check.elapsed() >= Duration::from_secs(2)
            {
                last_pid_check = Instant::now();
                if let AudioSourceKind::ProcessLoopback { exe_name, .. } = source {
                    let current_pid = find_root_pid_by_exe(exe_name);
                    if current_pid != attached_pid {
                        info!(
                            track = track_name,
                            exe = %exe_name,
                            old_pid = ?attached_pid,
                            new_pid = ?current_pid,
                            "Target process PID changed or exited; re-attaching Process Loopback"
                        );
                        break;
                    }
                }
            }

            let packet_len = match unsafe { capture_client.GetNextPacketSize() } {
                Ok(n) => n,
                Err(err) => {
                    debug!(track = track_name, ?err, "WASAPI GetNextPacketSize failed; reconnecting");
                    break;
                }
            };

            if packet_len == 0 {
                std::thread::sleep(Duration::from_millis(8));
                continue;
            }

            let mut data_ptr: *mut u8 = std::ptr::null_mut();
            let mut num_frames: u32 = 0;
            let mut flags: u32 = 0;

            let got = unsafe {
                capture_client.GetBuffer(&mut data_ptr, &mut num_frames, &mut flags, None, None)
            };
            if let Err(err) = got {
                debug!(track = track_name, ?err, "WASAPI GetBuffer failed; reconnecting");
                break;
            }

            let is_silent = (flags & (AUDCLNT_BUFFERFLAGS_SILENT.0 as u32)) != 0 || data_ptr.is_null();
            let raw_bytes = if is_silent || num_frames == 0 {
                &[][..]
            } else {
                let bytes_per_sample = pcm_fmt.sample_format.bytes_per_sample();
                let byte_len = (num_frames as usize) * usize::from(pcm_fmt.channels) * bytes_per_sample;
                unsafe { std::slice::from_raw_parts(data_ptr, byte_len) }
            };

            let converted = convert_to_48k_stereo_i16(raw_bytes, pcm_fmt, num_frames as usize, is_silent);
            let _ = unsafe { capture_client.ReleaseBuffer(num_frames) };

            if (track_id == TRACK_COMMS || track_id == TRACK_MIC) && !converted.is_empty() {
                if let Some(hype) = hype_ctx {
                    hype_f32_buf.clear();
                    hype_f32_buf.extend(converted.iter().map(|&s| f32::from(s) / 32768.0));
                    let now_ms = clock_start.elapsed().as_millis() as u64;
                    let trigger = {
                        let mut det = hype.detector.lock().expect("hype detector lock poisoned");
                        det.feed_pcm_stereo_f32(track_id, &hype_f32_buf, TARGET_SAMPLE_RATE, now_ms)
                    };
                    if let Some(tr) = trigger {
                        let _ = hype.tx.try_send(GameEvent::new(
                            hype.game,
                            EventKind::VoiceHype,
                            tr.occurred_at_ms,
                            Some(tr.detail),
                        ));
                    }
                }
            }

            pcm_accum.extend_from_slice(&converted);
            while pcm_accum.len() >= AAC_CHUNK_I16_LEN {
                let mut pts_us = stream_start_us.saturating_add(
                    (stream_samples_emitted * 1_000_000) / u64::from(TARGET_SAMPLE_RATE),
                );
                let wall_us = clock_start.elapsed().as_micros() as u64;
                if pts_us.abs_diff(wall_us) > 100_000 {
                    let min_next =
                        last_emitted_pts_us.map_or(0, |p| p.saturating_add(AAC_FRAME_DURATION_US));
                    stream_start_us = wall_us.max(min_next);
                    stream_samples_emitted = 0;
                    pts_us = stream_start_us;
                } else if let Some(last) = last_emitted_pts_us {
                    if pts_us <= last {
                        pts_us = last.saturating_add(AAC_FRAME_DURATION_US);
                    }
                }

                if let Err(err) = unsafe {
                    encoder.encode_chunk(
                        track_id,
                        &pcm_accum[..AAC_CHUNK_I16_LEN],
                        pts_us,
                        ring_buffer,
                    )
                } {
                    debug!(track = track_name, ?err, "AAC encode chunk error");
                }
                pcm_accum.drain(..AAC_CHUNK_I16_LEN);
                last_emitted_pts_us = Some(pts_us);
                stream_samples_emitted =
                    stream_samples_emitted.saturating_add(AAC_FRAME_SAMPLES as u64);
            }
        }

        unsafe {
            let _ = audio_client.Stop();
            encoder.flush();
        }
        pcm_accum.clear();
    }

    let fallback_pts_us = last_emitted_pts_us.map_or_else(
        || clock_start.elapsed().as_micros() as u64,
        |p| p.saturating_add(AAC_FRAME_DURATION_US),
    );
    unsafe {
        encoder.shutdown(track_id, fallback_pts_us, ring_buffer);
    }
}

fn is_unsupported_os_error(err: &anyhow::Error) -> bool {
    err.chain().any(|cause| {
        cause.downcast_ref::<windows::core::Error>().is_some_and(|we| {
            matches!(
                we.code(),
                E_NOTIMPL
                    | ERROR_NOT_SUPPORTED_HR
                    | E_INVALIDARG
                    | E_NOINTERFACE
                    | ERROR_NOT_FOUND_HR
                    | E_ACCESSDENIED
            )
        })
    })
}

fn sleep_interruptible(total: Duration, stop_flag: &AtomicBool) {
    let end = Instant::now() + total;
    while !stop_flag.load(Ordering::Relaxed) && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Finds the root PID of an executable (a process whose parent is NOT the same executable).
/// Critical for Chromium/Electron apps like `Discord.exe`, where audio plays inside a child subprocess
/// captured automatically by `PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE`.
fn find_root_pid_by_exe(target_exe: &str) -> Option<u32> {
    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0).ok()?;
        let mut entry = PROCESSENTRY32W {
            dwSize: size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };

        let mut matches: Vec<(u32, u32)> = Vec::new(); // (pid, parent_pid)
        if Process32FirstW(snap, &mut entry).is_ok() {
            loop {
                let end = entry
                    .szExeFile
                    .iter()
                    .position(|&c| c == 0)
                    .unwrap_or(entry.szExeFile.len());
                let exe = String::from_utf16_lossy(&entry.szExeFile[..end]);
                if exe.eq_ignore_ascii_case(target_exe) {
                    matches.push((entry.th32ProcessID, entry.th32ParentProcessID));
                }
                if Process32NextW(snap, &mut entry).is_err() {
                    break;
                }
            }
        }
        let _ = CloseHandle(snap);

        if matches.is_empty() {
            return None;
        }
        let pid_set: HashSet<u32> = matches.iter().map(|(pid, _)| *pid).collect();
        // Prefer the process whose parent is NOT in `pid_set` (the root of the process tree).
        matches
            .iter()
            .find(|(_, ppid)| !pid_set.contains(ppid))
            .or_else(|| matches.first())
            .map(|(pid, _)| *pid)
    }
}

#[implement(IActivateAudioInterfaceCompletionHandler, IAgileObject)]
struct ProcessLoopbackHandler {
    state: Arc<(Mutex<Option<std::result::Result<IAudioClient, HRESULT>>>, Condvar)>,
}

impl IAgileObject_Impl for ProcessLoopbackHandler_Impl {}

impl IActivateAudioInterfaceCompletionHandler_Impl for ProcessLoopbackHandler_Impl {
    fn ActivateCompleted(
        &self,
        activateoperation: Option<&IActivateAudioInterfaceAsyncOperation>,
    ) -> windows::core::Result<()> {
        let outcome = unsafe {
            match activateoperation {
                Some(op) => {
                    let mut hr = HRESULT(0);
                    let mut unk = None;
                    if op.GetActivateResult(&mut hr, &mut unk).is_ok() && hr.is_ok() {
                        match unk.and_then(|u| u.cast::<IAudioClient>().ok()) {
                            Some(client) => Ok(client),
                            None => Err(E_FAIL),
                        }
                    } else {
                        Err(if hr.is_err() { hr } else { E_FAIL })
                    }
                }
                None => Err(E_FAIL),
            }
        };

        let (lock, cvar) = &*self.state;
        if let Ok(mut guard) = lock.lock() {
            *guard = Some(outcome);
            cvar.notify_all();
        }
        Ok(())
    }
}

unsafe fn open_process_loopback(pid: u32) -> Result<(IAudioClient, IAudioCaptureClient, PcmInputFormat)> {
    let mut params = AUDIOCLIENT_ACTIVATION_PARAMS {
        ActivationType: AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK,
        Anonymous: AUDIOCLIENT_ACTIVATION_PARAMS_0 {
            ProcessLoopbackParams: AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS {
                TargetProcessId: pid,
                ProcessLoopbackMode: PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE,
            },
        },
    };

    let raw_pv = RawBlobPropVariant {
        vt: 65, // VT_BLOB
        reserved1: 0,
        reserved2: 0,
        reserved3: 0,
        cb_size: size_of::<AUDIOCLIENT_ACTIVATION_PARAMS>() as u32,
        _pad: 0,
        p_blob_data: (&mut params as *mut AUDIOCLIENT_ACTIVATION_PARAMS) as *mut u8,
    };

    let state = Arc::new((Mutex::new(None), Condvar::new()));
    let handler: IActivateAudioInterfaceCompletionHandler = ProcessLoopbackHandler {
        state: Arc::clone(&state),
    }
    .into();

    let _op = ActivateAudioInterfaceAsync(
        VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK,
        &IAudioClient::IID,
        Some((&raw_pv as *const RawBlobPropVariant) as *const PROPVARIANT),
        &handler,
    )
    .context("ActivateAudioInterfaceAsync(ProcessLoopback) failed")?;

    let (lock, cvar) = &*state;
    let mut guard = lock.lock().expect("activation lock");
    let wait_res = cvar
        .wait_timeout_while(guard, Duration::from_secs(5), |g| g.is_none())
        .expect("condvar wait");
    guard = wait_res.0;

    let audio_client = match guard.take() {
        Some(Ok(c)) => c,
        Some(Err(hr)) => {
            return Err(anyhow::Error::new(windows::core::Error::from(hr))
                .context(format!("Process Loopback activation returned HRESULT {hr:?}")));
        }
        None => bail!("Process Loopback activation timed out"),
    };

    // Process loopback does not support GetMixFormat; ask WASAPI directly for 48 kHz Stereo 16-bit PCM.
    let wfx = WAVEFORMATEX {
        wFormatTag: WAVE_FORMAT_PCM as u16,
        nChannels: TARGET_CHANNELS,
        nSamplesPerSec: TARGET_SAMPLE_RATE,
        nAvgBytesPerSec: TARGET_SAMPLE_RATE * u32::from(TARGET_CHANNELS) * 2,
        nBlockAlign: TARGET_CHANNELS * 2,
        wBitsPerSample: 16,
        cbSize: 0,
    };

    audio_client
        .Initialize(
            AUDCLNT_SHAREMODE_SHARED,
            AUDCLNT_STREAMFLAGS_LOOPBACK
                | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM
                | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
            2_000_000, // 200ms buffer
            0,
            &wfx,
            None,
        )
        .context("Process Loopback IAudioClient::Initialize failed")?;

    let capture_client: IAudioCaptureClient = audio_client.GetService()?;
    Ok((
        audio_client,
        capture_client,
        PcmInputFormat {
            sample_rate: TARGET_SAMPLE_RATE,
            channels: TARGET_CHANNELS,
            sample_format: SampleFormat::Int16,
        },
    ))
}

unsafe fn open_system_loopback() -> Result<(IAudioClient, IAudioCaptureClient, PcmInputFormat)> {
    let enumerator: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
    let device = enumerator.GetDefaultAudioEndpoint(eRender, eConsole)?;
    init_standard_wasapi(&device, AUDCLNT_STREAMFLAGS_LOOPBACK)
}

unsafe fn open_microphone(
    preferred_name: Option<&str>,
) -> Result<(IAudioClient, IAudioCaptureClient, PcmInputFormat)> {
    let enumerator: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
    let device = match preferred_name {
        Some(wanted) => match find_capture_device_by_name(&enumerator, wanted)? {
            Some(dev) => dev,
            None => default_capture_device(&enumerator)?,
        },
        None => default_capture_device(&enumerator)?,
    };
    init_standard_wasapi(&device, 0)
}

unsafe fn default_capture_device(enumerator: &IMMDeviceEnumerator) -> Result<IMMDevice> {
    enumerator
        .GetDefaultAudioEndpoint(eCapture, eCommunications)
        .or_else(|_| enumerator.GetDefaultAudioEndpoint(eCapture, eConsole))
        .map_err(Into::into)
}

unsafe fn init_standard_wasapi(
    device: &IMMDevice,
    extra_flags: u32,
) -> Result<(IAudioClient, IAudioCaptureClient, PcmInputFormat)> {
    let audio_client: IAudioClient = device.Activate(CLSCTX_ALL, None)?;
    let mix_ptr = audio_client.GetMixFormat()?;
    if mix_ptr.is_null() {
        bail!("IAudioClient::GetMixFormat returned null");
    }

    let pcm_fmt = parse_wave_format(mix_ptr);
    let init_res = audio_client.Initialize(
        AUDCLNT_SHAREMODE_SHARED,
        extra_flags,
        2_000_000,
        0,
        mix_ptr,
        None,
    );
    CoTaskMemFree(Some(mix_ptr as *const c_void));
    init_res.context("IAudioClient::Initialize failed")?;

    let capture_client: IAudioCaptureClient = audio_client.GetService()?;
    Ok((audio_client, capture_client, pcm_fmt))
}

unsafe fn parse_wave_format(wfx_ptr: *const WAVEFORMATEX) -> PcmInputFormat {
    let wfx = *wfx_ptr;
    let tag = u32::from(wfx.wFormatTag);
    let sample_format = if tag == WAVE_FORMAT_IEEE_FLOAT {
        SampleFormat::Float32
    } else if tag == WAVE_FORMAT_PCM {
        match wfx.wBitsPerSample {
            16 => SampleFormat::Int16,
            24 => SampleFormat::Int24,
            _ => SampleFormat::Int32,
        }
    } else if tag == WAVE_FORMAT_EXTENSIBLE {
        let ext = *(wfx_ptr as *const WAVEFORMATEXTENSIBLE);
        let sub: GUID = ext.SubFormat;
        if sub == SUBTYPE_IEEE_FLOAT {
            SampleFormat::Float32
        } else if sub == SUBTYPE_PCM {
            match wfx.wBitsPerSample {
                16 => SampleFormat::Int16,
                24 => SampleFormat::Int24,
                _ => SampleFormat::Int32,
            }
        } else {
            SampleFormat::Int32
        }
    } else {
        SampleFormat::Float32
    };

    PcmInputFormat {
        sample_rate: wfx.nSamplesPerSec,
        channels: wfx.nChannels,
        sample_format,
    }
}

unsafe fn find_capture_device_by_name(
    enumerator: &IMMDeviceEnumerator,
    wanted: &str,
) -> Result<Option<IMMDevice>> {
    let collection = enumerator.EnumAudioEndpoints(eCapture, DEVICE_STATE_ACTIVE)?;
    let count = collection.GetCount()?;
    let needle = wanted.to_lowercase();
    for i in 0..count {
        if let Ok(dev) = collection.Item(i) {
            if let Some(name) = read_device_friendly_name(&dev) {
                if name.to_lowercase().contains(&needle) {
                    return Ok(Some(dev));
                }
            }
        }
    }
    Ok(None)
}

pub fn list_capture_devices() -> Vec<String> {
    let mut out = Vec::new();
    unsafe {
        let com_ok = CoInitializeEx(None, COINIT_MULTITHREADED).is_ok();
        if let Ok(enumerator) = CoCreateInstance::<_, IMMDeviceEnumerator>(&MMDeviceEnumerator, None, CLSCTX_ALL) {
            if let Ok(collection) = enumerator.EnumAudioEndpoints(eCapture, DEVICE_STATE_ACTIVE) {
                if let Ok(count) = collection.GetCount() {
                    for i in 0..count {
                        if let Ok(dev) = collection.Item(i) {
                            if let Some(name) = read_device_friendly_name(&dev) {
                                out.push(name);
                            }
                        }
                    }
                }
            }
        }
        if com_ok {
            CoUninitialize();
        }
    }
    out
}

unsafe fn read_device_friendly_name(device: &IMMDevice) -> Option<String> {
    let store = device.OpenPropertyStore(STGM_READ).ok()?;
    let pv = store.GetValue(&PKEY_Device_FriendlyName).ok()?;
    let s = pv.to_string();
    if s.is_empty() {
        None
    } else {
        Some(s)
    }
}

struct MfAacEncoder {
    mft: IMFTransform,
    mft_provides_samples: bool,
    output_buf_size: u32,
}

impl MfAacEncoder {
    unsafe fn new(bitrate_bytes_sec: u32) -> Result<Self> {
        let out_info_type = MFT_REGISTER_TYPE_INFO {
            guidMajorType: MFMediaType_Audio,
            guidSubtype: MFAudioFormat_AAC,
        };
        let mut activates_ptr: *mut Option<IMFActivate> = std::ptr::null_mut();
        let mut count: u32 = 0;

        MFTEnumEx(
            MFT_CATEGORY_AUDIO_ENCODER,
            MFT_ENUM_FLAG_SYNCMFT | MFT_ENUM_FLAG_SORTANDFILTER,
            None,
            Some(&out_info_type),
            &mut activates_ptr,
            &mut count,
        )
        .context("MFTEnumEx(AAC audio encoder) failed")?;

        if count == 0 || activates_ptr.is_null() {
            bail!("Windows Media Foundation AAC encoder MFT not found");
        }

        let slice = std::slice::from_raw_parts_mut(activates_ptr, count as usize);
        let mut mft_opt = None;
        for slot in slice.iter_mut() {
            if let Some(act) = slot.take() {
                if mft_opt.is_none() {
                    if let Ok(mft) = act.ActivateObject::<IMFTransform>() {
                        mft_opt = Some(mft);
                    }
                }
            }
        }
        CoTaskMemFree(Some(activates_ptr as *const c_void));

        let mft = mft_opt.ok_or_else(|| anyhow!("failed to activate Windows AAC MFT"))?;

        // Input: 48 kHz, Stereo, 16-bit PCM.
        let in_type: IMFMediaType = MFCreateMediaType()?;
        in_type.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)?;
        in_type.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_PCM)?;
        in_type.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16)?;
        in_type.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, TARGET_SAMPLE_RATE)?;
        in_type.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, u32::from(TARGET_CHANNELS))?;
        in_type.SetUINT32(&MF_MT_AUDIO_BLOCK_ALIGNMENT, u32::from(TARGET_CHANNELS) * 2)?;
        in_type.SetUINT32(
            &MF_MT_AUDIO_AVG_BYTES_PER_SECOND,
            TARGET_SAMPLE_RATE * u32::from(TARGET_CHANNELS) * 2,
        )?;
        mft.SetInputType(0, &in_type, 0)
            .context("AAC MFT SetInputType(PCM) failed")?;

        // Output: 48 kHz, Stereo, raw AAC-LC frames (payload type 0 = raw, no ADTS header).
        let out_type: IMFMediaType = MFCreateMediaType()?;
        out_type.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)?;
        out_type.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_AAC)?;
        out_type.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16)?;
        out_type.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, TARGET_SAMPLE_RATE)?;
        out_type.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, u32::from(TARGET_CHANNELS))?;
        out_type.SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, bitrate_bytes_sec)?;
        out_type.SetUINT32(&MF_MT_AAC_PAYLOAD_TYPE, 0)?;
        mft.SetOutputType(0, &out_type, 0)
            .context("AAC MFT SetOutputType(AAC) failed")?;

        let stream_info = mft.GetOutputStreamInfo(0)?;
        let provide_mask = (MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0
            | MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES.0) as u32;
        let mft_provides_samples = (stream_info.dwFlags & provide_mask) != 0;
        let output_buf_size = stream_info.cbSize.max(8192);

        mft.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
        mft.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;

        Ok(Self {
            mft,
            mft_provides_samples,
            output_buf_size,
        })
    }

    unsafe fn encode_chunk(
        &self,
        track_id: u8,
        pcm_i16: &[i16],
        pts_us: u64,
        ring_buffer: &Arc<Mutex<RamRingBuffer>>,
    ) -> Result<()> {
        let byte_len = (pcm_i16.len() * 2) as u32;
        let buf = MFCreateMemoryBuffer(byte_len)?;
        let mut ptr: *mut u8 = std::ptr::null_mut();
        buf.Lock(&mut ptr, None, None)?;
        if !ptr.is_null() {
            std::ptr::copy_nonoverlapping(pcm_i16.as_ptr() as *const u8, ptr, byte_len as usize);
        }
        buf.Unlock()?;
        buf.SetCurrentLength(byte_len)?;

        let sample: IMFSample = MFCreateSample()?;
        sample.AddBuffer(&buf)?;
        sample.SetSampleTime((pts_us * 10) as i64)?;
        sample.SetSampleDuration(213_333)?; // 1024 / 48000s in 100ns units

        self.mft.ProcessInput(0, &sample, 0)?;
        self.drain_outputs(track_id, pts_us, ring_buffer)
    }

    unsafe fn drain_outputs(
        &self,
        track_id: u8,
        fallback_pts_us: u64,
        ring_buffer: &Arc<Mutex<RamRingBuffer>>,
    ) -> Result<()> {
        loop {
            let prealloc = if self.mft_provides_samples {
                None
            } else {
                let s = MFCreateSample()?;
                let ob = MFCreateMemoryBuffer(self.output_buf_size)?;
                s.AddBuffer(&ob)?;
                Some(s)
            };

            let mut out_bufs = [MFT_OUTPUT_DATA_BUFFER {
                dwStreamID: 0,
                pSample: ManuallyDrop::new(prealloc),
                dwStatus: 0,
                pEvents: ManuallyDrop::new(None),
            }];
            let mut status = 0u32;

            let res = self.mft.ProcessOutput(0, &mut out_bufs, &mut status);
            let sample_opt = ManuallyDrop::into_inner(std::ptr::read(&out_bufs[0].pSample));
            let _events_opt = ManuallyDrop::into_inner(std::ptr::read(&out_bufs[0].pEvents));

            match res {
                Ok(()) => {
                    if let Some(out_sample) = sample_opt {
                        let out_pts_us = out_sample
                            .GetSampleTime()
                            .map(|t| (t.max(0) / 10) as u64)
                            .unwrap_or(fallback_pts_us);
                        let contig = out_sample.ConvertToContiguousBuffer()?;
                        let mut optr: *mut u8 = std::ptr::null_mut();
                        let mut olen: u32 = 0;
                        contig.Lock(&mut optr, None, Some(&mut olen))?;
                        let payload = if !optr.is_null() && olen > 0 {
                            std::slice::from_raw_parts(optr, olen as usize).to_vec()
                        } else {
                            Vec::new()
                        };
                        let _ = contig.Unlock();

                        if !payload.is_empty() {
                            let mut rb = ring_buffer.lock().expect("ring buffer lock poisoned");
                            rb.push_audio(AudioPacket {
                                track_id,
                                pts_us: out_pts_us,
                                payload,
                            });
                        }
                    }
                }
                Err(err) if err.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => break,
                Err(_) => break,
            }
        }

        Ok(())
    }

    unsafe fn flush(&self) {
        let _ = self.mft.ProcessMessage(MFT_MESSAGE_COMMAND_FLUSH, 0);
    }

    unsafe fn shutdown(
        &self,
        track_id: u8,
        fallback_pts_us: u64,
        ring_buffer: &Arc<Mutex<RamRingBuffer>>,
    ) {
        let _ = self.mft.ProcessMessage(MFT_MESSAGE_NOTIFY_END_OF_STREAM, 0);
        let _ = self.mft.ProcessMessage(MFT_MESSAGE_COMMAND_DRAIN, 0);
        let _ = self.drain_outputs(track_id, fallback_pts_us, ring_buffer);
    }
}
