//! Park–Miller seed policy for deterministic and live sessions.
//!
//! The live switch is process-wide, so these tests drive the injectable
//! entry points instead of mutating `WOLF_LIVE_RNG`. Retail-data checks skip
//! cleanly when `work/Data` is unavailable.

use std::collections::BTreeSet;
use std::path::PathBuf;

use wolf_format::gamedat::GameDat;
use wolf_game::savegame;
use wolf_game::Game;
use wolf_vm::rng::{live_jitter, live_rng_enabled, WolfRng, LIVE_RNG_ENV, SYNTHETIC_TABLE_LEN};

const MODULUS: u64 = 2_147_483_647;
const RETAIL_TABLE_LEN: usize = 28_942;

fn normalize_seed(raw: u32) -> u32 {
    let seed = u64::from(raw) % MODULUS;
    if seed == 0 {
        1
    } else {
        seed as u32
    }
}

fn cursor_seed(base: usize) -> u32 {
    normalize_seed((base as u32).wrapping_add(1))
}

fn table() -> Vec<u8> {
    (0..4093u32).map(|index| (index % 128) as u8).collect()
}

fn data_root() -> Option<PathBuf> {
    let raw = std::env::var("WOLF_DATA_ROOT").unwrap_or_else(|_| "work/Data".to_owned());
    let path = PathBuf::from(raw);
    let path = if path.is_absolute() {
        path
    } else {
        let mut base = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        base.pop();
        base.pop();
        base.join(path)
    };
    if !path.is_dir() {
        eprintln!("skipping: no data root at {path:?}");
        return None;
    }
    Some(path)
}

fn game_root() -> Option<PathBuf> {
    let root = data_root()?;
    let game_dat = root.join("BasicData").join("Game.dat");
    if !game_dat.is_file() {
        eprintln!("skipping: no Game.dat at {game_dat:?}");
        return None;
    }
    Some(root)
}

fn retail_game_dat() -> Option<(PathBuf, GameDat)> {
    let root = game_root()?;
    let path = root.join("BasicData").join("Game.dat");
    let bytes = std::fs::read(&path).expect("read Game.dat");
    let dat = GameDat::parse(&bytes).expect("parse Game.dat");
    Some((root, dat))
}

#[test]
fn live_switch_name_and_environment_semantics_are_unchanged() {
    assert_eq!(LIVE_RNG_ENV, "WOLF_LIVE_RNG");
    let expected = std::env::var_os(LIVE_RNG_ENV).is_some_and(|value| {
        let value = value.to_string_lossy();
        let value = value.trim();
        !value.is_empty()
            && !matches!(
                value.to_ascii_lowercase().as_str(),
                "0" | "false" | "off" | "no"
            )
    });
    assert_eq!(live_rng_enabled(), expected);
}

#[test]
fn deterministic_game_seed_uses_normalized_seed_a() {
    let table = table();
    for seed_a in [
        0,
        1,
        17,
        22_507,
        MODULUS as u32,
        MODULUS as u32 + 1,
        u32::MAX,
    ] {
        let rng = WolfRng::from_game_with_live(seed_a, 0, table.clone(), false);
        assert_eq!(rng.state(), normalize_seed(seed_a), "seed_a={seed_a}");
        assert_eq!(rng.table_len(), table.len());
        assert_eq!(rng.draws(), 0);
    }
}

#[test]
fn deterministic_game_seed_ignores_seed_b_and_table_entries() {
    let first = WolfRng::from_game_with_live(9, 1, vec![0; 3], false);
    let second = WolfRng::from_game_with_live(9, 0xDEAD_BEEF, vec![127; 31], false);
    assert_eq!(first.state(), normalize_seed(9));
    assert_eq!(second.state(), first.state());
    assert_eq!(first.table_len(), 3);
    assert_eq!(second.table_len(), 31);
}

#[test]
fn table_length_reports_input_and_empty_fallback() {
    let rng = WolfRng::from_game_with_live(1, 2, table(), false);
    assert_eq!(rng.table_len(), 4093);

    let empty = WolfRng::from_game_with_live(1, 2, Vec::new(), false);
    assert_eq!(empty.table_len(), SYNTHETIC_TABLE_LEN);
    assert_eq!(empty.state(), 1);
}

#[test]
fn live_new_game_mixes_seed_a_with_fresh_entropy() {
    let first = WolfRng::from_game_with_live(1, 2, table(), true);
    let second = WolfRng::from_game_with_live(1, 2, table(), true);
    assert_eq!(first.table_len(), 4093);
    assert_eq!(second.table_len(), 4093);
    assert_ne!(first.state(), second.state());

    let empty_first = WolfRng::from_game_with_live(1, 2, Vec::new(), true);
    let empty_second = WolfRng::from_game_with_live(1, 2, Vec::new(), true);
    assert_eq!(empty_first.table_len(), SYNTHETIC_TABLE_LEN);
    assert_eq!(empty_second.table_len(), SYNTHETIC_TABLE_LEN);
    assert_ne!(empty_first.state(), empty_second.state());
}

#[test]
fn cursor_positions_map_to_normalized_position_plus_one() {
    let mut rng = WolfRng::from_game_with_live(1, 2, table(), false);
    rng.set_cursor(17);
    assert_eq!(rng.state(), 18);
    rng.set_cursor(0);
    assert_eq!(rng.state(), 1);

    let mut injected = WolfRng::from_game_with_live(1, 2, table(), false);
    injected.set_cursor_with_live(17, false);
    assert_eq!(injected.state(), 18);
    injected.set_cursor_with_live(0, false);
    assert_eq!(injected.state(), 1);

    let mut jittered = WolfRng::from_game_with_live(1, 2, table(), false);
    jittered.set_cursor_with_jitter(17, 0);
    assert_eq!(jittered.state(), 18);
    jittered.set_cursor_with_jitter(0, 0);
    assert_eq!(jittered.state(), 1);
}

#[test]
fn live_cursor_calls_reseed_while_plain_calls_repeat() {
    let mut rng = WolfRng::from_game_with_live(1, 2, table(), false);
    rng.set_cursor_with_live(17, false);
    let plain = rng.state();
    assert_eq!(plain, 18);
    rng.set_cursor_with_live(17, false);
    assert_eq!(rng.state(), plain);

    rng.set_cursor_with_live(17, true);
    let first_live = rng.state();
    rng.set_cursor_with_live(17, true);
    let second_live = rng.state();
    assert_ne!(first_live, second_live);

    rng.set_cursor_with_live(17, false);
    assert_eq!(rng.state(), plain);
}

#[test]
fn retail_save_loads_are_repeatable_offline_and_forked_live() {
    let Some(root) = game_root() else {
        return;
    };
    let save_path = root.join("Save").join("SaveData01.sav");
    if (!root.join("BasicData").join("CommonEvent.dat").is_file()
        && !root.join("CommonEvent.dat").is_file())
        || !save_path.is_file()
    {
        eprintln!("skipping: no WOLF data or SaveData01.sav at {save_path:?}");
        return;
    }
    let mut game = Game::new(&root).expect("open WOLF data");

    game.set_live_rng(false);
    let first_load = savegame::load_into(&mut game, &save_path).expect("load SaveData01");
    let expected = cursor_seed(first_load.playtime_frames as usize);
    let first_seed = game.vm.rng.state();
    assert_eq!(first_seed, expected);

    let second_load = savegame::load_into(&mut game, &save_path).expect("load SaveData01 again");
    assert_eq!(second_load.playtime_frames, first_load.playtime_frames);
    assert_eq!(game.vm.rng.state(), first_seed);

    game.set_live_rng(true);
    let first_live_load = savegame::load_into(&mut game, &save_path).expect("live load SaveData01");
    let first_live_seed = game.vm.rng.state();
    let second_live_load =
        savegame::load_into(&mut game, &save_path).expect("live load SaveData01 again");
    let second_live_seed = game.vm.rng.state();
    assert_eq!(first_live_load.playtime_frames, first_load.playtime_frames);
    assert_eq!(second_live_load.playtime_frames, first_load.playtime_frames);
    assert_ne!(first_live_seed, second_live_seed);
}

#[test]
fn game_session_reseeds_live_and_repins_deterministic() {
    let Some((root, dat)) = retail_game_dat() else {
        return;
    };
    let expected = normalize_seed(dat.random_a);
    if !root.join("BasicData").join("CommonEvent.dat").is_file()
        && !root.join("CommonEvent.dat").is_file()
    {
        eprintln!("skipping: no WOLF data at {root:?}");
        return;
    }
    let mut game = Game::new(&root).expect("open WOLF data");
    assert_eq!(game.vm.rng.table_len(), RETAIL_TABLE_LEN);

    game.set_live_rng(false);
    assert_eq!(game.vm.rng.state(), expected);

    game.set_live_rng(true);
    let mut previous = game.vm.rng.state();
    assert_ne!(previous, expected);
    for _ in 0..3 {
        game.reset_to_title();
        let next = game.vm.rng.state();
        assert_ne!(next, previous);
        previous = next;
    }

    game.set_live_rng(false);
    assert_eq!(game.vm.rng.state(), expected);
}

#[test]
fn live_jitter_requests_do_not_repeat() {
    let jitters: BTreeSet<usize> = (0..8).map(|_| live_jitter()).collect();
    assert_eq!(jitters.len(), 8, "{jitters:?}");
}

#[test]
fn retail_game_dat_table_length_is_metadata_only() {
    let Some((_, dat)) = retail_game_dat() else {
        return;
    };
    assert_eq!(dat.static_randoms.len(), RETAIL_TABLE_LEN);
    let expected = normalize_seed(dat.random_a);
    let rng = WolfRng::from_game_with_live(dat.random_a, dat.random_b, dat.static_randoms, false);
    assert_eq!(rng.table_len(), RETAIL_TABLE_LEN);
    assert_eq!(rng.state(), expected);
}
