use crate::logger::log_line;
use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::ptr;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::SyncSender;
use std::sync::Arc;
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use sub_core::{mix_to_mono_and_resample, AudioSource};
use windows::core::PCWSTR;
use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName;
use windows::Win32::Media::Audio::{
    eCapture, eConsole, eMultimedia, eRender, IAudioCaptureClient, IAudioClient, IMMDevice,
    IMMDeviceEnumerator, MMDeviceEnumerator, AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_SHAREMODE_SHARED,
    AUDCLNT_STREAMFLAGS_LOOPBACK, DEVICE_STATE_ACTIVE, WAVEFORMATEX,
};
use windows::Win32::System::Com::StructuredStorage::PropVariantToStringAlloc;
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_ALL,
    COINIT_MULTITHREADED, STGM_READ,
};

const TARGET_SAMPLE_RATE: u32 = 16_000;
const WAVE_FORMAT_PCM: u16 = 1;
const WAVE_FORMAT_IEEE_FLOAT: u16 = 3;
const WAVE_FORMAT_EXTENSIBLE: u16 = 0xFFFE;

// KSDATAFORMAT_SUBTYPE_IEEE_FLOAT / PCM first DWORD
const SUBTYPE_IEEE_FLOAT_DATA1: u32 = 0x0000_0003;
const SUBTYPE_PCM_DATA1: u32 = 0x0000_0001;

#[derive(Debug, Clone)]
pub struct AudioDeviceInfo {
    pub id: String,
    pub name: String,
}

#[derive(Debug, Clone)]
pub struct AudioFormatInfo {
    pub sample_rate: u32,
    pub channels: u16,
    pub bits_per_sample: u16,
    pub is_float: bool,
    pub source: AudioSource,
    pub device_name: String,
}

fn to_wide_null(s: &str) -> Vec<u16> {
    OsStr::new(s).encode_wide().chain(Some(0)).collect()
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

unsafe fn read_device_info(device: &IMMDevice) -> AudioDeviceInfo {
    let id = device
        .GetId()
        .ok()
        .map(|pw| {
            let s = pw.to_string().unwrap_or_default();
            CoTaskMemFree(Some(pw.0 as *const _));
            s
        })
        .unwrap_or_default();

    let name = device
        .OpenPropertyStore(STGM_READ)
        .ok()
        .and_then(|store| store.GetValue(&PKEY_Device_FriendlyName).ok())
        .and_then(|prop| {
            let res = PropVariantToStringAlloc(&prop).ok().map(|pw| {
                let s = pw.to_string().unwrap_or_default();
                CoTaskMemFree(Some(pw.0 as *const _));
                s
            });
            drop(prop);
            res
        })
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "未知音频设备".to_string());

    AudioDeviceInfo { id, name }
}

pub fn list_render_devices() -> Vec<AudioDeviceInfo> {
    let mut out = Vec::new();
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        if let Ok(enumerator) =
            CoCreateInstance::<_, IMMDeviceEnumerator>(&MMDeviceEnumerator, None, CLSCTX_ALL)
        {
            if let Ok(collection) = enumerator.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE) {
                let count = collection.GetCount().unwrap_or(0);
                for i in 0..count {
                    if let Ok(dev) = collection.Item(i) {
                        out.push(read_device_info(&dev));
                    }
                }
            }
        }
        CoUninitialize();
    }
    out
}

fn parse_wave_format(fmt: *const WAVEFORMATEX) -> Result<(u32, u16, u16, bool), String> {
    if fmt.is_null() {
        return Err("GetMixFormat returned NULL".to_string());
    }
    let wf = unsafe { &*fmt };
    let sample_rate = wf.nSamplesPerSec;
    let channels = wf.nChannels;
    let bits = wf.wBitsPerSample;

    let is_float = if wf.wFormatTag == WAVE_FORMAT_IEEE_FLOAT {
        true
    } else if wf.wFormatTag == WAVE_FORMAT_PCM {
        false
    } else if wf.wFormatTag == WAVE_FORMAT_EXTENSIBLE && wf.cbSize >= 22 {
        // WAVEFORMATEXTENSIBLE::SubFormat GUID starts at offset 24 (18 + 2 + 4).
        let base = fmt as *const u8;
        let data1 = unsafe { ptr::read_unaligned(base.add(24) as *const u32) };
        if data1 == SUBTYPE_IEEE_FLOAT_DATA1 {
            true
        } else if data1 == SUBTYPE_PCM_DATA1 {
            false
        } else {
            bits == 32
        }
    } else {
        bits == 32
    };

    Ok((sample_rate, channels, bits, is_float))
}

fn open_client(
    source: AudioSource,
    device_id: Option<&str>,
) -> Result<(IAudioClient, IAudioCaptureClient, AudioFormatInfo), String> {
    unsafe {
        let enumerator: IMMDeviceEnumerator =
            CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)
                .map_err(|e| format!("CoCreateInstance MMDeviceEnumerator failed: {}", e))?;

        let device: IMMDevice = match source {
            AudioSource::Loopback => {
                if let Some(id) = device_id.map(str::trim).filter(|s| !s.is_empty()) {
                    let wid = to_wide_null(id);
                    match enumerator.GetDevice(PCWSTR(wid.as_ptr())) {
                        Ok(d) => d,
                        Err(e) => {
                            log_line(&format!(
                                "WASAPI configured device not found ({}), falling back to default eMultimedia: {}",
                                id, e
                            ));
                            enumerator
                                .GetDefaultAudioEndpoint(eRender, eMultimedia)
                                .or_else(|_| enumerator.GetDefaultAudioEndpoint(eRender, eConsole))
                                .map_err(|e2| format!("GetDefaultAudioEndpoint failed: {}", e2))?
                        }
                    }
                } else {
                    enumerator
                        .GetDefaultAudioEndpoint(eRender, eMultimedia)
                        .or_else(|_| enumerator.GetDefaultAudioEndpoint(eRender, eConsole))
                        .map_err(|e| format!("GetDefaultAudioEndpoint failed: {}", e))?
                }
            }
            AudioSource::Microphone => enumerator
                .GetDefaultAudioEndpoint(eCapture, eConsole)
                .map_err(|e| format!("GetDefaultAudioEndpoint failed: {}", e))?,
        };

        let dev_info = read_device_info(&device);

        let audio_client: IAudioClient = device
            .Activate(CLSCTX_ALL, None)
            .map_err(|e| format!("device.Activate IAudioClient failed: {}", e))?;

        let mix_fmt = audio_client
            .GetMixFormat()
            .map_err(|e| format!("GetMixFormat failed: {}", e))?;
        let parsed = parse_wave_format(mix_fmt);
        let (sample_rate, channels, bits_per_sample, is_float) = match parsed {
            Ok(v) => v,
            Err(e) => {
                CoTaskMemFree(Some(mix_fmt as *const _));
                return Err(e);
            }
        };

        let stream_flags = match source {
            AudioSource::Loopback => AUDCLNT_STREAMFLAGS_LOOPBACK,
            AudioSource::Microphone => 0,
        };
        // 100ms buffer in 100ns reference-time units.
        let hns_buffer_duration = 1_000_000i64;
        let init_res = audio_client.Initialize(
            AUDCLNT_SHAREMODE_SHARED,
            stream_flags,
            hns_buffer_duration,
            0,
            mix_fmt,
            None,
        );
        CoTaskMemFree(Some(mix_fmt as *const _));
        init_res.map_err(|e| format!("IAudioClient::Initialize failed: {}", e))?;

        let capture_client: IAudioCaptureClient = audio_client
            .GetService()
            .map_err(|e| format!("IAudioClient::GetService(IAudioCaptureClient) failed: {}", e))?;

        let info = AudioFormatInfo {
            sample_rate,
            channels,
            bits_per_sample,
            is_float,
            source,
            device_name: dev_info.name,
        };
        Ok((audio_client, capture_client, info))
    }
}

/// Probe default WASAPI endpoint for `--self-test`.
pub fn probe_wasapi(source: AudioSource) -> Result<AudioFormatInfo, String> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }
    let res = open_client(source, None).map(|(_, _, info)| info);
    unsafe {
        CoUninitialize();
    }
    res
}

pub struct WasapiCaptureHandle {
    stop: Arc<AtomicBool>,
    join: Option<thread::JoinHandle<()>>,
}

impl WasapiCaptureHandle {
    pub fn start(
        source: AudioSource,
        device_id: Option<String>,
        paused: Arc<AtomicBool>,
        tx: SyncSender<Vec<f32>>,
        rms_out: Arc<AtomicU32>,
        last_audio_ms: Arc<AtomicU64>,
        on_device: impl Fn(String) + Send + 'static,
        on_status: impl Fn(String) + Send + 'static,
    ) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let stop_bg = Arc::clone(&stop);

        let join = thread::Builder::new()
            .name("livesub-wasapi".to_string())
            .spawn(move || unsafe {
                let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
                run_capture_loop(
                    source,
                    device_id.as_deref(),
                    stop_bg,
                    paused,
                    tx,
                    rms_out,
                    last_audio_ms,
                    on_device,
                    on_status,
                );
                CoUninitialize();
            })
            .expect("failed to spawn WASAPI capture thread");

        Self {
            stop,
            join: Some(join),
        }
    }

    #[allow(dead_code)]
    pub fn stop(mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
    }
}

impl Drop for WasapiCaptureHandle {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
    }
}

fn decode_packet_to_f32(
    data: *const u8,
    frames: usize,
    channels: usize,
    bits: u16,
    is_float: bool,
    silent: bool,
) -> Vec<f32> {
    let total = frames * channels;
    if silent || data.is_null() {
        return vec![0.0f32; total];
    }

    let mut out = Vec::with_capacity(total);
    if is_float && bits == 32 {
        let slice = unsafe { std::slice::from_raw_parts(data as *const f32, total) };
        out.extend_from_slice(slice);
    } else if !is_float && bits == 16 {
        let slice = unsafe { std::slice::from_raw_parts(data as *const i16, total) };
        for &s in slice {
            out.push(s as f32 / 32768.0);
        }
    } else if !is_float && bits == 24 {
        let bytes = unsafe { std::slice::from_raw_parts(data, total * 3) };
        for i in 0..total {
            let b0 = bytes[i * 3] as i32;
            let b1 = bytes[i * 3 + 1] as i32;
            let b2 = bytes[i * 3 + 2] as i32;
            let mut val = b0 | (b1 << 8) | (b2 << 16);
            if (val & 0x0080_0000) != 0 {
                val |= !0x00FF_FFFF;
            }
            out.push(val as f32 / 8_388_608.0);
        }
    } else if !is_float && bits == 32 {
        let slice = unsafe { std::slice::from_raw_parts(data as *const i32, total) };
        for &s in slice {
            out.push(s as f32 / 2_147_483_648.0);
        }
    } else {
        out.resize(total, 0.0);
    }
    out
}

fn compute_rms(samples: &[f32]) -> f32 {
    if samples.is_empty() {
        return 0.0;
    }
    let mut sum_sq = 0.0f64;
    for &s in samples {
        sum_sq += (s as f64) * (s as f64);
    }
    (sum_sq / samples.len() as f64).sqrt() as f32
}

#[allow(clippy::too_many_arguments)]
fn run_capture_loop(
    source: AudioSource,
    device_id: Option<&str>,
    stop: Arc<AtomicBool>,
    paused: Arc<AtomicBool>,
    tx: SyncSender<Vec<f32>>,
    rms_out: Arc<AtomicU32>,
    last_audio_ms: Arc<AtomicU64>,
    on_device: impl Fn(String),
    on_status: impl Fn(String),
) {
    let src_label = match source {
        AudioSource::Loopback => "系统内录",
        AudioSource::Microphone => "麦克风",
    };

    while !stop.load(Ordering::Relaxed) {
        let (audio_client, capture_client, info) = match open_client(source, device_id) {
            Ok(v) => v,
            Err(err) => {
                log_line(&format!("{} open failed: {}", src_label, err));
                on_status(format!("{}打开失败: {}", src_label, err));
                thread::sleep(Duration::from_millis(800));
                continue;
            }
        };

        log_line(&format!(
            "WASAPI {:?} opened: '{}' {}Hz {}ch {}-bit {}",
            source,
            info.device_name,
            info.sample_rate,
            info.channels,
            info.bits_per_sample,
            if info.is_float { "float" } else { "pcm" }
        ));
        on_device(info.device_name.clone());

        if let Err(e) = unsafe { audio_client.Start() } {
            log_line(&format!("{} start failed: {}", src_label, e));
            on_status(format!("{}启动失败: {}", src_label, e));
            thread::sleep(Duration::from_millis(800));
            continue;
        }

        let mut disconnected = false;
        while !stop.load(Ordering::Relaxed) && !disconnected {
            thread::sleep(Duration::from_millis(20));

            loop {
                let packet_len = match unsafe { capture_client.GetNextPacketSize() } {
                    Ok(len) => len,
                    Err(_) => {
                        disconnected = true;
                        break;
                    }
                };
                if packet_len == 0 {
                    break;
                }

                let mut data_ptr: *mut u8 = ptr::null_mut();
                let mut frames: u32 = 0;
                let mut flags: u32 = 0;
                if unsafe {
                    capture_client.GetBuffer(&mut data_ptr, &mut frames, &mut flags, None, None)
                }
                .is_err()
                {
                    disconnected = true;
                    break;
                }

                if frames > 0 && !paused.load(Ordering::Relaxed) {
                    let silent = (flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32) != 0;
                    let raw = decode_packet_to_f32(
                        data_ptr,
                        frames as usize,
                        info.channels as usize,
                        info.bits_per_sample,
                        info.is_float,
                        silent,
                    );
                    let pcm_16k = mix_to_mono_and_resample(
                        &raw,
                        info.channels as usize,
                        info.sample_rate,
                        TARGET_SAMPLE_RATE,
                    );
                    if !pcm_16k.is_empty() {
                        let rms = compute_rms(&pcm_16k);
                        rms_out.store(rms.to_bits(), Ordering::Relaxed);
                        if rms >= 0.0008 {
                            last_audio_ms.store(now_ms(), Ordering::Relaxed);
                        }
                        if let Err(std::sync::mpsc::TrySendError::Disconnected(_)) =
                            tx.try_send(pcm_16k)
                        {
                            unsafe {
                                let _ = capture_client.ReleaseBuffer(frames);
                                let _ = audio_client.Stop();
                            }
                            return;
                        }
                    }
                }

                let _ = unsafe { capture_client.ReleaseBuffer(frames) };
            }
        }

        unsafe {
            let _ = audio_client.Stop();
        }
        if !stop.load(Ordering::Relaxed) && disconnected {
            log_line(&format!("{} device changed, reconnecting...", src_label));
            on_status(format!("{}设备变动，正在重连...", src_label));
            thread::sleep(Duration::from_millis(500));
        }
    }
}
