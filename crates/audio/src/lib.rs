use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{SampleFormat, SampleRate, StreamConfig};
use parking_lot::Mutex;
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{mpsc, Arc};
use std::thread;
use std::time::Duration;
use thiserror::Error;
use tracing::{info, warn};

const MAX_RING_SAMPLES: usize = 48_000 * 2 / 6; // ~166ms cap absorbs Wi-Fi jitter while staying ultra-low latency
const CHUNK_SAMPLES: usize = 480; // 240 stereo frames = 5ms @ 48kHz (fits inside 1 UDP MTU)
const SILENCE_GATE_PEAK: i16 = 8;
const AUDIO_INIT_TIMEOUT: Duration = Duration::from_secs(4);

#[derive(Debug, Error)]
pub enum AudioError {
    #[error("no audio device available: {0}")]
    NoDevice(String),
    #[error("audio stream error: {0}")]
    Stream(String),
}

struct PeerAudioChannel {
    ring: VecDeque<i16>,
    volume: f32,
    muted: bool,
    peak_level: f32,
    last_sample: [f32; 2],
}

impl Default for PeerAudioChannel {
    fn default() -> Self {
        Self {
            ring: VecDeque::with_capacity(MAX_RING_SAMPLES),
            volume: 1.0,
            muted: false,
            peak_level: 0.0,
            last_sample: [0.0; 2],
        }
    }
}

/// Host-side multi-peer real-time mixer & DAC playback engine for the LAN Audio Bridge.
/// Receives encrypted 48kHz stereo PCM frames from connected peers over UDP and mixes them
/// smoothly into the Host's default headphones/speakers with per-peer volume & mute controls.
pub struct AudioBridgeMixer {
    channels: Arc<Mutex<HashMap<String, PeerAudioChannel>>>,
    output_rate: Arc<AtomicU32>,
    output_channels: Arc<AtomicU32>,
    stop: Arc<AtomicBool>,
    device_name: String,
}

impl AudioBridgeMixer {
    pub fn start() -> Result<Self, AudioError> {
        let channels: Arc<Mutex<HashMap<String, PeerAudioChannel>>> =
            Arc::new(Mutex::new(HashMap::new()));
        let output_rate = Arc::new(AtomicU32::new(48_000));
        let output_channels = Arc::new(AtomicU32::new(2));
        let stop = Arc::new(AtomicBool::new(false));

        let th_channels = Arc::clone(&channels);
        let th_rate = Arc::clone(&output_rate);
        let th_ch = Arc::clone(&output_channels);
        let th_stop = Arc::clone(&stop);
        let (ready_tx, ready_rx) = mpsc::channel::<Result<String, String>>();

        thread::Builder::new()
            .name("crosslink-audio-mixer".into())
            .spawn(move || {
                let host = cpal::default_host();
                let Some(device) = host.default_output_device() else {
                    let _ = ready_tx.send(Err("未检测到系统默认音频输出设备".into()));
                    return;
                };
                let dev_name = device.name().unwrap_or_else(|_| "Default Output".into());
                let supported = match device.default_output_config() {
                    Ok(c) => c,
                    Err(e) => {
                        let _ = ready_tx.send(Err(format!("获取输出音频配置失败: {e}")));
                        return;
                    }
                };

                let sample_format = supported.sample_format();
                let sr = supported.sample_rate().0;
                let ch = supported.channels() as usize;
                th_rate.store(sr, Ordering::Release);
                th_ch.store(ch.max(1) as u32, Ordering::Release);

                let config: StreamConfig = supported.into();
                let err_fn = |err| {
                    tracing::trace!(target: "crosslink_count", audio_errors = 1u64);
                    warn!("Audio mixer output error: {err}");
                };

                let mix_cb_channels = Arc::clone(&th_channels);
                let stream_res = match sample_format {
                    SampleFormat::F32 => device.build_output_stream(
                        &config,
                        move |out: &mut [f32], _| {
                            mix_into_f32(&mix_cb_channels, out, ch);
                        },
                        err_fn,
                        None,
                    ),
                    SampleFormat::I16 => {
                        let mut scratch = Vec::<f32>::with_capacity(2048);
                        device.build_output_stream(
                            &config,
                            move |out: &mut [i16], _| {
                                scratch.resize(out.len(), 0.0);
                                mix_into_f32(&mix_cb_channels, &mut scratch, ch);
                                for (dst, src) in out.iter_mut().zip(scratch.iter()) {
                                    *dst = (src * 32767.0) as i16;
                                }
                            },
                            err_fn,
                            None,
                        )
                    }
                    SampleFormat::U16 => {
                        let mut scratch = Vec::<f32>::with_capacity(2048);
                        device.build_output_stream(
                            &config,
                            move |out: &mut [u16], _| {
                                scratch.resize(out.len(), 0.0);
                                mix_into_f32(&mix_cb_channels, &mut scratch, ch);
                                for (dst, src) in out.iter_mut().zip(scratch.iter()) {
                                    *dst = ((src.clamp(-1.0, 1.0) * 0.5 + 0.5) * 65535.0) as u16;
                                }
                            },
                            err_fn,
                            None,
                        )
                    }
                    other => {
                        let _ = ready_tx.send(Err(format!("不支持的音频输出采样格式: {other:?}")));
                        return;
                    }
                };

                let stream = match stream_res {
                    Ok(s) => s,
                    Err(e) => {
                        let _ = ready_tx.send(Err(format!("打开音频输出流失败: {e}")));
                        return;
                    }
                };

                if let Err(e) = stream.play() {
                    let _ = ready_tx.send(Err(format!("启动音频播放失败: {e}")));
                    return;
                }

                tracing::info!(target: "crosslink_audit", event = "audio.output", rate = sr, channels = ch);
                info!("LAN Audio Bridge mixer active on '{dev_name}' ({sr}Hz, {ch}ch)");
                let _ = ready_tx.send(Ok(dev_name));

                while !th_stop.load(Ordering::Acquire) {
                    thread::sleep(Duration::from_millis(40));
                }
                drop(stream);
            })
            .map_err(|e| AudioError::Stream(e.to_string()))?;

        match ready_rx.recv_timeout(AUDIO_INIT_TIMEOUT) {
            Ok(Ok(device_name)) => Ok(Self {
                channels,
                output_rate,
                output_channels,
                stop,
                device_name,
            }),
            Ok(Err(e)) => Err(AudioError::NoDevice(e)),
            Err(_) => {
                stop.store(true, Ordering::SeqCst);
                Err(AudioError::Stream("音频输出设备初始化超时，请检查默认播放设备".into()))
            }
        }
    }

    pub fn device_name(&self) -> &str {
        &self.device_name
    }

    /// Push incoming decrypted PCM audio samples from a remote peer into its mixer ring buffer.
    pub fn push_remote_pcm(&self, peer_id: &str, src_rate: u32, src_channels: u8, samples: &[i16]) {
        if samples.is_empty() || src_rate == 0 {
            return;
        }
        let dst_rate = self.output_rate.load(Ordering::Relaxed).max(8000);
        let dst_ch = self.output_channels.load(Ordering::Relaxed).clamp(1, 2) as usize;
        let src_ch = src_channels.clamp(1, 2) as usize;

        // Compute normalized peak level for live UI VU meters.
        let max_abs = samples
            .iter()
            .fold(0i32, |acc, &s| acc.max((s as i32).abs()));
        let level = (max_abs as f32 / 32768.0).clamp(0.0, 1.0);

        // Zero-copy fast path when source matches DAC sample rate & channels (common 48kHz stereo).
        let resampled_opt = if src_rate == dst_rate && src_ch == dst_ch {
            None
        } else {
            Some(resample_pcm_i16(samples, src_rate, src_ch, dst_rate, dst_ch))
        };
        let slice: &[i16] = match resampled_opt.as_deref() {
            Some(v) => v,
            None => samples,
        };

        let mut map = self.channels.lock();
        let ch = map.entry(peer_id.to_string()).or_default();
        ch.peak_level = (ch.peak_level * 0.45 + level * 0.55).clamp(0.0, 1.0);
        if ch.muted {
            return;
        }
        let incoming = slice.len();
        if ch.ring.len() + incoming > MAX_RING_SAMPLES {
            let drop_n = (ch.ring.len() + incoming).saturating_sub(MAX_RING_SAMPLES);
            let actual = drop_n.min(ch.ring.len());
            tracing::trace!(target: "crosslink_count", audio_samples_discarded = actual as u64);
            ch.ring.drain(..actual);
        }
        ch.ring.extend(slice.iter().copied());
    }

    pub fn set_peer_gain(&self, peer_id: &str, volume: f32, muted: bool) {
        let mut map = self.channels.lock();
        let ch = map.entry(peer_id.to_string()).or_default();
        ch.volume = volume.clamp(0.0, 1.5);
        ch.muted = muted;
        if muted {
            ch.ring.clear();
            ch.peak_level = 0.0;
        }
    }

    pub fn remove_peer(&self, peer_id: &str) {
        self.channels.lock().remove(peer_id);
    }

    pub fn peer_levels(&self) -> HashMap<String, f32> {
        let mut map = self.channels.lock();
        let mut out = HashMap::with_capacity(map.len());
        for (id, ch) in map.iter_mut() {
            ch.peak_level *= 0.85;
            if ch.peak_level < 0.01 {
                ch.peak_level = 0.0;
            }
            out.insert(id.clone(), ch.peak_level);
        }
        out
    }

    pub fn stop(&self) {
        self.stop.store(true, Ordering::SeqCst);
    }
}

impl Drop for AudioBridgeMixer {
    fn drop(&mut self) {
        self.stop();
    }
}

fn mix_into_f32(
    channels: &Arc<Mutex<HashMap<String, PeerAudioChannel>>>,
    out: &mut [f32],
    out_ch: usize,
) {
    out.fill(0.0);
    let Some(mut map) = channels.try_lock() else {
        return;
    };
    let step_ch = out_ch.clamp(1, 2);
    for ch in map.values_mut() {
        if ch.muted {
            continue;
        }
        if ch.ring.is_empty() && ch.last_sample[0].abs() < 1e-4 && ch.last_sample[1].abs() < 1e-4 {
            continue;
        }
        let gain = ch.volume;
        let frames = out.len() / out_ch.max(1);
        for f in 0..frames {
            for c in 0..step_ch {
                let s = if let Some(raw) = ch.ring.pop_front() {
                    let v = raw as f32 / 32768.0;
                    ch.last_sample[c] = v;
                    v
                } else {
                    // Smooth exponential fade-out on brief network jitter underruns (eliminates audio clicks!).
                    ch.last_sample[c] *= 0.94;
                    ch.last_sample[c]
                };
                out[f * out_ch + c] += s * gain;
            }
        }
    }
    for sample in out.iter_mut() {
        *sample = (*sample).clamp(-0.98, 0.98);
    }
}

/// Fast linear resampler & mono/stereo channel mapper for arbitrary LAN peer sample rates.
pub fn resample_pcm_i16(
    input: &[i16],
    src_rate: u32,
    src_ch: usize,
    dst_rate: u32,
    dst_ch: usize,
) -> Vec<i16> {
    if src_rate == dst_rate && src_ch == dst_ch {
        return input.to_vec();
    }
    let src_frames = input.len() / src_ch.max(1);
    if src_frames == 0 {
        return Vec::new();
    }
    let dst_frames = ((src_frames as u64 * dst_rate as u64) / src_rate.max(1) as u64).max(1) as usize;
    let mut out = Vec::with_capacity(dst_frames * dst_ch);
    let ratio = src_frames as f64 / dst_frames as f64;

    for df in 0..dst_frames {
        let pos = df as f64 * ratio;
        let idx0 = (pos.floor() as usize).min(src_frames - 1);
        let idx1 = (idx0 + 1).min(src_frames - 1);
        let frac = (pos - idx0 as f64) as f32;

        for c in 0..dst_ch {
            let sc = c.min(src_ch - 1);
            let s0 = input[idx0 * src_ch + sc] as f32;
            let s1 = input[idx1 * src_ch + sc] as f32;
            out.push((s0 + (s1 - s0) * frac).round().clamp(-32768.0, 32767.0) as i16);
        }
    }
    out
}

/// Client-side system loopback audio capturer for LAN Audio Bridge.
/// - Windows: native WASAPI Loopback capture on the default speakers/headphones (zero drivers!)
/// - macOS: auto-selects installed loopback device (BlackHole / Loopback / Virtual) or default input
/// - Linux: auto-selects PipeWire/PulseAudio monitor source or default input
pub struct AudioLoopbackCapture {
    stop: Arc<AtomicBool>,
    source_name: String,
}

impl AudioLoopbackCapture {
    pub fn start<F>(on_pcm_chunk: F) -> Result<Self, AudioError>
    where
        F: Fn(u32, u8, &[i16]) + Send + 'static,
    {
        let stop = Arc::new(AtomicBool::new(false));
        let th_stop = Arc::clone(&stop);
        let (ready_tx, ready_rx) = mpsc::channel::<Result<String, String>>();

        thread::Builder::new()
            .name("crosslink-audio-capture".into())
            .spawn(move || {
                let host = cpal::default_host();

                #[cfg(windows)]
                let chosen = host.default_output_device().map(|d| (d, true));

                #[cfg(not(windows))]
                let chosen = {
                    let mut picked = None;
                    if let Ok(devs) = host.input_devices() {
                        for d in devs {
                            let name = d.name().unwrap_or_default().to_lowercase();
                            if name.contains("blackhole")
                                || name.contains("loopback")
                                || name.contains("soundflower")
                                || name.contains("monitor")
                                || name.contains("virtual")
                            {
                                picked = Some((d, false));
                                break;
                            }
                        }
                    }
                    picked.or_else(|| host.default_input_device().map(|d| (d, false)))
                };

                let Some((device, is_wasapi_loopback)) = chosen else {
                    let _ = ready_tx.send(Err("未找到可用于音频桥接的采集设备".into()));
                    return;
                };

                let dev_name = device.name().unwrap_or_else(|_| "Audio Source".into());

                let (sample_format, config) = if is_wasapi_loopback {
                    // On Windows WASAPI, opening an input stream on the default *output* device
                    // automatically activates native WASAPI Loopback desktop audio capture!
                    match device.default_output_config() {
                        Ok(c) => (c.sample_format(), StreamConfig::from(c)),
                        Err(e) => {
                            let _ = ready_tx.send(Err(format!("读取 WASAPI 回环配置失败: {e}")));
                            return;
                        }
                    }
                } else {
                    match device.default_input_config() {
                        Ok(c) => {
                            let fmt = c.sample_format();
                            let mut cfg: StreamConfig = c.into();
                            if cfg.sample_rate.0 == 0 {
                                cfg.sample_rate = SampleRate(48_000);
                            }
                            (fmt, cfg)
                        }
                        Err(e) => {
                            let _ = ready_tx.send(Err(format!("读取音频输入配置失败: {e}")));
                            return;
                        }
                    }
                };

                let sr = config.sample_rate.0;
                let ch = config.channels.clamp(1, 2) as u8;
                let raw_ch = config.channels as usize;

                // Pre-allocated single-lock zero-alloc dispatch helper for the real-time OS audio callback.
                struct CaptureState<F> {
                    pending: VecDeque<i16>,
                    conv: Vec<i16>,
                    on_chunk: F,
                }
                let cap_state = Arc::new(Mutex::new(CaptureState {
                    pending: VecDeque::with_capacity(CHUNK_SAMPLES * 4),
                    conv: Vec::with_capacity(2048),
                    on_chunk: on_pcm_chunk,
                }));

                let flush_chunks = move |st: &mut CaptureState<F>| {
                    let mut chunk = [0i16; CHUNK_SAMPLES];
                    // Cap pending backlog to avoid unbounded latency if callback bursts.
                    if st.pending.len() > CHUNK_SAMPLES * 12 {
                        let drop_n = st.pending.len() - CHUNK_SAMPLES * 4;
                        st.pending.drain(..drop_n);
                    }
                    while st.pending.len() >= CHUNK_SAMPLES {
                        let mut peak: i16 = 0;
                        for slot in &mut chunk {
                            let s = st.pending.pop_front().unwrap_or(0);
                            peak = peak.max(s.saturating_abs());
                            *slot = s;
                        }
                        if peak >= SILENCE_GATE_PEAK {
                            (st.on_chunk)(sr, ch, &chunk);
                        }
                    }
                };

                let err_fn = |err| {
                    tracing::trace!(target: "crosslink_count", audio_errors = 1u64);
                    warn!("Audio capture stream warning: {err}");
                };
                let st_f32 = Arc::clone(&cap_state);
                let st_i16 = Arc::clone(&cap_state);
                let st_u16 = Arc::clone(&cap_state);

                let stream_res = match sample_format {
                    SampleFormat::F32 => device.build_input_stream(
                        &config,
                        move |data: &[f32], _| {
                            let Some(mut st) = st_f32.try_lock() else {
                                return;
                            };
                            st.conv.clear();
                            if raw_ch <= 2 {
                                st.conv.reserve(data.len());
                                for &s in data {
                                    st.conv.push((s.clamp(-1.0, 1.0) * 32767.0) as i16);
                                }
                            } else {
                                for frame in data.chunks(raw_ch) {
                                    if frame.len() >= 2 {
                                        st.conv.push((frame[0].clamp(-1.0, 1.0) * 32767.0) as i16);
                                        st.conv.push((frame[1].clamp(-1.0, 1.0) * 32767.0) as i16);
                                    }
                                }
                            }
                            let n = st.conv.len();
                            for i in 0..n {
                                let v = st.conv[i];
                                st.pending.push_back(v);
                            }
                            flush_chunks(&mut st);
                        },
                        err_fn,
                        None,
                    ),
                    SampleFormat::I16 => device.build_input_stream(
                        &config,
                        move |data: &[i16], _| {
                            let Some(mut st) = st_i16.try_lock() else {
                                return;
                            };
                            if raw_ch <= 2 {
                                st.pending.extend(data.iter().copied());
                            } else {
                                for frame in data.chunks(raw_ch) {
                                    if frame.len() >= 2 {
                                        st.pending.push_back(frame[0]);
                                        st.pending.push_back(frame[1]);
                                    }
                                }
                            }
                            flush_chunks(&mut st);
                        },
                        err_fn,
                        None,
                    ),
                    SampleFormat::U16 => device.build_input_stream(
                        &config,
                        move |data: &[u16], _| {
                            let Some(mut st) = st_u16.try_lock() else {
                                return;
                            };
                            for &s in data {
                                st.pending.push_back((s as i32 - 32768) as i16);
                            }
                            flush_chunks(&mut st);
                        },
                        err_fn,
                        None,
                    ),
                    other => {
                        let _ = ready_tx.send(Err(format!("不支持的音频采集格式: {other:?}")));
                        return;
                    }
                };

                let stream = match stream_res {
                    Ok(s) => s,
                    Err(e) => {
                        let _ = ready_tx.send(Err(format!("创建音频采集流失败: {e}")));
                        return;
                    }
                };

                if let Err(e) = stream.play() {
                    let _ = ready_tx.send(Err(format!("启动音频采集失败: {e}")));
                    return;
                }

                info!(
                    "LAN Audio Bridge capture active on '{}' ({}Hz, {}ch, loopback={})",
                    dev_name, sr, ch, is_wasapi_loopback
                );
                let _ = ready_tx.send(Ok(dev_name));

                while !th_stop.load(Ordering::Acquire) {
                    thread::sleep(Duration::from_millis(40));
                }
                drop(stream);
            })
            .map_err(|e| AudioError::Stream(e.to_string()))?;

        match ready_rx.recv_timeout(AUDIO_INIT_TIMEOUT) {
            Ok(Ok(source_name)) => Ok(Self { stop, source_name }),
            Ok(Err(e)) => Err(AudioError::NoDevice(e)),
            Err(_) => {
                stop.store(true, Ordering::SeqCst);
                Err(AudioError::Stream("音频采集设备初始化超时，请检查麦克风/回环权限".into()))
            }
        }
    }

    pub fn source_name(&self) -> &str {
        &self.source_name
    }

    pub fn stop(&self) {
        self.stop.store(true, Ordering::SeqCst);
    }
}

impl Drop for AudioLoopbackCapture {
    fn drop(&mut self) {
        self.stop();
    }
}

pub fn is_audio_capture_supported() -> bool {
    let host = cpal::default_host();
    #[cfg(windows)]
    {
        host.default_output_device().is_some()
    }
    #[cfg(not(windows))]
    {
        host.default_input_device().is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resampler_handles_rate_and_channel_conversion() {
        let mono_24k: Vec<i16> = (0..240).map(|i| (i * 100) as i16).collect();
        let stereo_48k = resample_pcm_i16(&mono_24k, 24_000, 1, 48_000, 2);
        assert_eq!(stereo_48k.len(), 480 * 2);
        assert_eq!(stereo_48k[0], stereo_48k[1]);
    }
}
