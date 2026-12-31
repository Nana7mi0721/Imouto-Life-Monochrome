//! Tests for M0 `wolf-audio` upgrades:
//! * Byte-source loader (`AudioLoader`, priority `overlays > loose files > loader`, security checks)
//! * Bounded-memory (< 2 MiB) streaming BGM & BGS decoding, loop-point wrapping, and cancellation
//! * Bounded SE LRU cache (64 entries / 24 MiB cap) and `prewarm_se`
//! * `SoundCmd.pitch` resampling (200 -> 2x, 50 -> 0.5x, <=0 -> 1.0x)
//! * `pause()` / `resume()` freezing voice cursors and envelopes cleanly

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use wolf_audio::decode::decode_bytes_with_hint;
use wolf_audio::{
    AudioError, AudioLoader, Engine, Mixer, StreamLoop, StreamingAudio, SE_CACHE_MAX_BYTES,
    SE_CACHE_MAX_ENTRIES, STREAM_RING_CAPACITY_SAMPLES,
};
use wolf_vm::{SoundAction, SoundChannel, SoundCmd};

/// Build a valid 16-bit PCM WAV byte buffer from interleaved `i16` samples.
fn wav_bytes(samples: &[i16], rate: u32, channels: u16) -> Vec<u8> {
    let data_len = (samples.len() * 2) as u32;
    let byte_rate = rate * u32::from(channels) * 2;
    let block_align = channels * 2;
    let mut out = Vec::with_capacity(44 + data_len as usize);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + data_len).to_le_bytes());
    out.extend_from_slice(b"WAVE");
    out.extend_from_slice(b"fmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&channels.to_le_bytes());
    out.extend_from_slice(&rate.to_le_bytes());
    out.extend_from_slice(&byte_rate.to_le_bytes());
    out.extend_from_slice(&block_align.to_le_bytes());
    out.extend_from_slice(&16u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_len.to_le_bytes());
    for sample in samples {
        out.extend_from_slice(&sample.to_le_bytes());
    }
    out
}

fn f32_to_i16(v: f32) -> i16 {
    (v.clamp(-1.0, 1.0) * 32_768.0)
        .round()
        .clamp(-32_768.0, 32_767.0) as i16
}

fn ramp_wav(start: f32, step: f32, frames: usize, rate: u32) -> Vec<u8> {
    let samples: Vec<i16> = (0..frames)
        .map(|i| f32_to_i16(start + i as f32 * step))
        .collect();
    wav_bytes(&samples, rate, 1)
}

fn const_wav(value: f32, frames: usize, rate: u32, channels: u16) -> Vec<u8> {
    let sample = f32_to_i16(value);
    wav_bytes(&vec![sample; frames * channels as usize], rate, channels)
}

fn make_map_loader(files: HashMap<String, Vec<u8>>, calls: Arc<AtomicUsize>) -> AudioLoader {
    Arc::new(move |path: &str| {
        calls.fetch_add(1, Ordering::SeqCst);
        files
            .get(path)
            .cloned()
            .ok_or_else(|| AudioError::Io(format!("not in virtual pak: {path}")))
    })
}

fn scratch_dir(name: &str) -> PathBuf {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join("target/test-scratch/streaming_and_lru")
        .join(name);
    let _ = std::fs::remove_dir_all(&path);
    std::fs::create_dir_all(&path).expect("create scratch dir");
    path
}

fn sound_cmd(
    channel: SoundChannel,
    action: SoundAction,
    file: &str,
    volume: i32,
    frames: i32,
    pitch: i32,
) -> SoundCmd {
    SoundCmd {
        channel,
        action,
        file: file.to_owned(),
        volume,
        frames,
        pitch,
    }
}

// ---------------------------------------------------------------------------
// 1. Byte-source loader, priority, hints, and security boundaries
// ---------------------------------------------------------------------------

#[test]
fn decode_bytes_with_hint_decodes_wav_buffer() {
    let wav = const_wav(0.5, 32, 48_000, 1);
    let decoded = decode_bytes_with_hint(wav, Some("wav")).expect("decode wav with hint");
    assert_eq!(decoded.sample_rate, 48_000);
    assert_eq!(decoded.channels, 1);
    assert_eq!(decoded.frames(), 32);
    assert!((decoded.sample(0, 0) - 0.5).abs() < 1e-3);
}

#[test]
fn loader_priority_is_overlays_then_loose_files_then_loader_and_blocks_traversal() {
    let base = scratch_dir("priority_base");
    let overlay = scratch_dir("priority_overlay");
    std::fs::create_dir_all(base.join("BGM")).expect("base BGM");
    std::fs::create_dir_all(overlay.join("BGM")).expect("overlay BGM");

    std::fs::write(base.join("BGM/loose.wav"), const_wav(0.4, 256, 48_000, 1))
        .expect("write loose");
    std::fs::write(base.join("BGM/over.wav"), const_wav(0.4, 256, 48_000, 1))
        .expect("write base over");
    std::fs::write(overlay.join("BGM/over.wav"), const_wav(0.8, 256, 48_000, 1))
        .expect("write overlay over");

    let mut pak = HashMap::new();
    pak.insert("BGM/over.wav".into(), const_wav(0.2, 256, 48_000, 1));
    pak.insert("BGM/loose.wav".into(), const_wav(0.2, 256, 48_000, 1));
    pak.insert("BGM/pak_only.wav".into(), const_wav(0.6, 256, 48_000, 1));
    pak.insert("../escape.wav".into(), const_wav(0.9, 256, 48_000, 1));

    let calls = Arc::new(AtomicUsize::new(0));
    let mut engine = Engine::null_with_overlays(&base, vec![overlay.clone()]);
    engine.set_loader(make_map_loader(pak, Arc::clone(&calls)));

    // Overlay wins over base loose file and loader.
    engine.play_bgm("BGM/over.wav", true).expect("overlay bgm");
    let s = engine.render_offline(8)[0];
    assert!((s - 0.8).abs() < 1e-3, "expected overlay 0.8, got {s}");
    assert_eq!(calls.load(Ordering::SeqCst), 0);

    // Loose file under asset_root wins over loader.
    engine.play_bgm("BGM/loose.wav", true).expect("loose bgm");
    let s = engine.render_offline(8)[0];
    assert!((s - 0.4).abs() < 1e-3, "expected loose 0.4, got {s}");
    assert_eq!(calls.load(Ordering::SeqCst), 0);

    // Missing on disk -> falls back to loader.
    engine
        .play_bgm("BGM/pak_only.wav", true)
        .expect("pak_only bgm");
    let s = engine.render_offline(8)[0];
    assert!((s - 0.6).abs() < 1e-3, "expected pak 0.6, got {s}");
    assert_eq!(calls.load(Ordering::SeqCst), 1);

    // Traversal / NUL / rooted paths must be rejected BEFORE reaching the loader.
    assert!(engine.play_bgm("../escape.wav", true).is_err());
    assert!(engine.play_bgm("BGM/\0bad.wav", true).is_err());
    assert!(engine.play_bgm("/BGM/pak_only.wav", true).is_err());
    assert_eq!(
        calls.load(Ordering::SeqCst),
        1,
        "unsafe paths must never invoke the loader"
    );

    // clear_loader disables pak fallback.
    engine.clear_loader();
    engine.stop_bgm(0);
    assert!(engine.play_bgm("BGM/pak_only.wav", true).is_err());

    let _ = std::fs::remove_dir_all(&base);
    let _ = std::fs::remove_dir_all(&overlay);
}

// ---------------------------------------------------------------------------
// 2. Streaming BGM & BGS: memory cap, fades, no-retrigger, cancellation
// ---------------------------------------------------------------------------

#[test]
fn streaming_bgm_and_bgs_stay_under_2mib_and_support_fades_and_no_retrigger() {
    let mut pak = HashMap::new();
    // 1 second of stereo audio at 48 kHz (96,000 samples > ring capacity 65,536).
    let mut step_samples = vec![0i16; 24_000 * 2];
    step_samples.extend(std::iter::repeat_n(f32_to_i16(0.5), 24_000 * 2));
    pak.insert("BGM/step.wav".into(), wav_bytes(&step_samples, 48_000, 2));
    pak.insert("BGS/rain.wav".into(), const_wav(0.25, 48_000, 48_000, 2));

    let calls = Arc::new(AtomicUsize::new(0));
    let mut engine = Engine::null_with_loader(48_000, 2, make_map_loader(pak, Arc::clone(&calls)));

    engine
        .play_bgm_with_fade("BGM/step.wav", true, 1.0, 6)
        .expect("stream bgm");
    engine
        .play_bgs_with_fade("BGS/rain.wav", true, 1.0, 0)
        .expect("stream bgs");

    assert!(engine.bgm_playing());
    assert!(engine.bgs_playing());

    // Both streaming voices must stay strictly under 2 MiB for their ring buffers.
    let bgm_mem = engine.bgm_stream_memory_bytes().expect("streaming bgm");
    let bgs_mem = engine.bgs_stream_memory_bytes().expect("streaming bgs");
    assert_eq!(bgm_mem, STREAM_RING_CAPACITY_SAMPLES * 4);
    assert_eq!(bgs_mem, STREAM_RING_CAPACITY_SAMPLES * 4);
    assert!(bgm_mem < 2 * 1024 * 1024);
    assert!(bgs_mem < 2 * 1024 * 1024);

    // Advance past the silent first half of BGM/step.wav (24,000 frames) and past the 6-frame fade-in.
    let rendered = engine.render_offline(30_000);
    let last = *rendered.last().expect("samples");
    assert!(
        (last - 0.75).abs() < 1e-2,
        "BGM 0.5 + BGS 0.25 should sum to 0.75, got {last}"
    );

    // Repeating the same BGM track updates volume without restarting or reloading.
    let gen_before = engine.bgm_stream_generation();
    let calls_before = calls.load(Ordering::SeqCst);
    engine
        .play_bgm_with_volume("BGM/step.wav", true, 0.5)
        .expect("same-track repeat");
    assert_eq!(engine.bgm_stream_generation(), gen_before);
    assert_eq!(calls.load(Ordering::SeqCst), calls_before);

    let after = engine.render_offline(32);
    // BGM 0.5 * 0.5 + BGS 0.25 = 0.50.
    assert!(
        (after[0] - 0.50).abs() < 1e-2,
        "expected BGM 0.25 + BGS 0.25 = 0.50, got {}",
        after[0]
    );

    // Fade-out BGM cleanly while leaving streaming BGS active.
    engine.stop_bgm(6);
    let _ = engine.render_offline(5_000);
    assert!(!engine.bgm_playing());
    assert!(engine.bgs_playing());
    let bgs_only = engine.render_offline(16);
    assert!((bgs_only[0] - 0.25).abs() < 1e-2);
}

#[test]
fn streaming_generation_and_cancellation_terminate_decoder_threads_promptly() {
    // Long looping audio whose background decoder thread blocks on a full ring buffer.
    let long_wav = Arc::new(const_wav(0.3, 96_000, 48_000, 2));
    let stream = StreamingAudio::open_bytes(Arc::clone(&long_wav), Some("wav"), true, 1)
        .expect("open streaming audio");
    assert!(stream.ring_memory_bytes() < 2 * 1024 * 1024);
    assert_eq!(stream.generation(), 1);
    assert!(!stream.is_finished());

    // Cancelling wakes the blocked background thread so it exits promptly.
    stream.cancel();
    let deadline = Instant::now() + Duration::from_secs(2);
    while !stream.is_finished() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(
        stream.is_finished(),
        "cancelled streaming decoder thread must exit promptly"
    );

    // Engine increments monotonic generation when replacing tracks.
    let mut pak = HashMap::new();
    pak.insert("BGM/a.wav".into(), (*long_wav).clone());
    pak.insert("BGM/b.wav".into(), const_wav(0.6, 96_000, 48_000, 2));
    let calls = Arc::new(AtomicUsize::new(0));
    let mut engine = Engine::null_with_loader(48_000, 2, make_map_loader(pak, calls));

    engine.play_bgm("BGM/a.wav", true).expect("play a");
    let gen_a = engine.bgm_stream_generation().expect("gen a");
    engine.play_bgm("BGM/b.wav", true).expect("play b");
    let gen_b = engine.bgm_stream_generation().expect("gen b");
    assert!(gen_b > gen_a, "generation must advance monotonically");
    let sample = engine.render_offline(16)[0];
    assert!((sample - 0.6).abs() < 1e-2);
}

#[test]
fn streaming_bgm_from_disk_file_loops_and_terminates_cleanly() {
    let root = scratch_dir("disk_stream");
    std::fs::create_dir_all(root.join("BGM")).expect("BGM dir");
    // 100 frames of 0.4 followed by 100 frames of 0.8 (looping seamlessly past 200 frames).
    let mut samples = vec![f32_to_i16(0.4); 100];
    samples.extend(std::iter::repeat_n(f32_to_i16(0.8), 100));
    std::fs::write(root.join("BGM/disk.wav"), wav_bytes(&samples, 48_000, 1)).expect("write disk");

    let mut engine = Engine::null_with_overlays(&root, Vec::new());
    engine.play_bgm("BGM/disk.wav", true).expect("disk bgm");
    assert!(engine.bgm_stream_memory_bytes().unwrap() < 2 * 1024 * 1024);

    // Render 350 frames stereo (200-frame track loops back to frame 0 at frame 200).
    let out = engine.render_offline(350);
    // Frame 10 -> 0.4, frame 150 -> 0.8, frame 210 -> 0.4 (wrapped!), frame 320 -> 0.8.
    assert!((out[10 * 2] - 0.4).abs() < 1e-2);
    assert!((out[150 * 2] - 0.8).abs() < 1e-2);
    assert!((out[210 * 2] - 0.4).abs() < 1e-2);
    assert!((out[320 * 2] - 0.8).abs() < 1e-2);

    drop(engine);
    let _ = std::fs::remove_dir_all(&root);
}

// ---------------------------------------------------------------------------
// 3. Streaming exact loop points (LOOPSTART / LOOPLENGTH)
// ---------------------------------------------------------------------------

#[test]
fn streaming_audio_wraps_exact_loop_points_seamless() {
    // 6-frame ramp: [0.0, 0.1, 0.2, 0.3, 0.4, 0.5] with loop [2, 4).
    // Expected stream output: 0.0, 0.1, 0.2, 0.3, 0.2, 0.3, 0.2, 0.3.
    let wav = Arc::new(ramp_wav(0.0, 0.1, 6, 48_000));
    let stream = StreamingAudio::open_bytes_with_loop(
        Arc::clone(&wav),
        Some("wav"),
        true,
        Some(StreamLoop {
            start: 2,
            end: Some(4),
        }),
        1,
    )
    .expect("open looping stream");
    assert_eq!(stream.loop_start(), Some(2));
    assert_eq!(stream.loop_end(), Some(4));

    let mut mixer = Mixer::new(48_000, 1);
    mixer.play_bgm_stream(stream, 1.0, 0, 1.0);
    let out = mixer.render(8);
    let expected = [0.0f32, 0.1, 0.2, 0.3, 0.2, 0.3, 0.2, 0.3];
    for (i, (got, want)) in out.iter().zip(expected.iter()).enumerate() {
        assert!(
            (got - want).abs() < 1e-3,
            "loop frame {i}: got {got}, want {want}"
        );
    }

    // LOOPSTART without LOOPLENGTH wraps at EOF back to loop_start.
    let stream_eof_loop = StreamingAudio::open_bytes_with_loop(
        wav,
        Some("wav"),
        true,
        Some(StreamLoop {
            start: 3,
            end: None,
        }),
        2,
    )
    .expect("open eof-looping stream");
    let mut mixer = Mixer::new(48_000, 1);
    mixer.play_bgm_stream(stream_eof_loop, 1.0, 0, 1.0);
    let out = mixer.render(9);
    let expected = [0.0f32, 0.1, 0.2, 0.3, 0.4, 0.5, 0.3, 0.4, 0.5];
    for (i, (got, want)) in out.iter().zip(expected.iter()).enumerate() {
        assert!(
            (got - want).abs() < 1e-3,
            "eof-loop frame {i}: got {got}, want {want}"
        );
    }
}

// ---------------------------------------------------------------------------
// 4. SE LRU cache (hit reuse, 64-entry cap, 24 MiB cap, prewarm_se)
// ---------------------------------------------------------------------------

#[test]
fn se_lru_cache_avoids_redecode_evicts_at_64_entries_and_prewarms() {
    let mut pak = HashMap::new();
    for i in 0..70 {
        pak.insert(format!("SE/cue_{i:02}.wav"), const_wav(0.25, 16, 48_000, 1));
    }
    let calls = Arc::new(AtomicUsize::new(0));
    let mut engine = Engine::null_with_loader(48_000, 1, make_map_loader(pak, Arc::clone(&calls)));

    // Prewarm two cues and one missing file.
    let warmed = engine.prewarm_se(&["SE/cue_00.wav", "SE/cue_01.wav", "SE/missing.wav"]);
    assert_eq!(warmed, 2);
    assert_eq!(engine.se_cache_stats().0, 2);
    assert_eq!(calls.load(Ordering::SeqCst), 3);

    // Playing a prewarmed SE hits the cache with zero extra loader calls.
    engine.play_se("SE/cue_00.wav").expect("cached cue_00");
    engine
        .play_se("SE/cue_00.wav")
        .expect("cached cue_00 again");
    assert_eq!(
        calls.load(Ordering::SeqCst),
        3,
        "cache hits must not call the loader or re-decode"
    );

    // Fill up to SE_CACHE_MAX_ENTRIES (64) with cues 02..64 (total 64 entries).
    for i in 2..SE_CACHE_MAX_ENTRIES {
        engine
            .play_se(&format!("SE/cue_{i:02}.wav"))
            .expect("fill cache");
    }
    assert_eq!(engine.se_cache_stats().0, SE_CACHE_MAX_ENTRIES);

    // Touch cue_00 so cue_01 is the least-recently-used entry.
    let calls_before_touch = calls.load(Ordering::SeqCst);
    engine.play_se("SE/cue_00.wav").expect("touch cue_00");
    assert_eq!(calls.load(Ordering::SeqCst), calls_before_touch);

    // Inserting cue_64 must evict cue_01 (LRU), keeping cue_00 resident.
    engine.play_se("SE/cue_64.wav").expect("evict lru");
    assert_eq!(engine.se_cache_stats().0, SE_CACHE_MAX_ENTRIES);

    let calls_after_evict = calls.load(Ordering::SeqCst);
    engine
        .play_se("SE/cue_00.wav")
        .expect("cue_00 still cached");
    assert_eq!(
        calls.load(Ordering::SeqCst),
        calls_after_evict,
        "recently touched cue_00 must survive eviction"
    );

    // cue_01 was evicted, so playing it invokes the loader again.
    engine.play_se("SE/cue_01.wav").expect("reload cue_01");
    assert_eq!(
        calls.load(Ordering::SeqCst),
        calls_after_evict + 1,
        "evicted LRU entry cue_01 must reload on next play"
    );
}

#[test]
fn se_lru_cache_enforces_24mib_byte_cap() {
    // Each WAV decodes to 1,572,864 f32 samples = 6 MiB of PCM.
    // Five cues = 30 MiB > SE_CACHE_MAX_BYTES (24 MiB), so at most 4 stay cached.
    let samples_6mib = 6 * 1024 * 1024 / 4;
    let big_wav = wav_bytes(&vec![1000i16; samples_6mib], 48_000, 1);
    let mut pak = HashMap::new();
    for i in 0..5 {
        pak.insert(format!("SE/big_{i}.wav"), big_wav.clone());
    }
    let calls = Arc::new(AtomicUsize::new(0));
    let mut engine = Engine::null_with_loader(48_000, 1, make_map_loader(pak, Arc::clone(&calls)));

    for i in 0..5 {
        engine
            .play_se(&format!("SE/big_{i}.wav"))
            .expect("play 6 MiB SE");
        engine.stop_all_se();
    }

    let (entries, bytes) = engine.se_cache_stats();
    assert!(
        bytes <= SE_CACHE_MAX_BYTES,
        "cache bytes {bytes} exceeded cap {SE_CACHE_MAX_BYTES}"
    );
    assert_eq!(entries, 4, "4 * 6 MiB = 24 MiB should remain cached");
    assert_eq!(calls.load(Ordering::SeqCst), 5);

    // big_0 was evicted by big_4, while big_4 is still cached.
    engine.play_se("SE/big_4.wav").expect("big_4 cached");
    assert_eq!(calls.load(Ordering::SeqCst), 5);
    engine.play_se("SE/big_0.wav").expect("big_0 evicted");
    assert_eq!(calls.load(Ordering::SeqCst), 6);
}

// ---------------------------------------------------------------------------
// 5. SoundCmd.pitch (200 -> 2x, 50 -> 0.5x, 0 -> 1.0x fallback)
// ---------------------------------------------------------------------------

#[test]
fn sound_cmd_pitch_scales_playback_speed_for_bgm_and_se() {
    let mut pak = HashMap::new();
    // Mono ramp at 48 kHz: frame i has value 0.05 * i.
    pak.insert("SE/ramp.wav".into(), ramp_wav(0.0, 0.05, 16, 48_000));
    pak.insert("BGM/ramp.wav".into(), ramp_wav(0.0, 0.05, 16, 48_000));
    let calls = Arc::new(AtomicUsize::new(0));
    let loader = make_map_loader(pak, calls);

    // 200% pitch -> 2x speed: frames 0, 2, 4, 6 -> 0.0, 0.10, 0.20, 0.30.
    let mut engine = Engine::null_with_loader(48_000, 1, Arc::clone(&loader));
    engine.apply_sound_cmd(&sound_cmd(
        SoundChannel::Se,
        SoundAction::Play,
        "SE/ramp.wav",
        100,
        0,
        200,
    ));
    let out_2x = engine.render_offline(4);
    for (i, want) in [0.0f32, 0.10, 0.20, 0.30].iter().enumerate() {
        assert!(
            (out_2x[i] - want).abs() < 1e-3,
            "SE pitch 200 frame {i}: got {}, want {want}",
            out_2x[i]
        );
    }

    // 50% pitch -> 0.5x speed: positions 0.0, 0.5, 1.0, 1.5 -> 0.0, 0.025, 0.05, 0.075.
    let mut engine = Engine::null_with_loader(48_000, 1, Arc::clone(&loader));
    engine.apply_sound_cmd(&sound_cmd(
        SoundChannel::Bgm,
        SoundAction::Play,
        "BGM/ramp.wav",
        100,
        0,
        50,
    ));
    let out_half = engine.render_offline(4);
    for (i, want) in [0.0f32, 0.025, 0.05, 0.075].iter().enumerate() {
        assert!(
            (out_half[i] - want).abs() < 1e-3,
            "BGM pitch 50 frame {i}: got {}, want {want}",
            out_half[i]
        );
    }

    // pitch == 0 (or negative) safely falls back to 1.0x speed: 0.0, 0.05, 0.10, 0.15.
    let mut engine = Engine::null_with_loader(48_000, 1, loader);
    engine.apply_sound_cmd(&sound_cmd(
        SoundChannel::Se,
        SoundAction::Play,
        "SE/ramp.wav",
        100,
        0,
        0,
    ));
    let out_zero = engine.render_offline(4);
    for (i, want) in [0.0f32, 0.05, 0.10, 0.15].iter().enumerate() {
        assert!(
            (out_zero[i] - want).abs() < 1e-3,
            "SE pitch 0 fallback frame {i}: got {}, want {want}",
            out_zero[i]
        );
    }
}

// ---------------------------------------------------------------------------
// 6. Lifecycle pause() / resume()
// ---------------------------------------------------------------------------

#[test]
fn pause_emits_silence_without_advancing_cursors_and_resumes_seamlessly() {
    let mut pak = HashMap::new();
    pak.insert("BGM/ramp.wav".into(), ramp_wav(0.0, 0.05, 20, 48_000));
    pak.insert("SE/beep.wav".into(), const_wav(0.2, 4, 48_000, 1));
    let calls = Arc::new(AtomicUsize::new(0));
    let mut engine = Engine::null_with_loader(48_000, 1, make_map_loader(pak, calls));

    engine.play_bgm("BGM/ramp.wav", true).expect("play bgm");
    engine.play_se("SE/beep.wav").expect("play se");

    // Play 2 frames: BGM [0.0, 0.05] + SE [0.2, 0.2] = [0.2, 0.25].
    let before = engine.render_offline(2);
    assert!((before[0] - 0.20).abs() < 1e-3);
    assert!((before[1] - 0.25).abs() < 1e-3);

    // Pause: outputs complete silence and does not consume SE or BGM frames.
    engine.pause();
    assert!(engine.is_paused());
    let paused = engine.render_offline(64);
    assert!(paused.iter().all(|&s| s == 0.0));
    assert!(engine.bgm_playing());
    assert_eq!(engine.se_count(), 1);

    // Resume: picks up at exact frame 2 (BGM 0.10 + SE 0.20 = 0.30, then 0.15 + 0.20 = 0.35,
    // then SE expires leaving BGM 0.20).
    engine.resume();
    assert!(!engine.is_paused());
    let resumed = engine.render_offline(3);
    assert!(
        (resumed[0] - 0.30).abs() < 1e-3,
        "frame 2 after resume: got {}",
        resumed[0]
    );
    assert!(
        (resumed[1] - 0.35).abs() < 1e-3,
        "frame 3 after resume: got {}",
        resumed[1]
    );
    assert!(
        (resumed[2] - 0.20).abs() < 1e-3,
        "frame 4 after SE ended: got {}",
        resumed[2]
    );
    assert_eq!(engine.se_count(), 0);
}
