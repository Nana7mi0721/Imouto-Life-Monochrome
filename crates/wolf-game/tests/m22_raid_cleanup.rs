//! M22: the raid HUD cell bars must not survive the scene that drew them.
//!
//! The bathroom raid paints two cell bars into the picture layer. The one on
//! the right of the screen sits at `(790, 230)` and is drawn by the parallel
//! meter events `CE 279` (実行バー表記) and `CE 281` (カットインタイマー右) into
//! picture slots `500` / `501`; the left-hand 警戒度 bar and its label use
//! `502` / `503`.
//!
//! The raid script never stops those meters. Their start conditions are the
//! ordinary variables `2000090`, `2000091` and `2000092`, and the whole game
//! only ever clears `2000090` from `CE 279` itself; `2000091` and `2000092`
//! are written by `CE 283` and never cleared anywhere in the 350 common
//! events. `CE 281` erases `500..=501` on its way out, but it only gets there
//! once the cells are full - interrupt the raid before that and the painted
//! cells stay on screen for the rest of the night. That is the eleven-cell
//! bar the play test found on the right of the bedroom screen.
//!
//! The host therefore tears the band down when the raid scene ends:
//! `crates/wolf-game/src/raid_cleanup.rs`.
//!
//! Data-missing runs print a skip line and return, so the default suite keeps
//! exiting 0.

use std::path::{Path, PathBuf};

use wolf_format::mps::Map;
use wolf_game::Game;

fn data_root() -> PathBuf {
    let raw = std::env::var("WOLF_DATA_ROOT").unwrap_or_else(|_| "work/Data".to_owned());
    let path = PathBuf::from(raw);
    if path.is_absolute() {
        return path;
    }
    let mut base = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    base.pop();
    base.pop();
    base.join(path)
}

fn save_path(root: &Path) -> PathBuf {
    root.join("Save").join("SaveData01.sav")
}

fn open_loaded() -> Option<Game> {
    let root = data_root();
    let save = save_path(&root);
    if (!root.join("BasicData").join("CommonEvent.dat").is_file()
        && !root.join("CommonEvent.dat").is_file())
        || !save.is_file()
    {
        eprintln!("skipping: no WOLF data or SaveData01 under {root:?}");
        return None;
    }
    let mut game = Game::new(root.clone()).expect("open WOLF data");
    game.load_save(&save).expect("load SaveData01");
    game.auto_advance = false;
    game.auto_choice = false;
    Some(game)
}

fn sample_map() -> Option<Map> {
    let bytes = std::fs::read(data_root().join("MapData").join("SampleMapA.mps")).ok()?;
    Map::parse(&bytes).ok()
}

fn slot(game: &Game, number: i32) -> Option<(i32, i32, i32, bool)> {
    game.screen
        .get(number)
        .map(|picture| (picture.x, picture.y, picture.opacity, picture.hidden))
}

/// Paints the right-hand bar the way the raid does and returns the game.
///
/// `SampleMapA` event 17 (the parallel night dispatcher) sets `var2000054` to
/// the mode of the current scene and `CE 283` raises `var2000091`, which is
/// `CE 281`'s start condition. `CE 281` then draws the eight frame cells into
/// picture `500` and the filled cells into `501`.
fn game_with_raid_bar() -> Option<Game> {
    let mut game = open_loaded()?;
    let map = sample_map()?;
    game.start_pages(&map, None);
    game.vm.vars.set(54, 1);
    game.vm.vars.set(91, 1);
    // CE 281 paints the frame cells first and only adds the filled cells on
    // its next pass, which is 50 frames later.
    for _ in 0..130 {
        game.frame();
    }
    Some(game)
}

/// The right-hand bar is painted into slots 500/501 at (790, 230).
#[test]
fn the_cut_in_timer_paints_the_right_hand_bar() {
    let Some(game) = game_with_raid_bar() else {
        return;
    };
    assert_eq!(
        slot(&game, 500),
        Some((790, 230, 255, false)),
        "CE 281 must paint the frame cells at the right-hand bar position"
    );
    assert!(
        slot(&game, 501).is_some(),
        "CE 281 must paint the filled cells into slot 501"
    );
}

/// The bar must be gone once the raid scene ends, and it must stay gone.
#[test]
fn the_raid_bar_is_torn_down_when_the_scene_ends() {
    let Some(mut game) = game_with_raid_bar() else {
        return;
    };
    assert!(
        game.screen.get(500).is_some(),
        "precondition: the bar is up"
    );

    // The raid scene stops running.
    game.auto_events.set_raid_scene_active(true);
    assert!(
        wolf_game::raid_cleanup::sync_raid_hud(&mut game),
        "the teardown must fire on the frame the raid scene ends"
    );

    for number in 500..=503 {
        assert!(
            game.screen.get(number).is_none(),
            "picture slot {number} must be erased when the raid scene ends"
        );
    }
    // The meters that paint the band are closed, so nothing brings it back.
    for index in wolf_game::raid_cleanup::RAID_GATE_VARS {
        assert_eq!(
            game.vm.vars.get(*index),
            0,
            "gate variable {index} must be cleared when the raid scene ends"
        );
    }
    for _ in 0..600 {
        game.frame();
    }
    for number in 500..=503 {
        assert!(
            game.screen.get(number).is_none(),
            "picture slot {number} must stay erased after the raid scene ended"
        );
    }
}

/// The teardown only fires on the edge of the raid scene.
#[test]
fn the_teardown_only_fires_when_the_scene_ends() {
    let Some(mut game) = game_with_raid_bar() else {
        return;
    };
    // No raid scene ran yet: nothing to tear down.
    assert!(!wolf_game::raid_cleanup::sync_raid_hud(&mut game));
    assert!(game.screen.get(500).is_some());

    // While the raid scene runs, the band stays.
    game.auto_events.set_raid_scene_active(true);
    let scene = game.vm.start_event(249);
    assert!(scene.is_some(), "the raid scene must start");
    assert!(wolf_game::raid_cleanup::raid_scene_running(&game.vm));
    assert!(!wolf_game::raid_cleanup::sync_raid_hud(&mut game));
    assert!(game.screen.get(500).is_some());

    // The raid scene ends: now the band goes.
    if let Some(scene) = scene {
        game.vm.stop_instance(scene);
    }
    assert!(!wolf_game::raid_cleanup::raid_scene_running(&game.vm));
    assert!(wolf_game::raid_cleanup::sync_raid_hud(&mut game));
    assert!(game.screen.get(500).is_none());
}

/// The teardown only touches the raid band.
#[test]
fn the_teardown_leaves_the_rest_of_the_picture_layer_alone() {
    let Some(mut game) = game_with_raid_bar() else {
        return;
    };
    // Picture 600 belongs to another HUD band and must survive.
    game.screen.insert(wolf_game::Picture::new(600));
    game.auto_events.set_raid_scene_active(true);
    wolf_game::raid_cleanup::sync_raid_hud(&mut game);
    assert!(
        game.screen.get(600).is_some(),
        "the teardown must not erase pictures outside the raid band"
    );
    assert!(game.screen.get(500).is_none());
}

/// End to end: the frame loop tears the band down on its own.
///
/// `Game::frame()` calls the teardown before the scheduler pass, so the meters
/// are closed and the band erased in the same frame.
#[test]
fn the_frame_loop_clears_the_band_when_the_raid_scene_ends() {
    let Some(mut game) = game_with_raid_bar() else {
        return;
    };
    assert!(
        game.screen.get(500).is_some(),
        "precondition: the bar is up"
    );

    // A raid scene runs.
    let scene = game.vm.start_event(249).expect("the raid scene must start");
    game.frame();
    assert!(
        wolf_game::raid_cleanup::raid_scene_running(&game.vm),
        "the raid scene must still be alive"
    );
    assert!(
        game.screen.get(500).is_some(),
        "the band must stay while the raid scene runs"
    );

    // The raid scene ends.
    game.vm.stop_instance(scene);
    game.frame();
    for number in 500..=503 {
        assert!(
            game.screen.get(number).is_none(),
            "picture slot {number} must be erased once the raid scene ended"
        );
    }
}

/// A partial left-hand bar must be erased even when slot 500 never existed.
#[test]
fn the_teardown_erases_a_partial_left_hand_bar() {
    let Some(mut game) = open_loaded() else {
        return;
    };
    game.screen.insert(wolf_game::Picture::new(502));
    game.screen.insert(wolf_game::Picture::new(503));
    game.auto_events.set_raid_scene_active(true);

    assert!(
        wolf_game::raid_cleanup::sync_raid_hud(&mut game),
        "the partial band must trigger the teardown"
    );
    assert!(
        game.screen.get(502).is_none() && game.screen.get(503).is_none(),
        "both left-hand cells must be erased without requiring slot 500"
    );
}

/// The night interaction owns the same meters but has no CE249/256/259 caller.
#[test]
fn the_night_interaction_falling_edge_clears_the_raid_band() {
    let Some(mut game) = game_with_raid_bar() else {
        return;
    };
    assert!(
        game.screen.get(500).is_some(),
        "precondition: the right-hand bar is up"
    );

    game.vm.vars.set(100, 1);
    assert!(
        !wolf_game::raid_cleanup::sync_raid_hud(&mut game),
        "the band must stay while the night interface is active"
    );
    assert!(game.screen.get(500).is_some());

    game.vm.vars.set(100, 0);
    assert!(
        wolf_game::raid_cleanup::sync_raid_hud(&mut game),
        "leaving the night interface must tear the meters down"
    );
    for number in 500..=503 {
        assert!(
            game.screen.get(number).is_none(),
            "night-exit picture slot {number} must be erased"
        );
    }
    assert_eq!(game.vm.vars.get(91), 0);
    assert_eq!(game.vm.vars.get(92), 0);
}

/// The toilet and 素股 scenes own the 510/511 band and their own gate variables.
#[test]
fn the_extra_timer_bands_and_scene_owners_are_cleaned_up() {
    let Some(mut game) = open_loaded() else {
        return;
    };
    game.vm.vars.set(100, 0);
    for event in [295, 298] {
        let scene = game
            .vm
            .start_event(event)
            .unwrap_or_else(|| panic!("scene {event} must start"));
        assert!(
            wolf_game::raid_cleanup::raid_scene_running(&game.vm),
            "scene {event} must count as a meter owner"
        );
        game.vm.stop_instance(scene);
    }

    game.vm.vars.set(155, 1);
    game.vm.vars.set(160, 1);
    game.vm.vars.set(170, 1);
    game.vm.vars.set(178, 1);
    for number in [510, 511, 520, 521, 600] {
        game.screen.insert(wolf_game::Picture::new(number));
    }
    game.auto_events.set_raid_scene_active(true);
    assert!(
        wolf_game::raid_cleanup::sync_raid_hud(&mut game),
        "the extra bands must trigger the teardown"
    );
    for number in [510, 511, 520, 521] {
        assert!(
            game.screen.get(number).is_none(),
            "timer picture slot {number} must be erased"
        );
    }
    assert!(
        game.screen.get(600).is_some(),
        "the teardown must not touch the unrelated slot 600"
    );
    for index in [155, 160, 170, 178] {
        assert_eq!(
            game.vm.vars.get(index),
            0,
            "meter gate variable {index} must be cleared"
        );
    }
}

/// Keep the host constants tied to the immutable CommonEvent headers.
#[test]
fn the_meter_gate_variables_match_the_retail_headers() {
    let Some(game) = open_loaded() else {
        return;
    };
    for (event, variable, value, operator) in [
        (273, 2_000_160, 1, 1),
        (274, 2_000_155, 1, 1),
        (277, 2_000_154, 1, 1),
        (279, 2_000_090, 1, 2),
        (281, 2_000_091, 1, 1),
        (282, 2_000_092, 1, 1),
        (294, 2_000_170, 1, 1),
        (299, 2_000_178, 1, 1),
    ] {
        let header = game
            .auto_events
            .events()
            .iter()
            .find(|header| header.id == event)
            .unwrap_or_else(|| panic!("event {event} must be scheduled"));
        assert_eq!(
            (header.variable, header.value, header.operator),
            (variable, value, operator),
            "retail header drifted for event {event}"
        );
    }
}

/// Getting caught in the bath clears `v154` while `CE 249` is still running.
///
/// The retail pc197 branch also forgets `v155/v160` and the `510..=511`
/// timer band; the host must close the timers and erase that band on the
/// gate's falling edge instead of waiting for the scene to return home.
#[test]
fn bath_alert_drop_clears_bath_timer_immediately_while_ce249_still_runs() {
    let Some(mut game) = open_loaded() else {
        return;
    };
    let Some(map) = sample_map() else {
        return;
    };
    game.start_pages(&map, None);

    let scene = game.vm.start_event(249).expect("CE 249 must start");
    game.vm.vars.set(154, 5);
    game.vm.vars.set(155, 1);
    game.screen.insert(wolf_game::Picture::new(510));
    game.screen.insert(wolf_game::Picture::new(511));
    wolf_game::raid_cleanup::reset_raid_hud_state(&mut game);

    game.vm.vars.set(154, 0);
    assert!(
        wolf_game::raid_cleanup::sync_raid_hud(&mut game),
        "dropping v154 must trigger immediate bath-timer teardown"
    );
    assert!(
        wolf_game::raid_cleanup::raid_scene_running(&game.vm),
        "the teardown must run while CE 249 is still alive"
    );
    assert_eq!(game.vm.vars.get(155), 0);
    assert_eq!(game.vm.vars.get(160), 0);
    assert!(game.screen.get(510).is_none());
    assert!(game.screen.get(511).is_none());

    game.vm.stop_instance(scene);
}

/// `CE 279` clears its own `v90` when the one-shot execution-bar animation
/// finishes. The painted cells are meant to stay for the owning scene, so the
/// immediate layer must not treat every gate drop as "erase now".
#[test]
fn execution_bar_survives_its_own_v90_clear() {
    let Some(mut game) = open_loaded() else {
        return;
    };
    game.screen.insert(wolf_game::Picture::new(500));
    game.screen.insert(wolf_game::Picture::new(501));
    game.vm.vars.set(90, 1);
    wolf_game::raid_cleanup::reset_raid_hud_state(&mut game);

    game.vm.vars.set(90, 0);
    assert!(
        !wolf_game::raid_cleanup::sync_raid_hud(&mut game),
        "a self-clearing execution bar must not be torn down"
    );
    assert!(game.screen.get(500).is_some());
    assert!(game.screen.get(501).is_some());
}

/// Left-only timer bars (502/503 without slot 500) must still be erased.
#[test]
fn left_only_bar_without_slot_500_is_still_erased() {
    let Some(mut game) = open_loaded() else {
        return;
    };
    game.screen.insert(wolf_game::Picture::new(502));
    game.screen.insert(wolf_game::Picture::new(503));
    game.vm.vars.set(92, 1);
    game.auto_events.set_raid_scene_active(true);

    assert!(wolf_game::raid_cleanup::sync_raid_hud(&mut game));
    assert_eq!(game.vm.vars.get(92), 0);
    assert!(game.screen.get(502).is_none());
    assert!(game.screen.get(503).is_none());
}

/// Exiting night prank (`v100: 1 -> 0`) tears down cut-in bars even though
/// none of `CE 249/256/259` ever ran.
#[test]
fn night_prank_exit_clears_cut_in_timers() {
    let Some(mut game) = open_loaded() else {
        return;
    };
    game.vm.vars.set(100, 1);
    game.vm.vars.set(91, 1);
    game.vm.vars.set(92, 1);
    game.screen.insert(wolf_game::Picture::new(500));
    game.screen.insert(wolf_game::Picture::new(502));
    wolf_game::raid_cleanup::reset_raid_hud_state(&mut game);

    game.vm.vars.set(100, 0);
    assert!(wolf_game::raid_cleanup::sync_raid_hud(&mut game));
    assert_eq!(game.vm.vars.get(91), 0);
    assert_eq!(game.vm.vars.get(92), 0);
    assert!(game.screen.get(500).is_none());
    assert!(game.screen.get(502).is_none());
}

/// Interrupting toilet (`CE 295`) or sumata (`CE 298`) clears its timer gate
/// and the `510..=511` band.
#[test]
fn toilet_and_sumata_exit_clears_510_511() {
    let Some(mut game) = open_loaded() else {
        return;
    };
    for &(event_id, gate_var) in &[(295u32, 170usize), (298u32, 178usize)] {
        let scene = game.vm.start_event(event_id).expect("scene must start");
        game.vm.vars.set(gate_var, 1);
        game.screen.insert(wolf_game::Picture::new(510));
        game.screen.insert(wolf_game::Picture::new(511));
        wolf_game::raid_cleanup::reset_raid_hud_state(&mut game);

        game.vm.stop_instance(scene);
        assert!(wolf_game::raid_cleanup::sync_raid_hud(&mut game));
        assert_eq!(game.vm.vars.get(gate_var), 0);
        assert!(game.screen.get(510).is_none());
        assert!(game.screen.get(511).is_none());
    }
}
