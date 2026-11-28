//! Regression tests for the 37955f8 runtime audit.
//!
//! BUG-N5: an opcode-123 poll that a held keyboard key (or opcode-125 automatic
//! key) already answers must not spend the same frame's mouse edge. The click
//! belongs to the next parallel poll or host hotspot.
//!
//! Every test that needs the retail data prints a skip line and returns when
//! `WOLF_DATA_ROOT` / `work/Data` is absent, so the default workspace run stays
//! green.

use std::path::PathBuf;

use wolf_format::command::{Command, RouteData, Slot, Tail};
use wolf_format::mps::{Map, MapEvent, MapEventPage};
use wolf_game::key;
use wolf_game::{Game, Picture};

fn cmd(opcode: u32, args: &[i32], strings: &[&str]) -> Slot {
    let mut params = Vec::new();
    for arg in args {
        params.extend_from_slice(&arg.to_le_bytes());
    }
    Slot::Command(Box::new(Command {
        param_count: (args.len() + 1) as u8,
        opcode,
        params,
        branch_depth: 0,
        strings: strings.iter().map(|text| (*text).to_owned()).collect(),
        tail: Tail::None,
    }))
}

fn map_page(commands: Vec<Slot>) -> MapEventPage {
    MapEventPage {
        graphic_chip_id: u32::MAX,
        graphic: String::new(),
        direction: 0,
        frame: 0,
        opacity: 255,
        display_type: 0,
        trigger: 2,
        trigger_switches: [0; 4],
        trigger_variables: [0; 4],
        trigger_values: [0; 4],
        route: RouteData::default(),
        commands,
        features: 3,
        shadow_graphic: 0,
        collision_width: 0,
        collision_height: 0,
        footer: Map::PAGE_FOOTER,
    }
}

fn synthetic_map(events: &[(u32, Vec<Slot>)]) -> Map {
    Map {
        version_header: 0x55,
        version: 0x66,
        name: String::new(),
        tileset_index: 0,
        width: 64,
        height: 36,
        has_tile_data: false,
        layers: Vec::new(),
        events: events
            .iter()
            .map(|(id, commands)| MapEvent {
                id: *id,
                name: format!("audit-37955f8-{id}"),
                x: 0,
                y: 0,
                pages: vec![map_page(commands.clone())],
            })
            .collect(),
        footer: Map::FOOTER,
    }
}

fn data_root() -> PathBuf {
    if let Ok(raw) = std::env::var("WOLF_DATA_ROOT") {
        if !raw.is_empty() {
            let path = PathBuf::from(raw);
            return if path.is_absolute() {
                path
            } else {
                PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                    .join("../..")
                    .join(path)
            };
        }
    }
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join("work/Data")
}

fn open_game() -> Option<Game> {
    let root = data_root();
    if !root.join("BasicData").join("CommonEvent.dat").is_file() {
        eprintln!(
            "skipping audit_37955f8_runtime: no game data under {}",
            root.display()
        );
        return None;
    }
    match Game::new(root) {
        Ok(game) => Some(game),
        Err(err) => {
            eprintln!("skipping audit_37955f8_runtime: cannot create Game: {err}");
            None
        }
    }
}

/// A poll that waits one frame and then writes p1 into p2's variable.
fn delayed_poll(poll: i32, out: i32, word: u32) -> Vec<Slot> {
    vec![
        cmd(180, &[1], &[]),
        cmd(123, &[2_000_000 + poll, word as i32], &[]),
        cmd(121, &[2_000_000 + out, 2_000_000 + poll, 0, 0], &[]),
        cmd(498, &[], &[]),
    ]
}

/// Keyboard UP answers poll A while a fresh mouse click rides in the same frame.
///
/// Poll A accepts both directions and decide. Before the fix it OR-ed the mouse
/// decide bit into its keyboard-held bits, reported CODE_OK instead of CODE_UP,
/// and marked the click spent. Poll B, which accepts only decide and cannot use
/// the held UP, then saw nothing.
#[test]
fn keyboard_satisfied_poll_leaves_the_same_frame_click_for_the_next_poll() {
    let Some(mut game) = open_game() else {
        return;
    };
    // 0x31 = decide + cancel + four directions; 0x10 = decide only.
    let map = synthetic_map(&[
        (10, delayed_poll(1, 10, 0x31)),
        (11, delayed_poll(2, 11, 0x10)),
    ]);
    game.key_bits = key::UP;
    game.mouse_buttons = 0;
    game.start_pages(&map, None);

    game.frame();
    assert_eq!(game.vm.vars.get(10), 0, "the first poll is still waiting");
    assert_eq!(game.vm.vars.get(11), 0, "the second poll is still waiting");

    game.mouse_buttons = 1;
    game.frame();
    assert_eq!(
        game.vm.vars.get(10),
        key::CODE_UP,
        "the held direction must answer poll A, not the mouse edge"
    );
    assert_eq!(
        game.vm.vars.get(11),
        key::CODE_OK,
        "the click must survive poll A for the decide-only poll B"
    );
}

/// Opcode-125 automatic input must short-circuit the mouse exactly like a
/// physical key does.
#[test]
fn automatic_key_satisfied_poll_leaves_the_same_frame_click_for_the_next_poll() {
    let Some(mut game) = open_game() else {
        return;
    };
    let mut automatic = delayed_poll(3, 12, 0x31);
    automatic.insert(1, cmd(125, &[0x80], &[]));
    let map = synthetic_map(&[(20, automatic), (21, delayed_poll(4, 13, 0x10))]);
    game.mouse_buttons = 0;
    game.start_pages(&map, None);

    game.frame();
    assert_eq!(game.vm.vars.get(12), 0, "the first poll is still waiting");
    assert_eq!(game.vm.vars.get(13), 0, "the second poll is still waiting");

    game.mouse_buttons = 1;
    game.frame();
    assert_eq!(
        game.vm.vars.get(12),
        key::CODE_UP,
        "the injected up key must answer poll A"
    );
    assert_eq!(
        game.vm.vars.get(13),
        key::CODE_OK,
        "the click must survive the automatic-key poll for poll B"
    );
}

fn timer_band_game() -> Option<Game> {
    let mut game = open_game()?;
    game.screen.insert(Picture::new(510));
    game.screen.insert(Picture::new(511));
    game.auto_events
        .set_raid_gate_mask(1 << 4 | 1 << 5 | 1 << 6 | 1 << 7);
    for index in [155usize, 160, 170, 178] {
        game.vm.vars.set(index, 1);
    }
    Some(game)
}

/// `CE 249` pc1954 clears `v155` on its own. If the shared timer band is still
/// painted, the host must erase it after the last timer gate reaches zero.
#[test]
fn timer_gate_drop_erases_the_shared_timer_band() {
    let Some(mut game) = timer_band_game() else {
        return;
    };
    for index in [155usize, 160, 170, 178] {
        game.vm.vars.set(index, 0);
    }
    assert!(
        wolf_game::raid_cleanup::sync_raid_hud(&mut game),
        "the timer teardown must fire on the falling edge"
    );
    for number in 510..=511 {
        assert!(
            game.screen.get(number).is_none(),
            "picture slot {number} must be erased when every timer gate is zero"
        );
    }
}

/// A single timer ending while a sibling is still active must not blank the
/// shared band. The erase waits for the group mask to reach zero.
#[test]
fn timer_gate_drop_waits_for_the_last_sibling() {
    let Some(mut game) = timer_band_game() else {
        return;
    };
    game.vm.vars.set(155, 0);
    assert!(
        !wolf_game::raid_cleanup::sync_raid_hud(&mut game),
        "one timer ending must not erase a band a sibling still owns"
    );
    assert!(game.screen.get(510).is_some());
    assert!(game.screen.get(511).is_some());

    game.vm.vars.set(160, 0);
    game.vm.vars.set(170, 0);
    game.vm.vars.set(178, 0);
    assert!(
        wolf_game::raid_cleanup::sync_raid_hud(&mut game),
        "the last timer gate must erase the shared band"
    );
    assert!(game.screen.get(510).is_none());
    assert!(game.screen.get(511).is_none());
}
