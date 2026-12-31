#![cfg(not(any(target_os = "android", target_os = "ios")))]

mod m12;

use std::cell::Cell;
use std::fs;
use std::time::{Duration, Instant};

use m12::{save_fixture::synthetic_valid_save, Fixture};
use winit::event::{
    DeviceId, ElementState, MouseButton, MouseScrollDelta, TouchPhase, WindowEvent,
};
use winit::keyboard::KeyCode;
use wolf_format::{commonevent::CommonEventData as Ce, mps::Map};
use wolf_game::{key, picture::Picture};
use wolf_shell::app::ShellInput;
use wolf_shell::cli::{parse_args, EntryMode, LaunchOptions};
use wolf_shell::gamepad::{GamepadPoller, GamepadRouter, GamepadSnapshot as Pad};
use wolf_shell::input::{DesktopInputMode, MOUSE_LEFT, MOUSE_RIGHT, WOLF_ENTER};
use wolf_shell::session::ShellSession;
use wolf_shell::ui_state::{ModalDecision, ModalKind, ModalState, SAVE_RETURN_RECT};

const IDLE: Pad = Pad {
    connected: true,
    dpad_up: false,
    dpad_down: false,
    dpad_left: false,
    dpad_right: false,
    a: false,
    b: false,
    x: false,
    y: false,
    lb: false,
    rb: false,
    back: false,
    start: false,
    lt: 0.0,
    rt: 0.0,
    right_stick: [0.0; 2],
};
const A: Pad = Pad { a: true, ..IDLE };
const B: Pad = Pad { b: true, ..IDLE };
const START: Pad = Pad {
    start: true,
    ..IDLE
};
const DOWN: Pad = Pad {
    dpad_down: true,
    ..IDLE
};
const RIGHT: Pad = Pad {
    dpad_right: true,
    ..IDLE
};

struct FakePoller(Pad, usize);

impl GamepadPoller for FakePoller {
    fn is_available(&self) -> bool {
        true
    }
    fn poll(&mut self) -> Pad {
        self.1 += 1;
        self.0
    }
}

fn command(opcode: u32, args: &[i32], strings: &[&str]) -> Vec<u8> {
    let mut bytes = vec![1 + args.len() as u8];
    bytes.extend(opcode.to_le_bytes());
    for arg in args {
        bytes.extend(arg.to_le_bytes());
    }
    bytes.extend([0, strings.len() as u8]);
    for text in strings {
        bytes.extend((text.len() as u32 + 1).to_le_bytes());
        bytes.extend(text.as_bytes());
        bytes.push(0);
    }
    bytes.push(0);
    bytes
}

fn script() -> Vec<u8> {
    let events = [
        (
            wolf_game::TITLE_EVENT,
            vec![
                command(102, &[3], &["menu1", "menu2", "menu3"]),
                command(401, &[2], &[]),
                command(210, &[500_850, 0], &[]),
                command(401, &[3], &[]),
                command(180, &[1], &[]),
                command(210, &[500_131, 1, 1], &[]),
                command(401, &[4], &[]),
                command(175, &[], &[]),
                command(499, &[], &[]),
            ],
        ),
        (
            850,
            vec![
                command(101, &[], &["First line"]),
                command(180, &[1], &[]),
                command(102, &[2], &["first", "second"]),
                command(401, &[2], &[]),
                command(121, &[2_000_001, 41, 0, 0], &[]),
                command(401, &[3], &[]),
                command(121, &[2_000_001, 42, 0, 0], &[]),
                command(421, &[0], &[]),
                command(121, &[2_000_001, 43, 0, 0], &[]),
                command(499, &[], &[]),
                command(180, &[1], &[]),
                command(210, &[500_131, 1, 0], &[]),
            ],
        ),
        (
            131,
            vec![
                command(123, &[2_000_000, 0xb0], &[]),
                command(111, &[1, 2_000_000, key::CODE_OK, 2], &[]),
                command(401, &[1], &[]),
                command(220, &[0, 1], &[]),
                command(123, &[2_000_000, 0xa0], &[]),
                command(499, &[], &[]),
            ],
        ),
    ];
    let mut bytes = Ce::MAGIC.to_vec();
    bytes.push(0x55);
    bytes.extend(Ce::MAGIC_TYPE);
    bytes.push(0xc9);
    bytes.extend((events.len() as u32).to_le_bytes());
    for (id, commands) in events {
        bytes.push(Ce::EVENT_START);
        bytes.extend(id.to_le_bytes());
        bytes.extend([0; 11 + 4]);
        bytes.extend((commands.len() as u32).to_le_bytes());
        bytes.extend(commands.into_iter().flatten());
        bytes.extend(Ce::UNKNOWN_4);
        bytes.extend([0; 4]);
        bytes.push(Ce::SEP_1);
        bytes.extend([0; 5 * 4]);
        bytes.push(Ce::SEP_2);
        bytes.extend([0; 4 + 4 * Ce::SELF_VARIABLE_SLOTS]);
        bytes.push(Ce::SEP_3);
        bytes.extend(Ce::UNKNOWN_4);
        bytes.push(Ce::SEP_4);
        bytes.extend([0; 8]);
        bytes.push(Ce::SEP_4);
    }
    bytes.push(Ce::FOOTER);
    bytes
}

// A saved map needs at least one event object. The title boot page must be event 2.
fn map(event: u32, command: Vec<u8>) -> Vec<u8> {
    let mut bytes = Map::MAGIC.to_vec();
    bytes.push(0x55);
    bytes.extend(Map::MAGIC2);
    bytes.extend(Map::UNKNOWN1.to_le_bytes());
    bytes.push(0x66);
    for word in [0, 0, 32, 18, 1, Map::EMPTY_TILE] {
        bytes.extend(word.to_le_bytes());
    }
    bytes.push(Map::EVENT_MAGIC);
    for word in [Map::EVENT_MAGIC2, event, 0, 0, 0, 1, Map::EVENT_SEPARATOR] {
        bytes.extend(word.to_le_bytes());
    }
    bytes.push(Map::PAGE_MAGIC);
    bytes.extend(u32::MAX.to_le_bytes());
    bytes.extend([0; 4]);
    bytes.extend([2, 1, 255, 0, 0]);
    bytes.extend([0; 4 + 16 + 16 + 6 + 4]);
    bytes.extend(1u32.to_le_bytes());
    bytes.extend(command);
    bytes.extend(3u32.to_le_bytes());
    bytes.extend([0, 0, 0, Map::PAGE_FOOTER, Map::EVENT_FOOTER, Map::FOOTER]);
    bytes
}

struct Deck {
    session: ShellSession,
    pad: GamepadRouter,
    poller: FakePoller,
    now: Instant,
    exit: Cell<bool>,
    root: Fixture,
}

impl Deck {
    fn open(label: &str) -> Self {
        let root = Fixture::new(label);
        let data = &root.0;
        fs::create_dir_all(data.join("BasicData")).unwrap();
        fs::create_dir_all(data.join("MapData")).unwrap();
        fs::write(data.join("BasicData/CommonEvent.dat"), script()).unwrap();
        fs::write(
            data.join("MapData/TitleMap.mps"),
            map(2, command(210, &[500_042, 0], &[])),
        )
        .unwrap();
        fs::write(data.join("MapData/Room.mps"), map(9, vec![0; 3])).unwrap();
        let mut seed = wolf_save::SaveFile::parse(&synthetic_valid_save(label)).unwrap();
        // Map dimensions are stored only in save versions >= 105.
        seed.file_version = 106;
        fs::write(
            root.save().join("System.sav"),
            seed.to_bytes_rebuilt().unwrap(),
        )
        .unwrap();
        let opts = LaunchOptions {
            entry: EntryMode::Menu,
            data_root: Some(data.clone()),
            save_dir: Some(root.save()),
            config_dir: Some(data.join("config")),
            no_audio: true,
            ..Default::default()
        };
        let mut deck = Self {
            session: ShellSession::open(&opts, true).expect("synthetic shell"),
            pad: GamepadRouter::new(),
            poller: FakePoller(IDLE, 0),
            now: Instant::now(),
            exit: Cell::new(false),
            root,
        };
        deck.until(|s| s.game.is_on_root_title_menu());
        deck
    }

    fn route(&mut self, pad: Pad, focused: bool) -> bool {
        self.now += Duration::from_nanos(16_666_667);
        self.poller.0 = pad;
        let active = self.pad.tick(
            &mut ShellInput {
                session: &mut self.session,
                renderer: None,
                owner_hwnd: None,
                exit: &|| self.exit.set(true),
            },
            &mut self.poller,
            focused,
            false,
            self.now,
        );
        if self.pad.cursor().is_visible() {
            let [x, y] = self.pad.cursor().position();
            if let Some(modal) = self.session.overlay.modal.as_mut() {
                modal.on_mouse_move(x, y);
            }
        }
        active
    }

    fn frame(&mut self, pad: Pad) -> bool {
        let active = self.route(pad, true);
        let summary = self.session.step_logic_only(active);
        assert!(self.session.game.raw_keys.is_empty());
        summary.quit_requested
    }

    fn tap(&mut self, pad: Pad) {
        assert!(!self.frame(pad));
        assert!(!self.frame(IDLE));
    }

    fn until(&mut self, reached: impl Fn(&ShellSession) -> bool) {
        for _ in 0..32 {
            if reached(&self.session) {
                return;
            }
            assert!(!self.frame(IDLE));
        }
        panic!(
            "unreached VM state: title={}, choice={}, message={}, grid={}",
            self.session.game.is_on_root_title_menu(),
            self.session.game.choices_active(),
            self.session.game.message_active(),
            self.session.game.save_grid_open()
        );
    }

    fn begin(&mut self) {
        self.frame(A);
        self.until(|s| s.game.message_active());
        self.enter_room();
        self.frame(IDLE);
        assert!(!self.session.game.on_title_screen());
        assert!(self.session.game.message_active());
    }

    fn enter_room(&mut self) {
        // The fixture has no map database to resolve an opcode 130 teleport.
        let room = Map::parse(&fs::read(self.root.0.join("MapData/Room.mps")).unwrap()).unwrap();
        self.session.game.start_pages(&room, None);
        self.session.game.current_map_path = Some("MapData/Room.mps".into());
    }

    fn grid(&mut self) {
        self.until(|s| s.game.save_grid_open());
        // CE94 normally creates this row in the 12xxx save-grid.
        self.session.game.screen.insert(Picture::new(12050));
        self.frame(IDLE);
        assert_eq!(self.session.game.selected_save_slot().unwrap().slot, 1);
    }

    fn safe_modal(&self) -> &ModalKind {
        let modal = self.session.overlay.modal.as_ref().expect("expected modal");
        assert_eq!(modal.confirm_selected(), ModalDecision::Cancel);
        &modal.kind
    }

    fn aim_return(&mut self) {
        let r = SAVE_RETURN_RECT;
        for _ in 0..100 {
            let [x, y] = self.pad.cursor().position();
            let dx = r.x + r.w / 2.0 - x;
            let dy = r.y + r.h / 2.0 - y;
            if self.pad.cursor().is_visible() && r.contains(x, y) {
                return;
            }
            let scale = dx.hypot(dy).max(1.0);
            self.frame(Pad {
                right_stick: [dx / scale, dy / scale],
                ..IDLE
            });
        }
        panic!("virtual cursor did not reach return control");
    }
}

#[test]
fn replacement_delete_confirmation_drops_the_old_pointer_and_preserves_the_save() {
    for external_transition in [false, true] {
        let mut d = Deck::open(if external_transition {
            "deck-external-modal"
        } else {
            "deck-pointer-modal"
        });
        let path = d.root.save().join("SaveData01.sav");
        let saved = synthetic_valid_save("preserved");
        fs::write(&path, &saved).unwrap();
        d.session.overlay.modal = Some(ModalState::new(ModalKind::TitleLoadSlot { slot: 1 }));
        d.frame(IDLE);
        for _ in 0..100 {
            let [x, y] = d.pad.cursor().position();
            if d.pad.cursor().is_visible() && (x - 460.0).abs() < 6.0 && (y - 370.0).abs() < 6.0 {
                break;
            }
            let dx = 460.0 - x;
            let dy = 370.0 - y;
            let scale = dx.hypot(dy).max(1.0);
            d.frame(Pad {
                right_stick: [dx / scale, dy / scale],
                ..IDLE
            });
        }
        let [x, y] = d.pad.cursor().position();
        assert!(d.pad.cursor().is_visible());
        assert!((x - 460.0).abs() < 6.0 && (y - 370.0).abs() < 6.0);
        assert_eq!(
            d.session.overlay.modal.as_ref().unwrap().hover_button,
            Some(1)
        );
        let held = Pad {
            right_stick: [1.0, 0.0],
            a: true,
            ..IDLE
        };
        if external_transition {
            d.session.overlay.modal =
                Some(ModalState::new(ModalKind::ConfirmDeleteSave { slot: 1 }));
            d.route(
                Pad {
                    right_stick: [1.0, 0.0],
                    ..IDLE
                },
                true,
            );
        } else {
            d.route(held, true);
        }
        assert!(matches!(
            d.safe_modal(),
            ModalKind::ConfirmDeleteSave { slot: 1 }
        ));
        assert!(!d.pad.cursor().is_visible());
        assert!(!d.pad.cursor().pressed());
        assert_eq!(d.session.overlay.modal.as_ref().unwrap().hover_button, None);
        assert_eq!(d.session.input.consume_logic_frame_input().mouse_buttons, 0);
        if !external_transition {
            for _ in 0..3 {
                d.route(held, true);
                assert!(matches!(
                    d.safe_modal(),
                    ModalKind::ConfirmDeleteSave { .. }
                ));
                assert!(!d.pad.cursor().is_visible());
                assert!(!d.pad.cursor().pressed());
            }
        }
        d.frame(IDLE);
        d.tap(A);
        assert!(d.session.overlay.modal.is_none());
        assert_eq!(fs::read(&path).unwrap(), saved);
    }
}

#[test]
fn synthetic_title_story_save_return_load_and_settings_use_the_session_route() {
    let mut d = Deck::open("deck-story");
    d.begin();
    d.tap(Pad { lb: true, ..IDLE });
    assert!(d.session.overlay.backlog.open);
    d.tap(B);
    assert!(!d.session.overlay.backlog.open);
    assert!(d.session.game.message_active());
    d.tap(A);
    d.until(|s| s.game.choices_active());
    d.tap(DOWN);
    assert_eq!(d.session.game.choice_cursor(), 1);
    d.tap(A);
    d.grid();
    assert_eq!(d.session.game.vm.vars.get(1), 42);
    assert!(d.session.save_return_button_visible());
    assert!(!d.session.game.selected_save_slot().unwrap().occupied);
    d.tap(A);
    let path = d.root.save().join("SaveData01.sav");
    let saved = fs::read(&path).unwrap();
    assert_eq!(
        wolf_save::SaveFile::parse(&saved).unwrap().normal_var(1),
        Some(42)
    );
    assert_eq!(
        wolf_save::SaveFile::parse(&saved)
            .unwrap()
            .part1
            .objects
            .iter()
            .map(|o| o.var1)
            .collect::<Vec<_>>(),
        vec![9]
    );
    d.tap(A);
    assert!(matches!(
        d.safe_modal(),
        ModalKind::OverwriteSave { slot: 1, .. }
    ));
    d.tap(START);
    assert!(matches!(d.safe_modal(), ModalKind::OverwriteSave { .. }));
    assert!(!d.session.overlay.quick_settings.open);
    d.tap(B);
    assert!(d.session.overlay.modal.is_none());
    assert_eq!(fs::read(&path).unwrap(), saved);
    assert!(!d.session.release_guard_active());

    d.aim_return();
    d.tap(Pad { rb: true, ..IDLE });
    assert!(matches!(d.safe_modal(), ModalKind::ConfirmReturnToTitle));
    d.tap(A);
    assert!(d.session.overlay.modal.is_none());
    assert!(d.session.save_return_button_visible());
    d.aim_return();
    d.tap(A);
    assert!(matches!(d.safe_modal(), ModalKind::ConfirmReturnToTitle));
    d.tap(RIGHT);
    d.tap(A);
    d.until(|s| s.game.is_on_root_title_menu());
    assert_ne!(d.session.game.vm.vars.get(1), 42);
    d.tap(DOWN);
    d.tap(A);
    d.grid();
    assert!(d.session.game.selected_save_slot().unwrap().loading);
    d.tap(A);
    assert!(matches!(
        d.safe_modal(),
        ModalKind::TitleLoadSlot { slot: 1 }
    ));
    d.tap(B);
    assert!(d.session.game.save_grid_open());
    d.tap(A);
    d.tap(RIGHT);
    d.tap(A);
    d.until(|s| !s.game.on_title_screen() && !s.game.save_grid_open());
    assert_eq!(d.session.game.vm.vars.get(1), 42);
    assert_eq!(
        d.session.game.current_map_path.as_deref(),
        Some("MapData/Room.mps")
    );
    assert_eq!(fs::read(&path).unwrap(), saved);

    let initial = d.session.config.eye_care;
    d.tap(START);
    assert!(d.session.overlay.quick_settings.open);
    assert_eq!(d.session.overlay.quick_settings.cursor, 0);
    d.tap(A);
    assert_ne!(d.session.config.eye_care, initial);
    d.tap(DOWN);
    assert_eq!(d.session.overlay.quick_settings.cursor, 1);
    d.tap(START);
    assert!(!d.session.overlay.any_blocking_overlay());
    d.session.shutdown_clean();
}

#[test]
fn gamepad_cancel_on_free_map_does_not_open_a_keyboard_dialog() {
    let mut d = Deck::open("free-map-cancel");
    d.enter_room();
    assert!(!d.session.game.on_title_screen() && !d.session.game.in_submenu());
    d.route(B, true);
    let frame = d.session.input.consume_logic_frame_input();
    assert_ne!(frame.key_bits & key::CANCEL, 0);
    assert!(!d.session.overlay.any_blocking_overlay());
    d.route(B, true);
    assert_eq!(d.session.input.consume_logic_frame_input().key_bits, 0);
}

#[test]
fn hold_confirm_does_not_skip_the_next_line_and_b_is_a_single_vm_edge() {
    let mut d = Deck::open("deck-edges");
    for _ in 0..12 {
        d.frame(A);
    }
    assert!(d.session.game.message_active());
    d.enter_room();
    d.frame(IDLE);
    d.tap(A);
    d.until(|s| s.game.choices_active());
    for _ in 0..12 {
        d.frame(B);
    }
    assert_eq!(d.session.game.vm.vars.get(1), 43);
    assert!(d.session.game.save_grid_open());
    assert_eq!(d.session.game.key_bits & key::CANCEL, 0);
    d.frame(IDLE);
    d.tap(B);
    d.until(|s| !s.game.save_grid_open());
    assert_eq!(d.session.game.vm.vars.get(0), key::CODE_CANCEL);
}

#[test]
fn title_exit_uses_the_vm_quit_request_and_confirmation_cannot_be_bypassed() {
    let mut d = Deck::open("deck-exit");
    d.session.overlay.modal = Some(ModalState::new(ModalKind::ConfirmQuit));
    d.tap(Pad {
        start: true,
        a: true,
        ..IDLE
    });
    assert!(matches!(d.safe_modal(), ModalKind::ConfirmQuit));
    d.tap(Pad {
        dpad_left: true,
        a: true,
        ..IDLE
    });
    assert!(!d.exit.get());
    assert_eq!(
        d.session.overlay.modal.as_ref().unwrap().confirm_selected(),
        ModalDecision::Confirm
    );
    d.tap(Pad {
        b: true,
        a: true,
        ..IDLE
    });
    assert!(!d.session.overlay.any_blocking_overlay());
    assert!(!d.exit.get() && !d.session.is_shutdown());
    d.tap(DOWN);
    d.tap(DOWN);
    assert_eq!(d.session.game.choice_cursor(), 2);
    assert!(d.frame(A));
}

#[test]
fn explicit_input_modes_select_one_source_and_keep_window_lifecycle_events() {
    assert_eq!(LaunchOptions::default().input_mode, DesktopInputMode::Mixed);
    for (name, mode, pad) in [
        ("mixed", DesktopInputMode::Mixed, true),
        ("gamepad", DesktopInputMode::Gamepad, true),
        ("keyboard-mouse", DesktopInputMode::KeyboardMouse, false),
    ] {
        for args in [
            vec!["--input-mode".to_owned(), name.to_owned()],
            vec![format!("--input-mode={name}")],
        ] {
            assert_eq!(parse_args(args).unwrap().input_mode, mode);
        }
        assert_eq!(mode.accepts_gamepad(), pad);
        for event in [
            WindowEvent::MouseInput {
                device_id: DeviceId::dummy(),
                state: ElementState::Pressed,
                button: MouseButton::Left,
            },
            WindowEvent::MouseWheel {
                device_id: DeviceId::dummy(),
                delta: MouseScrollDelta::LineDelta(0.0, 1.0),
                phase: TouchPhase::Moved,
            },
            WindowEvent::CursorEntered {
                device_id: DeviceId::dummy(),
            },
            WindowEvent::ModifiersChanged(Default::default()),
        ] {
            assert_eq!(
                mode.accepts_window_event(&event),
                mode != DesktopInputMode::Gamepad
            );
        }
        for event in [
            WindowEvent::Focused(false),
            WindowEvent::Focused(true),
            WindowEvent::CloseRequested,
        ] {
            assert!(mode.accepts_window_event(&event));
        }
    }
    for args in [
        vec!["--input-mode".to_owned()],
        vec!["--input-mode=unknown".to_owned()],
    ] {
        assert!(parse_args(args).is_err());
    }
}

#[test]
fn keyboard_mouse_mode_stops_native_polling_and_mixed_keeps_physical_keys_owned() {
    let mut d = Deck::open("deck-input-mode");
    d.session.opts.input_mode = DesktopInputMode::KeyboardMouse;
    let polls = d.poller.1;
    assert!(!d.route(START, true));
    assert_eq!(d.poller.1, polls);
    assert!(!d.session.overlay.quick_settings.open);
    d.session.opts.input_mode = DesktopInputMode::Mixed;
    d.route(IDLE, true);
    d.session.input.latch_key_press(KeyCode::Enter);
    d.session.input.latch_mouse_click(MOUSE_RIGHT, [10, 20]);
    d.route(DOWN, true);
    let input = d.session.input.consume_logic_frame_input();
    assert_eq!(input.key_bits, key::OK | key::DOWN);
    assert_eq!(input.raw_keys, vec![WOLF_ENTER as i32]);
    assert_eq!(input.mouse_buttons, MOUSE_RIGHT);
    d.pad.clear_session(&mut d.session);
    let input = d.session.input.consume_logic_frame_input();
    assert_eq!(input.key_bits, key::OK);
    assert_eq!(input.raw_keys, vec![WOLF_ENTER as i32]);
    assert_eq!(input.mouse_buttons, MOUSE_RIGHT);
    d.session.input.release_key(KeyCode::Enter);
    d.session.input.release_mouse_button(MOUSE_RIGHT);
    let input = d.session.input.consume_logic_frame_input();
    assert_eq!(input.key_bits, 0);
    assert!(input.raw_keys.is_empty());
    assert_eq!(input.mouse_buttons, 0);
}

#[test]
fn focus_and_disconnect_require_neutral_before_rearming_buttons_and_triggers() {
    for disconnect in [false, true] {
        let mut d = Deck::open(if disconnect {
            "deck-disconnect"
        } else {
            "deck-focus"
        });
        let held = Pad {
            dpad_down: true,
            rt: 1.0,
            ..IDLE
        };
        d.route(held, true);
        assert!(d.pad.is_fast_forward_held());
        assert_eq!(
            d.session.input.consume_logic_frame_input().key_bits,
            key::DOWN
        );
        let polls = d.poller.1;
        d.route(if disconnect { Pad::default() } else { held }, disconnect);
        assert_eq!(d.poller.1, polls + usize::from(disconnect));
        assert!(!d.pad.is_fast_forward_held());
        assert_eq!(d.session.input.consume_logic_frame_input().key_bits, 0);
        for _ in 0..3 {
            d.route(held, true);
            assert!(!d.pad.is_fast_forward_held());
            assert_eq!(d.session.input.consume_logic_frame_input().key_bits, 0);
        }
        d.route(IDLE, true);
        d.route(held, true);
        assert!(d.pad.is_fast_forward_held());
        let input = d.session.input.consume_logic_frame_input();
        assert_eq!(input.key_bits, key::DOWN);
        assert!(input.raw_keys.is_empty());
    }
}

#[test]
fn virtual_cursor_clicks_release_on_disconnect_without_releasing_physical_mouse() {
    let mut d = Deck::open("deck-pointer");
    d.session.input.latch_mouse_click(MOUSE_RIGHT, [10, 20]);
    d.session.input.consume_logic_frame_input();
    d.route(
        Pad {
            right_stick: [1.0, 0.0],
            rb: true,
            ..IDLE
        },
        true,
    );
    let input = d.session.input.consume_logic_frame_input();
    assert_eq!(input.mouse_buttons, MOUSE_LEFT | MOUSE_RIGHT);
    assert!(input.raw_keys.is_empty());
    assert!(d.pad.cursor().pressed());
    d.route(Pad::default(), true);
    assert!(!d.pad.cursor().is_visible());
    assert!(!d.pad.cursor().pressed());
    let input = d.session.input.consume_logic_frame_input();
    assert_eq!(input.mouse_buttons, MOUSE_RIGHT);
    assert_eq!(input.mouse_pos, [10, 20]);
    assert_eq!(input.key_bits, 0);
}
