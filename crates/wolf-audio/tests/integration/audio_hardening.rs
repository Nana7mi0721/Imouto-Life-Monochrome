//! Audio hardening regressions: bus gains, SE polyphony, allocation-free rendering
//! and safe loop wrapping.

use std::io::Write;
use std::path::{Path, PathBuf};

use wolf_audio::mixer::{Mixer, MAX_SE_VOICES};
use wolf_audio::{DecodedAudio, Engine};

fn constant(value: f32, frames: usize, rate: u32, channels: u16) -> DecodedAudio {
    DecodedAudio {
        sample_rate: rate,
        channels,
        samples: vec![value; frames * channels as usize],
        loop_start: None,
        loop_end: None,
    }
}

fn ramp(start: f32, step: f32, frames: usize, rate: u32) -> DecodedAudio {
    DecodedAudio {
        sample_rate: rate,
        channels: 1,
        samples: (0..frames).map(|i| start + i as f32 * step).collect(),
        loop_start: None,
        loop_end: None,
    }
}

/// Minimal 16-bit mono PCM WAV so path-based `Engine` calls can resolve a real file.
fn write_pcm16(path: &Path, rate: u32, samples: &[i16]) {
    let data_len = (samples.len() * 2) as u32;
    let mut bytes = Vec::with_capacity(44 + data_len as usize);
    bytes.extend_from_slice(b"RIFF");
    bytes.extend_from_slice(&(36 + data_len).to_le_bytes());
    bytes.extend_from_slice(b"WAVEfmt ");
    bytes.extend_from_slice(&16u32.to_le_bytes());
    bytes.extend_from_slice(&1u16.to_le_bytes());
    bytes.extend_from_slice(&1u16.to_le_bytes());
    bytes.extend_from_slice(&rate.to_le_bytes());
    bytes.extend_from_slice(&(rate * 2).to_le_bytes());
    bytes.extend_from_slice(&2u16.to_le_bytes());
    bytes.extend_from_slice(&16u16.to_le_bytes());
    bytes.extend_from_slice(b"data");
    bytes.extend_from_slice(&data_len.to_le_bytes());
    for sample in samples {
        bytes.extend_from_slice(&sample.to_le_bytes());
    }
    let mut file = std::fs::File::create(path).expect("create wav");
    file.write_all(&bytes).expect("write wav");
}

fn scratch_dir(name: &str) -> PathBuf {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join("target/test-scratch/audio_hardening")
        .join(name);
    let _ = std::fs::remove_dir_all(&path);
    std::fs::create_dir_all(&path).expect("scratch dir");
    path
}

fn tone_fixture(name: &str) -> (PathBuf, String) {
    let root = scratch_dir(name);
    std::fs::create_dir_all(root.join("BGM")).expect("BGM dir");
    let path = root.join("BGM/tone.wav");
    write_pcm16(&path, 48_000, &vec![i16::MAX; 48_000]);
    let relative = "BGM/tone.wav".to_owned();
    (root, relative)
}

// ---------------------------------------------------------------------------
// S4-02: the per-track volume must not be written into the master BGM gain
// ---------------------------------------------------------------------------

#[test]
fn repeating_a_bgm_command_does_not_square_the_track_volume() {
    let (root, file) = tone_fixture("repeat_bgm_volume");

    let mut engine = Engine::null_with_overlays(&root, Vec::new());
    engine
        .play_bgm_with_volume(&file, true, 0.25)
        .expect("first play");
    let first = engine.render_offline(64);
    assert!(
        (first[0] - 0.25).abs() < 1e-4,
        "first play should use the per-track gain: {}",
        first[0]
    );

    // The same SoundCmd is re-issued from another update branch. Before S4-02
    // this wrote 0.25 into the *master* BGM gain, so this render would be 0.0625.
    engine
        .play_bgm_with_volume(&file, true, 0.25)
        .expect("repeat play");
    let repeated = engine.render_offline(64);
    assert!(
        (repeated[0] - 0.25).abs() < 1e-4,
        "a repeat must update the voice, not attenuate the track twice: {}",
        repeated[0]
    );

    // A real master change stays independent: 1.0 track * 0.5 master = 0.5.
    engine.set_bgm_volume(0.5);
    engine
        .play_bgm_with_volume(&file, true, 1.0)
        .expect("repeat at full track gain");
    let mastered = engine.render_offline(64);
    assert!(
        (mastered[0] - 0.5).abs() < 1e-4,
        "repeat must not reset the master gain: {}",
        mastered[0]
    );

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn repeating_a_bgm_fade_command_does_not_write_the_master_gain() {
    let (root, file) = tone_fixture("repeat_bgm_fade");

    let mut engine = Engine::null_with_overlays(&root, Vec::new());
    engine
        .play_bgm_with_fade(&file, true, 0.5, 60)
        .expect("first play");
    // 60 game frames at 48 kHz is 48,000 output frames; render past the fade so
    // the repeat below is not still inside the fade-in envelope.
    let _ = engine.render_offline(50_000);
    engine
        .play_bgm_with_fade(&file, true, 0.5, 60)
        .expect("repeat play");
    let after = engine.render_offline(64);
    assert!(
        (after[0] - 0.5).abs() < 1e-4,
        "a repeated fade command must only update the live voice gain: {}",
        after[0]
    );

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn bgm_master_volume_scales_and_mutes_the_bgs_bus() {
    let mut mixer = Mixer::new(48_000, 1);
    mixer.play_bgm(constant(0.6, 4_800, 48_000, 1), true, 1.0);
    mixer.play_bgs_with_fade(constant(0.4, 4_800, 48_000, 1), true, 1.0, 0);

    // Master 0 silences both BGM and BGS ambience.
    mixer.set_bgm_volume(0.0);
    for sample in mixer.render(8) {
        assert!(
            sample.abs() < 1e-6,
            "BGM master 0 must mute the BGS bus too: {sample}"
        );
    }

    // Master 0.5 halves both BGM (0.3) and BGS (0.2) -> 0.5 total.
    mixer.set_bgm_volume(0.5);
    for sample in mixer.render(8) {
        assert!(
            (sample - 0.5).abs() < 1e-6,
            "BGM master 0.5 must scale both BGM and BGS: {sample}"
        );
    }

    // With BGM stopped, BGS alone is halved at master 0.5 and silent at master 0.0.
    mixer.stop_bgm(0);
    for sample in mixer.render(8) {
        assert!(
            (sample - 0.2).abs() < 1e-6,
            "BGS amplitude must halve at BGM master 0.5: {sample}"
        );
    }
    mixer.set_bgm_volume(0.0);
    for sample in mixer.render(8) {
        assert!(
            sample.abs() < 1e-6,
            "BGS alone must be completely silent at BGM master 0.0: {sample}"
        );
    }
}

#[test]
fn set_bgm_voice_volume_only_touches_the_bgm_voice() {
    let mut mixer = Mixer::new(48_000, 1);
    mixer.play_bgm(constant(0.2, 4_800, 48_000, 1), true, 1.0);
    mixer.play_bgs_with_fade(constant(0.3, 4_800, 48_000, 1), true, 1.0, 0);
    mixer.play_se(constant(0.1, 4_800, 48_000, 1), 1.0);

    mixer.set_bgm_voice_volume(0.5);
    assert_eq!(mixer.bgm_volume(), 1.0, "the master gain must not move");
    for sample in mixer.render(8) {
        assert!(
            (sample - 0.5).abs() < 1e-6,
            "BGM 0.2*0.5 + BGS 0.3 + SE 0.1 = 0.5: {sample}"
        );
    }

    // Out-of-range per-voice gains clamp instead of amplifying or inverting.
    mixer.set_bgm_voice_volume(9.0);
    let loud = mixer.render(1)[0];
    assert!((loud - 0.6).abs() < 1e-6, "clamped to 1.0: {loud}");
    mixer.set_bgm_voice_volume(-1.0);
    let silent_bgm = mixer.render(1)[0];
    assert!(
        (silent_bgm - 0.4).abs() < 1e-6,
        "BGM clamps to 0 while BGS/SE keep playing: {silent_bgm}"
    );

    // No BGM voice: updating the per-voice gain is a harmless no-op.
    let mut empty = Mixer::new(48_000, 1);
    empty.set_bgm_voice_volume(0.5);
    assert!(!empty.bgm_playing());
}

// ---------------------------------------------------------------------------
// S4-07: SE polyphony, render_into and callback behaviour
// ---------------------------------------------------------------------------

#[test]
fn se_polyphony_is_capped_by_dropping_the_oldest_voice() {
    let mut mixer = Mixer::new(48_000, 1);
    for _ in 0..MAX_SE_VOICES {
        mixer.play_se(constant(0.01, 64, 48_000, 1), 1.0);
    }
    assert_eq!(mixer.se_count(), MAX_SE_VOICES);

    mixer.play_se(constant(0.5, 64, 48_000, 1), 1.0);
    assert_eq!(
        mixer.se_count(),
        MAX_SE_VOICES,
        "the bus must not grow past the cap"
    );

    let out = mixer.render(1);
    let expected = 0.01 * (MAX_SE_VOICES - 1) as f32 + 0.5;
    assert!(
        (out[0] - expected).abs() < 1e-6,
        "the oldest 0.01 voice should have been stolen: {} != {}",
        out[0],
        expected
    );
}

#[test]
fn render_into_matches_render_and_overwrites_partial_trailing_frames() {
    let mut expected_mixer = Mixer::new(48_000, 2);
    let mut actual_mixer = Mixer::new(48_000, 2);
    for mixer in [&mut expected_mixer, &mut actual_mixer] {
        mixer.play_bgm(constant(0.3, 4_800, 48_000, 2), true, 1.0);
        mixer.play_se(constant(0.1, 4_800, 48_000, 1), 1.0);
    }
    let expected = expected_mixer.render(32);

    // Pre-fill with a sentinel: render_into must overwrite, not accumulate.
    let mut out = vec![9.0f32; 32 * 2];
    actual_mixer.render_into(&mut out);
    assert_eq!(out, expected);

    let mut partial = vec![9.0f32; 5]; // two stereo frames + one stranded sample
    actual_mixer.render_into(&mut partial);
    assert_eq!(partial[4], 0.0, "the partial trailing frame is zeroed");
}

// ---------------------------------------------------------------------------
// S4-08: loop wrapping must not iterate per skipped sample
// ---------------------------------------------------------------------------

#[test]
fn a_huge_resampling_step_wraps_without_a_while_loop() {
    // step = 3e9 / 1. The old `while pos >= end { pos -= span }` would have run
    // 1.5 billion iterations for a two-frame loop; rem_euclid is O(1).
    let mut audio = ramp(0.0, 0.1, 4, 3_000_000_000);
    audio.loop_start = Some(0);
    audio.loop_end = Some(2);

    let mut mixer = Mixer::new(1, 1);
    mixer.play_bgm(audio, true, 1.0);
    let out = mixer.render(4);
    assert_eq!(out.len(), 4);
    for sample in &out {
        assert!(
            sample.is_finite(),
            "wrap produced a non-finite sample: {sample}"
        );
        assert!(
            sample.abs() < 1e-6,
            "3e9 is congruent to 0 modulo 2: {sample}"
        );
    }
    assert!(mixer.bgm_playing());
}

#[test]
fn fractional_steps_wrap_into_the_loop_region() {
    // step = 120 kHz / 48 kHz = 2.5; loop [1, 3) over a ramp of 0.1/frame.
    // Positions: 0.0 -> 2.5 -> 5.0 (wraps to 1.0) -> ...
    let mut audio = ramp(0.0, 0.1, 4, 120_000);
    audio.loop_start = Some(1);
    audio.loop_end = Some(3);

    let mut mixer = Mixer::new(48_000, 1);
    mixer.play_bgm(audio, true, 1.0);
    let out = mixer.render(3);
    let expected = [0.0f32, 0.25, 0.1];
    for (i, (got, want)) in out.iter().zip(expected.iter()).enumerate() {
        assert!(
            (got - want).abs() < 1e-3,
            "frame {i}: got {got}, want {want}"
        );
    }
}
