//! Public-API regression tests for the retail Park-Miller random source.
//!
//! The runtime sequence is MINSTD: `seed = seed * 16807 % 2_147_483_647`.
//! Values above 2_000_000_000 are rejected and redrawn. `range()` maps an
//! accepted raw value with `min + raw % (max - min + 1)` after normalizing the
//! bounds, and it advances the generator even for a zero-width interval.

use wolf_vm::rng::SYNTHETIC_TABLE_LEN;
use wolf_vm::WolfRng;

const GOLDEN_SEED: u32 = 1;

fn next_raw_sequence(seed: u32, len: usize) -> Vec<u32> {
    let mut rng = WolfRng::from_seed(seed);
    (0..len).map(|_| rng.next_raw()).collect()
}

fn range_sequence(seed: u32, min: i32, max: i32, len: usize) -> Vec<i32> {
    let mut rng = WolfRng::from_seed(seed);
    (0..len).map(|_| rng.range(min, max)).collect()
}

fn assert_chi_square(min: i32, max: i32, threshold: f64) {
    const SAMPLES: u32 = 200_000;

    let bins = usize::try_from(i64::from(max) - i64::from(min) + 1).unwrap();
    let mut counts = vec![0u32; bins];
    let mut rng = WolfRng::from_seed(GOLDEN_SEED);
    for _ in 0..SAMPLES {
        let value = rng.range(min, max);
        assert!(
            (min..=max).contains(&value),
            "range({min}, {max}) produced {value}"
        );
        counts[usize::try_from(i64::from(value) - i64::from(min)).unwrap()] += 1;
    }

    let expected = f64::from(SAMPLES) / bins as f64;
    let chi_square: f64 = counts
        .iter()
        .map(|&count| {
            let delta = f64::from(count) - expected;
            delta * delta / expected
        })
        .sum();

    assert!(
        chi_square < threshold,
        "chi-square for {min}..={max} is {chi_square:.3} (threshold {threshold:.1}, {} degrees of freedom)",
        bins - 1
    );
    assert!(
        counts.iter().all(|&count| count > 0),
        "not every bin in {min}..={max} was observed"
    );
}

#[test]
fn golden_minstd_sequence_and_retail_rejection() {
    let mut rng = WolfRng::from_seed(GOLDEN_SEED);
    let got: Vec<u32> = (0..10).map(|_| rng.next_raw()).collect();
    assert_eq!(
        got,
        vec![
            16_807,
            282_475_249,
            1_622_650_073,
            984_943_658,
            1_144_108_930,
            470_211_272,
            101_027_544,
            1_457_850_878,
            1_458_777_923,
            823_564_440,
        ]
    );
    assert_eq!(rng.state(), 823_564_440);

    // The first MINSTD step from this seed is 2_029_844_983 (> 2_000_000_000),
    // so the public draw must be the next accepted state.
    let mut rejected = WolfRng::from_seed(547_756_575);
    assert_eq!(rejected.next_raw(), 679_413_039);
    assert_eq!(rejected.state(), 679_413_039);
    assert_eq!(rejected.next_raw(), 724_395_374);
    assert_eq!(rejected.next_raw(), 828_255_975);
    assert_eq!(rejected.draws(), 0);
}

#[test]
fn equal_seeds_replay_and_different_seeds_diverge() {
    assert_eq!(
        next_raw_sequence(GOLDEN_SEED, 128),
        next_raw_sequence(GOLDEN_SEED, 128)
    );
    assert_eq!(
        range_sequence(GOLDEN_SEED, -10_000, 10_000, 128),
        range_sequence(GOLDEN_SEED, -10_000, 10_000, 128)
    );
    assert_ne!(
        next_raw_sequence(GOLDEN_SEED, 128),
        next_raw_sequence(GOLDEN_SEED + 1, 128)
    );
    assert_ne!(
        range_sequence(GOLDEN_SEED, 0, 1_000_000, 128),
        range_sequence(GOLDEN_SEED + 1, 0, 1_000_000, 128)
    );
}

#[test]
fn wide_range_covers_almost_every_value_and_both_endpoints() {
    const SAMPLES: usize = 500_000;
    const MIN: i32 = 30_000;
    const MAX: i32 = 50_000;
    const BINS: usize = (MAX - MIN + 1) as usize;

    let mut rng = WolfRng::from_seed(GOLDEN_SEED);
    let mut seen = vec![false; BINS];
    for _ in 0..SAMPLES {
        let value = rng.range(MIN, MAX);
        assert!((MIN..=MAX).contains(&value), "wide range produced {value}");
        seen[(value - MIN) as usize] = true;
    }

    let covered = seen.iter().filter(|&&hit| hit).count();
    assert!(
        covered > BINS * 999 / 1000,
        "wide range covered {covered}/{BINS} values, not >99.9%"
    );
    assert!(seen[0], "lower endpoint {MIN} was never drawn");
    assert!(seen[BINS - 1], "upper endpoint {MAX} was never drawn");
    assert_eq!(rng.draws(), SAMPLES as u64);
}

#[test]
fn hundred_bin_range_passes_chi_square() {
    assert_chi_square(0, 99, 160.0);
}

#[test]
fn eleven_bin_range_passes_chi_square() {
    assert_chi_square(0, 10, 40.0);
}

#[test]
fn one_based_ten_value_range_passes_chi_square() {
    assert_chi_square(1, 10, 40.0);
}

#[test]
fn reversed_and_negative_bounds_follow_normalized_interval() {
    let mut reversed = WolfRng::from_seed(GOLDEN_SEED);
    let mut normalized = WolfRng::from_seed(GOLDEN_SEED);
    for _ in 0..256 {
        let value = reversed.range(7, 3);
        assert!((3..=7).contains(&value));
        assert_eq!(value, normalized.range(3, 7));
    }

    let mut negative = WolfRng::from_seed(GOLDEN_SEED);
    let mut negative_reversed = WolfRng::from_seed(GOLDEN_SEED);
    for _ in 0..256 {
        let value = negative.range(-100, -50);
        assert!((-100..=-50).contains(&value));
        assert_eq!(value, negative_reversed.range(-50, -100));
    }

    let mut crossing_zero = WolfRng::from_seed(GOLDEN_SEED);
    for _ in 0..256 {
        let value = crossing_zero.range(-5, 5);
        assert!((-5..=5).contains(&value));
    }
}

#[test]
fn zero_width_ranges_advance_the_generator() {
    let mut rng = WolfRng::from_seed(GOLDEN_SEED);
    assert_eq!(rng.range(5, 5), 5);
    assert_eq!(rng.state(), 16_807);
    assert_eq!(rng.draws(), 1);

    assert_eq!(rng.range(-3, -3), -3);
    assert_eq!(rng.state(), 282_475_249);
    assert_eq!(rng.draws(), 2);

    assert_eq!(rng.range(0, 0), 0);
    assert_eq!(rng.state(), 1_622_650_073);
    assert_eq!(rng.draws(), 3);

    // A zero-width range still consumes and rejects an out-of-bound raw step.
    let mut rejected = WolfRng::from_seed(547_756_575);
    assert_eq!(rejected.range(5, 5), 5);
    assert_eq!(rejected.state(), 679_413_039);
    assert_eq!(rejected.draws(), 1);
}

#[test]
fn full_i32_range_is_exact_and_does_not_overflow() {
    let mut rng = WolfRng::from_seed(GOLDEN_SEED);
    assert_eq!(rng.range(i32::MIN, i32::MAX), i32::MIN + 16_807);
    assert_eq!(rng.range(i32::MAX, i32::MIN), i32::MIN + 282_475_249);
    assert_eq!(rng.draws(), 2);

    assert_eq!(rng.range(i32::MIN, i32::MIN), i32::MIN);
    assert_eq!(rng.range(i32::MAX, i32::MAX), i32::MAX);
    let lower_adjacent = rng.range(i32::MIN, i32::MIN + 1);
    assert!((i32::MIN..=i32::MIN + 1).contains(&lower_adjacent));
    let upper_adjacent = rng.range(i32::MAX, i32::MAX - 1);
    assert!((i32::MAX - 1..=i32::MAX).contains(&upper_adjacent));
    assert_eq!(rng.draws(), 6);
}

#[test]
fn from_game_uses_seed_a_and_keeps_only_table_metadata() {
    let table = vec![0, 64, 127, 255];
    let mut game = WolfRng::from_game_with_live(GOLDEN_SEED, 999, table.clone(), false);
    let mut direct = WolfRng::from_seed(GOLDEN_SEED);
    assert_eq!(game.state(), direct.state());
    assert_eq!(game.table_len(), table.len());
    for _ in 0..64 {
        assert_eq!(game.next_raw(), direct.next_raw());
    }

    // Neither seed_b nor the table contents may enter the deterministic stream.
    let mut same_seed_other_table =
        WolfRng::from_game_with_live(GOLDEN_SEED, 123_456, vec![255, 254, 253, 252], false);
    let mut expected = WolfRng::from_seed(GOLDEN_SEED);
    for _ in 0..64 {
        assert_eq!(same_seed_other_table.next_raw(), expected.next_raw());
    }
    assert_eq!(same_seed_other_table.table_len(), 4);
}

#[test]
fn from_game_empty_table_falls_back_to_synthetic_metadata() {
    let mut empty = WolfRng::from_game_with_live(22_507, 0, Vec::new(), false);
    let mut direct = WolfRng::from_seed(22_507);
    assert_eq!(empty.table_len(), SYNTHETIC_TABLE_LEN);
    assert_eq!(empty.state(), direct.state());
    for _ in 0..64 {
        assert_eq!(empty.next_raw(), direct.next_raw());
    }
}

#[test]
fn draws_counts_range_calls_only() {
    let mut rng = WolfRng::from_seed(GOLDEN_SEED);
    assert_eq!(rng.draws(), 0);

    for _ in 0..16 {
        let _ = rng.next_raw();
    }
    assert_eq!(rng.draws(), 0, "raw draws must not count as range calls");

    for _ in 0..7 {
        let _ = rng.range(0, 10);
    }
    assert_eq!(rng.draws(), 7);

    let _ = rng.range(4, 4);
    assert_eq!(rng.draws(), 8, "zero-width range must count");
    let _ = rng.range(10, 0);
    assert_eq!(rng.draws(), 9, "reversed range must count");
    let _ = rng.range(i32::MIN, i32::MAX);
    assert_eq!(rng.draws(), 10, "full i32 range must count");

    let mut rejected = WolfRng::from_seed(547_756_575);
    let _ = rejected.next_raw();
    assert_eq!(rejected.draws(), 0);
}
