//! The game layer: one VM, one picture screen, one asset database, one frame at a time.
//!
//! [`Game`] is the piece that turns the interpreter into something a window can draw. It
//! implements [`Host`] itself (through a short-lived borrow shim, because the VM needs
//! the host while living inside the game), so every WOLF callback - pictures, sounds,
//! database reads, messages, choices - lands in typed state the renderer can consume.
//!
//! Two rules keep this honest:
//!
//! * Nothing here invents game state. If the VM asks for something we do not model yet,
//!   the request is recorded as a diagnostic and dropped; the frame still runs. A port
//!   that panics on the first unknown opcode never gets past the title screen.
//! * The frame boundary is explicit. Input is latched at the top of [`Game::frame`];
//!   everything the VM produced during the frame is readable when it returns. That makes
//!   a recorded session replayable, which is how the save-compat work will be verified.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use std::sync::{Arc, OnceLock};
use std::time::SystemTime;

use wolf_format::commonevent::CommonEventData;
use wolf_format::gamedat::GameDat;
use wolf_format::media_pack::MediaPack;
use wolf_format::mps::Map;
use wolf_format::tileset::TileSetData;
use wolf_vm::{
    ChoiceReply, DbOp, DbValue, Host, LogLevel, PictureCmd, Program, ProgramSet, SaveOp,
    SaveTarget, SoundAction, SoundChannel, SoundCmd, StepReport, Vm, WaitState, WolfRng,
};

use crate::assets::Assets;
use crate::atlas::{
    sprite_from_with, sprites_with_panel_rect_excluding_paged,
    sprites_with_panel_rect_excluding_paged_into, Atlas, AtlasPacker, PagedSpriteQuad, SpriteQuad,
};
use crate::auto_events::AutoEvents;
use crate::db::Databases;
use crate::map_runtime::MapRuntime;
use crate::overlay::{OverlayLayer, ScreenOverlay};
use crate::picture::{PictureKind, Screen, SCREEN_H, SCREEN_W};
use crate::tilemap::TileMap;
use crate::tint::ScreenTint;
use crate::transition::ScreenTransition;
use crate::translate::{Context as TextContext, Translator};

/// The event the game opens with in this build (the "original title screen A").
pub const TITLE_EVENT: u32 = 42;

/// The map the original boots into (SysDatabase type 0, row 0).
pub const BOOT_MAP: &str = "MapData/TitleMap.mps";

/// The path of a map inside the data folder, as the map settings table spells it.
///
/// SysDatabase type 0 keys the scenery background by the path *with* its
/// extension - the shipped rows read `MapData/SampleMapA.mps`, `MapData/Map003.mps`
/// and so on - and `Databases::map_path` hands the same spelling to a `130`
/// teleport. A host path without the suffix therefore never matches, and the
/// room loses its background layer.
fn map_data_path(name: &str) -> String {
    if name.ends_with(".mps") {
        format!("MapData/{name}")
    } else {
        format!("MapData/{name}.mps")
    }
}

/// The autorun event on [`BOOT_MAP`] that plays the splashes and reaches the title.
pub const BOOT_EVENT: u32 = 2;

/// Events the engine starts unconditionally, because their header says
/// `parallel_process_always(3)`.
///
/// Measured on this game's 350 common events: run_condition histogram
/// `{0: 312, 2: 31, 3: 7}`, and the seven `== 3` events are exactly the ids
/// below (the sibling game had ten, so this list is not copied from it).
///
/// Order matters: 48 fills the system variables; 261 must precede 270 (270 reads
/// `2700000..2700005`); 269 must precede 270 (270 tests the flag `1600099` that 269
/// sets).
/// Common event that performs the one-shot engine initialisation.
pub const ENGINE_INIT_EVENT: u32 = 48;

pub const ENGINE_ALWAYS: &[u32] = &[
    48,  // X[共]基本ｼｽﾃﾑ自動初期化 - system variables first
    261, // ×◆座標変数初期化      - writes 2700000..2700005 for 270
    269, // ×┣[ﾒｯｾｰｼﾞ]初期化・設定 - sets self 1600099 for 270
    270, // ×┣[ﾒｯｾｰｼﾞ]表示処理
    271, // ×┗[ﾒｯｾｰｼﾞ]オートスキップ - writes sysstr 26/27
    214, // 応援会話リコ
    216, // 性興味監視
];
/// Run-condition-3 events that are re-entered after they end.
///
/// 48/261/269 are one-shot initialisers: re-running them resets system variables
/// and the HUD every frame. 270 (message display), 271 (auto-skip), 214 (support
/// dialogue) and 216 (interest monitor) are per-frame passes that terminate
/// themselves and must be restarted, which is what 常時作動 means in WOLF.
pub const ENGINE_RESTART: &[u32] = &[216, 270, 271];

// 271 is the balloon-message library's initiator: it calls event 98, which registers 19
// window pictures (10225..10248). Starting it without the rest of the engine initiators
// leaves those widgets at (0,0) and visible, moving retail title parity from mean abs
// 0.012 to 0.130 at max 255. With the normal call arguments, self bank and database
// writes in place they land at (-2784, 2880), the library's own parking spot;
// `picture::on_screen` then drops them because a quad that cannot touch the screen is
// not a drawing. In isolation its frame is indistinguishable from not starting it;
// retail parity is mean abs 0.012 / psnr 67.20 dB (docs/ENGINE_EVENTS.md section 10.5).

/// `auto_start(1)`: run once when the game starts. It clears its own condition variable
/// (slot 628 writes `v350 = 0`) and ends, so it never becomes a resident coroutine.
pub const ENGINE_AUTO_START: &[u32] = &[241];

/// Started by an engine *feature* rather than by `run_condition`: YADOT-WOLF documents
/// that every 【文章の表示】 executes 063, and no script anywhere targets 500063, so
/// without this the message-window frame never appears.
pub const ENGINE_IMPLICIT: &[u32] = &[63];

/// One visible message window.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Message {
    /// Text as the script produced it, escape-expanded, with the @-face prefix removed.
    pub text: String,
    /// Face graphic id from the @-prefix, when the script carries one.
    pub face: Option<i32>,
    /// Frames this message has been on screen.
    pub frames: u32,
}

/// How many messages the history keeps.
///
/// The retail window replaces its one message on every 101, so a line the player has
/// already advanced past is gone. Keeping the last two hundred is enough for a full
/// in-game day of conversation while bounding memory at one short string per line.
pub const HISTORY_LIMIT: usize = 200;

/// Frames a mouse press edge waits for a script key poll before it is dropped.
///
/// A quarter of a second is longer than any engine wait that does not poll keys, and
/// short enough that a click cannot surprise a menu that opens much later.
const PENDING_MOUSE_TTL: u32 = 15;

/// Map events whose visible control is a picture, not the event's tile rectangle.
///
/// The shipped save/album/data/end buttons are drawn at one place and carry a map
/// event collision box at another. The picture rectangle is the click surface;
/// the tile rectangle remains only for data/editor compatibility and must not
/// stay live around a visible icon.
const PICTURE_ACTION_CONTROLS: &[(i32, u32, &str)] = &[
    (-7, 35, "Picture/icon06.png"),
    (-5, 5, "Picture/icon01.png"),
    (-4, 30, "Picture/icon05.png"),
    (1108, 21, "Picture/endbutton.png"),
    (1110, 22, "Picture/pose_icon"),
    (1117, 28, "Picture/pose_icon02.png"),
];

/// Common events that drive a blocking story/transition scene.
///
/// This is deliberately a positive list rather than "any non-menu common event":
/// the night interface (CE230) and its animation/text helpers (CE231..CE235,
/// CE240, CE264, CE270) are long-lived but interactive, and locking the quick
/// icons for them made save/album unclickable during normal night play. The
/// scenes below are the ones whose dialogue/transition gaps must suppress the
/// host-level quick UI: the night command and its scenes, sleep/morning, the
/// daytime and holiday menus, the evening meal that ends in the auto-save, and
/// the deep-night cut-in/cleanup handlers (CE219, CE220, CE283, CE284, CE290).
/// Those five ids are common events called by the map interaction pages, not map
/// event ids; they keep the quick UI closed while a scene hands control back.
const STORY_COMMON_EVENTS: &[u32] = &[
    219, 220, 245, 246, 247, 248, 249, 250, 251, 252, 253, 254, 255, 256, 257, 258, 259, 283, 284,
    290,
];

/// CE270's completed body-text picture.
///
/// CE269 configures the balloon library with picture base 36000 and its default
/// "picture mode", where CE270 lays the message body out as picture `base + 13`
/// instead of using the engine's native `101` text renderer.
const BALLOON_BODY_TEXT_PICTURE: i32 = 36013;

/// CE270's balloon name text picture.
const BALLOON_NAME_TEXT_PICTURE: i32 = 36014;

/// Vertical adjustment for the speaker name inside the 34 px name window.
///
/// `36008` paints only the bottom 24 px of that window as the grey body, while
/// the 20 px text run starts at the top of the 34 px box. The retail ink is
/// centred in the grey band, seven pixels below the unadjusted run.
const BALLOON_NAME_TEXT_Y_OFFSET: f32 = 7.0;

/// Extra inset for the balloon body text.
///
/// CE270 places `36013` tight against the wash's top-left corner. The user
/// asked for a little more breathing room even though the retail layout is
/// tight. The frame also grows upward by [`BALLOON_BODY_TEXT_FRAME_EXTRA`] so
/// the lower body inset does not eat the two/three-line bottom margin.
const BALLOON_BODY_TEXT_X_OFFSET: f32 = 12.0;
const BALLOON_BODY_TEXT_Y_OFFSET: f32 = 6.0;
const BALLOON_BODY_TEXT_FRAME_EXTRA: f32 = 10.0;

/// CE270's balloon frame picture (nine-slice window base).
const BALLOON_FRAME_PICTURE: i32 = 36000;

/// CE270's speaker face picture inside the balloon.
const BALLOON_FACE_PICTURE: i32 = 36_002;

/// Native `101` message frame and face slots.
///
/// Picture mode keeps them resident for input/pacing but excludes them from the
/// atlas before packing so they cannot enlarge the uploaded content rectangle.
const NATIVE_MESSAGE_PICTURES: &[i32] = &[19_500, 19_501, 19_502, 19_503];

/// Data 26 row 0 `[固定モード]サイズH`, the minimum balloon body height.
const BALLOON_FRAME_MIN_HEIGHT: i32 = 60;

/// Retail balloon frame height when a speaker face avatar is present.
///
/// Measured from a retail 1536x907 windowed screenshot of the 1024x576 viewport at
/// 1.5x; the captured content starts at physical y = 43.
///
/// The retail balloon is a soft-edged rounded rectangle: its top gradient starts
/// at physical y = 732 and its bottom edge ends at physical y = 892, i.e. logical
/// y 459.3 .. 566.0 - a height of 106.7 px. The frame's BOTTOM edge is script
/// owned (CE270 anchors the 580x60 window, so the host may only change the
/// height and must keep the bottom at logical y = 566), which is why the height
/// constant is the single number that carries the retail measurement:
/// 566 - 459.3 = 106.7, rounded to 107.
const BALLOON_FACE_FRAME_MIN_HEIGHT: i32 = 107;

/// Avatar bottom edge inside the expanded balloon frame.
///
/// The retail avatar is `Picture/face02.png` (180x180) drawn at 50 %, i.e. 90x90
/// logical pixels. Fitting that artwork over the retail screenshot - the thin
/// ahoge curl and the white line art of the hair, torso and shoulder against
/// the screenshot's own pixels - puts the picture's top-left corner at logical
/// (228, 469) and its bottom edge at logical 559.
///
/// The artwork's own alpha box is (22, 0, 168, 172) of 180, so the ink bottom
/// lands at logical 555 and the ahoge - the topmost alpha row - at 469. A bottom
/// edge of 563 would put the avatar four pixels too low and the ahoge at 473,
/// opening an empty band between the balloon's top edge and the avatar's head.
const BALLOON_FACE_BOTTOM_Y: f32 = 558.0;

/// Data 26 row 0 `余白[px]`: top and bottom breathing room inside the balloon.
const BALLOON_FRAME_PADDING: f32 = 10.0;

/// CE242's action-point readout ("行动力 current/max").
const HUD_ACTION_PICTURE: i32 = 230;

/// Render-only layout for the optional action-point gauge.
///
/// The retail top bar paints slot 230 as one text picture. The gauge is a
/// project-specific addition, so the host splits that picture into a label and
/// a value and leaves a hollow gap for the bar between them. The coordinates
/// are logical pixels on the 1024x576 canvas. The 165x14 gauge matches the
/// thickness and visual length of the white bar in the sibling-game reference
/// (`姊妹作顶部状态栏特写.png`). Its right edge stays just before the widest
/// possible value, while the value run remains right-anchored at 750. Thus
/// `8/40`, `70/75` and a three-digit `100/120` all end at the same edge and
/// still clear slot 240 (`精力`) at x = 760.
const HUD_ACTION_LABEL_X: f32 = 482.0;
const HUD_ACTION_VALUE_X: f32 = 750.0;
const HUD_ACTION_BAR: [f32; 4] = [531.0, 15.0, 165.0, 14.0];

/// Height of the retail top bar band, in logical pixels.
///
/// The retail black screen is `cg/blackscreen.jpg` (1024x540) drawn into slot
/// -1 at (0, 36): SampleMapA.mps Ev0 pc=22 issues
/// `150 [0x300, -1, 0, 1, 1, 1, 255, 0, 36, 100, 0]`, so the cover starts
/// exactly below the 36 px top bar and leaves that band showing whatever was
/// there. A cover therefore only hides the gauge when it really paints over
/// that band; testing only whether slot -1 is alive would hide it for the whole
/// transition and swallow the top bar along with the gauge.
const HUD_TOP_BAND_HEIGHT: f32 = 36.0;

/// Picture slots that can carry a cover over the top bar.
///
/// Slot -1 is the retail black screen of SampleMapA.mps and slot 9000 is the
/// same artwork over the whole canvas (Map003.mps Ev0). Both are checked
/// geometrically, never by "is the slot alive".
const HUD_COVER_SLOTS: &[i32] = &[-1, 9000];

fn picture_alpha_fading(picture: &crate::picture::Picture) -> bool {
    picture.fade > 0
        && picture.opacity != picture.fade_from
        && picture.age.saturating_sub(picture.fade_start) < picture.fade
}

/// Split CE242's `行动力60/65` into a label run and a value run.
///
/// The raw picture text may start with style tags such as `\f[14]`; those are
/// repeated on the value run because each `layout_with` call starts from a fresh
/// style state.
fn split_action_readout(text: &str) -> Option<(String, String)> {
    let style_end = leading_control_prefix_len(text);
    let split = text[style_end..]
        .char_indices()
        .find(|(_, ch)| ch.is_ascii_digit())
        .map(|(index, _)| style_end + index)?;
    let prefix = &text[..split];
    // Slot 230 is also used for ordinary narration during the black-screen
    // prologue ("一个月前——" / "第1天"). Merely seeing a digit accepted that text
    // as the gauge and drew an orphan bar over the prologue. CE242's readout is
    // the only owner that writes the literal 行动力 label before the number.
    let plain_prefix = wolf_format::messagetext::strip(prefix);
    if !plain_prefix.contains("行动力") && !plain_prefix.contains("行動力") {
        return None;
    }
    let style_prefix = &text[..style_end];
    Some((
        prefix.to_owned(),
        format!("{style_prefix}{}", &text[split..]),
    ))
}

/// Length of the leading WOLF control sequences (for example `\f[14]`).
///
/// Text runs are laid out independently, so a split run has to repeat the
/// style prefix it inherited from the source picture.
fn leading_control_prefix_len(text: &str) -> usize {
    let bytes = text.as_bytes();
    let mut index = 0;
    while index < bytes.len() && bytes[index] == b'\\' {
        let start = index;
        index += 1;
        while index < bytes.len() && bytes[index].is_ascii_alphabetic() {
            index += 1;
        }
        if index < bytes.len() && bytes[index] == b'[' {
            let Some(close) = bytes[index..].iter().position(|byte| *byte == b']') else {
                return start;
            };
            index += close + 1;
        } else if index == start + 1 {
            return start;
        }
    }
    index
}

/// Click surface of a visible picture's non-transparent pixels.
///
/// Hidden and fully transparent pictures have no click surface at all. The VM
/// may still poll `hover` on a slot that a parallel page has hidden (the night
/// data icon is the shipped case), so callers must not fall back to the raw
/// picture rectangle in that state.
fn picture_ink_rect_in(screen: &Screen, assets: &mut Assets, number: i32) -> Option<[f32; 4]> {
    let picture = screen.get(number)?.clone();
    if picture.hidden || picture.opacity <= 0 || picture.file.is_empty() {
        return None;
    }
    let destination = screen.picture_rect(number, |name| assets.texture_size(name))?;
    let (source, _) =
        crate::picture::picture_frame(&picture, &mut |name| assets.texture_size(name))?;
    let bounds = assets.alpha_bounds_in(&picture.file, source, 16)?;

    let u0 = (bounds[0] as f32 - source[0] as f32) / source[2] as f32;
    let u1 = (bounds[0] as f32 + bounds[2] as f32 - source[0] as f32) / source[2] as f32;
    let (u0, u1) = if picture.scale < 0 {
        (1.0 - u1, 1.0 - u0)
    } else {
        (u0, u1)
    };
    let v0 = (bounds[1] as f32 - source[1] as f32) / source[3] as f32;
    let v1 = (bounds[1] as f32 + bounds[3] as f32 - source[1] as f32) / source[3] as f32;
    Some([
        destination[0] + u0 * destination[2],
        destination[1] + v0 * destination[3],
        (u1 - u0) * destination[2],
        (v1 - v0) * destination[3],
    ])
}

/// A local wall-clock reading.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LocalDateTime {
    year: i32,
    month: i32,
    day: i32,
    hour: i32,
    minute: i32,
    second: i32,
}

impl LocalDateTime {
    /// A fixed reading, for a deterministic regression run.
    #[must_use]
    pub const fn fixed(
        year: i32,
        month: i32,
        day: i32,
        hour: i32,
        minute: i32,
        second: i32,
    ) -> Self {
        Self {
            year,
            month,
            day,
            hour,
            minute,
            second,
        }
    }

    /// The year.
    #[must_use]
    pub const fn year(self) -> i32 {
        self.year
    }

    /// The month, 1 to 12.
    #[must_use]
    pub const fn month(self) -> i32 {
        self.month
    }

    /// The day of the month, 1 to 31.
    #[must_use]
    pub const fn day(self) -> i32 {
        self.day
    }

    /// The hour, 0 to 23.
    #[must_use]
    pub const fn hour(self) -> i32 {
        self.hour
    }

    /// The minute, 0 to 59.
    #[must_use]
    pub const fn minute(self) -> i32 {
        self.minute
    }

    /// The second, 0 to 59.
    #[must_use]
    pub const fn second(self) -> i32 {
        self.second
    }
}

/// Where the game reads the wall clock from.
///
/// The retail engine asks Windows for the local time, so the host has to agree
/// with it: the game's day counter (`Sys79`) turns over at *local* midnight,
/// and a UTC clock is a day behind between local midnight and 08:00 in UTC+8.
/// That difference is what makes `CE251/256/257/258` and map event 24 read a
/// different date in the small hours.
///
/// A test can pin the clock instead, so a baseline that depends on the day or
/// the hour does not drift with the wall clock.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Clock {
    /// The system clock, read in the local time zone.
    System,
    /// A fixed local timestamp.
    Fixed(LocalDateTime),
}

impl Clock {
    /// The current local date and time.
    #[must_use]
    pub fn now(self) -> LocalDateTime {
        match self {
            Self::System => local_datetime(),
            Self::Fixed(stamp) => stamp,
        }
    }
}

/// The local wall clock, the way the retail engine reads it.
///
/// `wolf-game` forbids unsafe code, so the `GetLocalTime` call the retail
/// engine makes lives in the host binary, which installs it here.
fn local_datetime() -> LocalDateTime {
    LOCAL_CLOCK
        .get()
        .map_or_else(utc_datetime, |reader| reader())
}

/// The process-wide local-clock reader the host installs.
///
/// The retail engine reads the wall clock through `GetLocalTime`, which hands
/// back the *local* time. `wolf-game` forbids unsafe code, so the host binary
/// owns that call and registers the reader here.
static LOCAL_CLOCK: OnceLock<fn() -> LocalDateTime> = OnceLock::new();

/// Installs the process-wide local-clock reader.
///
/// The host calls this once at start-up with a reader that returns the local
/// wall clock. Without it the game falls back to UTC, which is a day behind
/// between local midnight and 08:00 in UTC+8 - and that is what makes the
/// game read the wrong day in the small hours.
pub fn install_local_clock(reader: fn() -> LocalDateTime) -> Result<(), &'static str> {
    LOCAL_CLOCK
        .set(reader)
        .map_err(|_| "the local clock reader is already installed")
}

/// The UTC reading, used as the local fallback.
fn utc_datetime() -> LocalDateTime {
    use std::time::{SystemTime, UNIX_EPOCH};
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let sec = (secs % 60) as i32;
    let min = ((secs / 60) % 60) as i32;
    let hour = ((secs / 3600) % 24) as i32;
    let mut days = (secs / 86400) as i32;
    let mut year = 1970;
    loop {
        let leap = if year % 4 == 0 && (year % 100 != 0 || year % 400 == 0) {
            1
        } else {
            0
        };
        let days_in_year = 365 + leap;
        if days >= days_in_year {
            days -= days_in_year;
            year += 1;
        } else {
            break;
        }
    }
    let leap = if year % 4 == 0 && (year % 100 != 0 || year % 400 == 0) {
        1
    } else {
        0
    };
    let days_in_months = [31, 28 + leap, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31];
    let mut month = 1;
    for &dim in &days_in_months {
        if days >= dim {
            days -= dim;
            month += 1;
        } else {
            break;
        }
    }
    let day = days + 1;
    LocalDateTime {
        year,
        month,
        day,
        hour,
        minute: min,
        second: sec,
    }
}

/// The right-edge triangle on the two parked side panels.
///
/// `status01.png` and `itemlist.png` are both 330x576. Their handles occupy the
/// rightmost transparent-canvas column, below the top window border. The bands are
/// source-image Y ranges, measured from the shipped alpha masks.
const STATUS_HANDLE_Y: (f32, f32) = (118.0, 157.0);
const ITEM_HANDLE_Y: (f32, f32) = (260.0, 297.0);
/// The closed panels leave their rightmost 25 source pixels on screen. A 20 px
/// band would start at screen x=5 and leave the left half of the visible triangle
/// unclickable.
const SIDE_PANEL_HANDLE_RIGHT: f32 = 25.0;

/// Alpha the parked side panels keep on the left edge.
///
/// Retail re-runs CE238/CE239's hide page every frame, and each repaint restarts
/// a ten-frame fade-in at age two, so the drawer never gets past `2/10 = 0.2`
/// alpha. That stuck fade is what makes the parked strip a faint handle rather
/// than a solid slab. The host answers `hover` stably for these two slots, so
/// nothing repaints them after a load; the renderer has to carry the retail alpha
/// itself.
const SIDE_PANEL_PARKED_ALPHA: f32 = 0.2;

/// Left edge of the parked position: a drawer at or past this x is off screen.
const SIDE_PANEL_PARKED_X: i32 = -300;

/// Full-body click surfaces for the bedroom sister when she is drawn as part of
/// the room CG rather than through CE 240's standing-art slots.
///
/// The shipped map only stores a 16x16-tile action box for each pose, which sits
/// on the lower-right part of the body and makes clicks on the head, hair or
/// outstretched legs miss. These rectangles were measured from the retail
/// screenshots on the 1024x576 logical canvas and cover the entire visible pose.
const SISTER_BODY_RECTS: &[(i32, [i32; 4])] = &[
    (0, [100, 246, 258, 118]),
    (1, [68, 238, 116, 200]),
    (2, [384, 292, 198, 280]),
    (3, [276, 292, 80, 206]),
    (5, [72, 284, 363, 121]),
    (6, [445, 265, 197, 305]),
];

/// Visible body rectangle for one `v14` bedroom pose.
fn sister_body_rect(pose: i32) -> Option<[i32; 4]> {
    SISTER_BODY_RECTS
        .iter()
        .find_map(|(known, rect)| (*known == pose).then_some(*rect))
}

/// Visual click rectangle for the pillow (Ev 13, 就寝兄) on the sofa.
const PILLOW_BODY_RECT: [i32; 4] = [56, 340, 134, 88];

/// Pillow click rectangle for Ev 13 (就寝兄).
fn pillow_body_rect() -> [i32; 4] {
    PILLOW_BODY_RECT
}

/// Left-column geometry of one save/load slot.
///
/// CE94 draws four full-width rows (928x115 at y=86, 201, ...). The reference
/// layout keeps the list in a 636 px column on the left and gives the right
/// side to the notice panel. Rendering, hit-testing and the pointer cursor all
/// read this one function so the three cannot drift apart.
const SAVE_GRID_X: i32 = 48;
const SAVE_GRID_TOP: i32 = 84;
const SAVE_GRID_WIDTH: i32 = 636;
const SAVE_GRID_HEIGHT: i32 = 112;
/// Fallback last page of CE131's shipped 16-slot grid (4 pages x 4 rows).
///
/// CE48 writes `CData 18 52 = 4` (slots per page) and `CData 18 53 = 4` (pages),
/// which CE131 loads into `self[627]` and `self[626]`.
const SAVE_GRID_LAST_PAGE: i32 = 3;
/// The front-end notice panel drawn over the save grid.
const SAVE_NOTICE_RECT: [f32; 4] = [716.0, 96.0, 276.0, 216.0];
/// The front-end "back to title" button below the notice panel.
const SAVE_RETURN_RECT: [f32; 4] = [892.0, 330.0, 90.0, 70.0];
const SAVE_GRID_PITCH: i32 = 116;

fn save_grid_row_layout(row: i32) -> [f32; 4] {
    [
        SAVE_GRID_X as f32,
        (SAVE_GRID_TOP + row * SAVE_GRID_PITCH) as f32,
        SAVE_GRID_WIDTH as f32,
        SAVE_GRID_HEIGHT as f32,
    ]
}

/// A pending choice prompt.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Choices {
    /// The option labels the player can see, in display order.
    ///
    /// WOLF builds the raw list from opcode 102's strings, which may contain empty
    /// entries (an optional action whose label lives in a self variable that the
    /// current branch never wrote). The engine does not paint a row for those, so
    /// neither do we: the empty entries are filtered out of this list.
    pub options: Vec<String>,
    /// Source index in opcode 102's original option array for each visible row.
    ///
    /// Filtering empty rows must not shift the case ids: opcode 102's case table is
    /// keyed by the original option position (docs/OPCODE_SPEC.md section 4.2), and
    /// an empty dynamic row can sit in the middle of the list (CE249 stores a
    /// conditional fourth entry before the constant 撤退). A click on visible row
    /// i therefore answers with sources[i], not with i.
    pub sources: Vec<usize>,
    /// Frames this prompt has been on screen.
    pub frames: u32,
}

/// A queued `130 Teleport` request. The map change runs after the VM step
/// because the host cannot borrow `Game`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct MapRequest {
    /// Raw `130` target: `-1` is the hero (`0xffffffff`), `-2` a variable.
    target: i32,
    /// Destination map id, the fourth raw argument.
    map: i32,
    x: i32,
    y: i32,
    /// Bit 0 = precise coordinates, bits 4..7 = transition kind.
    options: i32,
}

/// Counters that make a headless run comparable to an interactive one.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GameStats {
    /// Frames advanced.
    pub frames: u64,
    /// Instructions executed across all coroutines.
    pub instructions: u64,
    /// Most coroutines alive at the end of any frame.
    pub peak_instances: usize,
    /// Picture commands applied.
    pub pictures: u64,
    /// Sound commands seen.
    pub sounds: u64,
    /// Database accesses seen.
    pub databases: u64,
    /// Of those, the ones that wrote a cell (`250` with bit 12 clear).
    pub database_writes: u64,
    /// Of those, the ones whose editor labels moved the script's numeric type id onto a
    /// different table row (see [`crate::db::Databases::resolve_labels`]).
    pub database_labels: u64,
    /// Of those, the ones that set a table's row count (`250` write to row -2).
    pub database_row_counts: u64,
    /// Of those, reads that landed on a runtime slot past the last row (`100 + n`);
    /// no file holds those rows, so the answer is the empty value
    /// (docs/BATTLE.md section 2.6).
    pub database_slots: u64,
    /// Of those, reads that fell past a table's own row or column bounds because the
    /// shipped `.dat` is smaller than the battle template the scripts were written
    /// against (the 16-field `戦闘時一時ステータス` carries no `装備中の武器/防具`,
    /// the 9-field `敵キャラ個体デ—タ` carries no `基本命中率/取得経験値`). The
    /// engine answers a Variant default there, so these are empty cells, counted
    /// apart from the reads that miss because a label failed to resolve.
    pub database_out_of_schema: u64,
    /// Of those, reads of a row a run-time `250` row-count shrink/clear dropped (the
    /// battle copy events clear each temporary table before refilling it, so a read that
    /// still uses an old address lands past the live count). The engine answers an empty
    /// cell for a row the table no longer holds, never the stale value, so these are
    /// empty answers counted apart from a label that truly failed to resolve.
    pub database_row_out_of_range: u64,
    /// Messages shown.
    pub messages: u64,
    /// Choice prompts shown.
    pub choices: u64,
    /// Warnings and errors logged by the interpreter.
    pub warnings: u64,
    /// Requests this layer does not model yet (deduplicated in [`Game::diagnostics`]).
    pub unmodelled: u64,
}

/// What one frame produced.
#[derive(Clone, Debug, Default)]
pub struct FrameOutcome {
    /// The interpreter's own per-frame report.
    pub report: StepReport,
    /// Pictures live at the end of the frame.
    pub pictures: usize,
    /// Sounds requested during the frame (the audio layer consumes these).
    pub sounds: usize,
    /// True once nothing is running any more.
    pub idle: bool,
}

/// Why the game could not be created.
#[derive(Debug)]
pub enum GameError {
    /// A data file could not be read.
    Io {
        /// Path that failed.
        path: PathBuf,
        /// Underlying error.
        source: std::io::Error,
    },
    /// A data file parsed incorrectly.
    Format(wolf_format::Error),
    /// The title event does not exist in this build.
    MissingEvent(u32),
    /// No `Save/System.sav` template is available, so global settings cannot be read
    /// from it or persisted into it.
    MissingSettings,
    /// A mod manifest is malformed or declares an unsatisfied dependency.
    Mod(crate::mods::ModError),
    /// A mod's text-level catalog (`translations.tsv`) is malformed.
    Translate(crate::translate::TranslateError),
    /// A media asset could not be resolved or read.
    Asset(crate::assets::AssetError),
}

impl fmt::Display for GameError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io { path, source } => write!(f, "cannot read {}: {source}", path.display()),
            Self::Format(err) => write!(f, "malformed game data: {err}"),
            Self::MissingEvent(id) => write!(f, "common event {id} is not in this build"),
            Self::MissingSettings => write!(f, "no Save/System.sav to hold the global settings"),
            Self::Mod(err) => write!(f, "mod error: {err}"),
            Self::Translate(err) => write!(f, "mod translation catalog: {err}"),
            Self::Asset(err) => write!(f, "media asset: {err}"),
        }
    }
}

impl std::error::Error for GameError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io { source, .. } => Some(source),
            Self::Format(err) => Some(err),
            Self::MissingEvent(_) => None,
            Self::MissingSettings => None,
            Self::Mod(err) => Some(err),
            Self::Translate(err) => Some(err),
            Self::Asset(err) => Some(err),
        }
    }
}

/// A live system variable interpreted as a WOLF volume (0..=120).
///
/// Negative or out-of-range values clamp instead of wrapping, because a script can write
/// anything into a Sys slot.
fn volume_word(value: i32) -> u32 {
    u32::try_from(value.clamp(0, crate::settings::VOLUME_MAX as i32))
        .unwrap_or(crate::settings::VOLUME_MAX)
}

/// One text picture's cache identity.
///
/// A cached layout is reused only while every input that shapes its quad list still
/// matches: the resolved markup (via [`crate::textpic::fingerprint`]), the base position,
/// the anchor, the alpha and the installed font generation. Position and alpha are kept as
/// raw bits so the key stays `Copy + Eq` and comparing two frames is free.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct TextQuadKey {
    fingerprint: u64,
    x_bits: u32,
    y_bits: u32,
    anchor: u8,
    alpha_bits: u32,
    font_gen: u64,
}

/// A laid-out picture, tagged with the key it was built for.
#[derive(Clone, Debug)]
struct CachedTextQuads {
    key: TextQuadKey,
    quads: Vec<crate::atlas::TextQuad>,
}

/// Per-picture text layout cache for [`Game::text_quads`].
///
/// A visible text picture is re-laid every frame; the cache keeps the last `Vec<TextQuad>`
/// per picture number and hands back a clone when nothing that affects it changed. Entries
/// for pictures that left the screen are dropped at the end of each call. The memory this
/// holds is one quad list per visible text picture (a few KB on the densest HUD), which is
/// bounded by the picture layer and released as soon as those pictures disappear.
#[derive(Default)]
struct TextQuadCache {
    pictures: HashMap<i32, CachedTextQuads>,
    hits: u64,
    misses: u64,
}

impl TextQuadCache {
    /// Drops every cached layout and resets the hit/miss counters.
    fn clear(&mut self) {
        self.pictures.clear();
        self.hits = 0;
        self.misses = 0;
    }
}

/// A snapshot of the text layout cache, for tests and diagnostics.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TextCacheStats {
    /// Pictures served from the cache (their key was unchanged since the last frame).
    pub hits: u64,
    /// Pictures that had to be laid out from scratch.
    pub misses: u64,
    /// Pictures currently resident in the cache.
    pub pictures: usize,
}

/// How long the front-end may show its "auto-saved" banner, in frames.
pub const AUTO_SAVE_BANNER_FRAMES: u32 = 120;

/// One save slot of the save/load grid.
///
/// CE131 numbers its slots across pages: the page and the row inside the page
/// together give the absolute slot number, and the absolute number is the file
/// name (`Save/SaveDataNN.sav`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SaveSlotHit {
    /// The 1-based slot number. Slot `n` is `Save/SaveDataNN.sav`.
    pub slot: i32,
    /// The file the slot maps to.
    pub path: PathBuf,
    /// Centre of the visible slot row, in the runtime's logical pixels.
    ///
    /// A keyboard confirm opens the same front-end modal as a mouse click; the
    /// modal replays a click on the game's own grid when "save" is chosen, so it
    /// needs the row's coordinates rather than the pointer's old position.
    pub center: [i32; 2],
    /// True when the slot already holds a save.
    pub occupied: bool,
    /// True when the grid reads saves (the title screen's load path) instead of
    /// writing them (the in-game save path).
    pub loading: bool,
}

/// CE131's own grid state, read out of the common event's self variables.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct SaveGridState {
    /// True when the grid reads saves instead of writing them.
    loading: bool,
    /// The page the cursor is on, 0-based.
    page: i32,
    /// The last valid 0-based page index (`self[626] - 1`, fallback [`SAVE_GRID_LAST_PAGE`]).
    last_page: i32,
    /// How many slots one page holds.
    per_page: i32,
    /// The row the cursor is on, 0-based.
    row: i32,
}

fn save_grid_last_page(instance: &wolf_vm::Instance) -> i32 {
    let pages = instance.self_vars.get(626);
    if pages > 0 {
        pages - 1
    } else {
        SAVE_GRID_LAST_PAGE
    }
}

impl SaveGridState {
    /// The absolute slot number of `row` on this page.
    fn slot_of_row(&self, row: i32) -> i32 {
        self.page * self.per_page + row + 1
    }
}

/// The fields the save grid prints for one occupied slot.
#[derive(Clone, Debug, PartialEq, Eq)]
struct SaveSummary {
    day: i32,
    weekday: i32,
    hour: i32,
    minute: i32,
    title: String,
    playtime_frames: u32,
}

impl SaveSummary {
    /// Playtime as `H:MM`, the first line of the left slot column.
    fn playtime(&self) -> String {
        let total_minutes = self.playtime_frames / 3600;
        format!("{}:{:02}", total_minutes / 60, total_minutes % 60)
    }

    /// Day, weekday, clock and brother title, as one left-aligned line.
    fn status_line(&self) -> String {
        const WEEKDAYS: [&str; 7] = ["周一", "周二", "周三", "周四", "周五", "周六", "周日"];
        let weekday = WEEKDAYS
            .get(self.weekday.rem_euclid(7) as usize)
            .copied()
            .unwrap_or("周一");
        let title = self.title.trim();
        if title.is_empty() {
            format!(
                "{}天 {} {:02}:{:02}",
                self.day, weekday, self.hour, self.minute
            )
        } else {
            format!(
                "{}天 {} {:02}:{:02} {}",
                self.day, weekday, self.hour, self.minute, title
            )
        }
    }
}

#[derive(Clone, Debug)]
struct CachedSaveSummary {
    generation: u64,
    fingerprint: Option<(u64, Option<SystemTime>)>,
    summary: Option<SaveSummary>,
}

#[derive(Clone)]
struct CachedParsedSave {
    generation: u64,
    fingerprint: Option<(u64, Option<SystemTime>)>,
    save: Option<Rc<wolf_save::SaveFile>>,
}

#[derive(Default)]
struct SaveSummaryCache {
    generation: Cell<u64>,
    entries: RefCell<HashMap<i32, CachedSaveSummary>>,
    entries_order: RefCell<std::collections::VecDeque<i32>>,
    parsed_saves: RefCell<HashMap<PathBuf, CachedParsedSave>>,
    latest_slot: RefCell<Option<(u64, Option<i32>)>>,
}

const MAX_CACHED_SAVE_SUMMARIES: usize = 256;
const MAX_CACHED_SAVE_FILES: usize = 16;

/// Maximum number of distinct keys stored in [`Game::diagnostics`].
pub const MAX_DIAGNOSTICS_ENTRIES: usize = 512;

fn record_diagnostic_entry(
    diagnostics: &mut BTreeMap<String, u64>,
    overflow: &mut u64,
    key: String,
    delta: u64,
) {
    if let Some(count) = diagnostics.get_mut(&key) {
        *count = count.saturating_add(delta);
        return;
    }
    if diagnostics.len() >= MAX_DIAGNOSTICS_ENTRIES {
        *overflow = overflow.saturating_add(1);
        return;
    }
    diagnostics.insert(key, delta);
}

impl SaveSummaryCache {
    /// Marks parsed summaries stale while keeping them for a metadata check.
    ///
    /// Save-grid opens and page turns use this path: unchanged files are reused
    /// without reading or parsing them again.
    fn invalidate_summaries(&self) {
        self.generation.set(self.generation.get().wrapping_add(1));
    }

    /// Releases cached full [`wolf_save::SaveFile`] blocks while keeping lightweight
    /// slot summaries and the latest-slot answer intact.
    pub(crate) fn clear_parsed_saves(&self) {
        let mut parsed = self.parsed_saves.borrow_mut();
        parsed.clear();
        parsed.shrink_to_fit();
    }

    /// Drops cached save metadata after a write, delete, import or memory trim.
    fn invalidate(&self) {
        self.invalidate_summaries();
        self.entries.borrow_mut().clear();
        self.entries_order.borrow_mut().clear();
        self.clear_parsed_saves();
        self.latest_slot.replace(None);
    }

    fn get_or_load(
        &self,
        slot: i32,
        path: &Path,
        load: impl FnOnce() -> Option<SaveSummary>,
    ) -> Option<SaveSummary> {
        let generation = self.generation.get();
        let cached = self.entries.borrow().get(&slot).cloned();
        if let Some(entry) = cached {
            if entry.generation == generation {
                return entry.summary;
            }
            let fingerprint = save_file_fingerprint(path);
            if entry.fingerprint == fingerprint {
                if let Some(entry) = self.entries.borrow_mut().get_mut(&slot) {
                    entry.generation = generation;
                }
                return entry.summary;
            }
        }
        let summary = load();
        let fingerprint = save_file_fingerprint(path);
        let mut entries = self.entries.borrow_mut();
        if let Some(entry) = entries.get_mut(&slot) {
            entry.generation = generation;
            entry.fingerprint = fingerprint;
            entry.summary = summary.clone();
        } else {
            let mut order = self.entries_order.borrow_mut();
            while entries.len() >= MAX_CACHED_SAVE_SUMMARIES {
                if let Some(oldest) = order.pop_front() {
                    if entries.remove(&oldest).is_some() {
                        break;
                    }
                } else if let Some(&any_key) = entries.keys().next() {
                    entries.remove(&any_key);
                    break;
                } else {
                    break;
                }
            }
            entries.insert(
                slot,
                CachedSaveSummary {
                    generation,
                    fingerprint,
                    summary: summary.clone(),
                },
            );
            order.push_back(slot);
        }
        summary
    }

    fn parsed_save(
        &self,
        path: &Path,
        load: impl FnOnce() -> Option<wolf_save::SaveFile>,
    ) -> Option<Rc<wolf_save::SaveFile>> {
        let generation = self.generation.get();
        let cached = self.parsed_saves.borrow().get(path).cloned();
        if let Some(entry) = cached {
            if entry.generation == generation {
                return entry.save;
            }
            let fingerprint = save_file_fingerprint(path);
            if entry.fingerprint == fingerprint {
                if let Some(entry) = self.parsed_saves.borrow_mut().get_mut(path) {
                    entry.generation = generation;
                }
                return entry.save;
            }
        }
        let save = load().map(Rc::new);
        let fingerprint = save_file_fingerprint(path);
        let mut parsed = self.parsed_saves.borrow_mut();
        if !parsed.contains_key(path) && parsed.len() >= MAX_CACHED_SAVE_FILES {
            parsed.clear();
        }
        parsed.insert(
            path.to_path_buf(),
            CachedParsedSave {
                generation,
                fingerprint,
                save: save.clone(),
            },
        );
        save
    }

    fn latest_slot(&self, scan: impl FnOnce() -> Option<i32>) -> Option<i32> {
        let generation = self.generation.get();
        if let Some((cached_generation, cached)) = *self.latest_slot.borrow() {
            if cached_generation == generation {
                return cached;
            }
        }
        let latest = scan();
        *self.latest_slot.borrow_mut() = Some((generation, latest));
        latest
    }
}

fn save_file_fingerprint(path: &Path) -> Option<(u64, Option<SystemTime>)> {
    let metadata = std::fs::metadata(path).ok()?;
    Some((metadata.len(), metadata.modified().ok()))
}

fn save_slot_from_file_name(name: &str) -> Option<i32> {
    let bytes = name.as_bytes();
    if bytes.len() != 14
        || !bytes[..8].eq_ignore_ascii_case(b"SaveData")
        || !bytes[10..].eq_ignore_ascii_case(b".sav")
        || !bytes[8].is_ascii_digit()
        || !bytes[9].is_ascii_digit()
    {
        return None;
    }
    let slot = i32::from(bytes[8] - b'0') * 10 + i32::from(bytes[9] - b'0');
    (1..=99).contains(&slot).then_some(slot)
}

/// The running game.
pub struct Game {
    /// The interpreter.
    pub vm: Vm,
    /// Live pictures, in WOLF draw order.
    pub screen: Screen,
    /// The engine's own mouse pointer, in its own one-slot screen.
    ///
    /// It is not a game picture: the retail shows it as the *system* pointer,
    /// so it must not appear in the picture counts the scripts and the save
    /// files rely on. See [`crate::pointer`].
    pub pointer: Screen,
    /// Whole-screen colour state from `151 ChangeColor`: a brightness ramp for the map
    /// and screen-layer pictures, plus a fading full-screen colour quad for a flash.
    pub screen_tint: ScreenTint,
    /// Transition installed by `160` and run by `161`/`162`. Inactive unless `162` starts
    /// a dissolve; `160` on its own (CE48) draws nothing.
    pub screen_transition: ScreenTransition,
    /// Real glyph advances for text-picture anchors, when the host has loaded the game's
    /// font. `None` keeps the testable half-em fallback in [`crate::textpic`].
    pub font_metrics: Option<crate::fontmetrics::FontMetrics>,
    /// Game.dat u8[0], the base font size used when a picture writes `\f[0]`.
    ///
    /// Size of retail's non-antialiased raster face, selected by `\A-`.
    ///
    /// This is not the meaning of `\f[0]` (that is Sys8, 20 px). The save-slot names
    /// turn antialiasing off and measure 16 px, so this value is the raster face's size;
    /// Game.dat u8[0] happens to hold 16 as well and is the best available source.
    text_base_font_px: f32,
    /// Bumped whenever [`Self::set_font_metrics`], [`Self::set_font_metrics_slice`], or
    /// [`Self::add_fallback_font_metrics_slice`] updates the advance table, so the text
    /// layout cache knows a cached layout is stale.
    text_font_gen: u64,
    /// Per-picture text layout cache for [`Self::text_quads`]. Interior mutability keeps
    /// that method `&self`, which every caller and test already relies on.
    text_cache: RefCell<TextQuadCache>,
    /// Parsed summaries of the save files the grid is showing, keyed by slot.
    ///
    /// Also keeps the parsed saves behind opcode `221`, so the grid's repeated
    /// per-slot probes do not decrypt the same file over and over. Steady calls
    /// hit memory without touching the filesystem; entering or paging the grid
    /// rechecks file metadata, while writes, deletes, imports and memory trims
    /// drop the entries outright.
    save_summary_cache: SaveSummaryCache,
    /// Grid page/size/mode last applied; a change invalidates summary entries.
    save_summary_grid_state: Option<(i32, i32, bool)>,
    /// Optional content catalog: exact runtime strings to replacement text. Empty by
    /// default, which leaves the shipped script untouched.
    translator: Translator,
    /// The current map's tile layers, drawn underneath every picture. WOLF draws the
    /// tile grid first and the picture layer over it; keeping the two separate here
    /// preserves that order and lets a map switch replace only the tile half.
    pub tilemap: Option<TileMap>,
    /// The map currently installed, retained so a save can rebuild SavePart1.
    ///
    /// `install_map` retains the parsed map after building the tile layer and page
    /// runtime so `save_to` has a map snapshot to write. Keeping the parsed data costs
    /// one map per switch and gives the save path the event list, tile layers and
    /// tileset index it needs.
    pub current_map: Option<Map>,
    /// Path of the map currently installed (e.g. `MapData/SampleMapA.mps`).
    pub current_map_path: Option<String>,
    /// The six decoded tilesets. Retained so a teleport can rebuild [`Self::tilemap`]
    /// without re-reading TileSetData.dat.
    tilesets: Option<TileSetData>,
    /// Decoded assets, cached by WOLF asset name.
    pub assets: Assets,
    /// The three .dat databases plus the cells the engine fills in itself
    /// (see [`crate::db`]). Opcode 250 answers every read from here.
    pub databases: Databases,
    /// Keys held this frame (see crate::key).
    pub key_bits: u32,
    /// Raw keyboard key codes held this frame, in WOLF's scancode+100 encoding.
    ///
    /// The key-config screen (CE132) polls opcode 123 with `0x101` and stores whatever
    /// it reads into Sys52..54, so the host has to expose the physical keys as codes.
    /// Empty on the headless paths, where nobody presses anything.
    pub raw_keys: Vec<i32>,
    /// Raw pad key codes held this frame (`301..303` in the shipped defaults).
    pub raw_pad_keys: Vec<i32>,
    /// Last BGM/SE volumes handed to the mixer, so a CE132 edit is applied once.
    applied_volumes: (u32, u32),
    /// Frames each repeatable key has been held, for the engine key repeat.
    ///
    /// Index order follows [`Self::repeat_bits`]: decide, cancel, sub, pause, up,
    /// down, left, right. CE48 seeds Sys15 (initial delay) and Sys16 (interval) from
    /// the キーリピート速度 row at boot, and CE115 rewrites them whenever the
    /// settings screen changes the speed.
    key_hold: [u32; 8],
    /// Keys the engine key repeat allows this frame (wait polls only).
    ///
    /// A held key is reported when it goes down, again after Sys15 frames, then every
    /// Sys16 frames. The report lasts one frame: a poll that is not running on that
    /// frame sees nothing, exactly like the retail engine's timed repeat.
    repeat_bits: u32,
    /// Sounds requested during the current frame.
    pub sounds: Vec<SoundCmd>,
    /// The BGM the save should record: file and volume (0..100).
    ///
    /// WOLF stores the running track in SavePart2; keeping the last Play command here
    /// lets `save_to` write it and `apply` restart it instead of loading into silence.
    pub current_bgm: Option<(String, i32)>,
    /// Real audio output. `None` keeps the pure-logic and test paths silent and
    /// allocation-free; [`Self::enable_audio`] installs a real engine.
    #[cfg(feature = "audio")]
    pub audio: Option<wolf_audio::Engine>,
    /// Message windows on screen.
    pub messages: Vec<Message>,
    /// Message transcript: every message shown since the current title/load, oldest first.
    pub history: Vec<Message>,
    /// Opt-in, runtime-only backlog of completed scenes. Never serialized into saves.
    pub previous_history: Option<Vec<String>>,
    /// Monotonically incremented whenever `history` changes.
    transcript_revision: u64,
    /// Pending choice prompt.
    pub choices: Option<Choices>,
    /// Touch layout latched when the active choice prompt opened so mid-session
    /// mode switches cannot resize rows until the next prompt.
    choice_touch_layout: bool,
    /// True when the last frame's `151` screen-tint ramp moved RGB.
    screen_tint_animating: bool,
    /// True when CE270's balloon body picture changed on the last frame.
    balloon_body_changed: bool,
    /// Counters.
    pub stats: GameStats,
    /// Deduplicated diagnostics, keyed by message, valued by hit count.
    pub diagnostics: BTreeMap<String, u64>,
    /// Count of new diagnostic messages dropped once `diagnostics` reached
    /// [`MAX_DIAGNOSTICS_ENTRIES`].
    diagnostics_overflow: u64,
    /// Opcode 175 (`EndGame`) ran: the title's おわる option asks the process to exit.
    ///
    /// A port must not close a window from inside the interpreter; the front-end
    /// polls this flag after the frame and quits its own event loop.
    pub quit_requested: bool,
    /// Whether the title image menu includes its quit row.
    ///
    /// iOS does not let an application terminate itself, so that host disables this
    /// row before the title runs. Desktop and Android keep the shipped three-row menu.
    title_quit_enabled: bool,
    /// Queued answers for choice prompts (front is delivered first).
    pub replies: std::collections::VecDeque<ChoiceReply>,
    /// When true, messages dismiss immediately.
    pub auto_advance: bool,
    /// When true, a choice prompt answers itself with the highlighted option.
    pub auto_choice: bool,
    /// Frames a choice prompt must stay on screen before [`Self::auto_choice`] may answer
    /// it. 0 answers the moment the script asks, which lets a menu loop run to the
    /// instruction budget inside ONE frame; 1 emulates a player confirming once a frame,
    /// which is what a scripted playthrough needs to march through a menu.
    pub auto_choice_delay: u32,
    /// The automatic pages of the map the game booted into.
    pub runtime: MapRuntime,
    /// True while the boot/title map is the installed map.
    ///
    /// Every other [`Self::install_map`] (teleport, save restore) clears it. The
    /// load-screen cancel path uses it to tell "back to the title map" from
    /// "cancelled an in-game load menu".
    boot_map_active: bool,
    /// True while CE131 owned the screen on the previous frame.
    load_grid_open: bool,
    /// CE131's page/row have been aligned with the newest save file.
    save_grid_page_initialized: bool,
    /// A load screen closed on the boot map and the title stack has not drained yet.
    ///
    /// The close and the end of CE42/CE14/event 2 can happen on different frames, so
    /// the transition has to be remembered until the stack is actually empty.
    load_cancel_pending: bool,
    /// The last map event started by a point-and-click action-key press (diagnostics
    /// and tests; `None` until the player clicks a trigger-0 hotspot).
    pub last_action_event: Option<u32>,
    /// Common events whose header says `run_condition == 2`: one coroutine each,
    /// created while the condition holds and destroyed when it fails.
    pub auto_events: AutoEvents,
    /// Frames of play time; the save stores this in SavePart2.vars3_21[0].
    pub playtime_frames: u32,
    /// Monotonic scene generation for host-side atlas reclamation.
    scene_epoch: u64,
    /// Where the wall clock comes from.
    ///
    /// The retail engine reads the local time, and a regression baseline must not
    /// depend on when it runs, so the source is a value the host can pin.
    pub clock: Clock,
    /// Mouse position in logical pixels, [-1, -1] when the pointer is outside.
    pub mouse: [i32; 2],
    /// Mouse buttons held this frame: bit 0 left, bit 1 right, bit 2 middle.
    pub mouse_buttons: u32,
    /// Touchscreen interaction mode (Android / touch front-ends).
    ///
    /// Defaults to `false` so desktop/Windows behaviour stays 100% unchanged.
    /// When enabled: hides the PC hand cursor (`2998`), widens small hit zones,
    /// switches side-panel dismissal from hover-leave auto-retract to outside-tap,
    /// and prevents CE132's raw keyboard/pad rebind polls from softlocking.
    pub touch_mode: bool,
    /// Frames the pointer has been outside a fully-open side drawer.
    side_panel_retract_frames: u8,
    /// One automatic retract has already been requested for this hover session.
    side_panel_retract_armed: bool,
    /// Mouse-wheel notches since the last frame: positive is up, negative down.
    ///
    /// The front-end accumulates `InputEventMouseButton` wheel events between
    /// physics ticks; [`Self::frame`] consumes them as one menu step per notch
    /// (choice cursor, or a page key while the save/load grid owns the screen).
    pub wheel: i32,
    /// Which option the player has highlighted in the current choice prompt.
    choice_cursor: usize,
    /// Title-menu cursor mirrored into Sys20 on the previous frame.
    ///
    /// Event 43 is a one-shot renderer that reads Sys20 at start-up, so a cursor
    /// change has to restart it; this field detects that change.
    previous_title_cursor: Option<usize>,
    /// Keys held on the previous frame, so a choice sees presses and not holds.
    previous_keys: u32,
    /// Mouse buttons held on the previous frame, so a press can be told from a hold.
    previous_mouse_buttons: u32,
    /// Press edges not yet consumed by a script key poll, in `key` bits.
    ///
    /// A front-end can only report the press for the frame it happened in, but the VM
    /// often sits inside an opcode that does not poll keys for several frames (a timer
    /// wait, a transition). Keeping the edge here until a poll runs is what makes a
    /// quick click during such a wait register instead of vanishing.
    pending_mouse: u32,
    /// Frames the pending edge has waited without a poll; dropped after the TTL so a
    /// click can never fire a menu that appears much later.
    pending_mouse_age: u32,
    /// Mouse edge bits already spent by this frame's first consumer.
    ///
    /// A single frame can carry both a left and a right edge (for example a
    /// right-click carried over from an earlier frame plus a fresh left click).
    /// Tracking the bits separately keeps a poll that only accepts CANCEL from
    /// clearing the still-unused decide edge.
    mouse_consumed_bits: u32,
    frame_mouse_blocked: bool,
    pending_return_to_title: bool,
    reserved_events: std::collections::VecDeque<(u32, Vec<i32>, Vec<String>)>,
    pub pending_sounds: Vec<SoundCmd>,
    frame_wheel_delta: i32,
    retail_rng_seed: Option<(u32, u32, Vec<u8>)>,
    /// Whether this session mixes fresh entropy into the RNG seed.
    ///
    /// The port's deterministic mode replays a fixed local seed; the Godot live
    /// entry enables fresh seeding after `open` so new games and loads vary.
    /// CLI runs and tests keep the environment default.
    live_rng: bool,
    screen_size_cached: (u32, u32),
    /// Mouse position on the previous frame, so a hover only follows the cursor when the
    /// pointer actually moved. Without this the highlight would snap back under a parked
    /// cursor and fight the keyboard up/down navigation.
    previous_mouse: [i32; 2],
    /// Replaces [`ENGINE_ALWAYS`] when set, so a capture can A/B one engine event at a
    /// time without editing the constant (see `wolf-cli --engine-events`).
    pub engine_always: Option<Vec<u32>>,
    /// True once the engine events have been started, so a map switch cannot start a
    /// second copy of a coroutine that is meant to live for the whole session.
    engine_events_started: bool,
    /// `220` loads queued by the interpreter; applied after the VM step that asked.
    save_requests: Vec<crate::savegame::SaveRequest>,
    /// The slot whose last load failed, for the host's recovery prompt.
    ///
    /// The VM queues `220` loads, so the front-end cannot see the parse error at
    /// the call site. The frame reports this once and the host may offer the
    /// `.prev` sibling before the player loses the scene.
    last_load_failure: Option<PathBuf>,
    /// The slot the daily auto-save writes to, when the host enabled one.
    ///
    /// The auto-save overwrites a slot the player may have written by hand, so it
    /// is the host's decision, not the engine's: the regression suite leaves it
    /// off and never touches the shipped save files.
    auto_save_slot: Option<u32>,
    /// Whether CE258 (晩ごはん処理) was alive on the previous frame.
    ///
    /// The auto-save fires on the edge where the event ends, so the flag has to
    /// remember the previous frame: an event that never ran must not save.
    pub(crate) ce258_running: bool,
    /// Frames left of the "auto-saved" banner the front-end can show.
    pub(crate) auto_saved_frames: u32,
    /// True during the frame in which a script-driven manual save (`220` mode 0) wrote to disk.
    manual_saved_this_frame: bool,
    /// `130` teleports queued by the interpreter; applied after the VM step that asked.
    map_requests: Vec<MapRequest>,
    /// The last save this game loaded or was born from, used as the template for
    /// 220 mode 0. A full save needs the map snapshot and object tables, which the
    /// running game does not otherwise keep; the template supplies them and the
    /// dynamic parts (play time, system anchor, normal variables, self variables)
    /// are copied from the live VM before writing.
    pub base_save: Option<wolf_save::SaveFile>,
    /// The pristine `Save/System.sav` template, kept separately from [`Self::base_save`]
    /// because the latter is replaced by every loaded numbered save. Global settings
    /// live here: a numbered save's part 2 must not become the System.sav skeleton, and
    /// loading a slot must not change the player's volumes.
    pub system_save: Option<wolf_save::SaveFile>,
    root: PathBuf,
    /// Writable directory for `System.sav` and `SaveDataNN.sav`.
    ///
    /// Defaults to `<root>/Save` in [`Self::new`] / [`Self::with_overlays`];
    /// mobile/sandboxed hosts point this at a writable user-data folder while
    /// keeping `root` read-only.
    save_dir: PathBuf,
    /// Optional mod data overlay roots, highest priority last. Each mirrors the data
    /// tree; a file present here is used instead of the base root. See
    /// [`Self::with_overlays`].
    overlays: Vec<PathBuf>,
    /// Validated manifests for those overlays, in the same order.
    mods: Vec<crate::mods::ModInfo>,
}

impl Game {
    /// Loads the data needed to run events and builds an idle VM.
    ///
    /// # Errors
    ///
    /// Fails when Game.dat or CommonEvent.dat is missing or malformed, because without
    /// them no event can run at all.
    pub fn new(root: impl Into<PathBuf>) -> Result<Self, GameError> {
        Self::with_overlays(root, Vec::new())
    }

    /// Loads the game with zero or more mod data overlay roots.
    ///
    /// Overlays mirror the data tree (for example mod/BasicData/CommonEvent.dat or
    /// mod/MapData/SampleMapA.mps) and take priority over the base root. A missing file
    /// in an overlay falls through to the base, so a mod only ships what it changes.
    ///
    /// # Errors
    ///
    /// Same as [`Self::new`].
    pub fn with_overlays(
        root: impl Into<PathBuf>,
        overlays: Vec<PathBuf>,
    ) -> Result<Self, GameError> {
        let root = root.into();
        let save_dir = root.join("Save");
        Self::with_overlays_and_save_dir(root, overlays, save_dir)
    }

    /// Loads the game with a read-only data root, optional mod overlays, and a
    /// separate writable `save_dir` for `System.sav` and `SaveDataNN.sav`.
    ///
    /// On boot, `System.sav` is read from `save_dir` first, falling back to the
    /// read-only template at `<root>/Save/System.sav` when `save_dir` does not
    /// have one yet. All subsequent save/settings writes target `save_dir`.
    ///
    /// # Errors
    ///
    /// Same as [`Self::new`].
    pub fn with_overlays_and_save_dir(
        root: impl Into<PathBuf>,
        overlays: Vec<PathBuf>,
        save_dir: impl Into<PathBuf>,
    ) -> Result<Self, GameError> {
        Self::with_overlays_and_save_dir_and_media(root, overlays, save_dir, None)
    }

    /// Loads the game with a host-provided media pack.
    ///
    /// Android uses this to read `media.pak` straight from the APK through
    /// Godot's random-access `FileAccess` instead of copying it into
    /// `user://data` first. All other inputs behave like
    /// [`Self::with_overlays_and_save_dir`].
    ///
    /// # Errors
    ///
    /// Same as [`Self::new`].
    pub fn with_overlays_and_save_dir_and_media(
        root: impl Into<PathBuf>,
        overlays: Vec<PathBuf>,
        save_dir: impl Into<PathBuf>,
        media: Option<Arc<MediaPack>>,
    ) -> Result<Self, GameError> {
        let root = root.into();
        let save_dir = save_dir.into();
        let mods = crate::mods::validate(&overlays).map_err(GameError::Mod)?;
        // A mod may carry a text-level patch catalog at its root:
        // it rewords individual messages/choices without replacing CommonEvent.dat.
        // Mods merge in --mod order (later wins); the explicit --translation catalog
        // is merged after the game is built, so it keeps the final say.
        let mut translator = Translator::default();
        for overlay in &overlays {
            let path = overlay.join("translations.tsv");
            if path.is_file() {
                translator.merge(Translator::load(&path).map_err(GameError::Translate)?);
            }
        }
        let basic = if root.join("BasicData").is_dir() {
            root.join("BasicData")
        } else {
            root.clone()
        };
        let events_path = layered_path_checked(&root, &basic, &overlays, "CommonEvent.dat")
            .ok_or_else(|| GameError::Io {
                path: basic.join("CommonEvent.dat"),
                source: std::io::Error::new(
                    std::io::ErrorKind::NotFound,
                    "CommonEvent.dat not found within data root or overlays",
                ),
            })?;
        let events = read_events(&events_path)?;
        let programs = ProgramSet::from_common_events(&events);
        // Common event 63 multiplies every message-window measurement by the
        // coordinate scale, which is one 32nd of the screen width and one 24th of
        // its height (docs/OPCODE_101.md section 3.1); Game.dat owns the screen
        // size, so that value is what the database layer needs.
        // Game.dat carries the screen size and the editor's static-random block.
        // The retail runtime draws from Park–Miller (docs/research/M7_PRNG.md);
        // the block is source metadata, not the live stream. Keep the parsed file
        // so screen geometry and metadata share one read.
        let game_dat = layered_read(&root, &basic, &overlays, "Game.dat")
            .and_then(|bytes| GameDat::parse(&bytes).ok());
        let screen = game_dat.as_ref().map_or(crate::db::DEFAULT_SCREEN, |dat| {
            let (width, height) = dat.screen_size();
            (u32::from(width), u32::from(height))
        });
        let databases = Databases::load_with_overlays(&basic, &overlays, screen);
        let tilesets = layered_read(&root, &basic, &overlays, "TileSetData.dat")
            .and_then(|bytes| TileSetData::parse(&bytes).ok());
        // System.sav is a complete save file in this game: use it as the template so a
        // brand-new game can write its first save without inventing part1/part4. Its
        // variable database is empty, though, so seed the CDataBase schema from the
        // static table before any save can use it.
        // Prefer the writable `save_dir/System.sav`; fall back to the read-only
        // template under `<root>/Save/System.sav`.
        let writable_system_sav = save_dir.join("System.sav");
        let system_save = if writable_system_sav.is_file() {
            crate::savegame::read_save(&writable_system_sav).ok()
        } else {
            None
        }
        .or_else(|| crate::savegame::read_save(&root.join("Save").join("System.sav")).ok());
        let mut base_save = system_save.clone();
        if let Some(save) = base_save.as_mut() {
            databases.seed_vardb(&mut save.vardb);
        }
        let auto_events = AutoEvents::from_common_events(&events);
        let assets = match media {
            Some(pack) => Assets::with_overlays_and_media_pack(&root, overlays.clone(), pack),
            None => Assets::with_overlays(&root, overlays.clone()),
        };
        let mut game = Self {
            vm: Vm::new(programs),
            screen: Screen::new(),
            pointer: Screen::new(),
            screen_tint: ScreenTint::new(),
            screen_transition: ScreenTransition::new(),
            font_metrics: None,
            text_font_gen: 0,
            text_base_font_px: game_dat.as_ref().map_or(16.0, |dat| {
                match dat.u8_settings.first().copied() {
                    Some(px) if (8..=64).contains(&px) => f32::from(px),
                    _ => 16.0,
                }
            }),
            text_cache: RefCell::new(TextQuadCache::default()),
            save_summary_cache: SaveSummaryCache::default(),
            save_summary_grid_state: None,
            translator,
            tilemap: None,
            current_map: None,
            current_map_path: None,
            tilesets,
            assets,
            databases,
            key_bits: 0,
            sounds: Vec::new(),
            current_bgm: None,
            #[cfg(feature = "audio")]
            audio: None,
            messages: Vec::new(),
            history: Vec::new(),
            previous_history: None,
            transcript_revision: 0,
            choices: None,
            choice_touch_layout: false,
            screen_tint_animating: false,
            balloon_body_changed: false,
            stats: GameStats::default(),
            diagnostics: BTreeMap::new(),
            diagnostics_overflow: 0,
            quit_requested: false,
            title_quit_enabled: true,
            replies: std::collections::VecDeque::new(),
            auto_advance: false,
            auto_choice: false,
            auto_choice_delay: 0,
            raw_keys: Vec::new(),
            raw_pad_keys: Vec::new(),
            applied_volumes: (u32::MAX, u32::MAX),
            key_hold: [0; 8],
            repeat_bits: 0,
            runtime: MapRuntime::new(),
            boot_map_active: false,
            load_grid_open: false,
            save_grid_page_initialized: false,
            load_cancel_pending: false,
            last_action_event: None,
            auto_events,
            playtime_frames: 0,
            scene_epoch: 0,
            clock: Clock::System,
            mouse: [-1, -1],
            mouse_buttons: 0,
            touch_mode: false,
            side_panel_retract_frames: 0,
            side_panel_retract_armed: false,
            wheel: 0,
            choice_cursor: 0,
            previous_title_cursor: None,
            previous_keys: 0,
            previous_mouse_buttons: 0,
            pending_mouse: 0,
            pending_mouse_age: 0,
            mouse_consumed_bits: 0,
            frame_mouse_blocked: false,
            pending_return_to_title: false,
            reserved_events: std::collections::VecDeque::new(),
            pending_sounds: Vec::new(),
            frame_wheel_delta: 0,
            retail_rng_seed: game_dat
                .as_ref()
                .map(|dat| (dat.random_a, dat.random_b, dat.static_randoms.clone())),
            live_rng: wolf_vm::rng::live_rng_enabled(),
            screen_size_cached: screen,
            previous_mouse: [-1, -1],
            engine_always: None,
            engine_events_started: false,
            save_requests: Vec::new(),
            last_load_failure: None,
            auto_save_slot: None,
            ce258_running: false,
            auto_saved_frames: 0,
            manual_saved_this_frame: false,
            map_requests: Vec::new(),
            base_save,
            system_save,
            root,
            save_dir,
            overlays,
            mods,
        };
        // Install the Park–Miller source. `random_a` is a stable local seed for
        // deterministic runs; live mode mixes fresh entropy into it.
        if let Some(dat) = &game_dat {
            game.vm.rng = WolfRng::from_game_with_live(
                dat.random_a,
                dat.random_b,
                dat.static_randoms.clone(),
                game.live_rng,
            );
        }
        // The retail engine loads Save/System.sav at boot and hands the stored global
        // settings to the basic-system scripts through Sys100/101/102 and Sys52..54.
        // Nothing else in the common events initialises them: CE48 does not touch them
        // and CE132 only rewrites them when its reset row is chosen.
        game.seed_live_settings();
        // WOLF publishes the logical screen geometry through Sys115..117. CE261
        // (the balloon library's coordinate constants) only uses Sys116/117 when
        // Sys115 == 220; otherwise it falls back to a 320x240/640x480/800x600 table
        // and every balloon/text position is computed for the wrong screen. CE48
        // also divides Sys116/117 by 32/24 to derive the coordinate scale.
        game.vm.vars.set_sys(115, 220);
        game.vm.vars.set_sys(116, screen.0 as i32);
        game.vm.vars.set_sys(117, screen.1 as i32);
        Ok(game)
    }

    /// Copies the settings held by the save template into the live system variables.
    ///
    /// See [`crate::settings`] for the mapping and its documented uncertainties.
    fn seed_live_settings(&mut self) {
        let settings = self.settings();
        self.vm.vars.set_sys(100, settings.bgm_volume as i32);
        // CE132 mirrors BGM volume into Sys101 for its on-screen number.
        self.vm.vars.set_sys(101, settings.bgm_volume as i32);
        self.vm.vars.set_sys(102, settings.se_volume as i32);
        // The file stores three (key code, flag) pairs; CE132's keyboard rows read the
        // *codes* from Sys52..54. Pad codes (301..303) are not carried by this file
        // version, so their Sys55..57 rows stay whatever the script/engine left there.
        self.vm.vars.set_sys(52, settings.key_config[0] as i32);
        self.vm.vars.set_sys(53, settings.key_config[2] as i32);
        self.vm.vars.set_sys(54, settings.key_config[4] as i32);
    }

    /// The data root this game was created from.
    #[must_use]
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Writable directory holding `System.sav` and `SaveDataNN.sav`.
    #[must_use]
    pub fn save_dir(&self) -> &Path {
        &self.save_dir
    }

    /// Monotonic generation bumped when a scene is loaded or the title is reset.
    #[must_use]
    pub fn scene_epoch(&self) -> u64 {
        self.scene_epoch
    }

    /// Current decoded RGBA asset cache budget in bytes.
    #[must_use]
    pub fn asset_cache_byte_limit(&self) -> usize {
        self.assets.cache_byte_limit()
    }

    /// Updates the decoded RGBA asset cache budget and immediately evicts
    /// least-recently-used entries beyond `limit`.
    pub fn set_asset_cache_bytes(&mut self, limit: usize) {
        self.assets.set_cache_byte_limit(limit);
    }

    /// Alias for [`Self::set_asset_cache_bytes`].
    pub fn set_asset_cache_byte_limit(&mut self, limit: usize) {
        self.assets.set_cache_byte_limit(limit);
    }

    /// Applies the desktop decoded asset cache budget
    /// ([`crate::assets::DESKTOP_ASSET_CACHE_BYTES`]).
    pub fn apply_desktop_memory_profile(&mut self) {
        self.assets
            .set_cache_byte_limit(crate::assets::DESKTOP_ASSET_CACHE_BYTES);
    }

    /// Applies the mobile low-memory decoded asset cache budget
    /// ([`crate::assets::MOBILE_LOW_MEMORY_CACHE_BYTES`]).
    pub fn apply_mobile_low_memory_profile(&mut self) {
        self.assets
            .set_cache_byte_limit(crate::assets::MOBILE_LOW_MEMORY_CACHE_BYTES);
    }

    /// Number of distinct diagnostic messages dropped because [`Self::diagnostics`]
    /// reached [`MAX_DIAGNOSTICS_ENTRIES`].
    #[must_use]
    pub fn diagnostics_overflow(&self) -> u64 {
        self.diagnostics_overflow
    }

    /// Records one diagnostic message hit, respecting [`MAX_DIAGNOSTICS_ENTRIES`].
    pub fn record_diagnostic(&mut self, key: impl Into<String>) {
        record_diagnostic_entry(
            &mut self.diagnostics,
            &mut self.diagnostics_overflow,
            key.into(),
            1,
        );
    }

    fn record_diagnostic_presence(&mut self, key: impl Into<String>) {
        record_diagnostic_entry(
            &mut self.diagnostics,
            &mut self.diagnostics_overflow,
            key.into(),
            0,
        );
    }

    /// Drops caches that can be rebuilt from disk or live runtime state.
    ///
    /// Mobile hosts call this when the app is backgrounded. The VM, map, messages,
    /// history, audio state and current save are deliberately left untouched; the
    /// next frame re-decodes images and re-lays text as needed.
    pub fn trim_memory_caches(&mut self) {
        self.assets.clear();
        self.text_cache.borrow_mut().pictures.clear();
        self.save_summary_cache.invalidate();
    }

    /// Drops rebuildable game caches and reclaims non-pinned pages from `atlas`.
    pub fn trim_memory_caches_with_atlas(&mut self, atlas: &mut crate::paged_atlas::PagedAtlas) {
        self.trim_memory_caches();
        atlas.reclaim_non_pinned_pages();
    }

    /// Marks cached save-slot summaries stale after an external file change.
    ///
    /// External imports and deletes drop both summaries and the latest-slot
    /// answer so the next read refreshes immediately.
    pub fn invalidate_save_summaries(&mut self) {
        self.save_summary_cache.invalidate();
    }

    /// Enables or disables touch-mode input and UI adaptations.
    pub fn set_touch_mode(&mut self, enabled: bool) {
        self.touch_mode = enabled;
    }

    /// Enables or disables the title menu's quit row.
    ///
    /// This only affects the image-button title prompt. The underlying script still
    /// offers `menu3`; disabling it removes that visible row so a host that cannot
    /// terminate its process never reaches opcode 175.
    pub fn set_title_quit_enabled(&mut self, enabled: bool) {
        self.title_quit_enabled = enabled;
    }

    /// Whether touch mode is currently enabled.
    #[must_use]
    pub fn touch_mode(&self) -> bool {
        self.touch_mode
    }

    /// True while a choice prompt is currently active.
    #[must_use]
    pub fn choices_active(&self) -> bool {
        self.choices.is_some()
    }

    /// True while a native `101` message window is visible.
    #[must_use]
    pub fn message_active(&self) -> bool {
        !self.messages.is_empty()
    }

    /// True while the screen is in a transition, tint/flash fade, or cover fade.
    #[must_use]
    pub fn transition_active(&self) -> bool {
        self.screen_transition.is_active()
            || self.screen_tint_animating
            || self
                .screen_overlays()
                .into_iter()
                .any(|overlay| overlay.alpha > 0.0)
            || HUD_COVER_SLOTS.iter().any(|slot| {
                self.screen
                    .get(*slot)
                    .is_some_and(|picture| !picture.hidden && picture_alpha_fading(picture))
            })
    }

    /// True while in-game dialogue or a screen transition should keep touch HUD
    /// controls quiet (suppressed during choice prompts, title screen, or blocking menus).
    #[must_use]
    pub fn dialogue_or_transition_active(&self) -> bool {
        (self.message_active() || self.transition_active())
            && !self.choices_active()
            && !self.on_title_screen()
            && !self.blocking_system_menu_active()
    }

    /// Touch layout latched when the current choice prompt opened.
    #[must_use]
    pub fn choice_touch_layout(&self) -> bool {
        self.choice_touch_layout
    }

    /// Top Y of an active lower-half message window for touch choice bottom avoidance.
    #[must_use]
    pub fn choice_bottom_limit_y(&self) -> Option<f32> {
        if !self.choice_touch_layout || !self.message_active() {
            return None;
        }
        let half_h = SCREEN_H as f32 * 0.5;
        let screen_h = SCREEN_H as f32;
        if self.balloon_owns_message() {
            self.balloon_frame_render_rect()
                .or_else(|| {
                    let frame = self.screen.get(BALLOON_FRAME_PICTURE)?;
                    if frame.hidden || frame.opacity <= 0 {
                        return None;
                    }
                    self.screen.picture_rect(BALLOON_FRAME_PICTURE, |file| {
                        self.assets.cached(file).map(|img| img.size())
                    })
                })
                .map(|rect| rect[1])
                .filter(|y| *y >= half_h && *y < screen_h)
        } else {
            self.screen
                .get(crate::message::FRAME_PICTURE)
                .filter(|frame| !frame.hidden && frame.opacity > 0)
                .and_then(|_| {
                    self.screen
                        .picture_rect(crate::message::FRAME_PICTURE, |file| {
                            self.assets.cached(file).map(|img| img.size())
                        })
                })
                .map(|rect| rect[1])
                .or_else(|| {
                    let y = self.message_vars().y;
                    (y > 0.0).then_some(y)
                })
                .filter(|y| *y >= half_h && *y < screen_h)
        }
    }

    /// Conservative predicate for host low-power idle throttling.
    ///
    /// Returns `true` only while parked on player input (an active choice prompt
    /// or a fully revealed message waiting to advance) with no active tweens,
    /// screen fades/flashes/shakes, auto-play/auto-advance, or sidebar slides.
    #[must_use]
    pub fn can_idle_throttle(&self) -> bool {
        if self.auto_advance
            || self.auto_choice
            || !self.replies.is_empty()
            || self.pending_return_to_title
            || !self.save_requests.is_empty()
            || !self.map_requests.is_empty()
            || self.quit_requested
        {
            return false;
        }
        if self.screen_transition.is_active()
            || self.screen_tint_animating
            || self.screen_tint.flash_overlay().is_some()
        {
            return false;
        }
        if self.vm.instances().iter().any(|instance| {
            matches!(instance.wait, wolf_vm::WaitState::Frames(_))
                || (instance.program.self_base == wolf_vm::program::COMMON_SELF_BASE
                    && matches!(instance.event, 238 | 239))
        }) {
            return false;
        }
        let active_picture_animation = self.screen.iter().any(|picture| {
            if picture.transition.is_some() || picture.erase_after_slide {
                return true;
            }
            if picture.hidden {
                return false;
            }
            let alpha_fading = picture_alpha_fading(picture);
            if !alpha_fading && picture.opacity <= 0 {
                return false;
            }
            let zoom_active = picture
                .zoom
                .as_ref()
                .is_some_and(|zoom| zoom.elapsed < zoom.duration);
            let shake_active = picture.shake.as_ref().is_some_and(|shake| !shake.is_over());
            let breath_active = picture.breath.is_some();
            let pattern_active = picture
                .pattern
                .as_ref()
                .is_some_and(|pattern| pattern.is_running());
            let flash_active = picture.effects.iter().any(|effect| {
                effect.kind == crate::picture::EFFECT_BLINK
                    || (effect.kind == crate::picture::EFFECT_FLASH && effect.age < effect.duration)
            });
            alpha_fading
                || zoom_active
                || shake_active
                || breath_active
                || pattern_active
                || flash_active
        });
        if active_picture_animation {
            return false;
        }
        if self.message_active() {
            if self.balloon_owns_message() && self.balloon_body_changed {
                return false;
            }
            return self.message_layout().is_some_and(|layout| !layout.typing);
        }
        self.choices_active()
    }

    /// True while either the status (320) or item (2300) side drawer is open.
    #[must_use]
    pub fn any_side_panel_open(&self) -> bool {
        self.side_panel_is_open(320) || self.side_panel_is_open(2300)
    }

    /// Opens the requested side panel (`0` = status 320 / CE238, `1` = item 2300 / CE239),
    /// closing the opposite panel first if it is engaged.
    ///
    /// Returns `false` when `kind` is unknown, the panel picture is absent/hidden,
    /// or a menu/dialog currently blocks free-map interaction.
    pub fn open_side_panel(&mut self, kind: i32) -> bool {
        if self.side_panel_blocked() {
            return false;
        }
        let (slot, file, ce, map_event, other_slot, other_ce) = match kind {
            0 => (320, "Picture/status01.png", 238, 10, 2300, 239),
            1 => (2300, "Picture/itemlist.png", 239, 7, 320, 238),
            _ => return false,
        };
        let panel_present = self.screen.get(slot).is_some_and(|picture| {
            !picture.hidden
                && picture.opacity > 0
                && picture.file == file
                && (-306..=1).contains(&picture.x)
        });
        if !panel_present {
            return false;
        }
        self.side_panel_retract_frames = 0;
        self.side_panel_retract_armed = false;
        if self.side_panel_is_engaged(other_slot) {
            self.start_panel_event(other_ce, 0);
        }
        if !self.side_panel_is_open(slot) {
            if let Some(id) = self.runtime.action_key_event(&mut self.vm, map_event) {
                self.last_action_event = Some(id);
            } else {
                self.start_panel_event(ce, 1);
                self.last_action_event = Some(map_event);
            }
        }
        true
    }

    /// Closes any currently open status/item side panel.
    ///
    /// Returns `true` when at least one panel close event was triggered.
    pub fn close_side_panels(&mut self) -> bool {
        let mut closed = false;
        if self.side_panel_is_open(320) {
            self.start_panel_event(238, 0);
            closed = true;
        }
        if self.side_panel_is_open(2300) {
            self.start_panel_event(239, 0);
            closed = true;
        }
        if closed {
            self.side_panel_retract_frames = 0;
            self.side_panel_retract_armed = false;
        }
        closed
    }

    /// The mod data overlay roots, lowest priority first.
    #[must_use]
    pub fn overlays(&self) -> &[PathBuf] {
        &self.overlays
    }

    /// Reads one raw media asset without decoding it.
    ///
    /// This is the host bridge used by the Godot front-end for audio files: it
    /// follows the same overlay > loose data > `media.pak` priority as image
    /// loading and applies any mod byte patches.
    ///
    /// # Errors
    ///
    /// Returns [`GameError::Asset`] when the name is invalid, missing or the
    /// selected layer contains unreadable/corrupt bytes.
    pub fn read_media_bytes(&self, name: &str) -> Result<Vec<u8>, GameError> {
        self.assets.read_raw(name).map_err(GameError::Asset)
    }

    /// The validated manifests of the loaded mod overlays, in layering order.
    #[must_use]
    pub fn mods(&self) -> &[crate::mods::ModInfo] {
        &self.mods
    }

    /// Installs a content catalog parsed in memory.
    pub fn set_translator(&mut self, translator: Translator) {
        self.translator = translator;
    }

    /// Loads a UTF-8 TSV content catalog and returns its entry count.
    ///
    /// # Errors
    ///
    /// Propagates a read or syntax error from [`crate::translate::Translator::load`].
    pub fn load_translation_file(
        &mut self,
        path: impl AsRef<Path>,
    ) -> Result<usize, crate::translate::TranslateError> {
        let translator = Translator::load(path)?;
        let entries = translator.len();
        self.translator = translator;
        Ok(entries)
    }

    /// Number of installed translation entries (0 when the script is shown verbatim).
    #[must_use]
    pub fn translation_len(&self) -> usize {
        self.translator.len()
    }

    /// The installed catalog, after mod-level and explicit merges.
    #[must_use]
    pub fn translator(&self) -> &Translator {
        &self.translator
    }

    /// Merges a content catalog over the installed one and returns its entry count.
    ///
    /// Unlike [`Self::load_translation_file`], this keeps mod-level catalogs loaded by
    /// [`Self::with_overlays`] and lets the explicit `--translation` file override
    /// them. The incoming entries win.
    ///
    /// # Errors
    ///
    /// Propagates a read or syntax error from [`crate::translate::Translator::load`].
    pub fn merge_translation_file(
        &mut self,
        path: impl AsRef<Path>,
    ) -> Result<usize, crate::translate::TranslateError> {
        let translator = Translator::load(path)?;
        let entries = translator.len();
        self.translator.merge(translator);
        Ok(entries)
    }

    /// Turns on real audio output. Safe on a machine with no device -- the engine
    /// degrades to a silent null backend -- and idempotent. Tests leave audio off because
    /// [`Self::new`] defaults to `None`.
    #[cfg(feature = "audio")]
    pub fn enable_audio(&mut self) {
        self.audio = Some(wolf_audio::Engine::with_overlays(
            self.root.clone(),
            self.overlays.clone(),
        ));
    }

    // --- global settings (Save/System.sav part 2) --------------------------

    /// The global settings the pristine `Save/System.sav` template carries.
    ///
    /// Falls back to [`crate::settings::GlobalSettings::default`] when this game has no
    /// `Save/System.sav` (the retail defaults: volumes 100, CE132's key reset codes).
    #[must_use]
    pub fn settings(&self) -> crate::settings::GlobalSettings {
        self.system_save
            .as_ref()
            .map(|save| crate::settings::GlobalSettings::from_part2(&save.part2))
            .unwrap_or_default()
    }

    /// The settings as the running game sees them: the save values with the live
    /// Sys100/Sys102 volumes and the Sys52..54 keyboard codes overlaid.
    ///
    /// CE132 edits those variables in memory; `settings()` alone would still show the
    /// values from the last persisted `System.sav`.
    #[must_use]
    pub fn live_settings(&self) -> crate::settings::GlobalSettings {
        let mut settings = self.settings();
        settings.bgm_volume = volume_word(self.sys(100));
        settings.se_volume = volume_word(self.sys(102));
        // Only the three keyboard codes are carried by the six file words (see
        // [`crate::settings::GlobalSettings::key_config`]); the flags at the odd
        // indices stay as the file has them.
        let keyboard = [self.sys(52), self.sys(53), self.sys(54)];
        for (slot, code) in [0usize, 2, 4].into_iter().zip(keyboard) {
            if code != 0 {
                settings.key_config[slot] =
                    u32::try_from(code).unwrap_or(crate::settings::VOLUME_MAX);
            }
        }
        settings
    }

    /// Writes settings into the `System.sav` template and the live system variables, then
    /// applies the volumes to the audio engine.
    ///
    /// Nothing is written to disk; call [`Self::save_system_settings`] for that.
    pub fn set_settings(
        &mut self,
        settings: crate::settings::GlobalSettings,
    ) -> Result<(), GameError> {
        let settings = settings.clamped();
        let Some(system_save) = self.system_save.as_mut() else {
            return Err(GameError::MissingSettings);
        };
        let mut part2 = system_save.part2.clone();
        settings.write_part2(&mut part2);
        system_save.set_part2(&part2).map_err(GameError::Format)?;

        let [bgm, cancel, sub] = [
            settings.key_config[0],
            settings.key_config[2],
            settings.key_config[4],
        ];
        self.vm.vars.set_sys(100, settings.bgm_volume as i32);
        self.vm.vars.set_sys(101, settings.bgm_volume as i32);
        self.vm.vars.set_sys(102, settings.se_volume as i32);
        self.vm.vars.set_sys(52, bgm as i32);
        self.vm.vars.set_sys(53, cancel as i32);
        self.vm.vars.set_sys(54, sub as i32);
        self.apply_settings();
        Ok(())
    }

    /// Copies the live Sys100/101/102 volumes and Sys52..54 keyboard codes into the
    /// `System.sav` template's part 2, without touching the disk.
    ///
    /// This is the bridge CE132's in-memory edits need before
    /// [`Self::save_system_settings`] can persist them.
    pub fn sync_live_settings(&mut self) -> Result<(), GameError> {
        let settings = self.live_settings();
        let Some(system_save) = self.system_save.as_mut() else {
            return Err(GameError::MissingSettings);
        };
        let mut part2 = system_save.part2.clone();
        settings.write_part2(&mut part2);
        system_save.set_part2(&part2).map_err(GameError::Format)?;
        Ok(())
    }

    /// Applies the live volumes to the audio engine, when one is installed.
    ///
    /// A no-op with no audio engine (the headless/test default). WOLF's 0..=120 scale
    /// maps 100 to unity; values above 100 saturate because the mixer clamps to 0..=1.
    pub fn apply_settings(&mut self) {
        #[cfg(feature = "audio")]
        {
            let settings = self.live_settings();
            if let Some(audio) = self.audio.as_mut() {
                audio.set_bgm_volume(settings.bgm_gain());
                audio.set_se_volume(settings.se_gain());
            }
        }
    }

    /// Advance the engine key repeat and publish the keys it may report this frame.
    ///
    /// WOLF reports a held key once when it goes down, then again after Sys15 frames
    /// and every Sys16 frames after that; CE115 maps the キーリピート速度 level onto
    /// exactly those two variables, and the settings screen calls it when the speed
    /// changes. Only the `123` polls with the wait bit use this (see
    /// [`Host::key_code`]): they are the menu input loop, so holding a direction
    /// steps the cursor at the configured speed instead of once per frame. A
    /// non-wait poll stays a raw level read, which is what CE132's key-capture loop
    /// needs to implement its own repeat.
    fn update_key_repeat(&mut self) {
        const ORDER: [u32; 8] = [
            crate::key::OK,
            crate::key::CANCEL,
            crate::key::SUB,
            crate::key::PAUSE,
            crate::key::UP,
            crate::key::DOWN,
            crate::key::LEFT,
            crate::key::RIGHT,
        ];
        // Zero means "the script never set it"; falling back to 1 keeps a once-per-frame
        // repeat instead of locking the key out.
        let delay = u32::try_from(self.sys(15).max(1)).unwrap_or(1);
        let interval = u32::try_from(self.sys(16).max(1)).unwrap_or(1);
        let mut out = 0;
        for (index, bit) in ORDER.iter().enumerate() {
            let hold = &mut self.key_hold[index];
            if self.key_bits & bit == 0 {
                *hold = 0;
                continue;
            }
            if *hold == 0 || (*hold >= delay && (*hold - delay).is_multiple_of(interval)) {
                out |= bit;
            }
            *hold = hold.saturating_add(1);
        }
        self.repeat_bits = out;
    }

    /// True when the live volumes or keyboard bindings (`Sys100`/`Sys102`/`Sys52..54`)
    /// differ from the last persisted `System.sav` template.
    #[must_use]
    pub fn settings_dirty(&self) -> bool {
        self.live_settings() != self.settings()
    }

    /// Persists the live settings to `Save/System.sav` atomically (`.prev` backup,
    /// sibling temp file then rename).
    ///
    /// The retail engine stores settings when the player leaves the settings screen or
    /// the game; this method is that write, exposed for the settings UI and the exit
    /// path. It never touches numbered save slots.
    pub fn save_system_settings(&mut self) -> Result<(), GameError> {
        self.sync_live_settings()?;
        let path = self.save_dir.join("System.sav");
        self.write_system_settings(&path)?;
        self.save_summary_cache.invalidate();
        Ok(())
    }

    /// Writes the `System.sav` template's settings to `path` atomically (with a
    /// `.prev` backup of the previous valid copy).
    ///
    /// Split from [`Self::save_system_settings`] so tests can exercise the format on a
    /// temporary copy without touching the data root.
    pub fn write_system_settings(&self, path: &std::path::Path) -> Result<(), GameError> {
        let save = self
            .system_save
            .as_ref()
            .ok_or(GameError::MissingSettings)?;
        let bytes = save.to_bytes().map_err(GameError::Format)?;
        crate::savegame::write_atomic(path, &bytes, true).map_err(|source| GameError::Io {
            path: path.to_path_buf(),
            source,
        })
    }

    /// Installs real glyph advances for text-picture layout from a borrowed byte slice
    /// (zero-copy for memory-mapped fonts). Returns `false` when the blob is not a usable
    /// font, preserving any previously installed font metrics and generation counter.
    pub fn set_font_metrics_slice(&mut self, bytes: &[u8]) -> bool {
        let Some(metrics) = crate::fontmetrics::FontMetrics::load_slice(bytes) else {
            return false;
        };
        self.font_metrics = Some(metrics);
        // Any change to the advance table invalidates every cached text layout.
        self.text_font_gen = self.text_font_gen.wrapping_add(1);
        true
    }

    /// Installs real glyph advances for text-picture layout. Returns `false` when the blob
    /// is not a usable font, preserving any previously installed font metrics and generation
    /// counter.
    pub fn set_font_metrics(&mut self, bytes: Vec<u8>) -> bool {
        let ok = self.set_font_metrics_slice(&bytes);
        drop(bytes);
        ok
    }

    /// Appends a fallback font face to the glyph advance table from a borrowed byte slice
    /// (zero-copy for memory-mapped fonts). Glyphs missing from the primary font are
    /// measured against installed fallback faces in order. When no primary font has been
    /// installed yet, the fallback face initializes the advance table directly. Returns
    /// `false` when the blob is not a usable font.
    pub fn add_fallback_font_metrics_slice(&mut self, bytes: &[u8]) -> bool {
        let installed = match self.font_metrics.as_mut() {
            Some(metrics) => metrics.add_fallback_slice(bytes),
            None => match crate::fontmetrics::FontMetrics::load_slice(bytes) {
                Some(metrics) => {
                    self.font_metrics = Some(metrics);
                    true
                }
                None => false,
            },
        };
        if installed {
            // Any change to the advance table invalidates every cached text layout.
            self.text_font_gen = self.text_font_gen.wrapping_add(1);
        }
        installed
    }

    /// Monotonic generation counter bumped whenever the active font metrics table changes.
    #[must_use]
    pub const fn font_metrics_generation(&self) -> u64 {
        self.text_font_gen
    }

    /// Frames of play time, as a save file stores them.
    #[must_use]
    pub fn playtime_frames(&self) -> u32 {
        self.playtime_frames
    }

    /// Replaces the play-time clock, used when a save is loaded.
    pub fn set_playtime_frames(&mut self, frames: u32) {
        self.playtime_frames = frames;
    }

    /// Enables or disables live RNG reseeding for this session.
    ///
    /// The Godot windowed entry calls this after `open` and before `boot`, so a
    /// new game and a reloaded save draw from a fresh seed. The CLI and the
    /// headless smoke keep the deterministic default.
    pub fn set_live_rng(&mut self, enabled: bool) {
        if self.live_rng == enabled {
            return;
        }
        self.live_rng = enabled;
        if let Some((random_a, random_b, static_randoms)) = &self.retail_rng_seed {
            self.vm.rng =
                WolfRng::from_game_with_live(*random_a, *random_b, static_randoms.clone(), enabled);
        }
    }

    /// Whether this session currently uses fresh RNG seeding.
    #[must_use]
    pub(crate) fn live_rng_enabled(&self) -> bool {
        self.live_rng
    }

    /// Pins the wall clock, so a regression run does not depend on the date.
    ///
    /// `Clock::System` is the default and is what the game plays on; a test
    /// that asserts on the day or the hour fixes it instead.
    pub fn set_clock(&mut self, clock: Clock) {
        self.clock = clock;
    }

    /// Writes the live game state to a save file.
    ///
    /// The map snapshot and object tables come from the base_save field (the save this
    /// game was loaded from, or System.sav for a new game); the pieces that change while
    /// playing are copied from the VM: play time, the Sys3/Sys4 choice anchor, the 800
    /// normal variables, and the self variables / self strings of every live common-event
    /// coroutine. Returns the number of encrypted bytes written.
    ///
    /// # Errors
    ///
    /// Fails when no template save is available or when a part cannot be encoded.
    pub fn save_to(&mut self, path: &Path) -> Result<usize, String> {
        let Some(mut save) = self.base_save.clone() else {
            return Err("220 SaveLoad: no template save (Save/System.sav is missing)".to_string());
        };

        let mut part2 = save.part2.clone();
        part2.vars3_21[0] = self.playtime_frames;
        part2.vars3_21[9] = self.vm.vars.get_sys(3) as u32;
        part2.vars3_21[10] = self.vm.vars.get_sys(4) as u32;
        // SavePart2 carries the running BGM. Leave the template's bytes alone while the
        // track is unchanged (byte fidelity), but record a new track and its volume.
        // A silent session clears the stored BGM so a reload cannot restore the old track.
        if let Some((file, volume)) = &self.current_bgm {
            if part2.bgm.is_none() {
                let mut path1 = crate::savegame::encode_save_text(file);
                path1.push(0);
                part2.bgm = Some(wolf_save::part2::SavePart2Bgm {
                    path1,
                    vars75_77: [(*volume).clamp(0, 100) as u32, 0, 1],
                    path2: Vec::new(),
                    vars78_80: [0; 3],
                });
            }
            if let Some(bgm) = part2.bgm.as_mut() {
                let current =
                    crate::savegame::decode_save_text(crate::savegame::strip_nul(&bgm.path1));
                if current != *file {
                    let mut body = crate::savegame::encode_save_text(file);
                    body.push(0);
                    bgm.path1 = body;
                }
                bgm.vars75_77[0] = (*volume).clamp(0, 100) as u32;
            }
        } else {
            part2.bgm = None;
        }
        save.set_part2(&part2)
            .map_err(|err| format!("220 SaveLoad: cannot encode part2: {err}"))?;

        // A retail save used as the template already carries the map snapshot the player
        // saved on, and the byte-fidelity tests rely on it surviving untouched. A fresh
        // session starts from System.sav, whose Part1 has no map at all; without this the
        // written file is unloadable ("the save carries no map event objects").
        if save.part1.objects.is_empty() {
            if let Some(map) = self.current_map.as_ref() {
                let tileset = self
                    .tilesets
                    .as_ref()
                    .and_then(|sets| sets.get(map.tileset_index));
                let template_tail = save.part1.tail_vars.clone();
                let mut part1 = crate::savegame::part1_from_map(map, tileset, save.file_version);
                if template_tail.len() == 11 {
                    part1.tail_vars = template_tail;
                }
                save.set_part1(&part1)
                    .map_err(|err| format!("220 SaveLoad: cannot encode part1: {err}"))?;
            }
        }

        // Fold live coroutines into the durable banks first: a menu or daily-loop event
        // can be running while the player saves, and its latest writes must be included.
        self.vm.capture_common_self();
        let mut part3 = save.part3.clone();
        for index in 0..800 {
            let _ = part3.set_normal_var(index, self.vm.vars.get(index));
        }
        // mds1 is the string counterpart of the normal-variable row. Keep the original
        // bytes while the text is unchanged; only encode when a script wrote a new value.
        for index in 0..part3.mds1.len() {
            let text = self.vm.vars.get_str(index);
            let current =
                crate::savegame::decode_save_text(crate::savegame::strip_nul(&part3.mds1[index]));
            if current == text {
                continue;
            }
            let mut body = crate::savegame::encode_save_text(text);
            body.push(0);
            part3.mds1[index] = body;
        }
        for event in 0..part3.list_counts.len() {
            let Some(bank) = self.vm.vars.common_self.get(&(event as u32)) else {
                continue;
            };
            for slot in 0..wolf_vm::vars::EVENT_SELF_SLOTS {
                let _ = part3.set_self_var(event as u32, slot, bank.get(slot));
            }
            for slot in 0..wolf_vm::vars::EVENT_SELF_STRINGS {
                let text = bank.get_str(slot);
                let unchanged = part3
                    .self_string_bytes(event as u32, slot)
                    .is_some_and(|bytes| {
                        let current =
                            crate::savegame::decode_save_text(crate::savegame::strip_nul(bytes));
                        current == text
                    });
                if unchanged {
                    continue;
                }
                let mut body = crate::savegame::encode_save_text(text);
                body.push(0);
                let _ = part3.set_self_string_bytes(event as u32, slot, &body);
            }
        }
        save.set_part3(&part3)
            .map_err(|err| format!("220 SaveLoad: cannot encode part3: {err}"))?;

        // The picture table is the frame the player saved on. Rebuilding it from the live
        // Screen (rather than keeping the template Part5) is what makes a saved game look
        // like the scene the player was in when they pressed save.
        let part5 = crate::savegame::part5_from_screen(&self.screen);
        save.set_part5(&part5)
            .map_err(|err| format!("220 SaveLoad: cannot encode part5: {err}"))?;

        // Runtime 250 writes live in the database layer, not in the interpreter banks, so
        // they have to be folded into the save variable database before the file is built.
        // A template without a schema (System.sav) gets the static CDataBase one first;
        // this also covers a base_save replaced by something other than a retail save.
        self.databases.seed_vardb(&mut save.vardb);
        let (written, missed) = self.databases.write_into(&mut save.vardb);
        if missed > 0 {
            let text = format!(
                "220 SaveLoad: {written} database cell(s) written, {missed} cell(s) could not be encoded"
            );
            self.record_diagnostic(text);
            self.stats.unmodelled += 1;
        }

        let bytes = save
            .to_bytes_rebuilt()
            .map_err(|err| format!("220 SaveLoad: cannot rebuild save: {err}"))?;
        crate::savegame::write_atomic(path, &bytes, true)
            .map_err(|err| format!("220 SaveLoad: cannot write {}: {err}", path.display()))?;
        self.base_save = Some(save);
        self.save_summary_cache.invalidate();
        Ok(bytes.len())
    }

    /// Asks the runtime to load `path` at the end of the current frame.
    ///
    /// The interpreter cannot load a save while it holds the game, so the retail
    /// `220` opcode queues the request and [`Self::frame`] applies it after the VM
    /// step. A front-end button has the same problem, so it publishes the request
    /// here instead of calling the loader directly: the load then travels the same
    /// path as the game's own, including the BGM flush, the menu teardown and the
    /// map resume.
    ///
    /// # Errors
    ///
    /// Fails when the file is not there; a missing slot must not queue a load
    /// that would fail later without a diagnostic.
    pub fn request_load(&mut self, path: &Path) -> Result<(), String> {
        if !path.is_file() {
            return Err(format!("220 SaveLoad: no save at {}", path.display()));
        }
        self.save_requests
            .push(crate::savegame::SaveRequest::Load(path.to_path_buf()));
        Ok(())
    }

    /// Turns the daily auto-save on or off.
    ///
    /// The auto-save writes slot `n` after the evening meal (CE258 晩ごはん処理)
    /// ends. It overwrites a slot the player may have written by hand, so the host
    /// decides: the regression suite leaves it off and never touches the shipped
    /// save files.
    pub fn set_auto_save_slot(&mut self, slot: Option<u32>) {
        self.auto_save_slot = slot.filter(|slot| (1..=99).contains(slot));
    }

    /// True while the front-end may show its "auto-saved" banner.
    #[must_use]
    pub fn auto_saved_banner(&self) -> bool {
        self.auto_saved_frames > 0
    }

    /// True during the frame in which a manual save slot write (`220` mode 0) succeeded.
    #[must_use]
    pub fn manual_saved(&self) -> bool {
        self.manual_saved_this_frame
    }

    /// The save slot under the pointer, when the save/load grid is up.
    ///
    /// CE94 draws one panel per slot row and those panels are the authoritative
    /// hit boxes: [`Screen::picture_rect`] answers with the panel box, not with the
    /// 18x18 window skin. The slot number needs the grid's own page state, because
    /// the rows of the second page are slots five to eight, not slots two to four.
    pub fn save_slot_at(&mut self, x: i32, y: i32) -> Option<SaveSlotHit> {
        let grid = self.save_grid_state()?;
        for row in 0..grid.per_page {
            let Some(rect) = self.save_grid_row_rect(row) else {
                continue;
            };
            if (x as f32) >= rect[0]
                && (x as f32) < rect[0] + rect[2]
                && (y as f32) >= rect[1]
                && (y as f32) < rect[1] + rect[3]
            {
                let slot = grid.slot_of_row(row);
                let center = [
                    (rect[0] + rect[2] * 0.5) as i32,
                    (rect[1] + rect[3] * 0.5) as i32,
                ];
                return Some(self.save_slot(grid, slot, center));
            }
        }
        None
    }

    /// The slot the grid's own cursor is on, when the save/load grid is up.
    ///
    /// This is the slot a keyboard confirm would act on. The pointer may have
    /// moved since the last frame, so a front end that wants to act on a click
    /// should ask for [`Self::save_slot_at`] instead.
    #[must_use]
    pub fn selected_save_slot(&self) -> Option<SaveSlotHit> {
        let grid = self.save_grid_state()?;
        let slot = grid.slot_of_row(grid.row);
        let rect = self.save_grid_row_rect(grid.row)?;
        let center = [
            (rect[0] + rect[2] * 0.5) as i32,
            (rect[1] + rect[3] * 0.5) as i32,
        ];
        Some(self.save_slot(grid, slot, center))
    }

    /// Fills in the file and the occupancy of one slot.
    fn save_slot(&self, grid: SaveGridState, slot: i32, center: [i32; 2]) -> SaveSlotHit {
        let path = self.save_dir.join(format!("SaveData{slot:02}.sav"));
        SaveSlotHit {
            slot,
            occupied: path.is_file(),
            path,
            center,
            loading: grid.loading,
        }
    }

    /// The visible rectangle of one slot row in CE131's grid.
    ///
    /// Presses, hover, the keyboard cursor and the renderer all use the left-column
    /// layout installed by [`Self::apply_save_grid_layout`]. The picture must still
    /// exist, because CE94 owns when a row is on screen at all.
    fn save_grid_row_rect(&self, row: i32) -> Option<[f32; 4]> {
        self.screen.get(12050 + 20 * row)?;
        Some(save_grid_row_layout(row))
    }

    /// Re-lays CE94's full-width rows onto the reference left column.
    ///
    /// CE94 recreates these pictures from the script constants whenever it
    /// redraws (open, page turn, cursor blink), so the override runs after every
    /// VM step. The row texts keep CE94's own offsets inside the panel:
    /// `+22/+19` for the slot label, `+28/+72` for playtime and `+240/+70` for
    /// the day/status line. Character portraits in `+4..+19` are hidden: the
    /// reference adds the summary line without the sister SD art or `NORMAL`.
    fn apply_save_grid_layout(&mut self) {
        let grid = self.save_grid_state();
        let grid_key = grid.map(|grid| (grid.page, grid.per_page, grid.loading));
        if self.save_summary_grid_state != grid_key {
            self.save_summary_grid_state = grid_key;
            self.save_summary_cache.invalidate_summaries();
        }
        let Some(grid) = grid else {
            return;
        };
        for row in 0..grid.per_page {
            let [x, y, width, height] = save_grid_row_layout(row);
            let base = 12050 + 20 * row;
            let slot = grid.slot_of_row(row);
            for offset in [0, 1] {
                if let Some(picture) = self.screen.get_mut(base + offset) {
                    picture.x = x as i32;
                    picture.y = y as i32;
                    picture.window = Some((width as i32, height as i32));
                    picture.anchor = 0;
                    picture.scale = 100;
                    picture.scale_y = 100;
                    picture.shift = (0, 0);
                    picture.transition = None;
                }
            }
            for (number, dx, dy) in [(base + 2, 22, 19), (base + 3, 28, 72), (base + 5, 240, 70)] {
                if let Some(picture) = self.screen.get_mut(number) {
                    if number == base + 2 {
                        // The host can change CE131's page without replaying CE94.
                        // Keep the label authoritative so the stale-row guard sees
                        // the current slot and the text overrides take over at once.
                        picture.text = format!("\\f[19]数据 {slot}");
                    }
                    picture.x = x as i32 + dx;
                    picture.y = y as i32 + dy;
                    picture.anchor = 0;
                    picture.scale = 100;
                    picture.scale_y = 100;
                    picture.shift = (0, 0);
                    picture.transition = None;
                }
            }
            for offset in 4..20 {
                if offset == 5 {
                    continue;
                }
                if let Some(picture) = self.screen.get_mut(base + offset) {
                    picture.hidden = true;
                }
            }
        }
        self.sync_save_grid_highlight(grid);
        // CE94 parks the page arrows at the far screen edges. The narrower slot
        // column puts them just outside the 48..684 panel, level with row two.
        for (number, x) in [(12004, 8), (12005, 691)] {
            if let Some(picture) = self.screen.get_mut(number) {
                picture.x = x;
                picture.y = 280;
                picture.anchor = 0;
                picture.shift = (0, 0);
                picture.transition = None;
            }
        }
        self.sync_save_grid_arrows(grid);
    }

    /// Keeps CE94's page arrows correct when the host moves the grid page.
    ///
    /// CE94 only paints an arrow while it draws the screen. The host aligns a
    /// freshly opened grid with the newest save *after* the script has already
    /// drawn page 1, so `self11` changes without a redraw: page 2+ showed the
    /// right arrow from page 1 and never created the missing left arrow. The
    /// arrow pictures are ordinary `<TRI-*>` system graphics, so create/clone and
    /// hide/unhide them here from the authoritative page state instead of
    /// replaying CE94 a second time.
    fn sync_save_grid_arrows(&mut self, grid: SaveGridState) {
        let Some(template) = self
            .screen
            .get(12005)
            .or_else(|| self.screen.get(12004))
            .cloned()
        else {
            return;
        };
        for (number, file, x, visible) in [
            (12004, "<TRI-LEFT>", 8, grid.page > 0),
            (12005, "<TRI-RIGHT>", 691, grid.page < grid.last_page),
        ] {
            if self.screen.get(number).is_none() {
                if !visible {
                    continue;
                }
                let mut picture = template.clone();
                picture.number = number;
                picture.file = file.to_owned();
                picture.text.clear();
                picture.hidden = false;
                picture.opacity = 255;
                self.screen.insert(picture);
            }
            if let Some(picture) = self.screen.get_mut(number) {
                picture.x = x;
                picture.y = 280;
                picture.anchor = 0;
                picture.scale = 100;
                picture.scale_y = 100;
                picture.shift = (0, 0);
                picture.transition = None;
                picture.hidden = !visible;
                if visible {
                    picture.opacity = 255;
                }
            }
        }
    }

    /// Keeps CE94's blinking cursor on the row the pointer is over.
    ///
    /// CE94 draws all four cursor windows at tone 0 and gives only the selected
    /// row a `290 type 5` blink. Its own cursor branch runs on keyboard/page
    /// events, not on mouse motion, so `sync_save_grid_cursor()` changing
    /// `self[610]` alone left the pulse on the previous row. Move the effect
    /// here, where mouse hover has already been folded into `grid.row`.
    fn sync_save_grid_highlight(&mut self, grid: SaveGridState) {
        for row in 0..grid.per_page {
            let number = 12051 + 20 * row;
            let Some(cursor) = self.screen.get_mut(number) else {
                continue;
            };
            let selected = row == grid.row;
            let has_blink = cursor
                .effects
                .iter()
                .any(|effect| effect.kind == crate::picture::EFFECT_BLINK);
            if selected {
                if !has_blink {
                    cursor.effects.push(crate::picture::PictureEffect::new(
                        crate::picture::EFFECT_BLINK,
                        15,
                        [100, 100, 100],
                    ));
                }
            } else if has_blink {
                cursor
                    .effects
                    .retain(|effect| effect.kind != crate::picture::EFFECT_BLINK);
            }
        }
    }

    /// True while the save/load grid (CE131) owns the screen.
    #[must_use]
    pub fn save_grid_open(&self) -> bool {
        self.save_grid_active()
    }

    /// True while a system submenu (save/load grid or a VM settings/gallery/album
    /// instance) owns the screen and should block floating touch chrome.
    ///
    /// Unlike [`Self::in_submenu`], ordinary dialogue, choice prompts and map
    /// `ActionKey` pages return `false` so the quick dock stays usable during play.
    #[must_use]
    pub fn blocking_system_menu_active(&self) -> bool {
        self.save_grid_active()
            || self.vm.instances().iter().any(|instance| {
                instance.program.self_base == wolf_vm::program::COMMON_SELF_BASE
                    && matches!(instance.event, 14 | 95 | 132 | 301 | 303)
            })
    }

    /// True while a dialog, menu or other secondary screen owns the input.
    ///
    /// The front-end uses this to route Escape to WOLF's cancel key instead of
    /// opening the "return to title" confirmation over a save/album/settings
    /// screen. Free exploration has no choice, message or active action-key page.
    #[must_use]
    pub fn in_submenu(&self) -> bool {
        if self.choices.is_some() || !self.messages.is_empty() || self.blocking_system_menu_active()
        {
            return true;
        }
        self.runtime.slots().iter().any(|slot| {
            slot.trigger == crate::map_runtime::Trigger::ActionKey && slot.instance().is_some()
        })
    }

    /// True while the game is on the title screen rather than in a playable map.
    ///
    /// The original title map is the boot surface; a direct CE42 start has no map
    /// at all. Both are title, and neither should paint the in-game hand pointer.
    #[must_use]
    pub fn on_title_screen(&self) -> bool {
        self.boot_map_active || self.current_map.is_none()
    }

    /// True while parked directly on the root title image-button menu (`menu1`/`menu2`,
    /// optionally with `menu3`) and not inside any secondary screen (save/load grid
    /// CE131, settings CE132, gallery/album CE301/303, message, or map action event).
    ///
    /// Unlike [`Self::in_submenu`] — which returns `true` on the root title menu because
    /// the title buttons are an opcode `102` choice prompt — this distinguishes the root
    /// title menu from title-launched submenus.
    #[must_use]
    pub fn is_on_root_title_menu(&self) -> bool {
        if !self.on_title_screen() {
            return false;
        }
        let has_title_menu_choices = self
            .choices
            .as_ref()
            .is_some_and(|choices| crate::choice::is_title_image_menu(&choices.options));
        if !has_title_menu_choices {
            return false;
        }
        if !self.messages.is_empty() || self.save_grid_active() {
            return false;
        }
        if self
            .vm
            .instances()
            .iter()
            .any(|instance| matches!(instance.event, 14 | 95 | 131 | 132 | 301 | 303))
        {
            return false;
        }
        !self.runtime.slots().iter().any(|slot| {
            slot.trigger == crate::map_runtime::Trigger::ActionKey && slot.instance().is_some()
        })
    }

    /// CE131's own grid state, or `None` when the grid is not up.
    fn save_grid_state(&self) -> Option<SaveGridState> {
        let instance = self
            .vm
            .instances()
            .iter()
            .find(|instance| instance.event == 131)?;
        Some(SaveGridState {
            loading: instance.self_vars.get(600) == 1,
            page: instance.self_vars.get(611).max(0),
            last_page: save_grid_last_page(instance),
            per_page: instance.self_vars.get(627).clamp(1, 10),
            row: instance.self_vars.get(610).max(0),
        })
    }

    /// Reads and caches the display fields of one save slot.
    fn save_summary(&self, slot: i32) -> Option<SaveSummary> {
        let path = self.save_dir.join(format!("SaveData{slot:02}.sav"));
        self.save_summary_cache.get_or_load(slot, &path, || {
            let bytes = std::fs::read(&path).ok()?;
            let save = wolf_save::SaveFile::parse(&bytes).ok()?;
            let mut title_parts = Vec::new();
            for field in [0usize, 1] {
                let Some(bytes) = save.vardb.string(0, 12, field) else {
                    continue;
                };
                let text = wolf_format::bytes::decode_wolf_str(crate::savegame::strip_nul(bytes));
                let text = text.trim();
                if !text.is_empty() {
                    title_parts.push(text.to_owned());
                }
            }
            let mut title = title_parts.join(" ");
            if !title.is_empty() {
                // CE242 builds the top-bar title as `<name><trait>哥哥（<job>）`.
                // The job is the first one of v10/v11/v12 that equals 1.
                let job = if save.normal_var(10) == Some(1) {
                    "学生"
                } else if save.normal_var(11) == Some(1) {
                    "自由职业者"
                } else if save.normal_var(12) == Some(1) {
                    "社会人"
                } else {
                    "废人"
                };
                title.push_str(" 哥哥（");
                title.push_str(job);
                title.push('）');
            }
            Some(SaveSummary {
                day: save.normal_var(99).unwrap_or(0),
                weekday: save.normal_var(6).unwrap_or(0),
                hour: save.normal_var(4).unwrap_or(0),
                minute: save.normal_var(5).unwrap_or(0),
                title,
                playtime_frames: save.playtime_frames().unwrap_or(0),
            })
        })
    }

    /// Replaces one script-drawn save-grid string with the project's added detail.
    ///
    /// The grid's original labels remain the source of truth for placement. This
    /// only changes the three text pictures that carry the slot label, playtime
    /// and summary:
    ///
    /// * slot 1 is labelled `数据 1 自动存档`;
    /// * the lower-left row keeps only `H:MM` playtime;
    /// * the right-hand text block carries day, weekday, game time and the
    ///   brother's full title on one left-aligned line.
    fn save_slot_text_override(&self, number: i32) -> Option<String> {
        let grid = self.save_grid_state()?;
        for row in 0..grid.per_page {
            let base = 12050 + 20 * row;
            let label = base + 2;
            let detail = base + 3;
            let status = base + 5;
            if number != label && number != detail && number != status {
                continue;
            }
            let slot = grid.slot_of_row(row);
            if !self.save_grid_label_is_current(label, slot) {
                // CE131 changes the page before CE94 has rebuilt every row. Until the
                // label picture itself carries the new slot number, the other text
                // pictures still hold the previous page's raw strings; hiding the row
                // avoids painting those stale labels, playtimes and titles for a frame.
                return Some(String::new());
            }
            if number == label {
                if slot == 1 {
                    return Some("\\f[19]数据 1 自动存档".to_owned());
                }
                continue;
            }
            if number == detail {
                if let Some(summary) = self.save_summary(slot) {
                    return Some(format!("\\f[19] {}", summary.playtime()));
                }
                return Some("\\f[19]没有数据".to_owned());
            }
            if number == status {
                if let Some(summary) = self.save_summary(slot) {
                    return Some(format!("\\f[16]{}", summary.status_line()));
                }
                return Some(String::new());
            }
        }
        None
    }

    /// True when CE94 has redrawn this row's label for the current page.
    ///
    /// CE94 writes the slot number last in the label string. The picture and its
    /// detail/status neighbours are rebuilt as one block, so a numeric suffix that
    /// still names the previous page is a reliable sign that the whole row is stale.
    fn save_grid_label_is_current(&self, label: i32, slot: i32) -> bool {
        let Some(picture) = self.screen.get(label) else {
            return false;
        };
        let text = picture.text.trim_end();
        let number_start = text
            .char_indices()
            .rev()
            .find(|(_, ch)| !ch.is_ascii_digit())
            .map_or(0, |(index, ch)| index + ch.len_utf8());
        text[number_start..].parse::<i32>() == Ok(slot)
    }

    /// Writes the daily auto-save when the evening meal ends.
    ///
    /// CE258 (晩ごはん処理) closes the evening; when it is gone the day's progress
    /// is worth keeping. The write only happens for a session that really played
    /// the evening: the boot map (the title screen) and a pending return to the
    /// title both skip it.
    fn sync_auto_save(&mut self) {
        let running = self
            .vm
            .instances()
            .iter()
            .any(|instance| instance.event == 258);
        let ended = self.ce258_running && !running;
        self.ce258_running = running;
        if !ended {
            return;
        }
        let Some(slot) = self.auto_save_slot else {
            return;
        };
        if self.boot_map_active || self.pending_return_to_title {
            return;
        }
        let path = self.save_dir.join(format!("SaveData{slot:02}.sav"));
        match self.save_to(&path) {
            Ok(bytes) => {
                self.record_diagnostic(format!(
                    "auto save: wrote {bytes} byte(s) to {}",
                    path.display()
                ));
                self.auto_saved_frames = AUTO_SAVE_BANNER_FRAMES;
            }
            Err(err) => {
                self.record_diagnostic_presence(err);
            }
        }
    }

    /// Starts one common event as a coroutine. Returns false when the id is unknown.
    pub fn start_event(&mut self, id: u32) -> bool {
        self.vm.start_event(id).is_some()
    }

    /// Starts the coroutines the runtime owns rather than the script.
    ///
    /// Idempotent: a map change re-enters it and must not spawn a second copy of a
    /// coroutine that is supposed to last the whole session. Returns the number of
    /// instances started this call.
    pub fn start_engine_events(&mut self) -> usize {
        if self.engine_events_started {
            return 0;
        }
        self.engine_events_started = true;
        // The three groups have different lifetimes: ENGINE_ALWAYS lives for the whole
        // session, ENGINE_AUTO_START runs once and ends, ENGINE_IMPLICIT belongs to an
        // engine feature. A future load-game path rebuilds only the first group.
        let always_ids: Vec<u32> = match &self.engine_always {
            Some(ids) => ids.clone(),
            None => ENGINE_ALWAYS.to_vec(),
        };
        let mut started = 0;
        for id in always_ids {
            if let Some(inst_id) = self.vm.start_event(id) {
                self.vm.set_instance_parallel(inst_id, true);
                started += 1;
            }
        }
        for id in ENGINE_AUTO_START {
            if self.start_event(*id) {
                started += 1;
            }
        }
        for id in ENGINE_IMPLICIT {
            if self.start_event(*id) {
                started += 1;
            }
        }
        // The run_condition == 2 group has no fixed id list: whether each one runs
        // depends on a variable. One pass here starts the ones already true at boot
        // (only event 38 in this game); `Game::frame` keeps them in sync afterwards.
        self.auto_events.sync(&mut self.vm);
        started
    }

    /// Restarts run_condition==3 coroutines that ended.
    ///
    /// WOLF calls these "常時作動" (always running): unlike the conditional
    /// scheduler, the engine re-enters the event whenever its previous pass
    /// terminates. Event 270 is the message-display pass: it parses the visible
    /// text and draws the balloon/name plate, then ends, so without this restart
    /// the balloon/name layer never appears even though CE245/CE264 configured
    /// it. Events 48/269/271 wait for a long time and are therefore already
    /// resident; the "no live instance" test leaves them untouched.
    fn restart_always_events(&mut self) {
        if !self.engine_events_started {
            return;
        }
        let ids = match &self.engine_always {
            Some(ids) => ids.clone(),
            None => ENGINE_ALWAYS.to_vec(),
        };
        for id in ids {
            if !ENGINE_RESTART.contains(&id) {
                continue;
            }
            if !self
                .vm
                .instances()
                .iter()
                .any(|instance| instance.event == id)
            {
                if let Some(inst_id) = self.vm.start_event(id) {
                    self.vm.set_instance_parallel(inst_id, true);
                }
            }
        }
    }

    /// Runs the one-shot engine initialisation before a save is loaded.
    ///
    /// Common event 48 (X[共]基本ｼｽﾃﾑ自動初期化) is an ENGINE_ALWAYS coroutine, but
    /// it only does its work on the first pass and then parks on a one-million-frame
    /// wait.  A save load that happens before that first pass finishes is overwritten
    /// a few frames later: CE48 calls CE70 with +999999 and CE124, which reset the
    /// loaded HP/stamina/action cells back to their initial values.  The real engine
    /// has already finished this pass before the title menu appears, so load paths
    /// must do the same.
    ///
    /// Starts the engine coroutines and runs frames until CE48 has ended (measured:
    /// 138 frames on this title).  Returns the number of frames driven so callers can
    /// log it; the normal path never needs more than the 600-frame safety bound.
    pub fn prime_engine(&mut self) -> usize {
        self.start_engine_events();
        for frame in 0..600 {
            if !self
                .vm
                .instances()
                .iter()
                .any(|instance| instance.event == ENGINE_INIT_EVENT)
            {
                return frame;
            }
            self.frame();
        }
        600
    }

    /// Boots the game the way the original does: the autorun event on the title map.
    ///
    /// Common event 42 is *not* the entry point. The measured boot chain is
    /// [`BOOT_MAP`] event 2 -> common event 549 (three splashes) -> a key wait ->
    /// common event 42 (the three-option menu), which is why starting at 42 shows the
    /// menu over a title graphic the original has not drawn yet.
    ///
    /// # Errors
    ///
    /// Fails when the map file is missing or malformed, or when it has no event 2.
    pub fn boot(&mut self) -> Result<(), GameError> {
        self.start_engine_events();
        let bytes = self.read(BOOT_MAP)?;
        let map = Map::parse(&bytes).map_err(GameError::Format)?;
        self.start_pages(&map, Some(BOOT_EVENT));
        // `BOOT_MAP` already spells the path the map settings table uses.
        self.current_map_path = Some(BOOT_MAP.to_owned());
        if self.start_map_event(&map, BOOT_EVENT) {
            // Only the real boot chain leaves the title map installed. Any teleport or
            // save restore goes through install_map and clears this again.
            self.boot_map_active = true;
            Ok(())
        } else {
            Err(GameError::MissingEvent(BOOT_EVENT))
        }
    }

    /// Clears runtime database mutations and reapplies the engine defaults.
    ///
    /// Called when a save is loaded and when the title resets, so cells written
    /// by the previous session never leak into the next one.
    pub(crate) fn reset_runtime_databases(&mut self) {
        self.databases.reset_runtime(self.screen_size_cached);
    }

    /// Resets runtime state and returns to the initial title screen.
    pub fn reset_to_title(&mut self) {
        self.runtime.stop_all(&mut self.vm);
        self.runtime = MapRuntime::new();
        self.current_map = None;
        self.current_map_path = None;
        self.tilemap = None;
        self.screen.clear();
        self.pointer.clear();
        self.key_hold = [0; 8];
        self.repeat_bits = 0;
        self.wheel = 0;
        let previous_base_save = self.base_save.take();
        self.base_save = self
            .system_save
            .clone()
            .or_else(|| crate::savegame::read_save(&self.save_dir.join("System.sav")).ok())
            .or_else(|| crate::savegame::read_save(&self.root.join("Save").join("System.sav")).ok())
            .or(previous_base_save);
        // The decoded-image cache is only useful while a session is running. Drop it
        // on the way back to the title so a long session cannot keep every viewed CG
        // and HUD frame resident; boot decodes what the title needs again.
        self.assets.clear();
        self.clear_message_history();
        self.clear_transient_prompts();
        self.reserved_events.clear();
        self.save_requests.clear();
        self.manual_saved_this_frame = false;
        self.last_load_failure = None;
        self.map_requests.clear();
        self.boot_map_active = false;
        self.load_grid_open = false;
        self.load_cancel_pending = false;
        self.save_grid_page_initialized = false;
        self.save_summary_grid_state = None;
        self.save_summary_cache.invalidate();
        self.choice_cursor = 0;
        self.previous_title_cursor = None;
        self.playtime_frames = 0;
        self.last_action_event = None;
        self.text_cache.borrow_mut().clear();
        self.side_panel_retract_frames = 0;
        self.side_panel_retract_armed = false;
        self.ce258_running = false;
        self.auto_saved_frames = 0;

        self.sounds.clear();
        self.pending_sounds.clear();
        self.current_bgm = None;
        self.dispatch_sound_command(SoundCmd {
            channel: SoundChannel::Bgm,
            action: SoundAction::Stop,
            file: String::new(),
            volume: 0,
            frames: 0,
            pitch: 100,
        });
        self.dispatch_sound_command(SoundCmd {
            channel: SoundChannel::Bgs,
            action: SoundAction::Stop,
            file: String::new(),
            volume: 0,
            frames: 0,
            pitch: 100,
        });
        self.dispatch_sound_command(SoundCmd {
            channel: SoundChannel::Se,
            action: SoundAction::Stop,
            file: String::new(),
            volume: 0,
            frames: 0,
            pitch: 100,
        });

        let programs = self.vm.programs.clone();
        self.vm = Vm::new(programs);
        if let Some((random_a, random_b, static_randoms)) = &self.retail_rng_seed {
            self.vm.rng = WolfRng::from_game_with_live(
                *random_a,
                *random_b,
                static_randoms.clone(),
                self.live_rng,
            );
        }
        self.seed_live_settings();
        self.vm.vars.set_sys(115, 220);
        self.vm.vars.set_sys(116, self.screen_size_cached.0 as i32);
        self.vm.vars.set_sys(117, self.screen_size_cached.1 as i32);

        self.reset_runtime_databases();
        self.auto_events.reset();
        self.engine_events_started = false;
        if let Err(err) = self.boot() {
            self.stats.warnings += 1;
            self.record_diagnostic(format!("title: boot after reset failed: {err}"));
        }
        crate::raid_cleanup::reset_raid_hud_state(self);
        self.scene_epoch = self.scene_epoch.saturating_add(1);
    }

    /// Asks the game to go back to the title screen at the end of this frame.
    ///
    /// The script's own `174 ReturnToTitle` sets the same flag from inside the
    /// interpreter, where tearing the map down mid-frame would corrupt the
    /// scheduler. A front-end button has the same problem, so it publishes the
    /// intent here instead of calling [`Self::reset_to_title`] directly.
    pub fn trigger_return_to_title(&mut self) {
        self.pending_return_to_title = true;
    }

    /// Starts one map event first page as a coroutine.
    ///
    /// A map page is an ordinary instruction stream, so it compiles through the same
    /// jump-table precompiler the common events use. Only the first page runs: later
    /// pages are not modeled here.
    /// Start every automatic page of `map` and remember them.
    ///
    /// The boot map's own event is started separately by `start_map_event`,
    /// because `BOOT_EVENT` is the title script and must run exactly once
    /// (an autorun page would be started by `MapRuntime` too, and starting it
    /// twice is a behaviour change nobody asked for).
    pub fn start_pages(&mut self, map: &Map, skip: Option<u32>) -> usize {
        self.install_map(map, skip);
        self.runtime.start_pending(&mut self.vm)
    }

    /// Installs the map for a save that was just loaded, without restarting any
    /// one-shot autorun page that the saved game had already run.
    ///
    /// The shipped save format does not store a map event current page, so the
    /// pages are re-selected from the restored global variables. That is correct
    /// for condition-driven pages, but it would also wake SampleMapA event 0 (the
    /// unconditional new-game opening). start_pending_loaded records those
    /// autorun pages as already run while still selecting their page.
    pub fn start_pages_loaded(&mut self, map: &Map) -> usize {
        self.install_map(map, None);
        self.runtime.start_pending_loaded(&mut self.vm)
    }

    fn install_map(&mut self, map: &Map, skip: Option<u32>) {
        // Retire the previous map's coroutines before replacing the runtime that
        // owns them. Without this, a loaded map leaves the title map's event 2 alive;
        // that orphan keeps its whole call chain (CE549 -> CE42 -> CE14 -> CE131)
        // after the load, so the save grid still owns the pointer and every map icon
        // click is ignored. Stopping the map event also stops its descendants through
        // `Vm::stop_instance`.
        self.runtime.stop_all(&mut self.vm);
        // `MapRuntime` only owns the pages it collected. A map-self coroutine
        // started directly - the boot event through `start_map_event`, a scripted
        // `CallByName`, or a child a page spawned outside the runtime - is not in
        // that list and would otherwise keep its whole call chain alive across the
        // map switch. Common-event coroutines share this VM and must survive a map
        // change, so the sweep matches `MAP_SELF_BASE` only. Ids are collected first
        // because `stop_instance` mutates the slice.
        let stale: Vec<_> = self
            .vm
            .instances()
            .iter()
            .filter(|instance| instance.program.self_base == wolf_vm::program::MAP_SELF_BASE)
            .map(|instance| instance.id)
            .collect();
        for id in stale {
            self.vm.stop_instance(id);
        }
        self.boot_map_active = false;
        // A map change retires the coroutine that owned any open prompt, so a
        // leftover `choices` would otherwise survive as a panel no script can
        // close. Clearing here also covers a teleport that
        // happens while the choice waiter is already dead. The cursor is reset
        // only when a prompt was actually open: callers (and tests) may set the
        // desired row before the map installs its first menu.
        if self.choices.take().is_some() {
            self.choice_cursor = 0;
            self.choice_touch_layout = false;
            self.replies.clear();
        }
        self.tilemap = match &self.tilesets {
            Some(sets) => sets
                .get(map.tileset_index)
                .map(|tileset| TileMap::new(map, tileset, sets.version)),
            None => None,
        };
        self.current_map = Some(map.clone());
        self.runtime = MapRuntime::collect_except(map, skip);
    }

    /// Builds the tile-layer quads for the current map.
    ///
    /// This is the layer WOLF draws before every picture. It is empty for a map with no
    /// tile data and for a game whose TileSetData.dat is absent, which keeps headless
    /// event-only runs working exactly as before.
    pub fn tile_quads(&mut self, atlas: &mut Atlas) -> Vec<SpriteQuad> {
        let mut out = Vec::new();
        self.tile_quads_into(atlas, &mut out);
        out
    }

    /// Clears `out` and fills it with the tile-layer quads for the current map.
    ///
    /// Reuses the caller's `Vec` and borrows directly from [`TileMap::quads_slice`]
    /// so steady-state draws avoid intermediate allocations.
    pub fn tile_quads_into(&mut self, atlas: &mut Atlas, out: &mut Vec<SpriteQuad>) {
        out.clear();
        let Some(tilemap) = self.tilemap.as_mut() else {
            return;
        };
        // The camera is fixed at the map origin: all playable maps in this game fit the
        // 1024x576 viewport at their origin, and Sys 104/105 are engine scroll *outputs*
        // with no script state behind them.
        //
        // `quads_slice` caches the drawn list against this map plus the autotile
        // animation phase (playtime_frames % period). Screen tint is applied into `out`,
        // never cached on the tilemap.
        let quads = tilemap.quads_slice(
            atlas,
            &mut self.assets,
            [0, 0],
            [crate::picture::SCREEN_W, crate::picture::SCREEN_H],
            self.playtime_frames,
        );
        out.extend_from_slice(quads);
        self.apply_screen_tint(out, false);
        self.drain_asset_fallbacks();
    }

    /// Map scenery background quad to draw behind map tiles and pictures, if configured.
    pub fn scenery_quad(&mut self, atlas: &mut Atlas) -> Option<SpriteQuad> {
        self.scenery_quad_paged(atlas).map(|entry| entry.quad)
    }

    /// [`Self::scenery_quad`] returning a page-tagged quad for multi-page atlases.
    pub fn scenery_quad_paged<P: AtlasPacker>(&mut self, atlas: &mut P) -> Option<PagedSpriteQuad> {
        let map_path = self.current_map_path.as_deref()?;
        let scenery_file = self.databases.map_scenery_by_path(map_path)?;
        let mut entry = sprite_from_with(
            atlas,
            &mut self.assets,
            scenery_file,
            -20_000,
            [0, 0, crate::picture::SCREEN_W, crate::picture::SCREEN_H],
            [
                0.0,
                0.0,
                crate::picture::SCREEN_W as f32,
                crate::picture::SCREEN_H as f32,
            ],
            1.0,
        )?;
        let [r, g, b] = self.screen_tint_rgb();
        entry.quad.tint[0] *= r;
        entry.quad.tint[1] *= g;
        entry.quad.tint[2] *= b;
        Some(entry)
    }

    /// Pictures to draw this frame, with the screen colour multiplier baked in.
    ///
    /// `151 ChangeColor` tints the map and every negative-numbered (screen-layer) picture,
    /// not the HUD. Baking the multiplier into each quad's tint is exact because the frame
    /// is drawn with linear alpha blending, and it is what makes the effect appear in
    /// `capture` output, which reads the composited frame texture.
    pub fn picture_quads(&mut self, atlas: &mut Atlas) -> Vec<SpriteQuad> {
        self.picture_quads_paged(atlas)
            .into_iter()
            .map(|entry| entry.quad)
            .collect()
    }

    /// [`Self::picture_quads`] returning page-tagged quads for multi-page atlases.
    pub fn picture_quads_paged<P: AtlasPacker>(&mut self, atlas: &mut P) -> Vec<PagedSpriteQuad> {
        let mut out = Vec::new();
        self.picture_quads_paged_into(atlas, &mut out);
        out
    }

    /// Clears `out` and fills it with page-tagged picture quads for this frame.
    ///
    /// Reusing a caller-owned `Vec` avoids reallocating the draw list across frames.
    pub fn picture_quads_paged_into<P: AtlasPacker>(
        &mut self,
        atlas: &mut P,
        out: &mut Vec<PagedSpriteQuad>,
    ) {
        let balloon_frame = self.balloon_frame_render_rect();
        let balloon_owns_message = self.balloon_owns_message();
        // CE270's picture mode owns the whole message presentation, so the
        // native 101 frame and faces never reach the screen. This must NOT
        // depend on the transient `balloon_visuals_active()` gate: common
        // event 63 erases the native slots a frame or three AFTER the balloon
        // takes over, and in that gap the stale 19502 face still sat in the
        // bottom-right corner at 170 % (quad [718, 347, 306, 229]).
        let balloon_mode =
            self.balloon_picture_mode_enabled() || self.balloon_picture_text_is_visible();
        let excluded = if balloon_mode {
            NATIVE_MESSAGE_PICTURES
        } else {
            &[]
        };
        sprites_with_panel_rect_excluding_paged_into(
            atlas,
            &self.screen,
            &mut self.assets,
            balloon_frame.map(|rect| (BALLOON_FRAME_PICTURE, rect)),
            excluded,
            out,
        );

        // Single pass over the screen picture quads before pointer append:
        // - Drop slot 230 until CE242 writes a valid action-point readout (the slot can
        //   carry a 1x1 window skin during the prologue before the gauge is active).
        // - Drop native 101 message slots (19500..=19503) while CE270 picture mode owns
        //   presentation, covering the frames before CE63 erases them.
        // - Drop nameplate pieces (36008..=36012) when inactive, or shift them upward by
        //   balloon frame growth so they stay pinned to the top of a grown balloon.
        // - Dim settled parked side drawers (320, 2300) to the retail 2/10 fade-in alpha;
        //   sliding drawers keep full opacity.
        // - Anchor the balloon face avatar (36002) to `BALLOON_FACE_BOTTOM_Y`.
        let drop_hud_action = self.hud_action_points().is_none();
        let parked_320 = self.screen.get(320).is_some_and(|picture| {
            picture.x <= SIDE_PANEL_PARKED_X && picture.transition.is_none()
        });
        let parked_2300 = self.screen.get(2300).is_some_and(|picture| {
            picture.x <= SIDE_PANEL_PARKED_X && picture.transition.is_none()
        });
        let growth = self.balloon_frame_growth();
        let anchor_balloon_face = balloon_owns_message && self.balloon_has_face();
        let drop_nameplate = !self.balloon_nameplate_active();

        out.retain_mut(|entry| {
            let number = entry.quad.number;
            if drop_hud_action && number == HUD_ACTION_PICTURE {
                return false;
            }
            if balloon_mode && NATIVE_MESSAGE_PICTURES.contains(&number) {
                return false;
            }
            if drop_nameplate && (36_008..=36_012).contains(&number) {
                return false;
            }
            if (number == 320 && parked_320) || (number == 2300 && parked_2300) {
                entry.quad.alpha *= SIDE_PANEL_PARKED_ALPHA;
            } else if growth > 0.0 && (36_008..=36_012).contains(&number) {
                entry.quad.rect[1] -= growth;
            } else if anchor_balloon_face && number == BALLOON_FACE_PICTURE {
                entry.quad.rect[1] = BALLOON_FACE_BOTTOM_Y - entry.quad.rect[3];
            }
            true
        });

        // The engine's own pointer rides on top of the scene, like the system
        // pointer of the retail does. It lives in its own screen, so the game
        // picture layer (and every count that reads it) stays untouched.
        if !self.pointer.is_empty() {
            out.extend(sprites_with_panel_rect_excluding_paged(
                atlas,
                &self.pointer,
                &mut self.assets,
                None,
                &[],
            ));
        }
        self.apply_screen_tint_paged(out, true);
        self.drain_asset_fallbacks();
    }

    /// The `151` brightness multiplier as RGB, `[1, 1, 1]` when nothing tints the screen.
    #[must_use]
    pub fn screen_tint_rgb(&self) -> [f32; 3] {
        self.screen_tint.rgb()
    }

    /// Whole-screen overlays to draw after the scene, bottom to top.
    ///
    /// * A `151` flash is a solid colour quad fading out over its frames
    ///   (`FUN_004c25f0`); its alpha decays from 1 to 0.
    /// * A running `160`/`161`/`162` transition draws the frame frozen by `161` over
    ///   the new scene (`FUN_004c28d0`), fading from 1 to 0 over the duration.
    ///
    /// The retail engine draws both after the scene with SetDrawBright reset, so they
    /// cover the HUD too and are never multiplied into a sprite tint. The host is
    /// expected to composite them after text, right before presenting.
    #[must_use]
    pub fn screen_overlays(&self) -> Vec<ScreenOverlay> {
        let mut overlays = Vec::new();
        if let Some((colour, alpha)) = self.screen_tint.flash_overlay() {
            overlays.push(ScreenOverlay {
                layer: OverlayLayer::Colour(colour),
                alpha,
            });
        }
        if self.screen_transition.is_active() {
            overlays.push(ScreenOverlay {
                layer: OverlayLayer::FrozenFrame,
                alpha: self.screen_transition.alpha(),
            });
        }
        overlays
    }

    /// Takes the pending freeze request from a `161 PrepareTransition`.
    ///
    /// The host copies the composited frame into the renderer's frozen texture when this
    /// returns true, before it draws the next frame.
    #[must_use]
    pub fn take_freeze_request(&mut self) -> bool {
        self.screen_transition.take_freeze_request()
    }

    /// Takes the save slot whose last queued load failed, if any.
    ///
    /// The host calls this once per frame after [`Self::frame`] and may offer to
    /// restore [`crate::savegame::previous_save_path`].
    pub fn take_load_failure(&mut self) -> Option<PathBuf> {
        self.last_load_failure.take()
    }

    /// Folds any asset-name fallbacks taken while building this frame into diagnostics.
    ///
    /// Keeps the workaround (e.g. the `Picture/word_effect*` typo) visible in the same
    /// `1x ...` diagnostic stream every other note uses, instead of silently succeeding.
    fn drain_asset_fallbacks(&mut self) {
        for message in self.assets.take_fallbacks() {
            self.record_diagnostic(message);
        }
    }

    /// Multiplies each quad's tint by the `151` brightness multiplier.
    ///
    /// Only the map and the negative-numbered screen-layer pictures are affected
    /// (`screen_layers_only`): the retail engine resets SetDrawBright for the HUD. The
    /// transition and the flash are whole-screen overlays drawn after the scene, so they
    /// are *not* folded in here -- see [`Self::screen_overlays`]. Skipped while neutral so
    /// the common case stays a no-op.
    fn apply_screen_tint(&self, quads: &mut [SpriteQuad], screen_layers_only: bool) {
        let tint = self.screen_tint.rgb();
        if tint == [1.0, 1.0, 1.0] {
            return;
        }
        for quad in quads {
            if !screen_layers_only || quad.number < 0 {
                quad.tint[0] *= tint[0];
                quad.tint[1] *= tint[1];
                quad.tint[2] *= tint[2];
            }
        }
    }

    fn apply_screen_tint_paged(&self, quads: &mut [PagedSpriteQuad], screen_layers_only: bool) {
        let tint = self.screen_tint.rgb();
        if tint == [1.0, 1.0, 1.0] {
            return;
        }
        for entry in quads {
            if !screen_layers_only || entry.quad.number < 0 {
                entry.quad.tint[0] *= tint[0];
                entry.quad.tint[1] *= tint[1];
                entry.quad.tint[2] *= tint[2];
            }
        }
    }

    /// Switches to the map at `path` and starts its automatic pages.
    ///
    /// `130 Teleport` runs on the same VM, so the current map coroutines are stopped
    /// once the target map is read and parsed: leaving them alive would keep a previous
    /// map parallel events drawing into the new map, while a failed switch keeps them
    /// running. Engine events are session-wide and keep running.
    ///
    /// Picture layers deliberately survive the switch. WOLF's `130` changes the map,
    /// not the picture store: the new-game processing map draws its black overlay
    /// over the still-visible title art and erases both itself. Dropping the negative
    /// layers here made the title background vanish before that overlay was opaque,
    /// so the title flashed back during the fade.
    fn switch_map(&mut self, path: &str) -> Result<(), GameError> {
        let bytes = self.read(path)?;
        let map = Map::parse(&bytes).map_err(GameError::Format)?;
        self.runtime.stop_all(&mut self.vm);
        self.start_pages(&map, None);
        self.current_map_path = Some(path.to_owned());
        Ok(())
    }

    /// Start one event of a named map, collecting that map's other pages too.
    ///
    /// This is what a new game does once the title menu answers: it switches to
    /// SampleMapA and runs event 0, the opening story script. The event itself
    /// is skipped by the page collector so its coroutine is only started once.
    ///
    /// # Errors
    ///
    /// Fails when the map file is missing or malformed, or when the map has no
    /// event with that id.
    pub fn start_map_event_by_name(
        &mut self,
        map_name: &str,
        event_id: u32,
    ) -> Result<(), GameError> {
        self.start_engine_events();
        let name = if map_name.contains('.') {
            map_name.to_owned()
        } else {
            format!("MapData/{map_name}.mps")
        };
        let bytes = self.read(&name)?;
        let map = Map::parse(&bytes).map_err(GameError::Format)?;
        self.start_pages(&map, Some(event_id));
        self.current_map_path = Some(name.clone());
        if self.start_map_event(&map, event_id) {
            Ok(())
        } else {
            Err(GameError::MissingEvent(event_id))
        }
    }

    pub fn start_map_event(&mut self, map: &Map, event_id: u32) -> bool {
        let Some(event) = map.events.iter().find(|event| event.id == event_id) else {
            return false;
        };
        let Some(page) = event.pages.first() else {
            return false;
        };
        let program = Program::from_slots(event.id, &event.name, page.commands.clone());
        self.vm.start_program(Arc::new(program)).is_some()
    }

    fn read(&self, name: &str) -> Result<Vec<u8>, GameError> {
        let Some(relative) = relative_path(name) else {
            return Err(GameError::Io {
                path: PathBuf::from(name),
                source: std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "path escapes the game data root",
                ),
            });
        };
        let mut escaped = false;
        for (base, candidate) in self
            .overlays
            .iter()
            .rev()
            .map(|overlay| (overlay.as_path(), overlay.join(&relative)))
            .chain(std::iter::once((
                self.root.as_path(),
                self.root.join(&relative),
            )))
        {
            if !candidate.is_file() {
                continue;
            }
            match contained_file(base, &candidate) {
                Some(canonical) => {
                    return std::fs::read(&canonical).map_err(|source| GameError::Io {
                        path: canonical,
                        source,
                    });
                }
                None => escaped = true,
            }
        }
        let path = self.root.join(&relative);
        if escaped {
            return Err(GameError::Io {
                path,
                source: std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "path escapes the game data root",
                ),
            });
        }
        std::fs::read(&path).map_err(|source| GameError::Io { path, source })
    }

    /// Starts the title screen event.
    ///
    /// # Errors
    ///
    /// Fails when this build has no event 42.
    pub fn start_title(&mut self) -> Result<(), GameError> {
        self.clear_message_history();
        if self.start_event(TITLE_EVENT) {
            Ok(())
        } else {
            Err(GameError::MissingEvent(TITLE_EVENT))
        }
    }

    /// Queues an answer for the next choice prompt.
    pub fn reply(&mut self, reply: ChoiceReply) {
        self.replies.push_back(reply);
    }

    /// Highlighted option of the current choice prompt (0 when none is open).
    #[must_use]
    pub fn choice_cursor(&self) -> usize {
        self.choice_cursor
    }

    /// Original opcode 102 index for a visible choice row.
    ///
    /// [`show_choices`](Self) drops empty raw options, so the visible row number and
    /// the script's case id can differ. The VM maps a reply back with `index + 2`, so
    /// every reply path has to translate through this table first.
    fn choice_source_index(&self, visible: usize) -> usize {
        self.choices
            .as_ref()
            .and_then(|choices| choices.sources.get(visible).copied())
            .unwrap_or(visible)
    }

    /// Where the engine puts the current choice window, from system variables 3 (X) and
    /// 4 (Y).
    ///
    /// WOLF has no centred default: [`102`] paints its window at exactly these two
    /// numbers (docs/OPCODE_102.md). The title event sets them to (512, 1000), which is
    /// why the original title screen shows no menu box at all.
    #[must_use]
    pub fn choice_anchor(&self) -> (i32, i32) {
        (self.vm.vars.get_sys(3), self.vm.vars.get_sys(4))
    }

    /// Which option row contains a screen point, when the prompt is open and visible.
    ///
    /// The geometry is [`choice::layout_at_sized`], the same one the renderer draws, so a
    /// click lands on the row the player sees. The original drives every menu with the
    /// mouse - the title hint line literally reads 通过鼠标进行选择，点击进行确定和取消 -
    /// and this hit test is what makes a click mean the same thing in the port.
    #[must_use]
    pub fn choice_row_at(&self, x: i32, y: i32) -> Option<usize> {
        let choices = self.choices.as_ref()?;
        let (anchor_x, anchor_y) = self.choice_anchor();
        let layout = crate::choice::layout_at_sized_touch(
            &choices.options,
            self.choice_cursor,
            anchor_x,
            anchor_y,
            self.font_px(),
            self.choice_touch_layout,
            self.choice_bottom_limit_y(),
        )?;
        let (px, py) = (x as f32, y as f32);
        layout.lines.iter().position(|line| {
            px >= line[0] && px < line[0] + line[2] && py >= line[1] && py < line[1] + line[3]
        })
    }
    /// One system variable by index, for diagnostics and for the layout laws that read
    /// engine state directly (the choice window's margins, the cursor mode).
    #[must_use]
    pub fn sys(&self, index: usize) -> i32 {
        self.vm.vars.get_sys(index)
    }

    #[must_use]
    pub fn bgm_volume(&self) -> u32 {
        volume_word(self.sys(100))
    }

    #[must_use]
    pub fn se_volume(&self) -> u32 {
        volume_word(self.sys(102))
    }

    /// Current/max action points for the optional white HUD gauge.
    ///
    /// CE242 draws the "行动力 current/max" text picture in slot 230 from
    /// CDataBase 0:12:8/9. Returning `None` while that HUD picture is absent
    /// keeps the gauge off title/menu screens and out of save thumbnails. The
    /// Gauge values come from the action-point row, not the stamina cells 6/7:
    /// reading those makes the gauge appear full whenever the separate `精力` row
    /// is full.
    #[must_use]
    pub fn hud_action_points(&self) -> Option<(i32, i32)> {
        let hud = self.screen.get(HUD_ACTION_PICTURE)?;
        if hud.hidden || hud.opacity <= 0 || !hud.kind.is_text() {
            return None;
        }
        // A cover only hides the gauge when it really paints over the band the
        // gauge lives in. The retail black screen is drawn at y = 36, i.e.
        // BELOW the top bar, so it leaves the bar - and the gauge with it -
        // visible for the whole transition. Testing only whether slot -1 is alive
        // would swallow the top bar during every black screen.
        if self.hud_top_band_covered() {
            return None;
        }
        // The picture itself has to be CE242's readout, not merely slot 230. A
        // black-screen opening ("一个月前——") has no top bar, yet the slot can
        // still be live with unrelated text; drawing the gauge there produced the
        // orphan bar in `新游戏与妈妈交代阶段显示行动力条.png`.
        split_action_readout(&hud.text)?;
        let current = self.databases.num(crate::db::Container::CData, 0, 12, 8)?;
        let maximum = self.databases.num(crate::db::Container::CData, 0, 12, 9)?;
        (maximum > 0).then_some((current.clamp(0, maximum), maximum))
    }

    /// True when a cover picture actually paints over the top bar band.
    ///
    /// The gauge is host drawn on top of the picture layer, so it has to be
    /// hidden whenever the pixels underneath it are covered - but only then.
    /// The retail black screen sits at y = 36 and leaves the 0..36 band
    /// untouched (see [`HUD_TOP_BAND_HEIGHT`]), so the gauge stays visible
    /// through the transition exactly like the retail top bar does.
    fn hud_top_band_covered(&self) -> bool {
        HUD_COVER_SLOTS
            .iter()
            .any(|number| self.picture_covers_top_band(*number))
    }

    /// True when the cover picture in one slot reaches into the top band.
    ///
    /// The test is geometric on purpose: the cover's destination rectangle has
    /// to start above the band and reach below the screen origin. A cover
    /// that starts at the bottom of the band (the retail black screen at
    /// y = 36) leaves the bar alone.
    fn picture_covers_top_band(&self, number: i32) -> bool {
        let Some(picture) = self.screen.get(number) else {
            return false;
        };
        if picture.hidden || picture.opacity <= 0 {
            return false;
        }
        let (width, height) = self.picture_draw_size(picture);
        let rect = picture.destination(width, height);
        rect[1] < HUD_TOP_BAND_HEIGHT && rect[1] + rect[3] > 0.0
    }

    /// The size one picture draws, in logical pixels.
    ///
    /// A file picture draws its texture at its native size. The artwork may
    /// not be decoded yet on the picture's first frame, and the asset cache is
    /// the only reader available without `&mut self`; the canvas size is the
    /// conservative stand-in then, because every cover in this game is a
    /// full-screen picture either way.
    fn picture_draw_size(&self, picture: &crate::picture::Picture) -> (f32, f32) {
        if picture.kind.is_window() {
            if let Some((width, height)) = picture.window {
                return (width as f32, height as f32);
            }
        }
        if let Some(size) = self.assets.cached(&picture.file).map(|image| image.size()) {
            return (size.0 as f32, size.1 as f32);
        }
        (
            crate::picture::SCREEN_W as f32,
            crate::picture::SCREEN_H as f32,
        )
    }

    /// The bar rectangle that belongs with [`Self::hud_action_points`].
    #[must_use]
    pub const fn hud_action_bar_rect() -> [f32; 4] {
        HUD_ACTION_BAR
    }

    /// Current/max stamina, kept for callers that still show the retail row.
    #[must_use]
    pub fn hud_energy(&self) -> Option<(i32, i32)> {
        let hud = self.screen.get(240)?;
        if hud.hidden || hud.opacity <= 0 {
            return None;
        }
        let current = self.databases.num(crate::db::Container::CData, 0, 12, 6)?;
        let maximum = self.databases.num(crate::db::Container::CData, 0, 12, 7)?;
        (maximum > 0).then_some((current.clamp(0, maximum), maximum))
    }

    /// The engine's font size, from Sys8.
    ///
    /// WOLF shares one font size between 文章の表示, 選択肢 and ピクチャ text, and
    /// common event 48 writes Sys8 = 20 during its system-initialisation
    /// branch, so every text path must read it from the VM instead of hard-coding a size.
    /// A value outside 8..=64 falls back to crate::message::DEFAULT_FONT_PX: Sys8 is 0
    /// before event 48 runs, and a negative or absurd size would shred the layout.
    #[must_use]
    pub fn font_px(&self) -> f32 {
        let size = self.vm.vars.get_sys(8);
        if (8..=64).contains(&size) {
            size as f32
        } else {
            crate::message::DEFAULT_FONT_PX
        }
    }

    /// The message-window system variables, as the engine reads them.
    ///
    /// WOLF keeps message geometry in system variables 1, 2, 5, 6, 8, 9 and 10, and
    /// common event 63 initialises them on the engine behalf before every message. The
    /// wrap width comes from the frame picture that same event paints
    /// (message::FRAME_PICTURE), so the text laid out here and the frame drawn by the
    /// script agree on the box; when the frame is not up yet the screen edge is the bound.
    #[must_use]
    pub fn message_vars(&self) -> crate::message::Vars {
        let sys = |index: usize| self.vm.vars.get_sys(index);
        let (cursor_x, cursor_y) = (sys(5), sys(6));
        let cursor_offset = if cursor_x >= 0 && cursor_y >= 0 {
            Some((cursor_x as f32, cursor_y as f32))
        } else {
            None
        };
        // The frame is an ordinary window-type draw (common event 63, picture slot
        // 19500), so when it is live its own box decides the wrap width. The text
        // origin sits one inset inside the frame's left edge (Sys1 = frame.x + 32 in
        // the measured layout), and the same inset is reserved on the right; ending at
        // the frame's right edge made long rows touch the border.
        let width = self
            .screen
            .get(crate::message::FRAME_PICTURE)
            .and_then(|frame| {
                let (window_w, window_h) = frame.window?;
                if window_w <= 0 {
                    return None;
                }
                let rect = frame.destination(window_w as f32, window_h.max(0) as f32);
                let text_x = sys(1) as f32;
                let right_inset = (text_x - rect[0]).max(0.0);
                Some((rect[0] + rect[2] - text_x - right_inset).max(0.0))
            });
        crate::message::Vars {
            x: sys(1) as f32,
            y: sys(2) as f32,
            font_px: sys(8) as f32,
            chars_per_second: sys(9),
            preroll: sys(10),
            width,
            cursor_offset,
            screen_w: crate::picture::SCREEN_W as f32,
        }
    }

    /// Every message shown since the current title screen or save load, oldest first.
    ///
    /// The F4 overlay exposes this transcript. It is runtime-only: saves
    /// keep their retail layout, so a transcript never travels between sessions.
    #[must_use]
    pub fn message_history(&self) -> &[Message] {
        &self.history
    }

    /// Monotonic counter incremented whenever [`Self::message_history`] changes.
    #[must_use]
    pub fn transcript_revision(&self) -> u64 {
        self.transcript_revision
    }

    /// Ends the current scene's transcript, including when a load follows a message
    /// in the same frame. Equal lines are distinct message events.
    pub fn clear_message_history(&mut self) {
        if let Some(previous) = &mut self.previous_history {
            previous.extend(
                self.history
                    .drain(..)
                    .map(|message| message.text)
                    .filter(|text| !text.trim().is_empty()),
            );
            previous.drain(..previous.len().saturating_sub(HISTORY_LIMIT));
        } else {
            self.history.clear();
        }
        self.transcript_revision = self.transcript_revision.wrapping_add(1);
    }

    /// Drops prompts that belong to the coroutine a load is about to replace.
    ///
    /// A `220` load replaces every script coroutine. A message or choice opened by
    /// the previous scene can therefore outlive its waiter: it stays painted on screen,
    /// swallows input, and no script is left to close it. Clear the visible prompt state
    /// together with the message history at the start of a load.
    pub(crate) fn clear_transient_prompts(&mut self) {
        self.messages.clear();
        self.choices = None;
        self.choice_touch_layout = false;
        self.screen_tint_animating = false;
        self.balloon_body_changed = false;
        self.replies.clear();
        self.screen_tint = ScreenTint::default();
        self.screen_transition = ScreenTransition::default();
        self.choice_cursor = 0;
        self.frame_mouse_blocked = false;
        self.pending_mouse = 0;
        self.pending_mouse_age = 0;
        self.mouse_consumed_bits = 0;
    }

    /// Drops cached text-picture layouts and resets hit/miss counters.
    pub(crate) fn clear_text_cache(&mut self) {
        self.text_cache.borrow_mut().clear();
    }

    /// Drops any queued `130 Teleport` requests from the replaced session.
    pub(crate) fn clear_map_requests(&mut self) {
        self.map_requests.clear();
    }

    /// The newest 101 message, laid out with its inline styling.
    ///
    /// Colour escapes resolve through the SysDatabase palette the same way text
    /// pictures do; the plain [crate::message::layout] would drop the colour and
    /// outline escapes and fold every glyph into one Sys8-sized run.
    #[must_use]
    pub fn message_layout(&self) -> Option<crate::message::Layout> {
        let message = self.messages.last()?;
        let vars = self.message_vars();
        let colours = PictureColours {
            databases: &self.databases,
        };
        Some(crate::message::layout_styled(
            &message.text,
            &vars,
            message.frames,
            &colours,
        ))
    }

    /// The native message layout a front-end should actually paint.
    ///
    /// The shipped dialogue uses CE270 in its default picture mode: the body text
    /// is picture 36013, while the native `101` layer remains the input and pacing
    /// owner. Painting both layers put the same line in the centre of the screen
    /// and in the balloon. Return `None` only while CE270's body picture is really
    /// on screen with text; article mode and non-balloon messages keep the native
    /// glyphs. [`Self::message_layout`] stays available for diagnostics and tests.
    #[must_use]
    pub fn rendered_message_layout(&self) -> Option<crate::message::Layout> {
        if self.balloon_owns_message() {
            return None;
        }
        self.message_layout()
    }

    /// True while a live 101 message belongs to CE270's balloon presentation.
    ///
    /// CE269 stores its mode in common self slot 11: zero is picture mode (the
    /// shipped default), one is the native article mode. Picture mode must own the
    /// first frame of a line even before CE270 has created/moved 36000, otherwise
    /// the native 101 text and face appear alone for one or two frames. Article
    /// mode deliberately keeps the native layer.
    fn balloon_owns_message(&self) -> bool {
        // A save can carry a stale CE269 mode bit (or no CE269 bank at all) while
        // CE270 is demonstrably still painting 36013. Trusting only the mode bit
        // in that state re-exposes the native 19500 window and the oversized
        // 19502 face under the balloon. If the body picture is visible, the
        // balloon owns this message regardless of the stored mode flag.
        (self.balloon_picture_mode_enabled() || self.balloon_picture_text_is_visible())
            && self.balloon_visuals_active()
    }

    /// True while CE270 still owns any part of the message presentation.
    ///
    /// `messages` becomes empty as soon as the native 101 waiter is dismissed,
    /// but CE270 deliberately keeps its frame/body/name plate alive for a few
    /// frames while its close timer runs. Testing only the native message slot lets
    /// the full-width 19500 window and the 19502 face reappear during that hand-off.
    fn balloon_visuals_active(&self) -> bool {
        !self.messages.is_empty()
            || self.screen.iter().any(|picture| {
                (36_000..=36_014).contains(&picture.number)
                    && !picture.hidden
                    && picture.opacity > 0
            })
    }

    fn balloon_picture_mode_enabled(&self) -> bool {
        if let Some(bank) = self.vm.vars.common_self.get(&269) {
            return bank.get(11) == 0;
        }
        // Saves/tests that never ran the engine initialiser can still expose the
        // picture-mode body slot. Its presence is enough to identify the layer.
        self.screen
            .get(BALLOON_BODY_TEXT_PICTURE)
            .is_some_and(|body| body.kind.is_text())
    }

    /// True only while the speaker-name picture is visible and names someone.
    ///
    /// The name plate is assembled from a base window and four decorative
    /// corners; the script animates those slots separately. Looking at any one
    /// corner therefore leaves a grey empty pill after the name has faded or
    /// when a narration line never supplied one.
    fn balloon_nameplate_active(&self) -> bool {
        let Some(name) = self.screen.get(BALLOON_NAME_TEXT_PICTURE) else {
            return false;
        };
        if name.hidden || name.opacity <= 0 || !name.kind.is_text() {
            return false;
        }
        let stripped = wolf_format::messagetext::strip(&name.text);
        !stripped.trim().is_empty()
    }

    fn balloon_picture_text_is_visible(&self) -> bool {
        let Some(picture) = self.screen.get(BALLOON_BODY_TEXT_PICTURE) else {
            return false;
        };
        if picture.hidden
            || picture.opacity <= 0
            || !picture.kind.is_text()
            || picture.text.is_empty()
        {
            return false;
        }
        self.screen
            .picture_rect(BALLOON_BODY_TEXT_PICTURE, |_| None)
            .is_some_and(crate::picture::on_screen)
    }

    /// Rendered rectangle of CE270's balloon frame for multi-line bodies.
    ///
    /// Data 26's `[固定モード]サイズH = 60` is the one-line size. A three-line body
    /// measures 69 px at the message pitch plus 10 px padding, so the retail frame is
    /// 79–80 px tall and keeps its bottom edge fixed. Leaving the frame at 60 puts the
    /// body text on top of a too-short bubble and clips the last row at y = 576.
    ///
    /// This is a render-only override: the script-owned Picture keeps its original
    /// height and position, so two draw calls are idempotent and saving during a
    /// balloon cannot persist the adjusted geometry.
    fn balloon_frame_render_rect(&self) -> Option<[f32; 4]> {
        let frame = self.screen.get(BALLOON_FRAME_PICTURE)?;
        // CE270 draws 36000 with the 0x1000 centre anchor; anything else is not the
        // shipped balloon and must keep its own geometry.
        if frame.anchor != 1 {
            return None;
        }
        let (width, current_height) = frame.window?;
        let height = self.balloon_frame_target_height()?;
        if height == current_height {
            return None;
        }
        let bottom = frame.y + current_height / 2;
        let y = bottom - height / 2;
        Some(frame.destination_with_origin(frame.x, y, width as f32, height as f32))
    }

    /// True while this balloon sentence associates a speaker face.
    ///
    /// CE270 installs the face file on the frame the body text appears, but
    /// ramps its opacity in over the next few frames. Waiting for opacity > 0
    /// kept the bubble at the 60 px no-face height for those frames, then
    /// jumped it to 107 px and shifted the text upward. The file is the stable
    /// signal that the sentence has a portrait; opacity only controls the fade.
    fn balloon_has_face(&self) -> bool {
        self.screen
            .get(BALLOON_FACE_PICTURE)
            .is_some_and(|face| !face.hidden && !face.file.is_empty())
    }

    fn balloon_frame_target_height(&self) -> Option<i32> {
        let body = self.screen.get(BALLOON_BODY_TEXT_PICTURE)?;
        if body.hidden || body.opacity <= 0 || body.text.is_empty() {
            return None;
        }
        let min_height = if self.balloon_has_face() {
            BALLOON_FACE_FRAME_MIN_HEIGHT
        } else {
            BALLOON_FRAME_MIN_HEIGHT
        };
        let body_height = body.text_size.map_or(0.0, |(_, height)| height as f32);
        Some(
            (body_height + BALLOON_FRAME_PADDING + BALLOON_BODY_TEXT_FRAME_EXTRA)
                .max(min_height as f32)
                .ceil() as i32,
        )
    }

    /// How far the balloon frame grew above its one-line height this frame.
    fn balloon_frame_growth(&self) -> f32 {
        if !self.balloon_picture_text_is_visible() {
            return 0.0;
        }
        let Some(frame) = self.screen.get(BALLOON_FRAME_PICTURE) else {
            return 0.0;
        };
        let current = frame
            .window
            .map_or(BALLOON_FRAME_MIN_HEIGHT, |(_, height)| height);
        self.balloon_frame_target_height()
            .map_or(0.0, |target| (target - current).max(0) as f32)
    }

    /// Preselects an option of the current choice prompt.
    ///
    /// Headless captures use this together with [`Self::auto_choice`] to take a
    /// specific branch without a keyboard.
    /// Every text picture, laid out into one quad per style run.
    ///
    /// A `150` text picture carries its own display markup and the HUD depends on all
    /// of it: the top bar writes `18:30` at 24 px beside `周一` at 18 px, the money
    /// counter right-aligns against x = 1015, and 877 pictures ask for the `\E` outline.
    /// [`crate::atlas::texts`] paints one default-sized quad per picture and cannot
    /// reproduce any of that; this is the markup-aware path the renderer uses.
    #[must_use]
    pub fn text_quads(&self) -> Vec<crate::atlas::TextQuad> {
        let cells = PictureCells {
            databases: &self.databases,
        };
        let colours = PictureColours {
            databases: &self.databases,
        };
        // The cache lives behind a RefCell so this stays `&self`; every caller and test
        // borrows the game immutably and must keep working.
        let mut cache = self.text_cache.borrow_mut();
        let font_gen = self.text_font_gen;
        let mut quads = Vec::new();
        let mut seen: HashSet<i32> = HashSet::new();
        for picture in self.screen.iter() {
            if !picture.kind.is_text() || picture.hidden || picture.text.is_empty() {
                continue;
            }
            // Inline-image meters (CE277 alertness grid, H scene progression) are rendered
            // as crisp texture SpriteQuads in Atlas::sprites_with_panel_rect_excluding.
            // Skip them here so they do not produce font-based character TextQuads.
            if crate::textpic::is_inline_image_only(&picture.text) {
                continue;
            }
            // The same prologue slot can hold unrelated narration. Do not let it
            // reach the ordinary text pass either; only a real CE242 readout is
            // routed through the label/value split below.
            if picture.number == HUD_ACTION_PICTURE && split_action_readout(&picture.text).is_none()
            {
                continue;
            }
            let override_text = self.save_slot_text_override(picture.number);
            let text = override_text.as_deref().unwrap_or(&picture.text);
            let owner_event = self.screen.get(picture.number).and_then(|p| p.owner_event);
            let vars = PictureVars {
                vars: &self.vm.vars,
                owner_event,
            };
            let ctx = crate::textpic::Ctx {
                vars: &vars,
                cells: &cells,
                colours: &colours,
                default_font_px: self.font_px(),
                base_font_px: self.text_base_font_px,
            };
            // Text pictures obey the same `290` positional effects as sprites. CE95, the
            // settings-screen renderer, draws all ten row labels at one base (x,y) and
            // separates them purely with a `290` type-2 coordinate shift per row; ignoring
            // the shift stacks every row on top of the first.
            let (dx, dy) = picture.effect_offset();
            let x = picture.x as f32 + dx;
            let y = picture.y as f32 + dy;
            // The native menu blocks in the 12xxx range carry 0x3000 with a dummy
            // x=1001 and centre their ink on the panel. Ordinary top-right text
            // (the HUD clock and money counter) still uses the plain anchor.
            let centred_in_ui = Self::uses_regular_ui_text(picture.number) && picture.anchor == 3;
            // Inside the native menu block the save-slot labels carry 0x3000 with
            // a dummy x=1001 and centre their ink on the 928 px panel's middle at
            // 512. In ordinary pixels 0x3000 remains a top-right anchor, which the
            // HUD clock and money counter rely on.
            let layout_anchor = if centred_in_ui { 0x83 } else { picture.anchor };
            let x = if centred_in_ui {
                SCREEN_W as f32 * 0.5
            } else {
                x
            };
            // The balloon frame grows upward from a fixed bottom, and both its body
            // text and its speaker name move up by exactly that growth. Fold the lift
            // into the position before it reaches `TextQuadKey`: otherwise a name that
            // first appeared beside a one-line body keeps its old y in the cache when
            // the streaming body wraps to a second or third line.
            let balloon_lift = if picture.number == BALLOON_BODY_TEXT_PICTURE
                || picture.number == BALLOON_NAME_TEXT_PICTURE
            {
                self.balloon_frame_growth()
            } else {
                0.0
            };
            let y = y - balloon_lift;
            let alpha = picture.alpha();
            // The variable-derived text rides inside the fingerprint; the rest of the
            // shape of the quad list comes from the base position, anchor, alpha and the
            // font generation.
            let key = TextQuadKey {
                fingerprint: crate::textpic::fingerprint(text, &ctx),
                x_bits: x.to_bits(),
                y_bits: y.to_bits(),
                anchor: picture.anchor,
                alpha_bits: alpha.to_bits(),
                font_gen,
            };
            seen.insert(picture.number);
            // Clone the cached quads out before touching the counter, so the borrow of
            // `cache.pictures` has ended by the time `cache.hits` is written.
            let reused = cache
                .pictures
                .get(&picture.number)
                .filter(|entry| entry.key == key)
                .map(|entry| entry.quads.clone());
            let cached = if let Some(cached) = reused {
                cache.hits += 1;
                cached
            } else {
                let built = self.build_text_picture(
                    picture,
                    text,
                    x,
                    y,
                    layout_anchor,
                    alpha,
                    Self::uses_regular_ui_text(picture.number),
                    &ctx,
                );
                cache.misses += 1;
                cache.pictures.insert(
                    picture.number,
                    CachedTextQuads {
                        key,
                        quads: built.clone(),
                    },
                );
                built
            };
            quads.extend(cached);
        }
        // Forget pictures that are no longer visible; their memory is not reused until
        // they come back, and holding every number forever would leak across a long run.
        cache.pictures.retain(|number, _| seen.contains(number));
        quads
    }

    /// Native menu text in the 12xxx range uses the regular face and its own
    /// baseline calibration. This is a font/layout choice, not a coordinate scale.
    fn uses_regular_ui_text(number: i32) -> bool {
        (12_000..13_000).contains(&number)
    }

    /// Lays one text picture out into its quad list; the cache calls it on a miss.
    #[allow(clippy::too_many_arguments)]
    fn build_text_picture(
        &self,
        picture: &crate::picture::Picture,
        text: &str,
        x: f32,
        y: f32,
        anchor: u8,
        alpha: f32,
        regular_ui: bool,
        ctx: &crate::textpic::Ctx<'_>,
    ) -> Vec<crate::atlas::TextQuad> {
        // Retail draws the HUD with a Japanese (CJK) face whose ASCII space is a full
        // half-em (16 px at 32 px). The named Windows family this build uses
        // (Microsoft YaHei UI Bold) has a much narrower 0.298 em space, so every
        // space-bearing HUD block - the top-right 同居 / 1天 block is the clearest
        // case - measures 9-10 px narrow and its right anchor pushes the whole block
        // that far right. Use the retail 0.5 em space for plain-pixel (UI scale 1)
        // text. Save-grid rows (12xxx slots) keep the real face advance:
        // "データ 1" matches the screenshot only with it.
        let metrics = self.font_metrics.as_ref();
        let advance = |ch: char, px: f32| -> f32 {
            if !regular_ui && ch == ' ' {
                px * 0.5
            } else if let Some(metrics) = metrics {
                metrics.advance(ch, px)
            } else {
                crate::choice::advance_at(ch, px)
            }
        };
        // The balloon frame grows upward from a fixed bottom. Its body text is
        // anchored to the top of that frame, so when a multi-line message makes it
        // taller the text must move up by exactly the growth; otherwise the last row
        // sits on the bottom edge and is clipped. `text_quads` has already folded that
        // lift into `y` (and into the text-cache key), so only the nameplate's ink
        // offset remains here.
        let balloon = picture.number == BALLOON_BODY_TEXT_PICTURE;
        let nameplate = picture.number == BALLOON_NAME_TEXT_PICTURE;
        let x = x + if balloon {
            BALLOON_BODY_TEXT_X_OFFSET
        } else {
            0.0
        };
        let y = y + if nameplate {
            BALLOON_NAME_TEXT_Y_OFFSET
        } else if balloon {
            BALLOON_BODY_TEXT_Y_OFFSET
        } else {
            0.0
        };
        let action_readout = if picture.number == HUD_ACTION_PICTURE {
            split_action_readout(text)
        } else {
            None
        };
        let runs = if let Some((label, value)) = action_readout {
            // Keep the retail "行动力 current/max" text but reserve the middle
            // for the host-drawn gauge: 行动力 [bar] 60/65.
            let mut runs =
                crate::textpic::layout_with(&label, HUD_ACTION_LABEL_X, y, anchor, ctx, &advance);
            // Right-anchor the value at its reserved column. The label/bar stay
            // left-aligned, but `8/40`, `70/75` and `100/120` must all finish at the
            // same x so a wider reading never drifts into the `精力` row at 760.
            runs.extend(crate::textpic::layout_with(
                &value,
                HUD_ACTION_VALUE_X,
                y,
                3,
                ctx,
                &advance,
            ));
            runs
        } else if balloon {
            crate::textpic::layout_message_with(text, x, y, anchor, ctx, &advance)
        } else {
            crate::textpic::layout_with(text, x, y, anchor, ctx, &advance)
        };
        let mut quads = Vec::new();
        for run in runs {
            if run.text.is_empty() {
                continue;
            }
            // A [textpic::Run] is a 1.3 em line box; glyphon puts the ink in the middle
            // of it, while WOLF anchors the ink near the picture y. Lift the quad by the
            // half-leading so the two agree (see textpic::TEXT_TOP_NUDGE_RATIO).
            // Plain-pixel text pictures (the HUD, message window) sit four pixels lower
            // in the retail build than the half-leading lift alone predicts; save-grid
            // rows (12xxx slots) are already calibrated without this.
            let top = run.y - run.font_px * crate::textpic::TEXT_TOP_NUDGE_RATIO
                + if regular_ui {
                    0.0
                } else {
                    crate::textpic::PLAIN_TEXT_TOP_OFFSET
                };
            // Split HUD runs at ASCII spaces and place every visible span explicitly.
            // The renderer shapes a span with the real face, whose space is narrower than
            // the retail half-em the layout above used; drawing the space would slide the
            // glyphs after it left by that difference. Whitespace spans are dropped, so
            // each glyph lands exactly where the layout put it.
            let segments: Vec<(String, f32, f32)> = if !regular_ui && run.text.contains(' ') {
                let mut out: Vec<(String, f32, f32)> = Vec::new();
                let mut text = String::new();
                let mut span_x = run.x;
                let mut cursor = run.x;
                for ch in run.text.chars() {
                    let advance_px = advance(ch, run.font_px);
                    if ch == ' ' {
                        if !text.is_empty() {
                            let width: f32 = text.chars().map(|c| advance(c, run.font_px)).sum();
                            out.push((std::mem::take(&mut text), span_x, width));
                        }
                        cursor += advance_px;
                        span_x = cursor;
                    } else {
                        if text.is_empty() {
                            span_x = cursor;
                        }
                        text.push(ch);
                        cursor += advance_px;
                    }
                }
                if !text.is_empty() {
                    let width: f32 = text.chars().map(|c| advance(c, run.font_px)).sum();
                    out.push((text, span_x, width));
                }
                out
            } else {
                vec![(run.text.clone(), run.x, run.width)]
            };
            for (text, span_x, span_w) in segments {
                // The box only has to be wide enough that the glyph pass never re-wraps
                // what the layout already broke; one extra em of slack covers the shaped
                // advance being a few percent off the half-em rule.
                let width = span_w + run.font_px;
                let dst = [
                    span_x,
                    top,
                    width.max(1.0),
                    run.font_px * crate::textpic::DEFAULT_LINE_PITCH_RATIO,
                ];
                // The balloon library keeps its controls parked far off screen;
                // shaping and drawing them costs time and cannot reach a pixel.
                if !crate::picture::on_screen(dst) {
                    continue;
                }
                quads.push(crate::atlas::TextQuad {
                    number: picture.number,
                    text,
                    rect: [
                        span_x,
                        top,
                        width.max(1.0),
                        run.font_px * crate::textpic::DEFAULT_LINE_PITCH_RATIO,
                    ],
                    alpha,
                    font_px: run.font_px,
                    colour: crate::textpic::rgb(ctx, run.colour).unwrap_or([255, 255, 255]),
                    outline: run.outline,
                    // Save-grid rows (12xxx data/time/name slots) match the retail
                    // screenshots with the regular face; plain-pixel text uses the
                    // Game.dat bold face, without which cosmic-text borrows digits from
                    // Segoe UI Symbol and draws them ~12% too narrow.
                    weight: if regular_ui { 400 } else { 700 },
                });
            }
        }
        quads
    }

    /// How the text layout cache is doing: hit/miss counters and resident picture count.
    #[must_use]
    pub fn text_cache_stats(&self) -> TextCacheStats {
        let cache = self.text_cache.borrow();
        TextCacheStats {
            hits: cache.hits,
            misses: cache.misses,
            pictures: cache.pictures.len(),
        }
    }

    /// Read-only progress snapshot for the statistics overlay.
    #[must_use]
    pub fn play_stats(&self) -> crate::achievements::PlayStats {
        crate::achievements::PlayStats::from_vars(&self.vm.vars)
    }

    /// Local milestones computed from the current variable bank.
    #[must_use]
    pub fn milestones(&self) -> Vec<crate::achievements::Milestone> {
        crate::achievements::milestones(&self.play_stats())
    }

    /// Loads a WOLF save file: normal variables, the choice anchor and the whole picture
    /// layer. The script state is deliberately left alone - `220` load is driven by the
    /// save-menu coroutine, which keeps running after the load and is what restarts the
    /// map; a bare capture only needs the screen and the variables.
    pub fn load_save(&mut self, path: &Path) -> Result<crate::savegame::LoadedSave, String> {
        let result = crate::savegame::load_into(self, path);
        if result.is_ok() {
            self.last_load_failure = None;
        } else {
            self.last_load_failure = Some(path.to_path_buf());
        }
        result
    }

    /// Rebuilds the map runtime after Self::load_save on a bare load path.
    ///
    /// The retail 220 load is driven by the still-running save-menu coroutine, which
    /// queues a map change; a CLI load has no such coroutine. SavePart1 carries the
    /// map snapshot (width, height, chip and the event-object table), so the map can
    /// be identified without a name field: the one .mps whose dimensions and event-id
    /// set match the save is the room the player saved in. Starting its pages installs
    /// the tile layer and the HUD/click pages, which is what the retail engine shows on
    /// the first frame after a load.
    ///
    /// Returns the map name (no extension) so the CLI can print what it resumed.
    pub fn resume_loaded_map(&mut self) -> Result<String, String> {
        let Some(save) = self.base_save.as_ref() else {
            return Err("no loaded save to resume the map from".to_owned());
        };
        let width = save.part1.map_width;
        let height = save.part1.map_height;
        if width == 0 || height == 0 {
            return Err("the save carries no map snapshot".to_owned());
        }
        let object_ids: Vec<u32> = save
            .part1
            .objects
            .iter()
            .map(|object| object.var1)
            .collect();
        if object_ids.is_empty() {
            return Err("the save carries no map event objects".to_owned());
        }

        let map_dir = self.root.join("MapData");
        // A mod that overrides a map ships another `MapData/<name>.mps` in its
        // overlay. Each map name is one candidate: the first overlay that carries it
        // shadows the lower layers, exactly like `Game::read` and the asset lookup.
        // Without the dedupe both copies look like two matching maps, the resume
        // fails as ambiguous, and `resume_loaded_map_with_fallback` reinstalls the
        // home map through `start_pages` -- replaying the opening autorun on the way.
        let mut names: Vec<(String, PathBuf)> = Vec::new();
        let mut seen: Vec<String> = Vec::new();
        for dir in self
            .overlays
            .iter()
            .rev()
            .map(|overlay| overlay.join("MapData"))
            .chain(std::iter::once(map_dir.clone()))
        {
            let Ok(entries) = std::fs::read_dir(&dir) else {
                continue;
            };
            let mut found: Vec<(String, PathBuf)> = entries
                .filter_map(|entry| entry.ok())
                .map(|entry| entry.path())
                .filter(|path| {
                    path.is_file()
                        && path
                            .extension()
                            .and_then(|extension| extension.to_str())
                            .is_some_and(|extension| extension.eq_ignore_ascii_case("mps"))
                })
                .filter_map(|path| {
                    let stem = path.file_stem().and_then(|stem| stem.to_str())?;
                    Some((stem.to_owned(), path))
                })
                .collect();
            found.sort();
            for (stem, path) in found {
                let key = stem.to_ascii_lowercase();
                if seen.contains(&key) {
                    continue;
                }
                seen.push(key);
                names.push((stem, path));
            }
        }
        if names.is_empty() {
            return Err(format!("cannot list {}: no .mps files", map_dir.display()));
        }
        names.sort();

        let mut matches: Vec<(String, Map)> = Vec::new();
        for (name, path) in names {
            let bytes = match std::fs::read(&path) {
                Ok(bytes) => bytes,
                Err(_) => continue,
            };
            let map = match Map::parse(&bytes) {
                Ok(map) => map,
                Err(_) => continue,
            };
            if map.width != width || map.height != height || map.events.len() != object_ids.len() {
                continue;
            }
            let same_objects = object_ids
                .iter()
                .all(|id| map.events.iter().any(|event| event.id == *id));
            if !same_objects {
                continue;
            }
            matches.push((name, map));
        }
        match matches.len() {
            0 => Err(format!(
                "no .mps in {} matches the saved map snapshot ({width}x{height}, {} event(s))",
                map_dir.display(),
                object_ids.len()
            )),
            1 => {
                let (name, map) = matches.remove(0);
                self.start_engine_events();
                self.start_pages_loaded(&map);
                // The map settings table keys the scenery background by the path
                // *with* its extension - `MapData/SampleMapA.mps` - so the
                // restored path has to carry it too, or the loaded room loses
                // its background layer that a normal `130` teleport keeps.
                self.current_map_path = Some(map_data_path(&name));
                Ok(name)
            }
            count => Err(format!(
                "the saved map snapshot ({width}x{height}, {} event(s)) matches {count} maps",
                object_ids.len()
            )),
        }
    }

    /// Resumes the saved map, falling back to the home map when the snapshot
    /// cannot be matched.
    ///
    /// `220 SaveLoad` has already replaced the picture layer and variables by
    /// the time this runs. Returning an error without installing any map would
    /// leave a painted room with zero live map events, so every click would be
    /// ignored (a soft lock). The save snapshot normally identifies SampleMapA,
    /// and that map is also the only persistent gameplay room in this title.
    pub fn resume_loaded_map_with_fallback(&mut self) -> Result<String, String> {
        let result = match self.resume_loaded_map() {
            Ok(name) => Ok(name),
            Err(err) => match self.switch_map("MapData/SampleMapA.mps") {
                Ok(()) => {
                    self.record_diagnostic(format!(
                        "220 SaveLoad: map resume failed ({err}); using SampleMapA"
                    ));
                    Ok("SampleMapA".to_owned())
                }
                Err(fallback) => {
                    let message = format!("{err}; fallback to SampleMapA failed: {fallback}");
                    self.record_diagnostic(message.clone());
                    Err(message)
                }
            },
        };
        if result.is_ok() {
            self.scene_epoch = self.scene_epoch.saturating_add(1);
        }
        result
    }

    /// Stops the title/save-menu call chain that requested a successful `220` load.
    ///
    /// A load is not a submenu that returns: the loaded save replaces the running
    /// session, and WOLF does not keep the load screen alive after it. This port
    /// drives `220` from CE131, so without an explicit retirement the grid would
    /// stay blocked in its poll loop forever and keep claiming the pointer.
    fn retire_load_ui_chain(&mut self) {
        // 95/132 are the settings screens; they are part of the same UI family and
        // must not survive a load either. 14 dispatches the menu, 131 is the grid,
        // and 42/BOOT_EVENT are the two ways the title chain can start.
        let doomed: Vec<u32> = self
            .vm
            .instances()
            .iter()
            .filter(|instance| {
                matches!(
                    instance.event,
                    BOOT_EVENT | TITLE_EVENT | 14 | 95 | 131 | 132
                )
            })
            .map(|instance| instance.id)
            .collect();
        for id in doomed {
            self.vm.stop_instance(id);
        }
    }

    pub fn set_choice_cursor(&mut self, index: usize) {
        self.choice_cursor = index;
    }

    /// Activates the map event under the pointer (WOLF trigger 0, `ActionKey`).
    ///
    /// The shipped game has no walking player: it is a fixed-screen point-and-click
    /// UI. This is the missing input bridge that lets a fresh left click (or the
    /// confirm key while the pointer hovers the map) run the trigger-0 page under
    /// that screen point - the save button, the day menu, the deep-night end prompt
    /// and the sister's click handlers all live only in map events.
    ///
    /// Gating, measured against the shipped map:
    /// * only a fresh press counts; hovering alone never activates;
    /// * a visible message or an open opcode-102 choice owns the press, so the same
    ///   click cannot both advance a conversation and open a map event;
    /// * the event's own activation conditions still select the page, and a page
    ///   that is already running is not restarted (`MapRuntime::action_key_at`).
    ///
    /// Deep-night interaction mode (`v100 != 0`) is script-owned: its parallel
    /// pages poll the mouse through picture hit boxes (op124/op123). The map's
    /// daytime trigger-0 rectangles (ev1..ev4) can still be selected in some
    /// state combinations, so the generic fallback below stays disabled in that
    /// mode. Picture-owned controls and event 35 return before reaching it and
    /// keep working; see `tests/m3_map_click.rs` for the measured points.
    fn handle_action_key_input(&mut self) -> bool {
        if !self.messages.is_empty() || self.choices.is_some() {
            return false;
        }
        // A save/load grid (CE131), the menu dispatcher (CE14) or the settings screen
        // (CE132/CE95) owns the pointer. Without this gate a click on a grid row also
        // reaches the map event under it: clicking save slot 3 opened the sister's
        // dialogue from the room behind the grid, and the write never happened.
        if self.vm.instances().iter().any(|instance| {
            instance.program.self_base == wolf_vm::program::COMMON_SELF_BASE
                && matches!(instance.event, 14 | 95 | 131 | 132)
        }) {
            return false;
        }
        let fresh_click = self.mouse_buttons & 1 != 0 && self.previous_mouse_buttons & 1 == 0;
        let fresh_ok = self.key_bits & !self.previous_keys & crate::key::OK != 0;
        if !fresh_click && !fresh_ok {
            return false;
        }
        let [x, y] = self.mouse;
        if x < 0
            || y < 0
            || x >= crate::picture::SCREEN_W as i32
            || y >= crate::picture::SCREEN_H as i32
        {
            return false;
        }
        // CE303's grid owns the screen while it waits on its final cancel poll.
        // A blank click leaves the album; a click on a thumbnail is left for the
        // script's own `124`/`123` pair, and nothing may fall through to the room
        // behind the full-screen overlay.
        if self.album_grid_active() {
            if fresh_click && !self.album_thumbnail_at(x, y) {
                self.inject_key_and_consume_click(crate::key::CANCEL);
            }
            return false;
        }
        // Dialogue/transition scenes: the quick icons and side drawers stay inert
        // even in the one-frame gap where `messages` is empty.
        if self.story_input_locked() {
            return false;
        }
        // In touch mode, hover-leave auto-retract is disabled; tapping outside an
        // open side panel's visible ink (and not on a side-panel handle) closes
        // the panel and consumes the tap so it never clicks through to the scene.
        if self.touch_mode && fresh_click {
            let status_open = self.side_panel_is_open(320);
            let item_open = self.side_panel_is_open(2300);
            if status_open || item_open {
                if self.try_side_panel_handle(x, y) {
                    return false;
                }
                let panel = if status_open { 320 } else { 2300 };
                let inside = self.picture_ink_rect(panel).is_some_and(|rect| {
                    let px = x as f32;
                    let py = y as f32;
                    px >= rect[0]
                        && px < rect[0] + rect[2]
                        && py >= rect[1]
                        && py < rect[1] + rect[3]
                });
                if !inside {
                    if status_open {
                        self.start_panel_event(238, 0);
                    }
                    if item_open {
                        self.start_panel_event(239, 0);
                    }
                    self.side_panel_retract_frames = 0;
                    self.side_panel_retract_armed = false;
                    self.mouse_consumed_bits |= crate::key::OK;
                    return true;
                }
            }
        }
        let governed = self.picture_governed_action_events();
        if let Some(event) = self.picture_action_event_at(x, y) {
            // Event 35's visible album icon is owned by its own Parallel page:
            // op124 hover(-7) followed by op123 decide. Starting the empty
            // ActionKey page here stopped that poller and ate the click edge,
            // which made the icon appear unresponsive for a frame or two.
            // Leave the edge for the running script to read.
            if event == 35 {
                return false;
            }
            // The visible icon owns the press even when its page condition is not
            // active: falling through would revive a tile rectangle or hit
            // an unrelated hotspot behind the icon.
            self.mouse_consumed_bits |= crate::key::OK;
            let mut started = self.runtime.action_key_event(&mut self.vm, event);
            if started.is_none() && matches!(event, 5 | 21 | 22 | 28) {
                // The visible night icons outlive the interaction-mode variable the
                // submenu rewrites (v100/深夜1). Every other page gate keeps its
                // script meaning; event 35 (album) is driven by its parallel page.
                started = self
                    .runtime
                    .action_key_event_ignoring_interaction_mode(&mut self.vm, event);
            }
            if let Some(id) = started {
                self.last_action_event = Some(id);
            }
            return false;
        }
        if self.try_side_panel_handle(x, y) {
            return false;
        }
        if let Some(event) = self.sister_body_action_event_at(x, y) {
            if let Some(id) = self.runtime.action_key_event(&mut self.vm, event) {
                self.last_action_event = Some(id);
                self.mouse_consumed_bits |= crate::key::OK;
                return false;
            }
        }
        // Sys100 (`深夜1`) is the interaction-mode switch. While it is non-zero,
        // the deep-night pages own input through their picture/script handlers;
        // the map's daytime trigger-0 rectangles (ev1..ev4) can still match, so
        // this generic fallback must stay dormant. Event 35, the mapped icons and
        // the sister hit test above remain reachable in this mode.
        if self.vm.vars.get(100) == 0 {
            if let Some(id) = self
                .runtime
                .action_key_at_excluding(&mut self.vm, x, y, &governed)
            {
                self.last_action_event = Some(id);
                self.mouse_consumed_bits |= crate::key::OK;
            }
        }
        false
    }

    /// Opens/closes either parked side panel from its visible right-edge handle.
    ///
    /// The original map pages use invisible 48x96 tile rectangles for these panels;
    /// the art itself exposes a triangle at the right edge of each 330x576 canvas.
    /// A click on that triangle is the whole affordance the player sees, and the two
    /// drawers are mutually exclusive. The status page has a dead `v15 == 99` gate,
    /// so its direct CE238 fallback remains necessary.
    fn try_side_panel_handle(&mut self, x: i32, y: i32) -> bool {
        let status = self.side_panel_handle_hit(320, "Picture/status01.png", STATUS_HANDLE_Y, x, y);
        let item = self.side_panel_handle_hit(2300, "Picture/itemlist.png", ITEM_HANDLE_Y, x, y);
        if !status && !item {
            return false;
        }

        // The visible handle owns the press even if the script gate is dead.
        self.mouse_consumed_bits |= crate::key::OK;
        self.side_panel_retract_frames = 0;
        self.side_panel_retract_armed = false;
        if status {
            let open = self.side_panel_is_open(320);
            if open {
                self.start_panel_event(238, 0);
            } else {
                // Only start the opposite drawer's close animation when it is
                // actually on screen. Replaying a hide event for an already
                // parked panel made the left strip redraw every time the other
                // handle was clicked, which looked like a one-frame flicker.
                if self.side_panel_is_engaged(2300) {
                    self.start_panel_event(239, 0);
                }
                if let Some(id) = self.runtime.action_key_event(&mut self.vm, 10) {
                    self.last_action_event = Some(id);
                } else {
                    self.start_panel_event(238, 1);
                    self.last_action_event = Some(10);
                }
            }
        } else {
            let open = self.side_panel_is_open(2300);
            if open {
                self.start_panel_event(239, 0);
            } else {
                if self.side_panel_is_engaged(320) {
                    self.start_panel_event(238, 0);
                }
                if let Some(id) = self.runtime.action_key_event(&mut self.vm, 7) {
                    self.last_action_event = Some(id);
                } else {
                    self.start_panel_event(239, 1);
                    self.last_action_event = Some(7);
                }
            }
        }
        true
    }

    fn side_panel_handle_hit(
        &mut self,
        slot: i32,
        file: &str,
        band: (f32, f32),
        x: i32,
        y: i32,
    ) -> bool {
        let Some(picture) = self.screen.get(slot) else {
            return false;
        };
        if picture.hidden
            || picture.opacity <= 0
            || picture.file != file
            || !(-306..=1).contains(&picture.x)
        {
            return false;
        }
        let screen = &self.screen;
        let assets = &mut self.assets;
        let Some(rect) = screen.picture_rect(slot, |name| assets.texture_size(name)) else {
            return false;
        };
        let px = x as f32;
        let py = y as f32;
        let (left, right, y_pad) = if self.touch_mode {
            let left = (rect[0] + rect[2] - 64.0).max(0.0);
            let right = (rect[0] + rect[2] + 2.0).max(64.0);
            (left, right, 20.0)
        } else {
            (
                rect[0] + rect[2] - SIDE_PANEL_HANDLE_RIGHT,
                rect[0] + rect[2] + 2.0,
                0.0,
            )
        };
        px >= left && px < right && py >= rect[1] + band.0 - y_pad && py < rect[1] + band.1 + y_pad
    }

    fn side_panel_blocked(&self) -> bool {
        !self.messages.is_empty()
            || self.choices.is_some()
            || self.save_grid_active()
            || self.story_input_locked()
            || self.vm.instances().iter().any(|instance| {
                instance.program.self_base == wolf_vm::program::COMMON_SELF_BASE
                    && matches!(instance.event, 14 | 95 | 131 | 132)
            })
    }

    fn side_panel_is_open(&self, slot: i32) -> bool {
        self.screen
            .get(slot)
            .is_some_and(|picture| !picture.hidden && picture.opacity > 0 && picture.x > -300)
    }

    /// True when the panel is open, opening, or closing rather than parked at
    /// its hidden x = -305 position. Used before starting the opposite drawer's
    /// close animation so a parked panel is not redrawn every toggle.
    fn side_panel_is_engaged(&self, slot: i32) -> bool {
        self.screen
            .get(slot)
            .is_some_and(|picture| !picture.hidden && picture.opacity > 0 && picture.x > -305)
    }

    /// Retracts a side drawer after the pointer has stayed outside it.
    ///
    /// Events 8/11 still drive the retail close animation, but they only react
    /// to `hover`; making that poll stable (see [`GameHost::hover`]) would leave
    /// the drawer open forever. This host-side watchdog is the only close path
    /// for a pointer that simply leaves the panel. A short delay keeps a quick
    /// trip to the top bar or a dialogue from collapsing the drawer mid-click.
    fn tick_side_panel_auto_retract(&mut self) {
        if self.touch_mode {
            return;
        }
        let status_open = self.side_panel_is_docked(320);
        let item_open = self.side_panel_is_docked(2300);
        if !status_open && !item_open {
            self.side_panel_retract_frames = 0;
            self.side_panel_retract_armed = false;
            return;
        }
        if self.side_panel_blocked() {
            self.side_panel_retract_frames = 0;
            return;
        }
        // Treat only the panel's visible ink as inside. Both 330x576 skins have
        // fully transparent rows above y=63 and below y=512; using the whole rail
        // kept the drawer open while the pointer sat outside any visible panel.
        let panel = if status_open { 320 } else { 2300 };
        let inside = self.picture_ink_rect(panel).is_some_and(|rect| {
            let px = self.mouse[0] as f32;
            let py = self.mouse[1] as f32;
            px >= rect[0] && px < rect[0] + rect[2] && py >= rect[1] && py < rect[1] + rect[3]
        });
        if inside {
            self.side_panel_retract_frames = 0;
            self.side_panel_retract_armed = false;
            return;
        }
        if self.side_panel_retract_armed {
            return;
        }
        self.side_panel_retract_frames = self.side_panel_retract_frames.saturating_add(1);
        if self.side_panel_retract_frames < 8 {
            return;
        }
        self.side_panel_retract_frames = 0;
        self.side_panel_retract_armed = true;
        if status_open {
            self.start_panel_event(238, 0);
        } else if item_open {
            self.start_panel_event(239, 0);
        }
    }

    /// True once a drawer has finished its slide-in and is at the left edge.
    fn side_panel_is_docked(&self, slot: i32) -> bool {
        self.screen
            .get(slot)
            .is_some_and(|picture| !picture.hidden && picture.opacity > 0 && picture.x >= -1)
    }

    /// Starts one panel transition.
    ///
    /// Showing is idempotent: a second click during the five-frame slide would
    /// otherwise spawn a duplicate opener. Hiding must be allowed to supersede an
    /// opener that is still resident, or the drawer can finish its slide back in
    /// after the player has explicitly closed it.
    fn start_panel_event(&mut self, event: u32, show: i32) {
        if show != 0
            && self
                .vm
                .instances()
                .iter()
                .any(|instance| instance.event == event)
        {
            return;
        }
        let _ = self.vm.start_event_with_args(event, &[show], &[]);
    }

    /// The bedroom sister's pose CG is her click target.
    ///
    /// The shipped map keeps only a 16x16 tile box per pose, far smaller than
    /// the visible character. The retail room draws the sister directly into the
    /// scenery, so the measured full-body rectangles above are the click surface.
    /// Resolve the pose through v14 to the same action-key event the map data
    /// defines; that event still owns its v23/v176/v238 conditions.
    ///
    /// CE240's slots 900..903 are presentation only. The original engine uses
    /// them for dialogue portraits and the stats screen, and never treats them as
    /// a second sister hotspot: dialogue/menu input owns those scenes, while the
    /// stats screen sets `v176` and the sister map events require `v176 == 0`.
    /// Returning early while any standing layer is visible keeps the port from
    /// inventing an interaction the retail game does not have.
    fn sister_body_action_event_at(&mut self, x: i32, y: i32) -> Option<u32> {
        if self.vm.vars.get(100) != 0 {
            return None;
        }
        let pose = self.vm.vars.get(14);
        let event = match pose {
            0 => 1,
            1 => 2,
            2 => 3,
            3 => 4,
            5 => 12,
            6 => 25,
            _ => return None,
        };

        let has_standing_art = (900..=903).any(|slot| {
            self.screen.get(slot).is_some_and(|picture| {
                !picture.hidden && picture.opacity > 0 && picture.file.starts_with("Picture/stand_")
            })
        });
        if has_standing_art {
            return None;
        }

        // Ev 13 (pillow) takes priority over Ev 12 (sleeping sister) in the
        // pillow area.
        if pose == 5 {
            let [left, top, width, height] = pillow_body_rect();
            let inside = (left..left + width).contains(&x) && (top..top + height).contains(&y);
            if inside {
                return Some(13);
            }
        }

        let [left, top, width, height] = sister_body_rect(pose)?;
        let inside = (left..left + width).contains(&x) && (top..top + height).contains(&y);
        inside.then_some(event)
    }

    /// Action-key events whose only valid click target is their picture control.
    ///
    /// This stays unconditional even when the icon is hidden. The map tile rectangles
    /// for save/data/end are larger than the art and must never revive
    /// a control that the current screen does not show (the night UI hides the
    /// data icon, and CE231 can hide the save row).
    fn picture_governed_action_events(&self) -> Vec<u32> {
        PICTURE_ACTION_CONTROLS
            .iter()
            .map(|(_, event, _)| *event)
            .collect()
    }

    /// Topmost visible picture button under `(x, y)`.
    fn picture_action_event_at(&mut self, x: i32, y: i32) -> Option<u32> {
        let mut best: Option<(i32, u32)> = None;
        for &(slot, event, file) in PICTURE_ACTION_CONTROLS {
            let Some(picture) = self.screen.get(slot) else {
                continue;
            };
            let norm_file = picture.file.replace('\\', "/");
            if picture.hidden || picture.opacity <= 0 || !norm_file.starts_with(file) {
                continue;
            }
            let Some(rect) = self.picture_ink_rect(slot) else {
                continue;
            };
            let px = x as f32;
            let py = y as f32;
            if px < rect[0] || px >= rect[0] + rect[2] || py < rect[1] || py >= rect[1] + rect[3] {
                continue;
            }
            // Screen order is slot order. A later slot is drawn above an earlier
            // one, so the end button wins over the data icon it overlaps.
            if best.is_none_or(|(best_slot, _)| slot > best_slot) {
                best = Some((slot, event));
            }
        }
        best.map(|(_, event)| event)
    }

    /// Click surface of a picture's non-transparent pixels, in screen coordinates.
    ///
    /// The UI files are deliberately padded canvases (80x60 for 48x48 artwork), and
    /// sprite sheets contain a whole grid of poses. Mapping the alpha bounding box
    /// through the same destination rectangle the renderer uses makes the clickable
    /// control follow the visible ink without changing any other picture hit box.
    fn picture_ink_rect(&mut self, number: i32) -> Option<[f32; 4]> {
        picture_ink_rect_in(&self.screen, &mut self.assets, number)
    }

    /// 1 when the pointer is over the picture, 0 when not, -1 when there is no such
    /// picture.
    ///
    /// This is the same test the script's `124` field 8 query runs, so a host
    /// rule that asks "is the pointer still on this picture?" cannot disagree
    /// with what the script sees.
    pub(crate) fn hover_picture(&mut self, number: i32) -> i32 {
        hover_picture(
            &mut self.screen,
            &mut self.assets,
            self.mouse,
            number,
            self.touch_mode,
        )
    }

    /// Applies this frame's key state to the open choice prompt, if there is one.
    ///
    /// WOLF's runtime owns choice navigation: opcode 102 hands the runtime a list of
    /// options and blocks the coroutine, and the runtime is what moves the cursor and
    /// returns an index. The port has to do the same, otherwise a script that opens a
    /// menu simply stops - the measured title screen does exactly that, advancing 45
    /// instructions and then waiting forever.
    fn handle_choice_input(&mut self) {
        let Some(count) = self.choices.as_ref().map(|choices| choices.options.len()) else {
            // No prompt is open. Keep the cursor: `set_choice_cursor` is how a headless
            // capture or test preselects a branch before `boot()`, and the title prompt
            // may appear one frame later than the caller expected. Resetting here threw
            // that preseed away and silently took the first option.
            return;
        };
        if count == 0 {
            return;
        }
        // A left click on a row both highlights and confirms it. WOLF's menu windows are
        // mouse-first, so without this the port would only answer to the keyboard.
        let clicked = self.mouse_buttons & 1 != 0 && self.previous_mouse_buttons & 1 == 0;
        if clicked {
            if let Some(row) = self.choice_row_at(self.mouse[0], self.mouse[1]) {
                // The prompt owns the click: it must not also reach a script poll later.
                self.mouse_consumed_bits |= crate::key::OK;
                self.reply(ChoiceReply::Index(self.choice_source_index(row)));
                self.choice_cursor = 0;
                return;
            }
            // Swallowing a click outside the panel makes the prompt feel dead. When the
            // script allows cancelling (opcode 102 has a 421 cancel marker) treat the
            // outside click as cancel, just like a right click. Without a marker it must
            // be a complete no-op: the prompt still owns the edge, so consuming it here
            // keeps a carried press from activating a map hotspot after the prompt
            // closes, while no CANCEL reaches the VM.
            //
            // A 101 immediately followed by 102 keeps its message visible while the
            // options are already up. In that state the same click has to advance the
            // message first (`message_dismissed`), not cancel the prompt and throw the
            // options away. Once the body is gone, outside-click cancellation resumes.
            if self.messages.is_empty() {
                self.mouse_consumed_bits |= crate::key::OK;
                if self.choice_cancel_allowed() {
                    self.reply(ChoiceReply::Cancel);
                    self.choice_cursor = 0;
                }
                return;
            }
        }
        // A right click cancels exactly like the keyboard CANCEL key, but only when the
        // 102 block carries a 421 marker. The night menus have one, so this is the only
        // path a right click has to leave such a choice open. A prompt without one owns
        // the press all the same - otherwise the unconsumed edge could run a map hotspot
        // once the prompt closes. Like the keyboard, only a fresh press edge counts.
        let right_clicked = self.mouse_buttons & 2 != 0 && self.previous_mouse_buttons & 2 == 0;
        if right_clicked {
            self.mouse_consumed_bits |= crate::key::CANCEL;
            if self.choice_cancel_allowed() {
                self.reply(ChoiceReply::Cancel);
                self.choice_cursor = 0;
            }
            return;
        }
        // Hover highlight: when the pointer moved this frame and lands on a row, follow it so
        // the highlighted option sits under the mouse. Gated on an actual move so a parked
        // cursor never overrides the keyboard up/down navigation below.
        if self.mouse != self.previous_mouse && self.mouse[0] >= 0 && self.mouse[1] >= 0 {
            if let Some(row) = self.choice_row_at(self.mouse[0], self.mouse[1]) {
                self.choice_cursor = row.min(count - 1);
            }
        }
        // Only fresh presses count: holding a key must not scroll a menu at 60 steps a
        // second, which is what a level-triggered read would do.
        let pressed = self.key_bits & !self.previous_keys;
        if pressed & crate::key::UP != 0 {
            self.choice_cursor = (self.choice_cursor + count - 1) % count;
        }
        if pressed & crate::key::DOWN != 0 {
            self.choice_cursor = (self.choice_cursor + 1) % count;
        }
        self.choice_cursor = self.choice_cursor.min(count - 1);
        if pressed & crate::key::OK != 0 {
            self.reply(ChoiceReply::Index(
                self.choice_source_index(self.choice_cursor),
            ));
            self.choice_cursor = 0;
            // The same press must not also dismiss the first message the chosen
            // branch shows in this frame. A choice answer consumes the confirm
            // edge; the player's next press is a new intent.
            self.key_bits &= !crate::key::OK;
        } else if pressed & crate::key::CANCEL != 0 {
            // The prompt owns CANCEL even when it has no 421 branch: spend the key
            // edge so a parallel key poll cannot see it, but do not answer the VM.
            self.key_bits &= !crate::key::CANCEL;
            if self.choice_cancel_allowed() {
                self.reply(ChoiceReply::Cancel);
                self.choice_cursor = 0;
            }
        }
    }

    /// True when the prompt on screen was opened by an opcode 102 that has a 421
    /// cancel marker, i.e. the script offers a real "back" answer.
    fn choice_cancel_allowed(&self) -> bool {
        self.vm.instances().iter().any(|instance| {
            let block = match instance.wait {
                WaitState::Choice { block } | WaitState::MessageWithChoices { block } => block,
                _ => return false,
            };
            instance
                .program
                .blocks
                .get(block)
                .is_some_and(|block| block.cancel_pc.is_some())
        })
    }

    /// Turns this frame's mouse-wheel notches into a menu step.
    ///
    /// Returns the key bits injected for opcode-123 polls. A choice prompt is
    /// driven directly (the same cursor the up/down keys move); the save/load grid
    /// is a 123-poll screen where the wheel pages it with the left/right keys. Any
    /// other menu gets up/down, so wheel scrolling works without a per-screen list.
    fn apply_wheel(&mut self) -> u32 {
        self.frame_wheel_delta = std::mem::take(&mut self.wheel);
        let notches = self.frame_wheel_delta;
        if notches == 0 {
            return 0;
        }
        let choice_count = self.choices.as_ref().map(|choices| choices.options.len());
        if let Some(count) = choice_count {
            if count > 0 {
                let count_i = count as i128;
                let cur = (self.choice_cursor % count) as i128;
                self.choice_cursor = (cur - i128::from(notches)).rem_euclid(count_i) as usize;
            }
            return 0;
        }
        let save_grid = self.save_grid_active();
        if save_grid {
            let bit = if notches > 0 {
                crate::key::LEFT
            } else {
                crate::key::RIGHT
            };
            self.key_bits |= bit;
            return bit;
        }
        // CE223 owns the wheel only while its Picture(100000) window is actually
        // on screen. The event starts under the new-game `v[1] == 1` condition
        // and stays running for the whole session, but exits at pc27 when that
        // picture is absent. Treating the bare instance as ownership swallowed
        // every choice and save-grid wheel event in normal play.
        if self.ce223_window_active() {
            return 0;
        }
        let bit = if notches > 0 {
            crate::key::UP
        } else {
            crate::key::DOWN
        };
        self.key_bits |= bit;
        bit
    }

    /// True while CE223's own window layer is present.
    fn ce223_window_active(&self) -> bool {
        self.screen
            .get(100_000)
            .is_some_and(|picture| !picture.hidden && picture.opacity > 0)
            && self
                .vm
                .instances()
                .iter()
                .any(|instance| instance.event == 223)
    }

    /// True while the save/load grid (CE131) owns the screen.
    fn save_grid_active(&self) -> bool {
        self.vm.instances().iter().any(|instance| {
            instance.program.self_base == wolf_vm::program::COMMON_SELF_BASE
                && instance.event == 131
        })
    }

    /// True while CE303's album grid is the visible, browsing surface.
    ///
    /// CE303 spends most of its first 880 slots drawing the frame and the
    /// thumbnails. The final block (roughly pc 880 onward) polls `123` for a
    /// cancel/confirm and is the only state where a blank click means "leave the
    /// album". Once a thumbnail is opened, CE303 hands control to a child
    /// coroutine and is no longer parked on that poll, so this guard also keeps
    /// a click on a full-screen CG from closing the whole album.
    fn album_grid_active(&self) -> bool {
        self.vm.instances().iter().any(|instance| {
            instance.event == 303
                && instance.program.self_base == wolf_vm::program::COMMON_SELF_BASE
                && instance.pc >= 880
        })
    }

    /// Whether `(x, y)` is over one of CE303's visible album thumbnails.
    fn album_thumbnail_at(&mut self, x: i32, y: i32) -> bool {
        for number in 100..=119 {
            let Some(picture) = self.screen.get(number) else {
                continue;
            };
            let normalised = picture.file.replace('\\', "/");
            if picture.hidden || picture.opacity <= 0 || !normalised.starts_with("Picture/album_") {
                continue;
            }
            let Some(rect) = self.picture_ink_rect(number) else {
                continue;
            };
            let px = x as f32;
            let py = y as f32;
            if px >= rect[0] && px < rect[0] + rect[2] && py >= rect[1] && py < rect[1] + rect[3] {
                return true;
            }
        }
        false
    }

    /// True while a blocking story scene owns the screen.
    ///
    /// The quick save/album/data icons and the side drawers are host-level
    /// affordances, not part of the dialogue scripts. During a conversation the
    /// message list is momentarily empty between two `101` lines, and during a
    /// transition it is empty for longer. The retail engine therefore needs a
    /// scene-level gate, not just a message-level one: one of the known story
    /// scenes in [`STORY_COMMON_EVENTS`] running non-parallel blocks the quick
    /// UI until that scene (including the morning/evening chain) ends.
    fn story_input_locked(&self) -> bool {
        self.vm.instances().iter().any(|instance| {
            !instance.is_parallel
                && instance.program.self_base == wolf_vm::program::COMMON_SELF_BASE
                && STORY_COMMON_EVENTS.contains(&instance.event)
        })
    }

    /// Newest save slot under `save_dir`, if any.
    ///
    /// The grid lives on disk, not in the save file, so the host has to inspect
    /// `SaveDataNN.sav` directly. Ties fall back to the lower slot; the shipped
    /// fixtures all share one mtime and must still open on page 1.
    fn latest_save_slot(&self) -> Option<i32> {
        self.save_summary_cache
            .latest_slot(|| self.scan_latest_save_slot())
    }

    fn scan_latest_save_slot(&self) -> Option<i32> {
        let mut newest: Option<(SystemTime, i32)> = None;
        let entries = std::fs::read_dir(&self.save_dir).ok()?;
        for entry in entries.flatten() {
            let file_name = entry.file_name();
            let Some(slot) = file_name.to_str().and_then(save_slot_from_file_name) else {
                continue;
            };
            let Ok(metadata) = std::fs::metadata(entry.path()) else {
                continue;
            };
            let Ok(modified) = metadata.modified() else {
                continue;
            };
            let replace = match newest {
                None => true,
                Some((best_time, best_slot)) => {
                    modified > best_time || (modified == best_time && slot < best_slot)
                }
            };
            if replace {
                newest = Some((modified, slot));
            }
        }
        newest.map(|(_, slot)| slot)
    }

    /// Aligns a freshly opened CE131 with the newest save file.
    ///
    /// CE131 keeps the page in self11 and the row in self10. The script starts
    /// at whatever page its own scratch value holds, which made the grid open on
    /// page 2 in live play. Wait until the script has published the slots-per-page
    /// value, then write both fields before the first layout pass.
    fn initialize_save_grid_page(&mut self) -> bool {
        let Some(instance) = self
            .vm
            .instances()
            .iter()
            .find(|instance| instance.event == 131)
        else {
            return false;
        };
        let id = instance.id;
        let per_page = instance.self_vars.get(627);
        if per_page <= 0 {
            return false;
        }
        let per_page = per_page.clamp(1, 10);
        let (page, row) = self.latest_save_slot().map_or((0, 0), |slot| {
            ((slot - 1) / per_page, (slot - 1) % per_page)
        });
        self.vm.set_instance_self_var(id, 610, row);
        self.vm.set_instance_self_var(id, 611, page);
        self.apply_save_grid_layout();
        true
    }

    /// Injects one logical key and spends the current click.
    ///
    /// `previous_mouse_buttons` is advanced so `Host::mouse_key_bits` cannot turn
    /// the same press into a confirm after the host has interpreted it as a page
    /// turn or a cancel.
    fn inject_key_and_consume_click(&mut self, bit: u32) {
        self.consume_current_click();
        self.key_bits |= bit;
        self.repeat_bits |= bit;
    }

    /// Spends the current click so the script cannot read it as a second key.
    fn consume_current_click(&mut self) {
        self.mouse_consumed_bits |= crate::key::OK | crate::key::CANCEL;
        self.pending_mouse = 0;
        self.pending_mouse_age = 0;
        self.previous_mouse_buttons = self.mouse_buttons;
    }

    /// Current 0-based save-grid page while CE131 owns the screen.
    #[must_use]
    pub fn save_grid_page(&self) -> Option<i32> {
        self.save_grid_state().map(|grid| grid.page)
    }

    /// Current 0-based save-grid row while CE131 owns the screen.
    #[must_use]
    pub fn save_grid_row(&self) -> Option<i32> {
        self.save_grid_state().map(|grid| grid.row)
    }

    /// Moves the save-grid cursor highlight vertically by `delta` rows, clamped to the page.
    pub fn step_save_grid_row(&mut self, delta: i32) -> bool {
        let Some(instance) = self
            .vm
            .instances()
            .iter()
            .find(|instance| instance.event == 131)
        else {
            return false;
        };
        let id = instance.id;
        let per_page = instance.self_vars.get(627).clamp(1, 10);
        let row = instance.self_vars.get(610).clamp(0, per_page - 1);
        let next = (row + delta).clamp(0, per_page - 1);
        if next == row {
            return false;
        }
        self.vm.set_instance_self_var(id, 610, next);
        if let Some(grid) = self.save_grid_state() {
            self.sync_save_grid_highlight(grid);
        }
        true
    }

    /// Turns one page of CE131's grid without replaying its keyboard poll.
    ///
    /// The arrow click is a host gesture, not a held direction key. The script's
    /// `LEFT`/`RIGHT` handler needs the key to stay down for more than one frame
    /// (its page clamp runs on the repeat path), so injecting a one-frame key
    /// moved from page 3 to page 2 but then stopped. Writing the page directly is
    /// the same state transition the script makes, and `apply_save_grid_layout`
    /// already keeps the rows, texts and arrows in sync with it.
    pub fn step_save_grid_page(&mut self, delta: i32) -> bool {
        let Some(instance) = self
            .vm
            .instances()
            .iter()
            .find(|instance| instance.event == 131)
        else {
            return false;
        };
        let id = instance.id;
        let page = instance.self_vars.get(611).max(0);
        let last_page = save_grid_last_page(instance);
        let next = (page + delta).clamp(0, last_page);
        if next == page {
            return false;
        }
        self.vm.set_instance_self_var(id, 611, next);
        self.apply_save_grid_layout();
        true
    }

    /// Hit test for CE94's two purple page arrows, with a finger-sized margin.
    fn save_grid_arrow_at(&mut self, x: i32, y: i32) -> Option<u32> {
        for (number, bit) in [(12004, crate::key::LEFT), (12005, crate::key::RIGHT)] {
            // The arrows are generated `<TRI-*>` system graphics, not PNG files;
            // `alpha_bounds_in` cannot sample them. Use the destination rectangle
            // (the same box the renderer draws) plus the touch margin.
            let screen = &self.screen;
            let assets = &mut self.assets;
            let Some(rect) = screen.picture_rect(number, |name| assets.texture_size(name)) else {
                continue;
            };
            let cx = rect[0] + rect[2] * 0.5;
            let cy = rect[1] + rect[3] * 0.5;
            if (x as f32 - cx).abs() <= 22.0 && (y as f32 - cy).abs() <= 32.0 {
                return Some(bit);
            }
        }
        None
    }

    /// Put the save/load grid's highlight under the pointer.
    ///
    /// CE131's slot list is keyboard-driven: it polls opcode 123 with the four
    /// directions and keeps the selected slot in self10 (`%` slots-per-page) and the
    /// page in self11 (`/` slots-per-page). A mouse click therefore always confirmed
    /// slot 0, because the click only supplies the decide code. CE94 draws the slot
    /// windows as pictures 12050, 12070, ... (20 apart), so their rendered rectangles
    /// are the authoritative hit boxes; hovering or clicking one writes self10 before
    /// the VM runs, and the next redraw moves the cursor there.
    fn sync_save_grid_cursor(&mut self) {
        let clicked = self.mouse_buttons & 1 != 0 && self.previous_mouse_buttons & 1 == 0;
        let moved = self.mouse != self.previous_mouse;
        if !clicked && !moved {
            return;
        }
        let (x, y) = (self.mouse[0], self.mouse[1]);
        if x < 0
            || y < 0
            || x >= crate::picture::SCREEN_W as i32
            || y >= crate::picture::SCREEN_H as i32
        {
            return;
        }
        let Some((id, slots)) = self
            .vm
            .instances()
            .iter()
            .find(|instance| instance.event == 131)
            .map(|instance| (instance.id, instance.self_vars.get(627)))
        else {
            return;
        };
        let slots = slots.clamp(1, 10);
        if clicked {
            if let Some(bit) = self.save_grid_arrow_at(x, y) {
                let delta = if bit == crate::key::LEFT { -1 } else { 1 };
                self.step_save_grid_page(delta);
                self.consume_current_click();
                return;
            }
        }
        let mut slot = None;
        for index in 0..slots {
            // CE94's per-slot window block: 50 = base + 10 (frame), +20 per slot.
            let Some(rect) = self.save_grid_row_rect(index) else {
                continue;
            };
            if (x as f32) >= rect[0]
                && (x as f32) < rect[0] + rect[2]
                && (y as f32) >= rect[1]
                && (y as f32) < rect[1] + rect[3]
            {
                slot = Some(index);
                break;
            }
        }
        if let Some(slot) = slot {
            self.vm.set_instance_self_var(id, 610, slot);
            return;
        }
        if clicked {
            let in_frontend_chrome = [SAVE_NOTICE_RECT, SAVE_RETURN_RECT].iter().any(|rect| {
                (x as f32) >= rect[0]
                    && (x as f32) < rect[0] + rect[2]
                    && (y as f32) >= rect[1]
                    && (y as f32) < rect[1] + rect[3]
            });
            if !in_frontend_chrome {
                self.inject_key_and_consume_click(crate::key::CANCEL);
            } else {
                self.consume_current_click();
            }
        }
    }

    /// Records the last BGM command of this frame for save/load.
    fn track_bgm(&mut self) {
        for cmd in &self.sounds {
            if cmd.channel != SoundChannel::Bgm {
                continue;
            }
            match cmd.action {
                SoundAction::Play if !cmd.file.is_empty() => {
                    self.current_bgm = Some((cmd.file.clone(), cmd.volume));
                }
                SoundAction::Stop => {
                    // The retail engine represents "no BGM" with the silent file
                    // BGM/none.mp3 (every shipped save uses it), so record that
                    // instead of leaving the template's old track in the save.
                    self.current_bgm = Some(("BGM/none.mp3".to_owned(), 0));
                }
                SoundAction::Play => {}
            }
        }
    }

    /// Moves queued sound commands into this frame's packet and counts them once.
    ///
    /// `Host::sound` counts a command as it is requested; a command that is queued
    /// outside the interpreter (a save load, or the title reset's BGM/BGS stop)
    /// has to be counted here so `stats.sounds` stays on the same footing.
    fn flush_pending_sounds(&mut self) {
        let count = self.pending_sounds.len();
        if count == 0 {
            return;
        }
        self.sounds.append(&mut self.pending_sounds);
        self.stats.sounds += count as u64;
    }

    /// Sends one sound command to the path that owns playback in this host.
    ///
    /// The two hosts never share a consumer: the CLI enables the internal audio
    /// engine and applies commands straight to the mixer, while the Godot extension
    /// leaves the engine off and plays the `sounds` packet. Acting on the engine
    /// *and* queueing the same command for the packet would run it twice on a host
    /// that does both, so pick the one path this host consumes.
    pub(crate) fn dispatch_sound_command(&mut self, cmd: SoundCmd) {
        #[cfg(feature = "audio")]
        if let Some(audio) = self.audio.as_mut() {
            audio.apply_sound_cmd(&cmd);
            return;
        }
        self.pending_sounds.push(cmd);
    }

    /// The deep-night end arrow replaces the stats button.
    ///
    /// Event 6 redraws the data icon every time its permanent page restarts,
    /// including while the night UI owns the screen. ev32 erases it for v100
    /// 0/1, but not for the touch/clothes sub-pages. Slot -4 is below the end
    /// button (1108), so its label leaked through the arrow's transparent
    /// cutout. Keep it hidden for exactly as long as the end button is visible.
    fn suppress_night_data_icon(&mut self) {
        let end_visible = self
            .screen
            .get(1108)
            .is_some_and(|picture| !picture.hidden && picture.opacity > 0);
        // v100 selects the deep-night interface and stays non-zero through its
        // touch/clothes sub-pages. Event 6 re-creates the data icon on its
        // permanent page, so gating only on the end arrow's visibility lets -4
        // reappear under the arrow as soon as a sub-page redraws.
        if !end_visible && self.vm.vars.get(100) == 0 {
            return;
        }
        if let Some(data) = self.screen.get_mut(-4) {
            data.hidden = true;
        }
    }

    /// Hides CE43's third title button when this host disabled the quit row.
    ///
    /// Event 43 always paints `Picture/menu3_b.png` into slot 5. Choices and hit rows
    /// already omit that row, so this hides the stale artwork as well.
    fn suppress_disabled_title_quit_picture(&mut self) {
        if self.title_quit_enabled {
            return;
        }
        let title_menu_active = self
            .choices
            .as_ref()
            .is_some_and(|choices| crate::choice::is_title_image_menu(&choices.options));
        if !title_menu_active {
            return;
        }
        if let Some(menu3) = self.screen.get_mut(5) {
            menu3.hidden = true;
        }
    }

    /// Ends the frame's click bookkeeping: a delivered click is spent, an undelivered
    /// one waits for a poll but is dropped after [`PENDING_MOUSE_TTL`] frames.
    fn settle_pending_mouse(&mut self) {
        if self.mouse_consumed_bits != 0 {
            self.pending_mouse &= !self.mouse_consumed_bits;
        }
        if self.pending_mouse == 0 {
            self.pending_mouse_age = 0;
        } else {
            self.pending_mouse_age += 1;
            if self.pending_mouse_age > PENDING_MOUSE_TTL {
                self.pending_mouse = 0;
                self.pending_mouse_age = 0;
            }
        }
        self.mouse_consumed_bits = 0;
    }

    /// Advances one frame at 1/60 s.
    pub fn frame(&mut self) -> FrameOutcome {
        self.manual_saved_this_frame = false;
        self.sounds.clear();
        self.flush_pending_sounds();
        // Carry a press edge that arrives while no script poll runs. The front-end only
        // reports the button for the frame it went down, so without this a click during
        // a timer wait or a transition would be forgotten before opcode 123 sees it.
        let fresh_mouse = crate::key::mouse_bits(self.mouse_buttons, self.previous_mouse_buttons);
        if fresh_mouse != 0 {
            self.pending_mouse |= fresh_mouse;
            self.pending_mouse_age = 0;
        }
        // Wheel input must land before the key-repeat pass: the save grid polls
        // opcode 123 with the wait bit, and that path only reports `repeat_bits`.
        let wheel_bits = self.apply_wheel();
        self.update_key_repeat();
        // Start or stop the conditional background events before anything runs, so a
        // condition that became true last frame is running now (docs/ENGINE_EVENTS.md
        // section 2.2). Events are level-triggered and restart when they end while
        // their condition still holds; the title renderer below is the one-shot
        // exception and only starts on the menu's rising edge.
        // The title menu renderer (event 43) may only run while the title menu is up;
        // its `v0 == 0` script condition also holds in synthetic states where v0 was
        // never set, and running it there would paint the title buttons over a scene.
        let title_menu_active = self
            .choices
            .as_ref()
            .is_some_and(|choices| crate::choice::is_title_image_menu(&choices.options));
        self.auto_events.set_title_menu_active(title_menu_active);
        // The raid HUD cell bars (picture slots 500..=503) are painted by parallel
        // meter events that the raid script never stops, so they have to be torn
        // down when the raid scene ends (crates/wolf-game/src/raid_cleanup.rs).
        // The teardown runs BEFORE the scheduler pass, so the meters are closed and
        // the band erased in the same frame - afterwards they could paint again.
        crate::raid_cleanup::sync_raid_hud(self);
        self.auto_events.sync(&mut self.vm);
        self.restart_always_events();
        // A prompt that was on screen at the start of this frame holds the cursor
        // that answered it. Once it closes (keyboard, mouse, or auto_choice), the
        // next prompt starts at row 0; leaving a previous index behind would make a
        // scripted title-load start at cursor 1 for the night menu's first row.
        let had_choice = self.choices.is_some();
        self.handle_choice_input();
        // Mirror the choice cursor into system variable 20 so the conditional title event
        // 43 can paint the matching Picture/menu*_a.png button (Sys20 == 0/1/2 selects the
        // dark highlight over the lighter `_b` rows). Only the three-key prompt uses it.
        let title_cursor = self.choices.as_ref().and_then(|choices| {
            crate::choice::is_title_image_menu(&choices.options).then(|| {
                self.choice_cursor
                    .min(choices.options.len().saturating_sub(1))
            })
        });
        if let Some(cursor) = title_cursor {
            let changed = self.previous_title_cursor != Some(cursor);
            self.vm.vars.set_sys(20, cursor as i32);
            // Event 43 draws the three button rows once and ends; it reads Sys20 only
            // while it runs. Replaying it is what makes the dark selected button move
            // with the keyboard, mouse hover and wheel.
            if changed {
                self.auto_events.restart(43, &mut self.vm);
            }
            self.previous_title_cursor = Some(cursor);
        } else {
            self.previous_title_cursor = None;
        }
        // CE131 opens on whatever page its scratch self11 happens to hold. Once
        // the script has published the page size, align it with the newest save
        // file before the grid maps the pointer or redraws its rows.
        let save_grid_now = self.save_grid_active();
        if save_grid_now && !self.save_grid_page_initialized {
            self.save_grid_page_initialized = self.initialize_save_grid_page();
        } else if !save_grid_now {
            self.save_grid_page_initialized = false;
        }
        // A fresh press can also be an action-key activation of the map event under
        // the pointer. Run it before the VM step so the started page executes this
        // same frame, exactly like an automatic page restarted at the frame's end.
        // The save grid maps the pointer onto its slot windows first, so a click
        // confirms the slot under the cursor instead of the keyboard-highlighted one.
        self.sync_save_grid_cursor();
        let dismissed_side_panel = self.handle_action_key_input();
        self.tick_side_panel_auto_retract();
        // A message that was already visible at the start of this frame owns the
        // mouse. Script key polls may run before the message coroutine's wait is
        // answered; without this snapshot the parallel night pollers consume the
        // click and `message_dismissed` never sees it.
        self.frame_mouse_blocked = !self.messages.is_empty() || dismissed_side_panel;
        // Sys28 is WOLF's global elapsed-frame clock (10,000,000-frame wrap).
        // CE270 snapshots it when a balloon opens and advances its close timer
        // only when the value moves; leaving it at zero kept the last balloon on
        // screen forever after the 101 waiter was dismissed.
        self.vm
            .vars
            .set_sys(28, (self.playtime_frames % 10_000_000) as i32);
        let dt = self.clock.now();
        self.vm.vars.set_sys(77, dt.year);
        self.vm.vars.set_sys(78, dt.month);
        self.vm.vars.set_sys(79, dt.day);
        self.vm.vars.set_sys(80, dt.hour);
        self.vm.vars.set_sys(81, dt.minute);
        self.vm.vars.set_sys(82, dt.second);
        let default_font_px = self.font_px();
        let base_font_px = self.text_base_font_px;
        let story_locked = self.story_input_locked();
        let prev_tint_rgb = self.screen_tint.rgb();
        let prev_balloon_sig = balloon_text_signature(self.screen.get(BALLOON_BODY_TEXT_PICTURE));
        let mut report = self.vm.step_frame(&mut GameHost {
            screen: &mut self.screen,
            screen_tint: &mut self.screen_tint,
            screen_transition: &mut self.screen_transition,
            assets: &mut self.assets,
            databases: &mut self.databases,
            sounds: &mut self.sounds,
            #[cfg(feature = "audio")]
            audio: self.audio.as_mut(),
            messages: &mut self.messages,
            history: &mut self.history,
            transcript_revision: &mut self.transcript_revision,
            choices: &mut self.choices,
            choice_touch_layout: &mut self.choice_touch_layout,
            translator: &self.translator,
            replies: &mut self.replies,
            diagnostics: &mut self.diagnostics,
            diagnostics_overflow: &mut self.diagnostics_overflow,
            stats: &mut self.stats,
            key_bits: self.key_bits,
            previous_keys: self.previous_keys,
            repeat_bits: self.repeat_bits,
            raw_keys: &self.raw_keys,
            raw_pad_keys: &self.raw_pad_keys,
            auto_advance: self.auto_advance,
            auto_choice: self.auto_choice,
            auto_choice_delay: self.auto_choice_delay,
            cursor: self.choice_cursor,
            default_font_px,
            base_font_px,
            mouse: self.mouse,
            mouse_delta: [
                self.mouse[0] - self.previous_mouse[0],
                self.mouse[1] - self.previous_mouse[1],
            ],
            mouse_buttons: self.mouse_buttons,
            previous_mouse_buttons: self.previous_mouse_buttons,
            frame_wheel_delta: self.frame_wheel_delta,
            pending_mouse: &mut self.pending_mouse,
            mouse_consumed_bits: &mut self.mouse_consumed_bits,
            frame_mouse_blocked: self.frame_mouse_blocked,
            touch_mode: self.touch_mode,
            title_quit_enabled: self.title_quit_enabled,
            story_locked,
            root: &self.root,
            save_dir: &self.save_dir,
            save_summary_cache: &self.save_summary_cache,
            current_map: &self.current_map,
            save_requests: &mut self.save_requests,
            map_requests: &mut self.map_requests,
            reserved_events: &mut self.reserved_events,
            pending_return_to_title: &mut self.pending_return_to_title,
            quit: &mut self.quit_requested,
        });
        // The cursor chain of the prank scene cannot reach its own default
        // branch, because the raid state deletes the picture its last probe
        // asks about. The host performs that fallback instead: a body-part icon
        // is only valid while the pointer is over a hot zone.
        // (crates/wolf-game/src/cursor_fallback.rs)
        crate::cursor_fallback::sync_cursor_fallback(self);
        // The retail shows a hand pointer over the map, and the game script
        // decides when it shows through system variable 74. The engine paints
        // that pointer itself, because the desktop only offers the arrow.
        // (crates/wolf-game/src/pointer.rs)
        crate::pointer::sync_pointer(self);
        if had_choice && self.choices.is_none() {
            self.choice_cursor = 0;
            self.choice_touch_layout = false;
        }
        // Record BGM before applying queued saves: a load that arrives this frame must
        // win over a track the script started earlier in the same frame.
        self.track_bgm();
        // A `220` load replaces the picture layer and the normal variables, so it runs
        // as soon as the VM step that requested it has released its borrow of `Game`.
        let mut loaded_save = false;
        let requests = std::mem::take(&mut self.save_requests);
        for request in requests {
            match request {
                crate::savegame::SaveRequest::Load(path) => {
                    match crate::savegame::load_into(self, &path) {
                        Ok(loaded) => {
                            loaded_save = true;
                            self.last_load_failure = None;
                            // The load queues its BGM Play/Stop in `pending_sounds`, but
                            // the frame-start flush has already run. Drain it now so the
                            // very packet that reports this frame carries the new track.
                            self.flush_pending_sounds();
                            // A loaded game is gameplay, not the boot/title flow, even
                            // when the load was requested from the title load screen.
                            self.boot_map_active = false;
                            // A successful 220 starts a different session: the
                            // common-event stack that drove the title and the save
                            // screen is not part of the loaded game. The title map's
                            // event 2 is the root of the whole chain but was started
                            // directly by `boot`, not through the map runtime, so the
                            // runtime stop in `install_map` cannot see it. Stop the
                            // roots by id; `Vm::stop_instance` also retires their
                            // descendants (CE549 -> CE42 -> CE14 -> CE131). Without
                            // this the grid stays alive and owns the pointer, so the
                            // loaded bedroom's icon clicks are ignored.
                            self.retire_load_ui_chain();
                            // A load replaces the whole session. Any click that was
                            // still travelling through the old grid must not become a
                            // synthetic edge on the newly installed map (the reported
                            // "load opens the album" path).
                            self.pending_mouse = 0;
                            self.pending_mouse_age = 0;
                            self.mouse_consumed_bits |= crate::key::OK | crate::key::CANCEL;
                            self.reserved_events.clear();
                            self.previous_mouse_buttons = self.mouse_buttons;
                            self.record_diagnostic(format!(
                                "220 SaveLoad: loaded {} picture(s), {} variable(s)",
                                loaded.pictures, loaded.normal_vars
                            ));
                            // The retail load is followed by the save-menu coroutine's
                            // map change; the port's CE14/CE131 chain does not issue it
                            // (the grid stays up until CANCEL). Install the saved map's
                            // runtime here, otherwise the room/HUD pictures show but no
                            // map event is alive: clicks, the save hotspot and the daily
                            // loop all do nothing.
                            match self.resume_loaded_map_with_fallback() {
                                Ok(name) => {
                                    self.record_diagnostic(format!(
                                        "220 SaveLoad: resumed map {name}"
                                    ));
                                }
                                Err(err) => {
                                    self.record_diagnostic_presence(format!(
                                        "220 SaveLoad: map resume skipped: {err}"
                                    ));
                                }
                            }
                            // `load_into` already synced raid HUD state against restored
                            // variables; re-sync here in case map resume retired a pre-load
                            // map coroutine that owned a raid scene common event.
                            crate::raid_cleanup::reset_raid_hud_state(self);
                        }
                        Err(err) => {
                            self.last_load_failure = Some(path);
                            self.record_diagnostic_presence(format!("220 SaveLoad: {err}"));
                        }
                    }
                }
                crate::savegame::SaveRequest::Save(path) => match self.save_to(&path) {
                    Ok(bytes) => {
                        if !path
                            .file_name()
                            .is_some_and(|name| name.eq_ignore_ascii_case("System.sav"))
                        {
                            self.manual_saved_this_frame = true;
                        }
                        self.record_diagnostic(format!("220 SaveLoad: wrote {bytes} byte(s)"));
                    }
                    Err(err) => {
                        self.record_diagnostic_presence(err);
                    }
                },
            }
        }
        // A `130` teleport queues a map switch for the same reason a `220` load does:
        // the host cannot borrow Game while the VM is inside `step_frame`.
        let map_requests = std::mem::take(&mut self.map_requests);
        for request in map_requests {
            // `130` already carries the destination map id; there is no
            // "-1 keeps the current map" convention (that is `150`).
            let path = self.databases.map_path(request.map).map(str::to_owned);
            let Some(path) = path else {
                self.record_diagnostic(format!(
                    "130 Teleport: no map registered for id {}",
                    request.map
                ));
                continue;
            };
            match self.switch_map(&path) {
                Ok(()) => {
                    self.record_diagnostic(format!(
                        "130 Teleport: {} at ({}, {}) target {} options {:#x}",
                        path, request.x, request.y, request.target, request.options
                    ));
                }
                Err(err) => {
                    self.record_diagnostic(format!("130 Teleport: {err}"));
                }
            }
        }
        self.suppress_night_data_icon();
        self.suppress_disabled_title_quit_picture();
        // A prompt belongs to the coroutine that ran opcode 102. A parallel page can
        // terminate that coroutine (forced scene transition, forced release, or a
        // scripted map change) without its `Choice`/`MessageWithChoices` waiter ever
        // returning. `self.choices` then survives as a panel no script can close and
        // keeps swallowing clicks, so drop it once the VM has no waiter.
        if self.choices.is_some()
            && !self.vm.instances().iter().any(|instance| {
                matches!(
                    instance.wait,
                    WaitState::Choice { .. } | WaitState::MessageWithChoices { .. }
                )
            })
        {
            self.choices = None;
            self.choice_cursor = 0;
            self.choice_touch_layout = false;
        }
        // The title menu is a one-shot op102 inside CE42. Cancelling CE131 unwinds
        // CE14 -> CE42 -> the TitleMap event 2 page, leaving a menu-less title
        // background with nothing running. Re-enter
        // CE42 once the whole title stack has drained, so CANCEL really means "back to
        // the title" instead of a soft lock. A successful load clears
        // `boot_map_active`, so this only fires on the cancel path.
        let load_grid_now = self.save_grid_active();
        if (self.load_grid_open || save_grid_now) && !load_grid_now {
            self.save_summary_cache.clear_parsed_saves();
        }
        if self.load_grid_open && !load_grid_now && self.boot_map_active && !loaded_save {
            self.load_cancel_pending = true;
        }
        if self.load_cancel_pending {
            if !self.boot_map_active || loaded_save {
                // A teleport or a loaded game superseded the cancel.
                self.load_cancel_pending = false;
            } else if self.choices.is_none()
                && !self
                    .vm
                    .instances()
                    .iter()
                    .any(|instance| matches!(instance.event, BOOT_EVENT | 14 | 42 | 131))
            {
                self.record_diagnostic("title: menu restarted after load-screen cancel");
                if let Err(err) = self.start_title() {
                    self.record_diagnostic(format!("title: restart after cancel failed: {err}"));
                }
                self.load_cancel_pending = false;
            }
        }
        self.load_grid_open = load_grid_now;
        // The evening meal (CE258) closes the day; when it ends the auto-save
        // writes the configured slot. This runs before the return-to-title flag
        // is taken, so a session that leaves for the title does not save.
        self.sync_auto_save();
        if self.auto_saved_frames > 0 {
            self.auto_saved_frames -= 1;
        }
        // `174 ReturnToTitle` and `211 CommonEventReserve` both wait for the VM step
        // and the queued save/map work to finish. A return-to-title discards every
        // instance and reservation, so it wins over a pending reservation.
        if std::mem::take(&mut self.pending_return_to_title) {
            self.reset_to_title();
            self.flush_pending_sounds();
        } else if !self.foreground_busy() {
            if let Some((event, args, strings)) = self.reserved_events.pop_front() {
                if self
                    .vm
                    .start_event_with_args(event, &args, &strings)
                    .is_none()
                {
                    self.record_diagnostic(format!(
                        "211 Reserve: event {event} is not in CommonEvent.dat"
                    ));
                }
            }
        }
        // One more frame of play time; the save stores this in SavePart2.vars3_21[0].
        self.playtime_frames = self.playtime_frames.saturating_add(1);
        // Age the UI state after the VM ran, so a message shown this frame is 0 frames old.
        for message in &mut self.messages {
            message.frames = message.frames.saturating_add(1);
        }
        if let Some(choices) = &mut self.choices {
            choices.frames = choices.frames.saturating_add(1);
        }
        // CE132 edits Sys100/Sys102 straight from the settings window; the retail
        // engine feeds the mixer as soon as the value changes, not only at exit.
        let volumes = (volume_word(self.sys(100)), volume_word(self.sys(102)));
        if volumes != self.applied_volumes {
            self.applied_volumes = volumes;
            self.apply_settings();
        }
        self.screen.tick();
        // Slides (150 Move with a duration tail) live on the same screen and advance
        // one frame at a time, so they are stepped with the fades rather than the VM.
        self.screen.advance();
        // CE94 redraws its rows with the shipped full-width geometry; re-apply
        // the reference column after every VM step so rendering and hit boxes
        // stay on the same rectangles.
        self.apply_save_grid_layout();
        // A `151 ChangeColor` ramp advances one frame at a time, alongside the picture
        // slides it shares the screen with.
        self.screen_tint.tick();
        self.screen_tint_animating = self.screen_tint.rgb() != prev_tint_rgb;
        self.balloon_body_changed =
            balloon_text_signature(self.screen.get(BALLOON_BODY_TEXT_PICTURE)) != prev_balloon_sig;
        // A `162` transition dissolve advances one frame at a time on the same clock.
        self.screen_transition.tick();
        // Sys12 (文章の表示 実行中？) is the engine's flag, not a script variable: a
        // scan of all 550 common events finds 7 reads and zero writes, and common
        // event 63 polls it every frame to decide whether to paint or erase the
        // message-window frame. Publishing it one frame late is invisible at 60 Hz and
        // keeps the borrow of the VM out of the host shim.
        self.vm
            .vars
            .set_sys(12, i32::from(!self.messages.is_empty()));
        // SysStr25 (magic 9_900_025) is WOLF's current-message buffer. The third-party balloon library
        // (CE270) watches Sys12 and copies this string into its own CSelf6 before
        // drawing the balloon; without it the interface events run but the balloon
        // never opens. Publish it alongside Sys12.
        // Clear the buffer when the live message ends. CE270 reads SysStr25 to
        // detect a new line; leaving the last string in place made the closed
        // balloon look like a still-current message and kept System 12/CE270's
        // body visible after the final click.
        let current_message = self
            .messages
            .first()
            .map_or("", |message| message.text.as_str());
        self.vm.vars.set_sys_str(900_025, current_message);
        // Drop the one-frame wheel key so it is not seen as held next frame. The
        // host's next `set_input` overwrites the field anyway; this also keeps the
        // pure `Game::frame` loops (tests, wolf-cli) honest.
        self.key_bits &= !wheel_bits;
        self.previous_keys = self.key_bits;
        // Automatic pages are restarted here, i.e. at the end of a frame, so a
        // parallel page that just ended comes back on the next tick.
        self.runtime.start_pending(&mut self.vm);
        self.settle_pending_mouse();
        self.previous_mouse_buttons = self.mouse_buttons;
        self.previous_mouse = self.mouse;
        self.stats.frames += 1;
        self.stats.instructions += report.steps as u64;
        self.stats.peak_instances = self.stats.peak_instances.max(report.running);
        let outcome = FrameOutcome {
            pictures: self.screen.len(),
            sounds: self.sounds.len(),
            // A coroutine parked on a menu is alive but does no work, and that is what
            // a renderer needs to know: idle means this frame executed nothing.
            idle: report.steps == 0,
            report: StepReport::default(),
        };
        report.notes.clear();
        // Keep the interpreter note list empty: everything worth keeping went through
        // Host::log, which deduplicates. A per-frame Vec would otherwise grow forever.
        FrameOutcome { report, ..outcome }
    }

    /// True while a foreground coroutine is still doing something.
    ///
    /// Parallel engine/auto events do not hold a `211` reservation back; a called
    /// event only starts once the non-parallel stack (a menu, a map page or a
    /// waiting message) is completely idle.
    fn foreground_busy(&self) -> bool {
        self.vm.instances().iter().any(|instance| {
            !instance.is_parallel
                && (instance.pc < instance.program.len() || instance.wait != WaitState::None)
        })
    }
}

/// Resolves a basic-system data file through the mod overlays, first match wins.
///
/// Overlays are searched highest priority last. Each overlay may either mirror the
/// root directly (`overlay/Game.dat`) or the `BasicData` folder (`overlay/BasicData/
/// Game.dat`, which is convenient when a mod was laid out like a data root). The base
/// `BasicData` (or the root itself when it has no `BasicData`) is the final fallback.
fn contained_file(root: &Path, candidate: &Path) -> Option<PathBuf> {
    if !candidate.is_file() {
        return None;
    }
    let canonical_root = std::fs::canonicalize(root).ok()?;
    let canonical_candidate = std::fs::canonicalize(candidate).ok()?;
    canonical_candidate
        .starts_with(&canonical_root)
        .then_some(canonical_candidate)
}

fn layered_path_checked(
    root: &Path,
    basic: &Path,
    overlays: &[PathBuf],
    name: &str,
) -> Option<PathBuf> {
    for overlay in overlays.iter().rev() {
        for candidate in [overlay.join("BasicData").join(name), overlay.join(name)] {
            if let Some(contained) = contained_file(overlay, &candidate) {
                return Some(contained);
            }
        }
    }
    for (base, candidate) in [(basic, basic.join(name)), (root, root.join(name))] {
        if let Some(contained) = contained_file(base, &candidate) {
            return Some(contained);
        }
    }
    None
}

fn layered_path(root: &Path, basic: &Path, overlays: &[PathBuf], name: &str) -> PathBuf {
    layered_path_checked(root, basic, overlays, name).unwrap_or_else(|| basic.join(name))
}

fn layered_read(root: &Path, basic: &Path, overlays: &[PathBuf], name: &str) -> Option<Vec<u8>> {
    std::fs::read(layered_path_checked(root, basic, overlays, name)?).ok()
}

/// Resolves one `BasicData` file through the mod overlays.
///
/// This is the same lookup the game uses internally, exposed so tools such as the
/// translation scanner read the same file the runtime would.
#[must_use]
pub fn layered_data_path(root: &Path, overlays: &[PathBuf], name: &str) -> PathBuf {
    let basic = if root.join("BasicData").is_dir() {
        root.join("BasicData")
    } else {
        root.to_path_buf()
    };
    layered_path(root, &basic, overlays, name)
}

fn read_events(path: &Path) -> Result<CommonEventData, GameError> {
    let bytes = std::fs::read(path).map_err(|source| GameError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    CommonEventData::parse(&bytes).map_err(GameError::Format)
}

/// Validates and normalises a script-supplied relative path.
///
/// Returns `None` for anything that could escape the directory the caller joins the
/// result to: NUL bytes, absolute paths (including UNC), Windows drive prefixes or
/// alternate-data-stream colons, and any `..` component. Empty and `.` segments
/// collapse, so `./MapData//SampleMapA.mps` and `MapData\SampleMapA.mps` resolve to
/// the same relative path.
fn relative_path(raw: &str) -> Option<PathBuf> {
    if raw.is_empty() || raw.contains('\0') {
        return None;
    }
    let normalized = raw.replace('\\', "/");
    if normalized.starts_with('/') || normalized.contains(':') {
        return None;
    }
    let mut path = PathBuf::new();
    let mut components = 0usize;
    for segment in normalized.split('/') {
        match segment {
            "" | "." => continue,
            ".." => return None,
            other => {
                // Win32 strips trailing dots and spaces from one component, so `.. `
                // and `...` must not slip through as an ordinary file name.
                if other.trim_end_matches([' ', '.']).is_empty() {
                    return None;
                }
                path.push(other);
                components += 1;
            }
        }
    }
    (components > 0).then_some(path)
}

/// One `250` write operator, `(flags >> 4) & 7` (docs/OPCODE_250.md section 3.1).
///
/// 0 assign / 1 add / 2 sub / 3 mul / 4 div / 5 rem / 6 max / 7 min. The money and
/// HP clamp idiom is add, then max with 0, then min with the cap. Division and
/// remainder by zero leave the cell alone, the same rule opcode 121 follows.
fn combine_cell(op: u8, current: i32, operand: i32) -> i32 {
    match op {
        1 => current.wrapping_add(operand),
        2 => current.wrapping_sub(operand),
        3 => current.wrapping_mul(operand),
        // `i32::MIN / -1` overflows the quotient; the two's-complement wrap keeps
        // the operator total instead of panicking on a script-supplied operand.
        4 if operand != 0 => current.wrapping_div(operand),
        4 => current,
        5 if operand != 0 => current.wrapping_rem(operand),
        5 => current,
        6 => current.max(operand),
        7 => current.min(operand),
        _ => operand,
    }
}

/// Read one `221` address out of a parsed save file.
///
/// Addresses use the same magic banks as the running VM: `2_000_000+n` is normal
/// variable `n`, `1_600_000+n` is self variable `n` of the *calling* event, and
/// `9_000_000+n` is system variable `n`. `Sys24` is the save-existence flag the
/// menu probes before it offers a slot; `Sys29` is the play time in seconds.
fn save_address(save: &wolf_save::SaveFile, op: &SaveOp) -> Option<DbValue> {
    match op.address {
        2_000_000..=2_999_999 => save
            .normal_var((op.address - 2_000_000) as usize)
            .map(DbValue::Num),
        1_600_000..=1_699_999 => save
            .self_var(op.owner, (op.address - 1_600_000) as usize)
            .map(DbValue::Num),
        9_000_000..=9_099_999 => {
            let index = (op.address - 9_000_000) as usize;
            match index {
                24 => Some(DbValue::Num(1)),
                29 => save
                    .playtime_frames()
                    .map(|frames| DbValue::Num((frames / 60) as i32)),
                0..=12 => save
                    .part2
                    .vars3_21
                    .get(index + 6)
                    .map(|value| DbValue::Num(*value as i32)),
                _ => None,
            }
        }
        // A computed database address: 1_100_000_000 + type*1_000_000 + row*100 + col.
        // CE94 builds these through self variables to read the hero id (type 6) and
        // the character name / level cells (type 0). The value can be textual, so the
        // answer is a DbValue, decoded with the game's own encoding detector.
        1_100_000_000..=1_200_000_000 => {
            let off = (op.address - 1_100_000_000) as usize;
            let db_type = off / 1_000_000;
            let rem = off % 1_000_000;
            let row = rem / 100;
            let col = rem % 100;
            if let Some(value) = save.vardb.number(db_type, row, col) {
                Some(DbValue::Num(value))
            } else {
                save.vardb.string(db_type, row, col).map(|bytes| {
                    // Fixed-width cell: WolfSave drops the single trailing NUL
                    // terminator (MemData::toString). Keep any trailing spaces --
                    // e.g. the term cell stores "数据 " on purpose -- but do not
                    // let the NUL reach the renderer as a stray glyph.
                    let body = bytes.strip_suffix(&[0u8]).unwrap_or(bytes);
                    DbValue::Str(wolf_format::bytes::decode_wolf_str(body))
                })
            }
        }
        _ => None,
    }
}

/// Write one `222` value into a parsed save file, returning false for an address
/// outside every bank.
fn write_save_address(save: &mut wolf_save::SaveFile, op: &SaveOp) -> bool {
    match op.address {
        2_000_000..=2_999_999 => save
            .set_normal_var((op.address - 2_000_000) as usize, op.value)
            .unwrap_or(false),
        1_600_000..=1_699_999 => save
            .set_self_var(op.owner, (op.address - 1_600_000) as usize, op.value)
            .unwrap_or(false),
        9_000_000..=9_099_999 => {
            let index = (op.address - 9_000_000) as usize;
            match index {
                29 => save
                    .set_playtime_frames((op.value.max(0) as u32).saturating_mul(60))
                    .is_ok(),
                0..=12 => {
                    let mut part2 = save.part2.clone();
                    let Some(cell) = part2.vars3_21.get_mut(index + 6) else {
                        return false;
                    };
                    *cell = op.value.max(0) as u32;
                    save.set_part2(&part2).is_ok()
                }
                _ => false,
            }
        }
        _ => false,
    }
}

/// One `250` cell read: numeric columns answer as numbers, string columns as text.
///
/// `None` means the cell does not exist in the addressed table, which is the signal
/// that the numeric type id the script carried drifted and the labels must decide.
fn lookup_cell(
    databases: &crate::db::Databases,
    container: crate::db::Container,
    db_type: i32,
    row: i32,
    column: i32,
) -> Option<DbValue> {
    databases
        .num(container, db_type, row, column)
        .map(DbValue::Num)
        .or_else(|| {
            databases
                .text(container, db_type, row, column)
                .map(|text| DbValue::Str(text.to_owned()))
        })
}

/// Resolves a `250` cell through its editor labels and counts the saves.
///
/// The eight `システム設定` / `装備可能欄数` reads pass type 18 column 22 and mean
/// `DataBase` type 17 column 22 (value 5); without this fallback they answer nothing and
/// the scripts behave as if the player had zero equipment slots.
fn resolve_cell(
    databases: &crate::db::Databases,
    stats: &mut GameStats,
    op: &DbOp,
    container: crate::db::Container,
) -> (i32, i32) {
    let numeric = (op.db_type, op.item_id);
    let resolved = databases.resolve_labels(
        container,
        op.db_type,
        op.item_id,
        op.type_label.as_deref(),
        op.field_label.as_deref(),
    );
    if resolved != numeric {
        stats.database_labels += 1;
    }
    resolved
}

/// [`crate::textpic::Vars`] over the global variable banks.
///
/// `\v[n]` and `\s[n]` in a picture string were already expanded by the interpreter
/// (it owns the running instance, so `\cself` needs no help here); this is the
/// fallback for a string the expander could not resolve.
struct PictureVars<'a> {
    vars: &'a wolf_vm::Variables,
    owner_event: Option<u32>,
}

impl crate::textpic::Vars for PictureVars<'_> {
    fn num(&self, index: usize) -> i32 {
        // `Variables` stores the ordinary banks by their bank-local slot; the VM
        // decodes the magic addresses before it reaches this store.
        self.vars.get(index)
    }

    fn text(&self, index: usize) -> String {
        let raw = self.vars.get_str(index);
        if raw.is_empty() {
            self.num(index).to_string()
        } else {
            raw.to_owned()
        }
    }

    fn text_in(&self, bank: wolf_format::messagetext::VarBank, index: usize) -> String {
        if matches!(
            bank,
            wolf_format::messagetext::VarBank::CommonSelf
                | wolf_format::messagetext::VarBank::SelfVar
        ) {
            if let Some(event) = self.owner_event {
                if let Some(bank) = self.vars.common_self.get(&event) {
                    return if (5..=9).contains(&index) {
                        bank.get_str(index - 5).to_owned()
                    } else if index <= 4 {
                        bank.get(index).to_string()
                    } else {
                        self.text(index)
                    };
                }
            }
        }
        self.text(index)
    }
}

/// A variable source for text that was already expanded by the VM.
///
/// `150` ships its markup with every `\v`/`\s`/`\cself` escape already resolved, so
/// measuring the measured block must not read the live banks a second time. The empty
/// answers only exist so the shared layout code can keep one `Vars` shape.
struct EmptyVars;

impl crate::textpic::Vars for EmptyVars {
    fn num(&self, _index: usize) -> i32 {
        0
    }

    fn text(&self, _index: usize) -> String {
        String::new()
    }
}

/// [`crate::textpic::Cells`] over the loaded databases.
struct PictureCells<'a> {
    databases: &'a crate::db::Databases,
}

impl crate::textpic::Cells for PictureCells<'_> {
    fn cdb(&self, ty: i32, row: i32, column: i32) -> Option<String> {
        self.databases
            .text(crate::db::Container::CData, ty, row, column)
            .map(str::to_owned)
            .or_else(|| {
                // Numeric-only cells have no string counterpart: a status picture that
                // reads 行動力 or 精力 out of the variable database gets its number in the
                // same column the text side cannot answer (CE242 re-paints slots 230/240
                // this way). Falling back to the number keeps the digits visible instead
                // of rendering an empty run.
                self.databases
                    .num(crate::db::Container::CData, ty, row, column)
                    .map(|value| value.to_string())
            })
    }

    fn udb(&self, ty: i32, row: i32, column: i32) -> Option<String> {
        self.databases
            .text(crate::db::Container::Data, ty, row, column)
            .map(str::to_owned)
            .or_else(|| {
                // See cdb: numeric-only variable-table cells render as their number.
                self.databases
                    .num(crate::db::Container::Data, ty, row, column)
                    .map(|value| value.to_string())
            })
    }
}

/// [`crate::textpic::Colours`] over the SystemDB palette.
struct PictureColours<'a> {
    databases: &'a crate::db::Databases,
}

impl crate::textpic::Colours for PictureColours<'_> {
    fn colour(&self, index: i32) -> Option<[u8; 3]> {
        self.databases.colour(index)
    }
}

impl crate::message::Colours for PictureColours<'_> {
    fn colour(&self, index: u32) -> Option<[u8; 3]> {
        self.databases.colour(index as i32)
    }
}

/// Per-frame borrow shim: the VM lives inside Game, so the host cannot borrow Game.
struct GameHost<'a> {
    screen: &'a mut Screen,
    screen_tint: &'a mut ScreenTint,
    screen_transition: &'a mut ScreenTransition,
    assets: &'a mut Assets,
    databases: &'a mut crate::db::Databases,
    sounds: &'a mut Vec<SoundCmd>,
    /// The real audio engine, when [`Game::enable_audio`] turned it on. `None` keeps
    /// `Host::sound` a pure recorder (tests, headless captures).
    #[cfg(feature = "audio")]
    audio: Option<&'a mut wolf_audio::Engine>,
    messages: &'a mut Vec<Message>,
    history: &'a mut Vec<Message>,
    transcript_revision: &'a mut u64,
    choices: &'a mut Option<Choices>,
    choice_touch_layout: &'a mut bool,
    /// content catalog; the host applies it where text leaves the VM.
    translator: &'a Translator,
    replies: &'a mut std::collections::VecDeque<ChoiceReply>,
    diagnostics: &'a mut BTreeMap<String, u64>,
    diagnostics_overflow: &'a mut u64,
    stats: &'a mut GameStats,
    key_bits: u32,
    /// Keys held on the previous frame, so message dismissal is edge-triggered.
    previous_keys: u32,
    /// Keys the engine key repeat allows this frame (wait polls only).
    repeat_bits: u32,
    /// Raw keyboard codes held this frame (scancode+100), for the device polls of
    /// opcode 123 that the key-config screen uses.
    raw_keys: &'a [i32],
    /// Raw pad codes held this frame (301..303).
    raw_pad_keys: &'a [i32],
    auto_advance: bool,
    auto_choice: bool,
    auto_choice_delay: u32,
    cursor: usize,
    /// Sys8 font size at the start of the frame, for text-picture measurement.
    default_font_px: f32,
    /// Retail raster face size, for the `\A-` path.
    base_font_px: f32,
    mouse: [i32; 2],
    /// Mouse movement since the previous frame, for `124 0x3000` fields 11/12.
    mouse_delta: [i32; 2],
    mouse_buttons: u32,
    previous_mouse_buttons: u32,
    /// Wheel notches consumed by this frame, for `124 0x3000` field 10.
    frame_wheel_delta: i32,
    /// Press edges carried from earlier frames (see `Game::pending_mouse`).
    pending_mouse: &'a mut u32,
    /// Mouse edge bits already spent by an earlier host or script consumer.
    mouse_consumed_bits: &'a mut u32,
    /// A message window owns this frame's mouse press.
    frame_mouse_blocked: bool,
    /// Touch-mode interaction flag (see [`Game::touch_mode`]).
    touch_mode: bool,
    /// Whether the title image menu includes its quit row.
    title_quit_enabled: bool,
    /// A blocking story scene owns the screen this frame (see
    /// [`Game::story_input_locked`]). Host picture polls use it to keep the
    /// parallel album icon from opening over a conversation.
    story_locked: bool,
    root: &'a Path,
    save_dir: &'a Path,
    save_summary_cache: &'a SaveSummaryCache,
    /// The installed map, for the `124 0x1000` coordinate queries.
    current_map: &'a Option<Map>,
    save_requests: &'a mut Vec<crate::savegame::SaveRequest>,
    map_requests: &'a mut Vec<MapRequest>,
    reserved_events: &'a mut std::collections::VecDeque<(u32, Vec<i32>, Vec<String>)>,
    pending_return_to_title: &'a mut bool,
    /// Set by opcode 175; the front-end polls [`Game::quit_requested`].
    quit: &'a mut bool,
}

impl GameHost<'_> {
    fn record_diagnostic(&mut self, text: String, delta: u64) {
        record_diagnostic_entry(self.diagnostics, self.diagnostics_overflow, text, delta);
    }

    fn note(&mut self, text: String) {
        self.record_diagnostic(text, 1);
        self.stats.unmodelled += 1;
    }

    /// Resolve a `220`/`221`/`222` file operand. A slot is one-based and maps to
    /// `<save_dir>/SaveDataNN.sav`; an explicit `Save/...` path maps into `save_dir`,
    /// and any other relative path is relative to the game root.
    ///
    /// `None` means the operand tried to leave those directories (an absolute path,
    /// a drive/UNC prefix, a NUL byte or a `..` component) and the caller must treat
    /// it as a missing file instead of resolving it.
    fn save_path(&self, file: &SaveTarget) -> Option<std::path::PathBuf> {
        match file {
            SaveTarget::Slot(slot) => Some(self.save_dir.join(format!("SaveData{slot:02}.sav"))),
            SaveTarget::Path(path) => {
                let normalized = path.replace('\\', "/");
                let (first, rest) = normalized
                    .split_once('/')
                    .map_or((normalized.as_str(), ""), |(first, rest)| (first, rest));
                // The save menu spells its slots `Save/SaveDataNN.sav`. That prefix
                // names the save directory, not a root-relative folder, so a custom
                // writable `save_dir` keeps working.
                let (base, relative) = if first.eq_ignore_ascii_case("save") && !rest.is_empty() {
                    (&self.save_dir, rest)
                } else {
                    (&self.root, normalized.as_str())
                };
                let relative = relative_path(relative)?;
                Some(base.join(relative))
            }
        }
    }

    /// 1 when the pointer is over the picture, 0 when not, -1 when there is no such
    /// picture (docs/OPCODE_124.md field 8).
    ///
    /// The test is a plain axis-aligned box that includes transparent pixels, as the
    /// engine documentation says: a picture hit area is its rectangle, not its alpha.
    fn hover(&mut self, number: i32) -> i32 {
        // Event 35 owns the album icon through a parallel hover/decide poll. A
        // story scene must not be able to open the album through that poll just
        // because the icon is still painted behind the dialogue.
        if number == -7 && self.story_locked {
            return 0;
        }
        hover_picture(
            self.screen,
            self.assets,
            self.mouse,
            number,
            self.touch_mode,
        )
    }

    /// Touch-mode escape hatch for CE132's raw keyboard/pad rebind polls.
    ///
    /// Returns true when the player triggers a tap, right-click cancel, or
    /// logical CANCEL bit so `key_code` can return WOLF Esc (127 = 100 + 27)
    /// and abort rebinding instead of softlocking without a physical keyboard.
    fn touch_rebind_cancel(&mut self) -> bool {
        if !self.touch_mode {
            return false;
        }
        let mouse_edge = crate::key::mouse_bits(self.mouse_buttons, self.previous_mouse_buttons);
        let matched = mouse_edge & (crate::key::OK | crate::key::CANCEL);
        if matched != 0 {
            *self.pending_mouse = 0;
            *self.mouse_consumed_bits |= matched;
            return true;
        }
        self.key_bits & crate::key::CANCEL != 0
    }

    /// Mouse buttons as fresh key bits for this frame.
    ///
    /// Only a press edge counts (see crate::key::mouse_bits); a held button looks
    /// like nothing so a menu polled every frame fires exactly once.
    fn mouse_key_bits(&mut self, query: wolf_vm::KeyQuery, banned: u32) -> u32 {
        if self.frame_mouse_blocked || !self.messages.is_empty() || self.choices.is_some() {
            return 0;
        }
        // A click already spent this frame belongs to the first consumer. Filter the
        // spent bits instead of the whole edge: a cancel poll must not erase a decide
        // click that is still waiting for the command poll.
        let pending = *self.pending_mouse;
        let bits =
            crate::key::mouse_bits(self.mouse_buttons, self.previous_mouse_buttons) | pending;
        let bits = mouse_click_for_poll(bits, query, banned, *self.mouse_consumed_bits);
        if bits == 0 {
            return 0;
        }
        *self.mouse_consumed_bits |= bits;
        bits
    }
}

/// Keeps the mouse edge bits the current `123` poll accepts and has not spent.
fn mouse_click_for_poll(bits: u32, query: wolf_vm::KeyQuery, banned: u32, consumed: u32) -> u32 {
    bits & crate::key::accepts(query) & !banned & !consumed
}

/// WOLF reports a mouse button as 0 released, 1 held, 2 pressed this frame.
fn mouse_state(held: bool, held_before: bool) -> i32 {
    if !held {
        0
    } else if held_before {
        1
    } else {
        2
    }
}

fn hover_picture_rect(dst: [f32; 4], number: i32, touch_mode: bool) -> [f32; 4] {
    let pad = if touch_mode
        && matches!(
            number,
            -7 | -5 | -4 | 1108 | 1109 | 1110 | 1117 | 12004 | 12005
        ) {
        10.0
    } else {
        0.0
    };
    let (mut left, mut top, mut right, mut bottom) = (
        dst[0] - pad,
        dst[1] - pad,
        dst[0] + dst[2] + pad,
        dst[1] + dst[3] + pad,
    );
    if touch_mode && matches!(number, 12004 | 12005) {
        let cx = dst[0] + dst[2] * 0.5;
        let cy = dst[1] + dst[3] * 0.5;
        let half_w = ((right - left) * 0.5).max(22.0);
        let half_h = ((bottom - top) * 0.5).max(32.0);
        left = cx - half_w;
        right = cx + half_w;
        top = cy - half_h;
        bottom = cy + half_h;
    } else {
        left = left.max(0.0);
        top = top.max(0.0);
        right = right.min(SCREEN_W as f32);
        bottom = bottom.min(SCREEN_H as f32);
    }
    [left, top, (right - left).max(0.0), (bottom - top).max(0.0)]
}

fn balloon_text_signature(picture: Option<&crate::picture::Picture>) -> Option<(bool, usize, u64)> {
    let picture = picture?;
    let mut hash = 0xcbf2_9ce4_8422_2325_u64;
    for byte in picture.text.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    Some((picture.hidden, picture.text.len(), hash))
}

/// 1 when the pointer is over the picture, 0 when not, -1 when there is no such
/// picture (docs/OPCODE_124.md field 8).
///
/// The test is a plain axis-aligned box that includes transparent pixels, as the
/// engine documentation says: a picture hit area is its rectangle, not its alpha.
///
/// It is the same test the script's `124` field 8 query uses, so a host rule
/// that asks "is the pointer still on this picture?" (see
/// [`crate::cursor_fallback`]) cannot disagree with what the script sees.
fn hover_picture(
    screen: &mut Screen,
    assets: &mut Assets,
    mouse: [i32; 2],
    number: i32,
    touch_mode: bool,
) -> i32 {
    let Some(picture) = screen.get(number) else {
        return -1;
    };
    if picture.hidden {
        return 0;
    }
    // A side panel is a click-to-toggle drawer, not a hover-triggered one.
    // Map events 8/11 poll this field every frame while the panel is parked
    // and call CE238/CE239's hide page whenever it answers 0. That re-runs
    // the whole erase animation every frame, which is both the visible handle
    // flicker and a measurable per-frame script load. Report a stable hover
    // for as long as the panel picture exists; opening and closing both go
    // through `try_side_panel_handle` and the host auto-retract watchdog.
    if matches!(number, 320 | 2300) {
        return match screen.get(number) {
            Some(picture) if !picture.hidden && picture.opacity > 0 => 1,
            Some(_) => 0,
            None => -1,
        };
    }
    // The hit box is the same rectangle the renderer draws: text metrics, window
    // box / native texture size, anchor, independent X/Y scale and the running 290
    // shift/shake. Sharing `picture_rect` keeps a click and the pixels it lands on
    // in one law. In particular a negative slot
    // is *not* automatically a full-screen layer: picture -7 is the 48x48 album
    // icon, and giving it the viewport as its box stole clicks from the data icon.
    let dst = if matches!(number, -7 | -5 | -4 | 1108 | 1109 | 1110 | 1117) {
        match picture_ink_rect_in(screen, assets, number) {
            Some(rect) => rect,
            None => return 0,
        }
    } else {
        let Some(rect) = screen.picture_rect(number, |file| assets.texture_size(file)) else {
            return -1;
        };
        rect
    };
    let hit = hover_picture_rect(dst, number, touch_mode);
    let (px, py) = (mouse[0] as f32, mouse[1] as f32);
    let inside_screen =
        mouse[0] >= 0 && mouse[1] >= 0 && px < SCREEN_W as f32 && py < SCREEN_H as f32;
    let over = inside_screen
        && px >= hit[0]
        && px < hit[0] + hit[2]
        && py >= hit[1]
        && py < hit[1] + hit[3];
    i32::from(over)
}

impl Host for GameHost<'_> {
    fn show_message(&mut self, text: &str, face: Option<i32>) {
        // A message shown by this same VM step must immediately stop later
        // parallel key polls from spending the click that belongs to the
        // message window. Without this, the night UI's permanent pollers could
        // consume the first click on a freshly opened system prompt and the
        // player had to interact with the sister to get rid of it.
        self.frame_mouse_blocked = true;
        // The engine keeps at most one message window: a new 101 replaces the old
        // text rather than stacking behind it.
        let text = self
            .translator
            .translate_in(TextContext::Message, text)
            .map_or_else(|| text.to_owned(), str::to_owned);
        let message = Message {
            text,
            face,
            frames: 0,
        };
        // The history copy is independent of the live window: advancing to the next
        // line must not move the transcript cursor, so frames start at zero.
        self.history.push(message.clone());
        if self.history.len() > HISTORY_LIMIT {
            let excess = self.history.len() - HISTORY_LIMIT;
            self.history.drain(..excess);
        }
        *self.transcript_revision = self.transcript_revision.wrapping_add(1);
        self.messages.clear();
        self.messages.push(message);
        self.stats.messages += 1;
    }

    fn message_dismissed(&mut self) -> bool {
        // A human dismisses messages with the confirm key or a left click. Both are
        // edges: a held button/key must not run through a whole conversation. A
        // level-triggered confirm skips every consecutive line the moment it appears.
        let fresh_click = self.mouse_buttons & 1 != 0 && self.previous_mouse_buttons & 1 == 0;
        let carried_click = *self.pending_mouse & crate::key::OK != 0;
        let clicked =
            (fresh_click || carried_click) && *self.mouse_consumed_bits & crate::key::OK == 0;
        let confirmed = self.key_bits & !self.previous_keys & crate::key::OK != 0;
        if clicked {
            *self.mouse_consumed_bits |= crate::key::OK;
        }
        // A headless run dismisses them immediately so a scripted capture can walk
        // through a conversation.
        self.auto_advance || confirmed || clicked
    }

    fn close_message(&mut self) {
        self.messages.clear();
    }

    fn show_choices(&mut self, options: &[String]) {
        // Choices are handled by `Game::handle_choice_input` before the VM
        // step. Parallel polls in the same step must not also spend the click.
        self.frame_mouse_blocked = true;
        // Opcode 102 hands over the script's raw strings. An empty string is an
        // optional action whose label the current branch never wrote; WOLF paints no
        // row for it (the measured five-row night menu has six raw strings, the last
        // one a bare \cself[5] that resolves empty). Keep the original index so the
        // case table still maps correctly when a conditional row sits in the middle.
        let mut visible = Vec::with_capacity(options.len());
        let mut sources = Vec::with_capacity(options.len());
        let hide_title_quit =
            !self.title_quit_enabled && crate::choice::is_title_image_menu(options);
        for (index, option) in options.iter().enumerate() {
            if hide_title_quit && index == 2 && option == "menu3" {
                continue;
            }
            let translated = self
                .translator
                .translate_in(TextContext::Choice, option)
                .map_or_else(|| option.clone(), str::to_owned);
            // Opcode 102 hands over the script's raw string, which can carry WOLF
            // style escapes (`\c[...]`, `\f[...]`, inline icon codes). The choice
            // renderer draws plain text, so an unstripped escape leaks into the row as
            // a missing-glyph diamond ("红茶 ♦ 2000" in the tea menu). Strip the markup
            // before measuring and drawing; empty labels stay skipped so the source
            // index still maps to the script's case table.
            let stripped = wolf_format::messagetext::strip(&translated);
            if stripped.trim().is_empty() {
                continue;
            }
            visible.push(stripped);
            sources.push(index);
        }
        // A prompt with no non-empty labels would be unanswerable; fall back to the
        // raw list so the script can still be driven (data has never hit this).
        if visible.is_empty() {
            for (index, option) in options.iter().enumerate() {
                visible.push(option.clone());
                sources.push(index);
            }
        }
        *self.choices = Some(Choices {
            options: visible,
            sources,
            frames: 0,
        });
        *self.choice_touch_layout = self.touch_mode;
        self.stats.choices += 1;
    }

    fn choice_made(&mut self) -> Option<ChoiceReply> {
        if let Some(reply) = self.replies.pop_front() {
            *self.choices = None;
            *self.choice_touch_layout = false;
            return Some(reply);
        }
        // A delay of 0 clicks the instant the script asks. Any larger value lets the
        // prompt live for that many frames first, which turns a menu loop into one
        // step per frame instead of a spin that burns the whole frame budget.
        let settled = self
            .choices
            .as_ref()
            .is_none_or(|choices| choices.frames >= self.auto_choice_delay);
        if self.auto_choice && settled {
            let source = self
                .choices
                .as_ref()
                .and_then(|choices| choices.sources.get(self.cursor).copied())
                .unwrap_or(self.cursor);
            *self.choices = None;
            *self.choice_touch_layout = false;
            return Some(ChoiceReply::Index(source));
        }
        None
    }

    fn picture(&mut self, cmd: &PictureCmd) {
        self.screen.apply(cmd);
        self.stats.pictures += 1;
        // Text pictures size themselves from their laid-out block. The VM has already
        // expanded every escape, so a blank variable source is enough here; use the live
        // database and palette for `\cdb`/`\c` that survive the expansion.
        if cmd.action != wolf_vm::PictureAction::Erase
            && PictureKind::from_code(cmd.kind).is_text()
            && !cmd.text.is_empty()
        {
            let vars = EmptyVars;
            let cells = PictureCells {
                databases: self.databases,
            };
            let colours = PictureColours {
                databases: self.databases,
            };
            let ctx = crate::textpic::Ctx {
                vars: &vars,
                cells: &cells,
                colours: &colours,
                default_font_px: self.default_font_px,
                base_font_px: self.base_font_px,
            };
            let (width, height) = if cmd.number == BALLOON_BODY_TEXT_PICTURE {
                crate::textpic::block_size_message(&cmd.text, &ctx)
            } else {
                crate::textpic::block_size(&cmd.text, &ctx)
            };
            if let Some(picture) = self.screen.get_mut(cmd.number) {
                picture.text_size = Some((width.ceil() as i32, height.ceil() as i32));
            }
        }
        // Warm the image cache for file pictures while the frame is running, so the
        // render path never blocks on a decode: by the time the frame ends, every picture
        // on screen already has its size (and usually its pixels) resident.
        if !PictureKind::from_code(cmd.kind).is_text() && !cmd.file.is_empty() {
            let _ = self.assets.texture_size(&cmd.file);
        }
    }

    fn sound(&mut self, cmd: &SoundCmd) {
        self.sounds.push(cmd.clone());
        self.stats.sounds += 1;
        // The VM already decoded opcode 140 into this SoundCmd; the engine does the
        // play/stop with the right volume and loop rules. Silently skipped when audio is
        // off, so headless captures and tests stay deterministic.
        #[cfg(feature = "audio")]
        if let Some(audio) = self.audio.as_mut() {
            audio.apply_sound_cmd(cmd);
        }
    }

    fn sound_db(&mut self, db_type: i32, entry: u16) -> Option<(String, i32)> {
        let resolved = self.databases.sound_entry(db_type, entry);
        if resolved.is_none() {
            self.record_diagnostic(format!("140 sound DB {db_type}/{entry}: no entry"), 0);
        }
        resolved
    }

    fn database_cell(
        &mut self,
        container: wolf_vm::DbContainer,
        db_type: i32,
        row: i32,
        column: i32,
    ) -> Option<i32> {
        let container = crate::db::Container::from(container);
        self.databases
            .engine_num(container, db_type, row, column)
            .or_else(|| {
                self.databases
                    .row_exists(container, db_type, row)
                    .then(|| self.databases.num(container, db_type, row, column))
                    .flatten()
            })
    }

    fn database_string(
        &mut self,
        container: wolf_vm::DbContainer,
        db_type: i32,
        row: i32,
        column: i32,
    ) -> Option<String> {
        // `\cdb[...]`-style escapes address the same cells as opcode 250. The
        // engine cell layer wins over the static table, exactly like a numeric
        // read, so a save that rewrote the player name is what the dialogue shows.
        let container = crate::db::Container::from(container);
        self.databases
            .engine_text(container, db_type, row, column)
            .map(str::to_owned)
            .or_else(|| {
                self.databases
                    .text(container, db_type, row, column)
                    .map(str::to_owned)
            })
            .or_else(|| {
                // Most cells the scripts read this way are numeric: CE242 paints
                // `行動力\cdb[0:12:8]/\cdb[0:12:9]` and CE242's stamina twin reads
                // columns 6/7. A numeric cell has no string value, so without this
                // fallback the escape expands to nothing and the HUD loses its
                // digits. This mirrors PictureCells::cdb, the renderer's own
                // database reader.
                self.databases
                    .engine_num(container, db_type, row, column)
                    .map(|value| value.to_string())
            })
            .or_else(|| {
                self.databases
                    .num(container, db_type, row, column)
                    .map(|value| value.to_string())
            })
    }

    fn set_database_cell(
        &mut self,
        container: wolf_vm::DbContainer,
        db_type: i32,
        row: i32,
        column: i32,
        value: i32,
    ) -> bool {
        let container = crate::db::Container::from(container);
        self.databases
            .set_num(container, db_type, row, column, value);
        self.stats.database_writes += 1;
        true
    }

    fn database(&mut self, op: &DbOp) -> Option<DbValue> {
        self.stats.databases += 1;
        // Which of the three .dat files this addresses is (flags >> 8) & 3, verified on
        // 2,195 labelled sites with no exceptions (docs/OPCODE_250.md section 3.2). The
        // interpreter decodes it, so no flags work is left here.
        let container = crate::db::Container::from(op.container);
        let row = op.data_id;
        // Bit 12 clear means the cell is written, and the operator is (flags >> 4) & 7.
        // A write never hands a value back: the source of truth is the table.
        if op.direction == wolf_vm::DbDirection::Write {
            // A write must land on the labelled cell straight away: writing the numeric
            // pair would create a stray row in the wrong type instead of failing loudly.
            let (db_type, column) = resolve_cell(self.databases, self.stats, op, container);
            // Row -2 is not a row: the operand is the table's new row count and the
            // column is a leftover the editor never clears (docs/OPCODE_250.md
            // section 3.5). CE191 pc30 sets 万能ウィンドウ to 2 and then writes rows 0
            // and 1 by hand; CE157 pc28 sets a table to 0 under the comment 全部消去;
            // every 一覧算出 event empties its scratch table this way before refilling it.
            // Nothing is handed back: the interpreter drops a write's answer.
            if row == crate::db::ROW_COUNT_SET {
                if let Some(DbValue::Num(count)) = op.source.as_ref() {
                    self.databases.set_row_count(container, db_type, *count);
                    self.stats.database_row_counts += 1;
                } else {
                    self.note(format!(
                        "250 RowCount: {container:?} ({db_type}, -2, {column}) carries no count"
                    ));
                }
                return None;
            }
            if column == crate::db::ROW_CLEAR_COLUMN {
                // Column -2 is not a column: clear every field of the addressed row.
                // CE75 pc169 does this under 強制全回復, and the battle copy events
                // CE79/CE143/CE144/CE171 clear each temporary table row before filling it.
                if self.databases.clear_row(container, db_type, row) {
                    self.stats.database_writes += 1;
                } else {
                    self.note(format!(
                        "250 RowClear: {container:?} ({db_type}, {row}) has no such type"
                    ));
                }
                return None;
            }
            match op.source.as_ref() {
                Some(DbValue::Num(operand)) => {
                    // A row the table holds is the base of the arithmetic. A row past the
                    // end -- the 100+n runtime slots, or a row a script grew into -- must
                    // start from zero: reading it through `num` would clamp onto the last
                    // row of the file and, say, add this character's HP to the last one's.
                    let current = self
                        .databases
                        .engine_num(container, db_type, row, column)
                        .or_else(|| {
                            self.databases
                                .row_exists(container, db_type, row)
                                .then(|| self.databases.num(container, db_type, row, column))
                                .flatten()
                        })
                        .unwrap_or(0);
                    let value = combine_cell(op.op, current, *operand);
                    self.databases
                        .set_num(container, db_type, row, column, value);
                    self.stats.database_writes += 1;
                }
                Some(DbValue::Str(text)) => {
                    self.databases
                        .set_text(container, db_type, row, column, text);
                    self.stats.database_writes += 1;
                }
                None => self.note(format!(
                    "250 DatabaseWrite: {container:?} ({db_type}, {row}, {column}) carries no value"
                )),
            }
            return None;
        }
        // Labels are authoritative, not a fallback. The editor numbering drifts from
        // the file's numbering (it counts separator types the .dat does not), and the
        // numeric pair can even hit a *different* table that happens to have a cell at
        // that address: CE105 asks for the party table member 1 as (3, 0, 1), but
        // CDataBase type 3 is 属性耐性, whose row 0 is all 100s. Reading numerically
        // first returned 100 and the status panel was drawn for a non-existent
        // character id. Resolve the labels first; a table without labels simply
        // returns the original pair.
        let (db_type, column) = resolve_cell(self.databases, self.stats, op, container);
        if row == crate::db::ROW_COUNT_QUERY {
            // CE48 pc153 reads (0, -1, 33) as the loop bound over every row of
            // 主人公ステータス; the engine answers with the row count. CE75 pc42 uses the
            // same read on 状態設定 to raise 「状態IDが大きすぎます」.
            let count = self.databases.row_count(container, db_type).unwrap_or(0);
            return Some(DbValue::Num(i32::try_from(count).unwrap_or(i32::MAX)));
        }
        let wants_text = op
            .destination
            .is_some_and(|target| wolf_vm::magic::Magic::is_string_slot(target, false));
        if column == crate::db::FIRST_EMPTY_COLUMN {
            // CE58 pc10 looks for the first row with no fields set before learning a
            // skill; the engine answers with a row index of this table.
            let row = self
                .databases
                .first_empty_row(container, db_type)
                .unwrap_or(0);
            return Some(DbValue::Num(row));
        }
        if row == crate::db::ROW_NAME_COLUMN && column == crate::db::ROW_NAME_COLUMN {
            // Type metadata, not a row name. The original handler (0x460bb0) checks
            // `row == -3 && column == -3`, then branches on flags bit 16:
            //   * set: answer the resolved type number (CE270 asks for the numeric
            //     id of メッセージウィンドウ種類 and stores it in self[90]);
            //   * clear: answer the type's editor name.
            // CE265's `(26, -1, 0)` row-count read and `(26, 0, -3)` row-name read
            // are different forms and must keep their existing branches below.
            if op.flags & 0x1_0000 != 0 {
                return Some(DbValue::Num(db_type));
            }
            return Some(DbValue::Str(
                self.databases
                    .type_name(container, db_type)
                    .unwrap_or_default()
                    .to_owned(),
            ));
        }
        if column == crate::db::ROW_NAME_COLUMN {
            // CE265/CE267 read the editor name of one row, not a field: type 26 is
            // メッセージウィンドウ種類 and type 24 is 顔グラフィック名, and the
            // destination is an event self variable (e.g. 1_600_007), which the VM
            // can hold as a string. The name comes from the .project companion (the
            // .dat carries no labels), so a table built without one answers empty
            // rather than a wrong value. Always a Str: the cell is a name; the VM
            // stores it with store_str, which a numeric-only destination ignores.
            let name = self
                .databases
                .row_name(container, db_type, row)
                .unwrap_or_default()
                .to_owned();
            return Some(DbValue::Str(name));
        }
        if column < 0 {
            // Any other negative column is still unverified. Do not clamp a negative
            // column onto a real field; answer empty and say so.
            self.note(format!(
                "250 DatabaseAccess: {container:?} ({db_type}, {row}, {column}) flags {:#x} labels {:?}/{:?} negative column not modelled",
                op.flags,
                op.type_label.as_deref().unwrap_or(""),
                op.field_label.as_deref().unwrap_or("")
            ));
            return Some(if wants_text {
                DbValue::Str(String::new())
            } else {
                DbValue::Num(0)
            });
        }
        // The engine cell layer first: it holds what a script wrote and what the save
        // carried, and it is the only place a runtime row (`100 + n`, or a row past a
        // shrunk count) can live.
        if let Some(value) = self.databases.engine_num(container, db_type, row, column) {
            return Some(DbValue::Num(value));
        }
        if let Some(text) = self.databases.engine_text(container, db_type, row, column) {
            return Some(DbValue::Str(text.to_owned()));
        }
        if self.databases.row_exists(container, db_type, row) {
            if let Some(value) = lookup_cell(self.databases, container, db_type, row, column) {
                return Some(value);
            }
        } else if row >= crate::db::EXTENSION_ROW_BASE {
            // `100 + n` battle slots: CE239 reads (0, 100, 0) as a character name while
            // CDataBase type 0 has 17 rows, so no file can answer. An untouched slot is
            // empty rather than missing. The destination decides which empty: a read into
            // a string variable wants "", a numeric one wants 0.
            self.stats.database_slots += 1;
            let wants_text = op
                .destination
                .is_some_and(|target| wolf_vm::magic::Magic::is_string_slot(target, false));
            return Some(if wants_text {
                DbValue::Str(String::new())
            } else {
                DbValue::Num(0)
            });
        } else if row >= 0 && self.databases.has_runtime_row_count(container, db_type) {
            // A row a run-time `250` row-count shrink dropped (set_row_count keeps the
            // cell layer consistent, so `row_exists` is already false here). The battle
            // copy events clear a temporary table to 0 rows and refill it; a read that
            // still uses an old address must answer EMPTY, not the stale cell the file
            // might still carry -- docs/BATTLE.md section 2.5 only shows the clear, but
            // the engine drops the rows, so a dropped row is absence, not a value.
            // Deliberately gated on a *runtime* count: a row past the file's own height
            // with no shrink stays unanswered, because that is the label-drift signal.
            self.stats.database_row_out_of_range += 1;
            return Some(if wants_text {
                DbValue::Str(String::new())
            } else {
                DbValue::Num(0)
            });
        }
        // A COLUMN past the table's own field count is an EMPTY cell, not a broken
        // label: a field the .dat does not declare cannot hold a value on ANY row, so
        // the row is irrelevant. THIS game was built from a battle template larger than
        // the shipped .dat: 戦闘時一時ステータス has 16 fields (no 装備中の武器/装備中の
        // 防具1..4) and 敵キャラ個体デ—タ has 9 (no 基本命中率/回避率/取得経験値/入手…).
        // The engine answers a Variant default for a field it does not hold, so answer
        // 0/"" and count it apart from the reads that miss because a label truly failed
        // to resolve. A row past the count is deliberately left unanswered (a shrunk or
        // cleared table must not serve a stale value), so this branch is column-only.
        if self
            .databases
            .field_count(container, db_type)
            .is_some_and(|fields| fields > 0 && usize::try_from(column).is_ok_and(|c| c >= fields))
        {
            self.stats.database_out_of_schema += 1;
            return Some(if wants_text {
                DbValue::Str(String::new())
            } else {
                DbValue::Num(0)
            });
        }
        // The labels ride along, because they are the only clue that a drifted type id is
        // the reason the read missed (an unresolvable label means the .project walk lost
        // the record, not that the script is wrong).
        self.note(format!(
            "250 DatabaseAccess: {container:?} ({db_type}, {row}, {column}) flags {:#x} labels {:?}/{:?} unanswered",
            op.flags,
            op.type_label.as_deref().unwrap_or(""),
            op.field_label.as_deref().unwrap_or("")
        ));
        None
    }

    /// 201 SetMoveRoute. Marked dead on purpose: every one of this game's five registered
    /// maps is a single fixed screen (docs/HANDOFF_M0.md section 4), so there is no scrolling
    /// map layer for a route to move through. The only shipped uses are the title/menu
    /// background walk, which draws no map layer and is not visible. The note is kept (not
    /// swallowed) so an unexpected map command would still surface in diagnostics.
    fn move_route(&mut self, target: i32, route: &[wolf_format::command::RouteCommand]) {
        let _ = target;
        self.note(format!(
            "201 SetMoveRoute: {} command(s) not applied (no map layer yet)",
            route.len()
        ));
    }

    fn teleport(&mut self, target: i32, map: i32, x: i32, y: i32, options: i32) {
        self.map_requests.push(MapRequest {
            target,
            map,
            x,
            y,
            options,
        });
    }

    fn change_color(&mut self, colour: i32, frames: i32) {
        // `151` is a whole-screen tint the engine applies to the map and the screen-layer
        // pictures; the store ramps it over `frames` and the renderer multiplies it in.
        self.screen_tint.set(colour, frames);
    }

    fn transition_install(&mut self, kind: i32, flags: i32) {
        // 160 stores the setting and loads the mask; it draws nothing and does not
        // block. The duration is `flags & 0xffff` (FUN_0045cdd0), the wait bit is
        // 0x1_0000, and `kind < 0` means "no mask" (the only shipped call, CE48 pc145
        // [-1, 65546], is a 10-frame dissolve without one).
        self.screen_transition.install(kind, flags);
        let mask = if self.screen_transition.wants_mask() {
            "mask not drawn, uniform dissolve"
        } else {
            "no mask"
        };
        self.note(format!(
            "160 InstallTransition: kind {kind} flags {flags:#x} ({} frame(s), {mask})",
            self.screen_transition.duration()
        ));
    }

    fn transition_prepare(&mut self) {
        // 161 copies the composited screen into the engine's old-frame graph; the host
        // takes the request at the start of the next frame and freezes the frame texture.
        self.screen_transition.prepare();
        self.note("161 PrepareTransition: freezing the current frame".to_owned());
    }

    fn transition_execute(&mut self) {
        // 162 starts the dissolve and the interpreter blocks for the duration. An execute
        // while one is already running is ignored (FUN_0045ceb0 keeps the one in flight).
        let running = self.screen_transition.is_active();
        self.screen_transition.execute();
        if !running {
            self.note(format!(
                "162 ExecuteTransition: dissolving over {} frame(s)",
                self.screen_transition.duration()
            ));
        }
    }

    /// 270 Party. Marked dead on purpose: this game has no party/combat system to model
    /// (docs/HANDOFF_M0.md section 4 - battle tables are template residue), and the shipped
    /// calls only reconfigure an unseen roster before a screen-fixed map. Arguments are
    /// counted in the note so an unexpected data change would still be visible.
    fn party(&mut self, args: &[i32]) {
        self.note(format!(
            "270 Party: {} argument(s) recorded only",
            args.len()
        ));
    }

    fn scroll(&mut self, args: &[i32]) {
        self.note(format!(
            "281 Scroll: {} argument(s) recorded only",
            args.len()
        ));
    }

    fn effect(&mut self, kind: i32, duration: i32, args: &[i32]) {
        // Colour effects belong to the picture store, not to the interpreter, because they
        // outlive the instruction: a type 5 flash keeps cycling for as long as the picture
        // exists. Every kind this game ships (0,1,2,3,4,5,7,8,9,10) is handled there - see
        // Screen::effect. A false here therefore means either an unsupported kind (never
        // present in the shipped data) or, far more often, that the instruction's target
        // picture range holds no live picture yet, which the real engine treats as a no-op
        // too. Only the first case is a real gap; keep them apart rather than silently
        // swallowing either.
        if !self.screen.effect(kind, duration, args) {
            if crate::picture::Screen::effect_kind_supported(kind) {
                self.note(format!(
                    "290 Effect: kind {kind} for {duration} frame(s) ({} args) has no live picture in its range (no-op)",
                    args.len()
                ));
            } else {
                self.note(format!(
                    "290 Effect: kind {kind} for {duration} frame(s) ({}) is not modelled (template residue; zero uses in this game)",
                    args.len()
                ));
            }
        }
    }

    fn save_load(&mut self, op: &SaveOp) -> Option<DbValue> {
        let Some(path) = self.save_path(&op.file) else {
            // A path that leaves the data root or the save directory is treated like
            // a missing file: probes answer 0, writes record a diagnostic and do
            // nothing.
            match op.opcode {
                221 => return Some(DbValue::Num(0)),
                220 => self.note(format!(
                    "220 SaveLoad: rejected file operand outside the data root: {:?}",
                    op.file
                )),
                222 => self.note(format!(
                    "222 SaveGame: rejected file operand outside the data root: {:?}",
                    op.file
                )),
                _ => {}
            }
            return None;
        };
        match op.opcode {
            220 => {
                if op.mode == 1 {
                    // A full load replaces the screen and every normal variable, so it
                    // cannot run while `Game` is borrowed field-by-field by the VM.
                    // Queue it; `Game::frame` applies it right after the VM step.
                    self.save_requests
                        .push(crate::savegame::SaveRequest::Load(path));
                } else {
                    // A full save needs the map template and every live VM bank, so it
                    // is queued for the same post-step slot as a load.
                    self.save_requests
                        .push(crate::savegame::SaveRequest::Save(path));
                }
                None
            }
            221 => {
                let is_system_save = path == self.save_dir.join("System.sav");
                let loaded = self.save_summary_cache.parsed_save(&path, || {
                    crate::savegame::read_save(&path).ok().or_else(|| {
                        if is_system_save {
                            crate::savegame::read_save(&self.root.join("Save").join("System.sav"))
                                .ok()
                        } else {
                            None
                        }
                    })
                });
                match loaded {
                    Some(save) => save_address(&save, op).or(Some(DbValue::Num(0))),
                    // A missing slot is the normal "no save here" answer: 221 is used for
                    // existence probes (docs/engine/OPCODE_220_SAVE.md section 3.3).
                    None => Some(DbValue::Num(0)),
                }
            }
            222 => {
                let loaded = crate::savegame::read_save(&path).or_else(|err| {
                    if path == self.save_dir.join("System.sav") {
                        crate::savegame::read_save(&self.root.join("Save").join("System.sav"))
                    } else {
                        Err(err)
                    }
                });
                match loaded {
                    Ok(mut save) => {
                        if write_save_address(&mut save, op) {
                            match crate::savegame::write_save(&path, &save) {
                                Ok(()) => self.save_summary_cache.invalidate(),
                                Err(err) => self.note(format!("222 SaveGame: {err}")),
                            }
                        } else {
                            self.note(format!(
                                "222 SaveGame: address {} is outside every bank",
                                op.address
                            ));
                        }
                    }
                    Err(err) => self.note(format!("222 SaveGame: {err}")),
                }
                None
            }
            _ => None,
        }
    }

    fn reserve(&mut self, event: wolf_vm::exec::EventId) {
        self.reserve_with_args(event, &[], &[]);
    }

    fn reserve_with_args(
        &mut self,
        event: wolf_vm::exec::EventId,
        args: &[i32],
        strings: &[String],
    ) {
        self.reserved_events
            .push_back((event, args.to_vec(), strings.to_vec()));
    }

    /// 106 ShowDebugMessage. Benign on purpose: this is the script's own debug print, not a
    /// missing feature. It is recorded under `diagnostics` (never `warnings`), so it can be
    /// inspected during a smoke run without being mistaken for an unmodelled instruction.
    fn debug_message(&mut self, text: &str) {
        self.record_diagnostic(format!("106 debug line: {text}"), 1);
    }

    fn clear_debug(&mut self) {}

    fn return_to_title(&mut self) {
        *self.pending_return_to_title = true;
    }

    fn end_game(&mut self) {
        // The title's third option おわる reaches this through CE42. A port must not
        // tear down its window from inside the interpreter, so publish the intent and
        // let the front-end quit its own loop after the frame.
        *self.quit = true;
    }

    fn pro_feature(&mut self, kind: i32, ms: i32) {
        self.note(format!(
            "1000 ProFeature: type {kind} ({ms} ms) not modelled"
        ));
    }

    fn log(&mut self, level: LogLevel, text: &str) {
        match level {
            LogLevel::Warn | LogLevel::Error => {
                self.stats.warnings += 1;
                self.record_diagnostic(text.to_owned(), 1);
            }
            LogLevel::Info => self.note(text.to_owned()),
            LogLevel::Trace => {}
        }
    }

    fn key_code(&mut self, query: wolf_vm::KeyQuery, banned: u32) -> i32 {
        match query.device {
            // The key-config screen polls a device directly: it wants the raw key
            // code the player just pressed, not the logical decide/cancel code.
            crate::key::DEVICE_KEYBOARD => {
                if let Some(code) = self.raw_keys.first().copied() {
                    code
                } else if self.touch_rebind_cancel() {
                    127
                } else {
                    0
                }
            }
            crate::key::DEVICE_PAD => {
                if let Some(code) = self.raw_pad_keys.first().copied() {
                    code
                } else if self.touch_rebind_cancel() {
                    127
                } else {
                    0
                }
            }
            crate::key::DEVICE_MOUSE => 0,
            _ => {
                // The request decides which keys count: a poll that only accepts
                // decide must read 0 while the player holds a direction. A mouse
                // click joins the held keyboard bits as an edge, so the command
                // menus (opcode 123) react to the mouse too. A keyboard key that
                // already answers the poll returns first, so this frame's click
                // stays available to the next parallel poll or host hotspot.
                let base = if query.wait {
                    self.repeat_bits
                } else {
                    self.key_bits
                };
                let banned = crate::key::from_wolf_bits(banned);
                let code = crate::key::code_for(base, query, banned);
                if code != crate::key::CODE_NONE {
                    return code;
                }
                let held = base | self.mouse_key_bits(query, banned);
                crate::key::code_for(held, query, banned)
            }
        }
    }

    fn key_code_auto(&mut self, query: wolf_vm::KeyQuery, auto: u32, banned: u32) -> i32 {
        // Opcode 125 exists exactly for script-driven input: the key bits it names
        // are pressed even when the player is not touching the keyboard. The mouse
        // joins in too, so a scripted menu and a real click follow the same path.
        if query.device != 0 {
            return self.key_code(query, banned);
        }
        // A script-driven press is already an intent for this frame; the repeat
        // timing only applies to keys the player holds down.
        let base = if query.wait {
            self.repeat_bits
        } else {
            self.key_bits
        };
        let banned = crate::key::from_wolf_bits(banned);
        let keyed = base | crate::key::from_wolf_bits(auto);
        let code = crate::key::code_for(keyed, query, banned);
        if code != crate::key::CODE_NONE {
            return code;
        }
        let held = keyed | self.mouse_key_bits(query, banned);
        crate::key::code_for(held, query, banned)
    }

    fn picture_state(&mut self, number: i32, field: i32) -> Option<i32> {
        // Fields 8 and 9 answer for a picture that does not exist either (-1 vs 0),
        // so they run before the existence check below.
        if field == 8 {
            return Some(self.hover(number));
        }
        if field == 9 {
            return Some(i32::from(self.screen.get(number).is_some()));
        }
        let picture = self.screen.get(number)?;
        let (shift_x, shift_y) = picture.effect_offset();
        match field {
            // `290` keeps its displacement outside the script-owned x/y fields.
            // Opcode 124 is a query of where the picture is now drawn, so expose
            // the shifted coordinate. CE223 combines fields 0 and 2 to size the
            // BGM/SE slider hit box and otherwise checks the unshifted panel.
            0 => Some(picture.x.saturating_add(shift_x.round() as i32)),
            1 => Some(picture.y.saturating_add(shift_y.round() as i32)),
            2 | 3 => {
                let kind = picture.kind;
                let file = picture.file.clone();
                let split = picture.split;
                let window = picture.window.unwrap_or((0, 0));
                let measured = picture.text_size;
                let (width, height) = if let Some(size) = measured {
                    size
                } else if kind.is_window() {
                    window
                } else {
                    self.assets
                        .texture_size(&file)
                        .map(|(width, height)| {
                            let columns = split.0.max(1);
                            let rows = split.1.max(1);
                            (
                                i32::try_from(width / columns).unwrap_or(i32::MAX),
                                i32::try_from(height / rows).unwrap_or(i32::MAX),
                            )
                        })
                        .unwrap_or(window)
                };
                Some(if field == 2 { width } else { height })
            }
            4 => picture.extras.first().copied(),
            10 => Some(if PictureKind::from_code(picture.kind as u8).is_text() {
                1
            } else {
                -1
            }),
            _ => None,
        }
    }

    fn character_state(&mut self, target: i32, field: i32) -> Option<i32> {
        // Map events carry tile coordinates; fields 6/7 are the same position in
        // pixels (16 px per tile).
        // Target -2 is the mouse pointer sentinel in WOLF RPG opcode 124. Map event 14
        // (night mouse tracking) reads fields 6/7 into self[0]/self[1] to drive Picture 2999
        // (cursor icon: hand1.png, look.png, talk.png).
        if target == -2 {
            let tile = crate::tilemap::TILE_PX as i32;
            return match field {
                0 | 2 => Some(self.mouse[0] / tile),
                1 | 3 => Some(self.mouse[1] / tile),
                6 => Some(self.mouse[0]),
                7 => Some(self.mouse[1]),
                _ => None,
            };
        }
        if target < 0 {
            return None;
        }
        let event = self
            .current_map
            .as_ref()?
            .events
            .iter()
            .find(|event| event.id == target as u32)?;
        match field {
            2 => Some(event.x as i32),
            3 => Some(event.y as i32),
            6 => Some(event.x as i32 * crate::tilemap::TILE_PX as i32),
            7 => Some(event.y as i32 * crate::tilemap::TILE_PX as i32),
            _ => None,
        }
    }

    fn engine_state(&mut self, field: i32) -> Option<i32> {
        match field {
            // Static map id and BGM data id: both unset in the port so far.
            0 => Some(0),
            1 => Some(-1),
            7 => Some(mouse_state(
                self.mouse_buttons & 1 != 0,
                self.previous_mouse_buttons & 1 != 0,
            )),
            8 => Some(mouse_state(
                self.mouse_buttons & 2 != 0,
                self.previous_mouse_buttons & 2 != 0,
            )),
            9 => Some(mouse_state(
                self.mouse_buttons & 4 != 0,
                self.previous_mouse_buttons & 4 != 0,
            )),
            10 => Some(self.frame_wheel_delta),
            11 => Some(self.mouse_delta[0]),
            12 => Some(self.mouse_delta[1]),
            20 => Some(self.mouse[0]),
            21 => Some(self.mouse[1]),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::key;

    fn data_root() -> PathBuf {
        if let Ok(value) = std::env::var("WOLF_DATA_ROOT") {
            if !value.is_empty() {
                return PathBuf::from(value);
            }
        }
        let mut path = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        path.pop();
        path.pop();
        path.push("work");
        path.push("full");
        path
    }

    fn have_data() -> Option<PathBuf> {
        let root = data_root();
        if root.join("BasicData").join("CommonEvent.dat").is_file() {
            Some(root)
        } else {
            eprintln!("skipping: no game data at {}", root.display());
            None
        }
    }

    #[test]
    fn a_save_written_from_a_retail_template_round_trips() {
        let Some(root) = have_data() else { return };
        let mut template = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        template.pop();
        template.pop();
        template.push("work");
        template.push("retail_backup");
        template.push("Save");
        template.push("SaveData01.sav");
        let Ok(bytes) = std::fs::read(&template) else {
            eprintln!("skipping: no retail save at {}", template.display());
            return;
        };
        let mut game = Game::new(&root).expect("game");
        game.base_save = Some(wolf_save::SaveFile::parse(&bytes).expect("template parses"));
        game.vm.vars.set(7, 4321);
        game.vm.vars.set_sys(3, 111);
        game.vm.vars.set_sys(4, 222);
        game.set_playtime_frames(1234);

        let mut out = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        out.push("..");
        out.push("..");
        out.push("target");
        out.push("test-scratch");
        std::fs::create_dir_all(&out).expect("scratch dir");
        out.push("savegame-roundtrip.sav");
        let written = game.save_to(&out).expect("save");
        assert!(written > 300_000, "{written} bytes");

        let save = crate::savegame::read_save(&out).expect("re-read");
        assert_eq!(save.part3.normal_var(7), Some(4321));
        assert_eq!(save.part2.vars3_21[0], 1234);
        assert_eq!(save.part2.vars3_21[9], 111);
        assert_eq!(save.part2.vars3_21[10], 222);
    }

    #[test]
    fn a_load_restores_normal_strings_self_banks_and_bgm() {
        let Some(root) = have_data() else { return };
        let path = root.join("Save").join("SaveData01.sav");
        if !path.is_file() {
            eprintln!("skipping: no save at {}", path.display());
            return;
        }
        let mut game = Game::new(&root).expect("game");
        game.load_save(&path).expect("load");
        // mds1[0] is the hero's display name variable; it used to stay at whatever the
        // live session held because the loader only copied the numeric row.
        assert_eq!(game.vm.vars.get_str(0), "强壮 ");
        // Event 270 (the daily loop) left CSelf42 = 512 in the save's durable bank.
        let bank = game.vm.vars.common_self.get(&270).expect("event 270 bank");
        assert_eq!(bank.get(42), 512);
        // The save's running track is BGM/none.mp3 at volume 70.
        assert_eq!(game.current_bgm, Some(("BGM/none.mp3".to_owned(), 70)));
    }

    #[test]
    fn an_event_started_after_a_load_sees_the_saved_self_variables() {
        let Some(root) = have_data() else { return };
        let path = root.join("Save").join("SaveData01.sav");
        if !path.is_file() {
            return;
        }
        let mut game = Game::new(&root).expect("game");
        game.load_save(&path).expect("load");
        let id = game.vm.start_event(270).expect("event 270 compiles");
        let instance = game.vm.instance_mut(id).expect("instance");
        assert_eq!(
            instance
                .self_vars
                .get(wolf_vm::program::COMMON_SELF_BASE + 42),
            512,
            "the new invocation did not inherit the saved bank"
        );
    }

    #[test]
    fn a_save_records_strings_self_banks_and_the_current_track() {
        let Some(root) = have_data() else { return };
        let path = root.join("Save").join("SaveData01.sav");
        if !path.is_file() {
            return;
        }
        let mut game = Game::new(&root).expect("game");
        game.load_save(&path).expect("load");
        game.vm.vars.set_str(0, "测试名");
        // A live coroutine's writes are folded into the durable bank by save_to.
        let id = game.vm.start_event(270).expect("event 270 compiles");
        game.vm
            .instance_mut(id)
            .expect("instance")
            .self_vars
            .set(wolf_vm::program::COMMON_SELF_BASE + 42, 777);
        game.current_bgm = Some(("BGM/asa_otozure.ogg".to_owned(), 55));
        let out = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .join("target")
            .join("test-scratch")
            .join("savegame-strings.sav");
        std::fs::create_dir_all(out.parent().expect("scratch")).expect("scratch dir");
        game.save_to(&out).expect("save");

        let saved = crate::savegame::read_save(&out).expect("re-read");
        let (text, _bad) =
            wolf_format::gbk::decode(crate::savegame::strip_nul(&saved.part3.mds1[0]));
        assert_eq!(text, "测试名");
        assert_eq!(saved.part3.self_var(270, 42), Some(777));
        let bgm = saved.part2.bgm.as_ref().expect("part2 bgm");
        let (track, _bad) = wolf_format::gbk::decode(crate::savegame::strip_nul(&bgm.path1));
        assert_eq!(track, "BGM/asa_otozure.ogg");
        assert_eq!(bgm.vars75_77[0], 55);

        // And a fresh load sees the same state back.
        let mut again = Game::new(&root).expect("game");
        again.load_save(&out).expect("reload");
        assert_eq!(again.vm.vars.get_str(0), "测试名");
        assert_eq!(
            again.vm.vars.common_self.get(&270).expect("bank").get(42),
            777
        );
        assert_eq!(
            again.current_bgm,
            Some(("BGM/asa_otozure.ogg".to_owned(), 55))
        );
        let _ = std::fs::remove_file(&out);
    }

    #[test]
    fn a_saved_game_reloads_its_live_picture_layer() {
        let Some(root) = have_data() else { return };
        let mut template = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        template.pop();
        template.pop();
        template.push("work");
        template.push("retail_backup");
        template.push("Save");
        template.push("SaveData01.sav");
        let Ok(bytes) = std::fs::read(&template) else {
            return;
        };
        let mut game = Game::new(&root).expect("game");
        game.base_save = Some(wolf_save::SaveFile::parse(&bytes).expect("template parses"));
        let loaded = game.load_save(&template).expect("load");
        assert!(loaded.pictures > 10, "{} pictures", loaded.pictures);
        let before: Vec<_> = game
            .screen
            .iter()
            .map(|p| {
                (
                    p.number,
                    p.kind,
                    p.file.clone(),
                    p.x,
                    p.y,
                    p.anchor,
                    p.scale,
                    p.scale_y,
                    p.split,
                    p.pattern_index,
                )
            })
            .collect();
        let mut out = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        out.push("..");
        out.push("..");
        out.push("target");
        out.push("test-scratch");
        std::fs::create_dir_all(&out).expect("scratch dir");
        out.push("savegame-pictures.sav");
        game.save_to(&out).expect("save");

        let mut refreshed = Game::new(&root).expect("game");
        refreshed.load_save(&out).expect("reload");
        let after: Vec<_> = refreshed
            .screen
            .iter()
            .map(|p| {
                (
                    p.number,
                    p.kind,
                    p.file.clone(),
                    p.x,
                    p.y,
                    p.anchor,
                    p.scale,
                    p.scale_y,
                    p.split,
                    p.pattern_index,
                )
            })
            .collect();
        assert_eq!(before, after);
    }

    #[test]
    fn a_saved_game_keeps_the_database_cells() {
        let Some(root) = have_data() else { return };
        let mut template = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        template.pop();
        template.pop();
        template.push("work");
        template.push("retail_backup");
        template.push("Save");
        template.push("SaveData01.sav");
        let Ok(bytes) = std::fs::read(&template) else {
            return;
        };
        let mut game = Game::new(&root).expect("game");
        game.base_save = Some(wolf_save::SaveFile::parse(&bytes).expect("template parses"));
        game.load_save(&template).expect("load");
        game.databases
            .set_num(crate::db::Container::CData, 0, 12, 5, 4242);

        let mut out = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        out.push("..");
        out.push("..");
        out.push("target");
        out.push("test-scratch");
        std::fs::create_dir_all(&out).expect("scratch dir");
        out.push("savegame-database.sav");
        game.save_to(&out).expect("save");

        let mut refreshed = Game::new(&root).expect("game");
        refreshed.load_save(&out).expect("reload");
        assert_eq!(
            refreshed
                .databases
                .num(crate::db::Container::CData, 0, 12, 5),
            Some(4242)
        );
    }

    #[test]
    fn a_missing_data_root_is_an_error_not_a_panic() {
        let err = match Game::new("no-such-root") {
            Ok(_) => panic!("loading from a bogus root must fail"),
            Err(err) => err,
        };
        assert!(matches!(err, GameError::Io { .. }), "unexpected: {err}");
    }

    #[test]
    fn the_title_event_parks_on_its_menu_after_one_graphic() {
        let Some(root) = have_data() else { return };
        let mut game = Game::new(&root).expect("game");
        game.start_title().expect("title event");
        let mut peak = 0usize;
        let mut last = FrameOutcome::default();
        for _ in 0..200 {
            last = game.frame();
            peak = peak.max(last.report.running);
        }
        // The real title script: draw one full-screen graphic, start one BGM, open a
        // three-option prompt, and let one-shot CE43 paint the three image buttons.
        // CE43 finishes after its single pass; only the title event and the prompt
        // remain, so the parked screen must stop doing work.
        assert!(
            (30..=120).contains(&game.stats.instructions),
            "{} instruction(s)",
            game.stats.instructions
        );
        assert_eq!(peak, 2, "the title event plus CE43's single render pass");
        assert!(game.choices.is_some(), "the title prompt should be open");
        // One full-screen title graphic, then CE43's single pass: it paints all three
        // dim (`_b`) rows and overdraws the selected row with its dark (`_a`) variant,
        // so four on-screen pictures come from five draw calls.
        assert_eq!(
            game.stats.pictures,
            5,
            "screen: {:?}",
            game.screen
                .iter()
                .map(|picture| (picture.number, picture.file.as_str()))
                .collect::<Vec<_>>()
        );
        assert!(last.idle, "a parked title does no work");
        let pictures: Vec<_> = game.screen.iter().collect();
        assert_eq!(
            pictures.len(),
            4,
            "pictures: {:?}",
            pictures
                .iter()
                .map(|picture| (picture.number, picture.file.as_str()))
                .collect::<Vec<_>>()
        );
        assert_eq!(
            pictures[0].number, -2,
            "the title layer is the whole screen"
        );
        assert!(pictures[0].is_screen_layer());
        assert_eq!(pictures[0].file, "SystemFile/TitleGraphic2.png");
        let menu_files: Vec<&str> = pictures[1..]
            .iter()
            .map(|picture| picture.file.as_str())
            .collect();
        assert_eq!(
            menu_files,
            [
                "Picture/menu1_a.png",
                "Picture/menu2_b.png",
                "Picture/menu3_b.png"
            ],
            "CE43 paints the selected first row and the two dim rows"
        );
        assert_eq!(
            game.stats.warnings, 0,
            "diagnostics: {:?}",
            game.diagnostics
        );
    }

    #[test]
    fn the_title_menu_repaints_the_highlight_when_the_cursor_moves() {
        let Some(root) = have_data() else { return };
        let mut game = Game::new(&root).expect("game");
        game.start_title().expect("title event");
        for _ in 0..200 {
            game.frame();
        }
        let menu_files = |game: &Game| -> Vec<String> {
            game.screen
                .iter()
                .map(|picture| picture.file.clone())
                .collect()
        };
        assert!(
            menu_files(&game)
                .iter()
                .any(|file| file == "Picture/menu1_a.png"),
            "the first row starts highlighted"
        );

        // Event 43 has already ended; moving the cursor must restart it so the dark
        // `_a` overlay follows the selection instead of staying on the first row.
        game.set_choice_cursor(1);
        // CE43 opens with a one-frame wait, so the replay paints on the next frame.
        game.frame();
        game.frame();
        let files = menu_files(&game);
        assert!(
            files.iter().any(|file| file == "Picture/menu2_a.png"),
            "the second row becomes the highlight: {files:?}"
        );
        assert!(
            files.iter().any(|file| file == "Picture/menu1_b.png"),
            "the first row returns to its dim variant: {files:?}"
        );
        assert!(
            !files.iter().any(|file| file == "Picture/menu1_a.png"),
            "the old highlight is replaced: {files:?}"
        );
    }

    #[test]
    fn the_message_wrap_box_is_inset_from_both_frame_edges() {
        let Some(root) = have_data() else { return };
        let mut game = Game::new(&root).expect("game");
        game.boot().expect("boot");
        // This title's dialogue goes through the third-party balloon library, which
        // deliberately leaves Sys0 at 0 so CE63 does not paint the native window.
        // The geometry contract still belongs to the engine, so put CE63's frame in
        // the screen explicitly instead of relying on the old misrouted template
        // chain that used to start the native window during the opening.
        game.screen.clear();
        let mut frame = crate::picture::Picture::new(crate::message::FRAME_PICTURE);
        frame.kind = PictureKind::WindowFile;
        frame.file = "SystemFile/WindowBase.png".to_owned();
        frame.window = Some((960, 168));
        frame.x = 32;
        frame.y = 408;
        game.screen.insert(frame);
        game.vm.vars.set_sys(1, 64);
        game.vm.vars.set_sys(2, 410);
        // The frame picture is 960 px wide at x = 32 and the text starts at Sys1 = 64:
        // 992 - 64 - (64 - 32) = 896, i.e. the same 32 px inset on both sides.
        assert_eq!(game.message_vars().width, Some(896.0));
        // Without a native frame the engine falls back to the screen edge, which is
        // what the balloon-routed dialogue uses.
        game.screen.clear();
        assert_eq!(game.message_vars().width, None);
        assert_eq!(game.message_vars().wrap_width(), 1024.0 - 64.0);
    }

    #[test]
    fn a_held_confirm_key_does_not_skip_a_new_message() {
        let Some(root) = have_data() else { return };
        let mut game = Game::new(&root).expect("game");
        let mut host = host(&mut game);
        host.show_message("first line", None);
        // Enter was already down when this line appeared: the level is not a press.
        host.key_bits = key::OK;
        host.previous_keys = key::OK;
        assert!(
            !host.message_dismissed(),
            "a held key skipped a fresh message"
        );
        // Releasing and pressing again does dismiss it.
        host.previous_keys = 0;
        assert!(host.message_dismissed());
    }

    #[test]
    fn a_pending_click_is_delivered_by_the_next_key_poll() {
        let Some(root) = have_data() else { return };
        let mut game = Game::new(&root).expect("game");
        // No physical button is down this frame: the edge was carried over from the
        // frame it happened in, while the VM was inside a wait.
        game.pending_mouse = key::OK;
        {
            let mut host = host(&mut game);
            assert_eq!(
                host.mouse_key_bits(
                    wolf_vm::KeyQuery {
                        ok: true,
                        ..Default::default()
                    },
                    0,
                ) & key::OK,
                key::OK,
                "the carried click was lost"
            );
        }
        assert_ne!(
            game.mouse_consumed_bits & key::OK,
            0,
            "the poll must spend the decide bit"
        );
    }

    #[test]
    fn a_consumed_click_is_not_delivered_to_a_second_poller() {
        let Some(root) = have_data() else { return };
        let mut game = Game::new(&root).expect("game");
        game.mouse_buttons = 1;
        game.previous_mouse_buttons = 0;
        game.mouse_consumed_bits = 0;

        let mut host = host(&mut game);
        let ok_query = wolf_vm::KeyQuery {
            ok: true,
            ..Default::default()
        };
        assert_eq!(
            host.mouse_key_bits(ok_query, 0) & key::OK,
            key::OK,
            "the first poller owns the fresh click"
        );
        assert_eq!(
            host.mouse_key_bits(ok_query, 0),
            0,
            "an overlapping poller must not replay the spent click"
        );
        assert_ne!(
            game.mouse_consumed_bits & key::OK,
            0,
            "the first poll spends the decide bit"
        );
    }

    #[test]
    fn a_cancel_poll_does_not_spend_the_same_frames_decide_click() {
        let Some(root) = have_data() else { return };
        let mut game = Game::new(&root).expect("game");
        game.pending_mouse = key::OK | key::CANCEL;

        {
            let mut host = host(&mut game);
            assert_eq!(
                host.mouse_key_bits(
                    wolf_vm::KeyQuery {
                        cancel: true,
                        ..Default::default()
                    },
                    0,
                ),
                key::CANCEL,
                "a cancel-only poll spends only the cancel bit"
            );
            assert_eq!(
                host.mouse_key_bits(
                    wolf_vm::KeyQuery {
                        ok: true,
                        ..Default::default()
                    },
                    0,
                ),
                key::OK,
                "the decide bit is still available to the command poll"
            );
        }
        assert_eq!(
            game.mouse_consumed_bits & (key::OK | key::CANCEL),
            key::OK | key::CANCEL,
            "both bits were delivered exactly once"
        );
        game.settle_pending_mouse();
        assert_eq!(game.pending_mouse, 0, "the spent bits left the pending set");
    }

    #[test]
    fn only_a_poll_that_accepts_the_click_keeps_it() {
        let click = key::OK;
        assert_eq!(
            mouse_click_for_poll(
                click,
                wolf_vm::KeyQuery {
                    directions: 1,
                    ..Default::default()
                },
                0,
                0,
            ),
            0,
            "a directions-only poll must ignore a decide click"
        );
        assert_eq!(
            mouse_click_for_poll(
                click,
                wolf_vm::KeyQuery {
                    ok: true,
                    ..Default::default()
                },
                0,
                0,
            ),
            click,
            "a poll that accepts decide keeps the click"
        );
    }

    #[test]
    fn a_poll_that_ignores_the_click_leaves_it_for_the_next_poller() {
        let Some(root) = have_data() else { return };
        let mut game = Game::new(&root).expect("game");
        game.mouse_buttons = 1;
        game.previous_mouse_buttons = 0;
        game.mouse_consumed_bits = 0;

        {
            let mut host = host(&mut game);
            assert_eq!(
                host.mouse_key_bits(
                    wolf_vm::KeyQuery {
                        directions: 1,
                        ..Default::default()
                    },
                    0,
                ),
                0,
                "a poll that accepts only directions ignores the click"
            );
        }
        assert!(
            game.mouse_consumed_bits == 0,
            "an uninterested poll must not spend the click"
        );

        let mut host = host(&mut game);
        assert_eq!(
            host.mouse_key_bits(
                wolf_vm::KeyQuery {
                    ok: true,
                    ..Default::default()
                },
                0,
            ) & key::OK,
            key::OK,
            "the next poll that accepts decide still sees the click"
        );
    }

    #[test]
    fn story_common_events_include_the_deep_night_handlers() {
        for event in [219, 220, 283, 284, 290] {
            assert!(
                STORY_COMMON_EVENTS.contains(&event),
                "CE{event} must hold the quick UI closed while it runs"
            );
        }
    }

    #[test]
    fn an_unpolled_click_expires_instead_of_haunting_a_later_menu() {
        let Some(root) = have_data() else { return };
        let mut game = Game::new(&root).expect("game");
        game.pending_mouse = key::OK;
        for _ in 0..PENDING_MOUSE_TTL {
            game.settle_pending_mouse();
            assert_eq!(game.pending_mouse, key::OK);
        }
        game.settle_pending_mouse();
        assert_eq!(game.pending_mouse, 0, "the stale click did not expire");
    }

    #[test]
    fn the_title_menu_advances_when_the_confirm_key_is_pressed() {
        let Some(root) = have_data() else { return };
        let mut game = Game::new(&root).expect("game");
        game.start_title().expect("title event");
        for _ in 0..30 {
            game.frame();
        }
        // With no keys held the script parks on its menu: a handful of instructions and
        // then nothing, which is what the original game does.
        let parked = game.stats.instructions;
        assert!(parked < 200, "the title should park quickly, ran {parked}");
        for _ in 0..30 {
            game.frame();
        }
        assert_eq!(
            game.stats.instructions, parked,
            "a parked title must not keep executing"
        );

        // A fresh confirm press has to wake it up and close the prompt.
        game.key_bits = key::OK;
        game.frame();
        game.key_bits = 0;
        for _ in 0..60 {
            game.frame();
        }
        assert!(
            game.stats.instructions > parked,
            "confirm did not advance the menu: {parked} -> {}",
            game.stats.instructions
        );
        assert!(game.choices.is_none(), "the prompt should be answered");
    }

    #[test]
    fn booting_reaches_the_title_art_and_confirm_opens_the_menu() {
        let Some(root) = have_data() else { return };
        let mut game = Game::new(&root).expect("game");
        if let Err(err) = game.boot() {
            eprintln!("skipping: {err}");
            return;
        }
        for _ in 0..800 {
            game.frame();
        }
        // Three splashes and then the real title art, which is a picture and not a common
        // event: the boot map event draws it before it calls event 42. This title's art is
        // TitleGraphic2.png; the sibling game's title01/Button01 assets do not exist here.
        let art = game
            .screen
            .iter()
            .find(|picture| picture.file == "SystemFile/TitleGraphic2.png")
            .expect("the title art should be on screen");
        assert_eq!(art.number, -2);
        assert_eq!((art.x, art.y), (0, 0));
        // CE43 paints the real three image-button rows over the art.
        for file in [
            "Picture/menu1_a.png",
            "Picture/menu2_b.png",
            "Picture/menu3_b.png",
        ] {
            assert!(
                game.screen.iter().any(|picture| picture.file == file),
                "CE43 should paint {file}: {:?}",
                game.screen
                    .iter()
                    .map(|picture| picture.file.clone())
                    .collect::<Vec<_>>()
            );
        }
        let title_choices = game
            .choices
            .as_ref()
            .expect("boot should reach the three-option title menu");
        assert_eq!(title_choices.options, ["menu1", "menu2", "menu3"]);

        // Confirming the first row answers that menu; CE43 must stop and its image
        // buttons must leave the screen as the new-game path starts.
        game.key_bits = key::OK;
        game.frame();
        game.key_bits = 0;
        for _ in 0..60 {
            game.frame();
        }
        assert!(
            game.screen
                .iter()
                .all(|picture| !picture.file.contains("menu1_")),
            "the closed title menu must stop CE43's image buttons"
        );
        assert!(
            game.choices
                .as_ref()
                .is_none_or(|choices| choices.options != ["menu1", "menu2", "menu3"]),
            "confirm should answer the title menu"
        );
    }

    #[test]
    fn a_database_write_operator_is_the_flags_nibble() {
        // docs/OPCODE_250.md section 3.1: 0 assign / 1 add / 2 sub / 3 mul / 4 div /
        // 5 rem / 6 max / 7 min. The money clamp in the game is add then max 0 then
        // min cap, so both ends of that chain are covered here.
        assert_eq!(combine_cell(0, 999, 7), 7, "op 0 assigns");
        assert_eq!(combine_cell(1, 10, 5), 15, "op 1 adds");
        assert_eq!(combine_cell(2, 10, 5), 5, "op 2 subtracts");
        assert_eq!(combine_cell(3, 10, 5), 50, "op 3 multiplies");
        assert_eq!(combine_cell(4, 10, 5), 2, "op 4 divides");
        assert_eq!(combine_cell(5, 11, 5), 1, "op 5 takes the remainder");
        assert_eq!(combine_cell(6, -3, 0), 0, "op 6 raises to the operand");
        assert_eq!(combine_cell(7, 40, 99), 40, "op 7 caps at the operand");
        assert_eq!(
            combine_cell(4, 10, 0),
            10,
            "dividing by zero keeps the cell"
        );
        assert_eq!(
            combine_cell(5, 10, 0),
            10,
            "remainder by zero keeps the cell"
        );
        assert_eq!(
            combine_cell(4, i32::MIN, -1),
            i32::MIN,
            "the one overflowing division wraps instead of panicking"
        );
        assert_eq!(
            combine_cell(5, i32::MIN, -1),
            0,
            "the matching remainder is zero"
        );
    }

    #[test]
    fn a_script_write_lands_in_the_cell_the_next_read_sees() {
        let Some(root) = have_data() else { return };
        let mut game = Game::new(&root).expect("game");
        // The player stat block the game keeps in the variable database: type 0 row 0
        // column 0 exists in CDataBase, so a write has a real cell to land in.
        let container = crate::db::Container::CData;
        let before = game.databases.num(container, 0, 0, 0).unwrap_or(0);
        game.databases.set_num(container, 0, 0, 0, before + 1);
        assert_eq!(game.databases.num(container, 0, 0, 0), Some(before + 1));
    }

    fn retail_save(number: u32) -> Option<wolf_save::SaveFile> {
        // The retail saves are not part of the unpacked data root, so the test only
        // runs on this machine. work/retail_backup is the byte copy taken before any
        // capture touched the install.
        let mut path = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        path.pop();
        path.pop();
        path.push("work");
        path.push("retail_backup");
        path.push("Save");
        path.push(format!("SaveData{number:02}.sav"));
        if !path.is_file() {
            eprintln!("skipping: no retail save at {}", path.display());
            return None;
        }
        Some(crate::savegame::read_save(&path).expect("retail save must parse"))
    }

    fn save_op(opcode: u8, address: i32, owner: u32) -> SaveOp {
        SaveOp {
            opcode,
            mode: 0,
            file: SaveTarget::Slot(0),
            destination: 0,
            address,
            value: 0,
            flag: 0,
            owner,
        }
    }

    #[test]
    fn a_save_address_finds_normal_self_and_system_variables() {
        let Some(save) = retail_save(1) else { return };
        // SaveData01 row 0 of the normal-variable table: slot 7 is the money the HUD
        // shows as 7586 G, and slot 8 is the action points the same HUD shows as 25.
        assert_eq!(
            save_address(&save, &save_op(221, 2_000_007, 0)),
            Some(DbValue::Num(7586))
        );
        assert_eq!(
            save_address(&save, &save_op(221, 2_000_008, 0)),
            Some(DbValue::Num(25))
        );
        // Event 131 keeps the save-slot number in its self variable 12.
        assert_eq!(
            save_address(&save, &save_op(221, 1_600_012, 131)),
            Some(DbValue::Num(8)),
            "self variables are addressed by the calling event id"
        );
        // 9_000_003 is the choice-window X the saved screen was using, and 9_000_029 is
        // the play time in whole seconds (the save stores frames).
        assert_eq!(
            save_address(&save, &save_op(221, 9_000_003, 0)),
            Some(DbValue::Num(512))
        );
        assert_eq!(
            save_address(&save, &save_op(221, 9_000_029, 0)),
            Some(DbValue::Num(
                (save.playtime_frames().expect("play time") / 60) as i32
            ))
        );
        assert_eq!(save_address(&save, &save_op(221, 2_000_999, 0)), None);
        // A computed database address: CE94 reads the hero name through
        // 1_100_000_000 + type*1_000_000 + row*100 + col. Type 0 row 12 col 0 is the
        // player's name ("早泄" in SaveData01), and col 4 is the level (1).
        assert_eq!(
            save_address(&save, &save_op(221, 1_100_001_200, 0)),
            Some(DbValue::Str("早泄".to_owned()))
        );
        assert_eq!(
            save_address(&save, &save_op(221, 1_100_001_204, 0)),
            Some(DbValue::Num(1))
        );
    }

    #[test]
    fn a_save_write_reaches_the_next_read() {
        let Some(mut save) = retail_save(1) else {
            return;
        };
        let mut op = save_op(222, 2_000_007, 0);
        op.value = 1234;
        assert!(write_save_address(&mut save, &op));
        assert_eq!(
            save_address(&save, &save_op(221, 2_000_007, 0)),
            Some(DbValue::Num(1234))
        );
        let mut playtime = save_op(222, 9_000_029, 0);
        playtime.value = 277;
        assert!(write_save_address(&mut save, &playtime));
        assert_eq!(save.playtime_frames(), Some(277 * 60));
        assert!(!write_save_address(&mut save, &save_op(222, 9_000_050, 0)));
    }

    #[test]
    fn an_overflowing_playtime_write_saturates() {
        let mut save = crate::savegame::synthetic_save_for_tests();
        let mut playtime = save_op(222, 9_000_029, 0);
        playtime.value = i32::MAX;
        assert!(write_save_address(&mut save, &playtime));
        assert_eq!(
            save.playtime_frames(),
            Some(u32::MAX),
            "seconds * 60 must saturate, not wrap or panic"
        );
    }

    #[test]
    fn a_save_file_round_trips_through_the_writer() {
        let Some(save) = retail_save(1) else { return };
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .join("target")
            .join("test-scratch");
        std::fs::create_dir_all(&dir).expect("scratch dir");
        let path = dir.join("save-roundtrip.sav");
        crate::savegame::write_save(&path, &save).expect("write");
        let again = crate::savegame::read_save(&path).expect("read");
        assert_eq!(again.to_bytes(), save.to_bytes());
        let _ = std::fs::remove_file(&path);
    }

    /// The borrow shim [`Game::frame`] builds, so a test can drive one `250` op.
    fn host<'a>(game: &'a mut Game) -> GameHost<'a> {
        let default_font_px = game.font_px();
        let base_font_px = game.text_base_font_px;
        let story_locked = game.story_input_locked();
        GameHost {
            screen: &mut game.screen,
            screen_tint: &mut game.screen_tint,
            screen_transition: &mut game.screen_transition,
            assets: &mut game.assets,
            databases: &mut game.databases,
            sounds: &mut game.sounds,
            #[cfg(feature = "audio")]
            audio: game.audio.as_mut(),
            messages: &mut game.messages,
            history: &mut game.history,
            transcript_revision: &mut game.transcript_revision,
            choices: &mut game.choices,
            choice_touch_layout: &mut game.choice_touch_layout,
            translator: &game.translator,
            replies: &mut game.replies,
            diagnostics: &mut game.diagnostics,
            diagnostics_overflow: &mut game.diagnostics_overflow,
            stats: &mut game.stats,
            key_bits: game.key_bits,
            previous_keys: game.previous_keys,
            repeat_bits: game.repeat_bits,
            raw_keys: &game.raw_keys,
            raw_pad_keys: &game.raw_pad_keys,
            auto_advance: game.auto_advance,
            auto_choice: game.auto_choice,
            auto_choice_delay: game.auto_choice_delay,
            cursor: game.choice_cursor,
            default_font_px,
            base_font_px,
            mouse: game.mouse,
            mouse_buttons: game.mouse_buttons,
            previous_mouse_buttons: game.previous_mouse_buttons,
            pending_mouse: &mut game.pending_mouse,
            mouse_consumed_bits: &mut game.mouse_consumed_bits,
            frame_mouse_blocked: game.frame_mouse_blocked,
            touch_mode: game.touch_mode,
            title_quit_enabled: game.title_quit_enabled,
            story_locked,
            root: &game.root,
            save_dir: &game.save_dir,
            save_summary_cache: &game.save_summary_cache,
            current_map: &game.current_map,
            save_requests: &mut game.save_requests,
            map_requests: &mut game.map_requests,
            frame_wheel_delta: game.frame_wheel_delta,
            mouse_delta: [
                game.mouse[0] - game.previous_mouse[0],
                game.mouse[1] - game.previous_mouse[1],
            ],
            reserved_events: &mut game.reserved_events,
            pending_return_to_title: &mut game.pending_return_to_title,
            quit: &mut game.quit_requested,
        }
    }

    #[test]
    fn a_translation_catalog_rewrites_messages_and_choices() {
        let Some(root) = have_data() else { return };
        let mut game = Game::new(&root).expect("game");
        game.set_translator(
            crate::translate::Translator::parse("original line\tyes\nyes\tYes\nno\tNo\n")
                .expect("catalog"),
        );
        {
            let mut host = host(&mut game);
            host.show_message("original line", None);
        }
        assert_eq!(game.messages[0].text, "yes");
        {
            let mut host = host(&mut game);
            host.show_choices(&["yes".to_owned(), "no".to_owned(), "other".to_owned()]);
        }
        let options = &game.choices.as_ref().expect("choices").options;
        assert_eq!(options, &["Yes", "No", "other"]);
        {
            let mut host = host(&mut game);
            host.show_message("untranslated", None);
        }
        assert_eq!(game.messages[0].text, "untranslated");
    }

    #[test]
    fn a_transcript_keeps_order_and_is_bounded() {
        let Some(root) = have_data() else { return };
        let mut game = Game::new(&root).expect("game");
        for index in 0..(HISTORY_LIMIT + 3) {
            let mut host = host(&mut game);
            host.show_message(&format!("line {index}"), None);
        }
        let history = game.message_history();
        assert_eq!(history.len(), HISTORY_LIMIT);
        assert_eq!(history.first().expect("oldest").text, "line 3");
        assert_eq!(
            history.last().expect("newest").text,
            format!("line {}", HISTORY_LIMIT + 2)
        );
        assert_eq!(game.messages.len(), 1, "the window still shows one line");
        assert_eq!(game.messages[0].text, history[HISTORY_LIMIT - 1].text);
        game.clear_message_history();
        assert!(game.message_history().is_empty());
    }

    #[test]
    fn loading_a_save_clears_the_transcript() {
        let Some(root) = have_data() else { return };
        let path = root.join("Save").join("SaveData01.sav");
        if !path.is_file() {
            return;
        }
        let mut game = Game::new(&root).expect("game");
        {
            let mut host = host(&mut game);
            host.show_message("a line from the old scene", None);
        }
        assert_eq!(game.message_history().len(), 1);
        game.load_save(&path).expect("retail save");
        assert!(game.message_history().is_empty());
    }

    #[test]
    fn a_mouse_press_reaches_both_key_polls() {
        let Some(root) = have_data() else { return };
        let mut game = Game::new(&root).expect("game");
        game.mouse = [300, 240];
        // 0x11 = four directions + decide; 0x31 adds cancel (both appear in the data).
        let decide_or_direction = wolf_vm::KeyQuery::decode(0x11);
        let with_cancel = wolf_vm::KeyQuery::decode(0x31);

        // opcode 123 (key_code): a left press edge is the decide code.
        game.mouse_buttons = 1;
        game.previous_mouse_buttons = 0;
        assert_eq!(
            host(&mut game).key_code(decide_or_direction, 0),
            crate::key::CODE_OK
        );

        // Holding the button is not a fresh press, so the poll reads nothing.
        game.previous_mouse_buttons = 1;
        assert_eq!(
            host(&mut game).key_code(decide_or_direction, 0),
            crate::key::CODE_NONE
        );

        // opcode 125 (key_code_auto): the scripted bits and the mouse both apply,
        // and the decide action still wins over an injected cancel.
        game.mouse_buttons = 1;
        game.previous_mouse_buttons = 0;
        assert_eq!(
            host(&mut game).key_code_auto(decide_or_direction, crate::key::CANCEL, 0),
            crate::key::CODE_OK
        );

        // With no mouse button, the injected bits are all the poll sees.
        game.mouse_buttons = 0;
        game.previous_mouse_buttons = 0;
        assert_eq!(
            host(&mut game).key_code_auto(decide_or_direction, crate::key::CANCEL, 0),
            crate::key::CODE_NONE,
            "0x11 asks for decide only; an injected cancel is not an accepted key"
        );
        assert_eq!(
            host(&mut game).key_code_auto(with_cancel, crate::key::CANCEL, 0),
            crate::key::CODE_CANCEL
        );

        // A right press edge is the cancel code on a poll that accepts cancel.
        game.mouse_buttons = 2;
        game.previous_mouse_buttons = 0;
        assert_eq!(
            host(&mut game).key_code(decide_or_direction, 0),
            crate::key::CODE_NONE,
            "a decide-only poll must ignore the right button"
        );
        assert_eq!(
            host(&mut game).key_code(with_cancel, 0),
            crate::key::CODE_CANCEL
        );
        assert_eq!(
            host(&mut game).key_code_auto(with_cancel, 0, 0),
            crate::key::CODE_CANCEL
        );
    }

    /// A prompt without a 421 marker has no cancel branch: the right press is
    /// still spent by the prompt (so it cannot leak to a later map poll), but no
    /// CANCEL reaches the VM and the options stay up.
    #[test]
    fn a_right_click_without_a_cancel_branch_is_consumed_and_ignored() {
        let Some(root) = have_data() else { return };
        let mut game = Game::new(&root).expect("game");
        game.choices = Some(Choices {
            options: vec!["one".to_owned(), "two".to_owned(), "three".to_owned()],
            sources: vec![0, 1, 2],
            frames: 0,
        });
        game.mouse_buttons = 2;
        game.previous_mouse_buttons = 0;
        game.mouse_consumed_bits = 0;
        game.handle_choice_input();
        assert!(
            game.replies.is_empty(),
            "a 102 without a 421 marker must not receive CANCEL"
        );
        assert_ne!(
            game.mouse_consumed_bits & crate::key::CANCEL,
            0,
            "the prompt must still own the right-button edge"
        );
        assert!(game.choices.is_some(), "the options must stay up");
        assert_eq!(game.choice_cursor(), 0);
    }

    /// The keyboard CANCEL path obeys the same rule: spend the key edge while a
    /// choice is open, but only answer the VM when the block has a 421 marker.
    #[test]
    fn a_cancel_key_without_a_cancel_branch_is_spent_without_answering() {
        let Some(root) = have_data() else { return };
        let mut game = Game::new(&root).expect("game");
        game.choices = Some(Choices {
            options: vec!["one".to_owned(), "two".to_owned(), "three".to_owned()],
            sources: vec![0, 1, 2],
            frames: 0,
        });
        game.key_bits = crate::key::CANCEL;
        game.previous_keys = 0;
        game.handle_choice_input();
        assert!(
            game.replies.is_empty(),
            "a 102 without a 421 marker must not receive CANCEL"
        );
        assert_eq!(
            game.key_bits & crate::key::CANCEL,
            0,
            "the open prompt must spend the CANCEL edge"
        );
        assert!(game.choices.is_some(), "the options must stay up");
    }

    /// A 101 immediately followed by 102 keeps the message and the options up
    /// together. Clicking empty space there must advance the message, not send
    /// CANCEL and discard the prompt the player is about to answer.
    #[test]
    fn a_click_outside_a_message_with_choices_advances_only_the_message() {
        let Some(root) = have_data() else { return };
        let mut game = Game::new(&root).expect("game");
        {
            let mut host = host(&mut game);
            host.show_message("first", None);
            host.show_choices(&["one".to_owned(), "two".to_owned()]);
        }
        game.mouse = [4, 4];
        game.previous_mouse = [-1, -1];
        game.mouse_buttons = 1;
        game.previous_mouse_buttons = 0;
        game.mouse_consumed_bits = 0;

        game.handle_choice_input();
        assert!(
            game.choices.is_some(),
            "an outside click cancelled the options before the message advanced"
        );
        assert!(
            game.replies.is_empty(),
            "the click must be left for the message waiter"
        );

        let dismissed = {
            let mut host = host(&mut game);
            host.message_dismissed()
        };
        assert!(dismissed, "the same click did not advance the message");
        assert_ne!(
            game.mouse_consumed_bits & crate::key::OK,
            0,
            "the message waiter must spend the click"
        );
    }

    /// Hovering the pointer over a row moves the highlight there, but a parked cursor must
    /// not override the keyboard up/down navigation.
    #[test]
    fn a_hover_follows_the_pointer_without_fighting_the_keyboard() {
        let Some(root) = have_data() else { return };
        let mut game = Game::new(&root).expect("game");
        let options = vec!["one".to_owned(), "two".to_owned(), "three".to_owned()];
        game.choices = Some(Choices {
            sources: (0..options.len()).collect(),
            options: options.clone(),
            frames: 0,
        });
        let (ax, ay) = game.choice_anchor();
        let layout = crate::choice::layout_at_sized(&options, 0, ax, ay, game.font_px())
            .expect("choice layout");
        let centre = |row: usize| {
            let line = layout.lines[row];
            [
                (line[0] + line[2] / 2.0) as i32,
                (line[1] + line[3] / 2.0) as i32,
            ]
        };

        // Pointer moves onto row 1: the highlight follows it.
        game.mouse = centre(1);
        game.previous_mouse = [-1, -1];
        game.mouse_buttons = 0;
        game.previous_mouse_buttons = 0;
        game.key_bits = 0;
        game.previous_keys = 0;
        game.handle_choice_input();
        assert_eq!(game.choice_cursor(), 1);

        // Pointer parked over row 0 while the keyboard presses DOWN: keyboard wins,
        // cursor steps 1 -> 2 rather than snapping back to the parked row.
        game.mouse = centre(0);
        game.previous_mouse = centre(0);
        game.key_bits = crate::key::DOWN;
        game.previous_keys = 0;
        game.handle_choice_input();
        assert_eq!(game.choice_cursor(), 2);
    }

    /// A numeric-only picture cell renders as its number (CE242 action/stamina digits).
    #[test]
    fn picture_cells_render_numeric_only_cells_as_their_number() {
        use crate::textpic::Cells as _;
        let mut databases = crate::db::Databases::default();
        databases.set_num(crate::db::Container::CData, 3, 2, 1, 60);
        let cells = PictureCells {
            databases: &databases,
        };
        // CData side answers the number; the Data side has no such cell.
        assert_eq!(cells.cdb(3, 2, 1), Some("60".to_owned()));
        assert_eq!(cells.udb(3, 2, 1), None);

        // A string cell still wins when both sides exist.
        databases.set_text(crate::db::Container::CData, 3, 2, 1, "sixty");
        let cells = PictureCells {
            databases: &databases,
        };
        assert_eq!(cells.cdb(3, 2, 1), Some("sixty".to_owned()));

        // The variable container has its own numeric fallback.
        databases.set_num(crate::db::Container::Data, 5, 0, 2, 65);
        let cells = PictureCells {
            databases: &databases,
        };
        assert_eq!(cells.udb(5, 0, 2), Some("65".to_owned()));
    }

    #[test]
    fn a_negative_name_column_reads_the_row_name_into_a_string_variable() {
        // CE265 reads Data (26, 0, -3) and CE267 reads Sys (24, 0, -3) into string
        // variables; column -3 is the row's editor name ([crate::db::ROW_NAME_COLUMN]),
        // not a field. Regression: this used to answer "" and blank the face/window.
        let Some(root) = have_data() else { return };
        let mut game = Game::new(&root).expect("game");
        let read = wolf_vm::DbDirection::Read;
        let data = DbOp {
            container: wolf_vm::DbContainer::Data,
            ..op(read, 26, 0, -3, 0x11200, None, Some(1_600_007))
        };
        assert_eq!(
            cell(&mut game, &data),
            Some(DbValue::Str("まる（妹）".to_owned()))
        );
        let sys = DbOp {
            container: wolf_vm::DbContainer::Sys,
            ..op(read, 24, 0, -3, 0x11100, None, Some(1_600_007))
        };
        assert_eq!(
            cell(&mut game, &sys),
            Some(DbValue::Str("ウィンドウ表示なし".to_owned()))
        );
    }

    #[test]
    fn a_negative_row_and_column_return_type_metadata() {
        // CE270 pc34 reads `250 [21, -3, -3, 0x11200, self90]` with the type label
        // メッセージウィンドウ種類. The original handler treats (-3, -3) as type
        // metadata; bit 16 asks for the resolved type number (Data type 26), not the
        // row name at a negative row. Returning a row name left self90 at zero and
        // made the balloon text query Data (0, 0, 8), painting a leading "0".
        let Some(root) = have_data() else { return };
        let mut game = Game::new(&root).expect("game");
        let read = wolf_vm::DbDirection::Read;
        let number = DbOp {
            container: wolf_vm::DbContainer::Data,
            type_label: Some("メッセージウィンドウ種類".to_owned()),
            ..op(read, 21, -3, -3, 0x11200, None, Some(1_600_090))
        };
        assert_eq!(cell(&mut game, &number), Some(DbValue::Num(26)));

        let name = DbOp {
            container: wolf_vm::DbContainer::Data,
            ..op(read, 26, -3, -3, 0x1200, None, Some(1_600_007))
        };
        assert_eq!(
            cell(&mut game, &name),
            Some(DbValue::Str("メッセージウィンドウ種類".to_owned()))
        );
    }

    /// One `250` access, through the same host the interpreter uses.
    fn cell(game: &mut Game, op: &DbOp) -> Option<DbValue> {
        Host::database(&mut host(game), op)
    }

    /// A `250` op with no editor labels: the numeric pair is used as written.
    fn op(
        direction: wolf_vm::DbDirection,
        db_type: i32,
        row: i32,
        column: i32,
        flags: i32,
        source: Option<DbValue>,
        destination: Option<i32>,
    ) -> DbOp {
        DbOp {
            container: wolf_vm::DbContainer::CData,
            direction,
            op: 0,
            db_type,
            data_id: row,
            item_id: column,
            flags,
            destination,
            source,
            type_label: None,
            field_label: None,
        }
    }

    #[test]
    fn a_row_count_write_resizes_the_table_and_a_resized_row_reads_back() {
        // Row -2 is the row count, not a row (docs/OPCODE_250.md section 3.5): CE191
        // pc30 sets 万能ウィンドウ (CDataBase type 22) to 2 and then writes rows 0 and 1
        // by hand, and CE157 pc28 sets a table to 0 under the comment 全部消去.
        let Some(root) = have_data() else { return };
        let mut game = Game::new(&root).expect("game");
        let before = game.databases.row_count(crate::db::Container::CData, 22);
        let write = wolf_vm::DbDirection::Write;
        let read = wolf_vm::DbDirection::Read;
        let set = |row, value| op(write, 22, row, 0, 0x10000, Some(DbValue::Num(value)), None);

        cell(&mut game, &set(-2, 2));
        assert_eq!(game.stats.database_row_counts, 1);
        assert_eq!(
            game.databases.row_count(crate::db::Container::CData, 22),
            Some(2),
            "row -2 sets the height (was {before:?})"
        );

        cell(&mut game, &set(0, 5));
        cell(&mut game, &set(1, 6));
        // A compound write on an existing row starts from the stored value. The
        // interpreter carries the operator in DbOp::op, taken out of flags ((flags >> 4)
        // & 7 in the bytecode), so 1 here is "add".
        let add = DbOp {
            op: 1,
            ..op(write, 22, 0, 0, 0x11010, Some(DbValue::Num(7)), None)
        };
        cell(&mut game, &add);
        assert_eq!(
            cell(
                &mut game,
                &op(read, 22, 0, 0, 0x11000, None, Some(1_600_001))
            ),
            Some(DbValue::Num(12)),
            "5 + 7"
        );
        // ... and row -1 still answers the count, which is what CE48 pc153 loops over.
        assert_eq!(
            cell(
                &mut game,
                &op(read, 22, -1, 0, 0x11000, None, Some(1_600_001))
            ),
            Some(DbValue::Num(2))
        );
        // Clearing to zero drops the rows: a read of row 0 must not answer with the
        // stale 12. The engine drops the rows, so a dropped row reads EMPTY (absence, not
        // a value); it is a run-time shrink, counted apart from a label that failed.
        cell(&mut game, &set(-2, 0));
        assert_eq!(
            cell(
                &mut game,
                &op(read, 22, 0, 0, 0x11000, None, Some(1_600_001))
            ),
            Some(DbValue::Num(0)),
            "a cleared row reads empty, never the stale value"
        );
        assert_eq!(
            cell(
                &mut game,
                &op(read, 22, 0, 0, 0x51000, None, Some(3_000_001))
            ),
            Some(DbValue::Str(String::new())),
            "and empty as a string when the destination is a string variable"
        );
        assert_eq!(game.stats.database_row_out_of_range, 2);
    }

    #[test]
    fn a_runtime_row_past_the_last_row_answers_the_empty_slot() {
        // CE239 is seen to read CData (0, 100, 0) as a character name while 主人公ステータス
        // has 17 rows (docs/BATTLE.md section 2.6). No file holds rows 100 and up: the
        // engine keeps them at run time and they start empty, as a string when the
        // destination is a string variable and as zero when it is numeric.
        let Some(root) = have_data() else { return };
        let mut game = Game::new(&root).expect("game");
        let read = wolf_vm::DbDirection::Read;
        let write = wolf_vm::DbDirection::Write;
        assert_eq!(
            cell(
                &mut game,
                &op(read, 0, 100, 0, 0x51000, None, Some(3_000_005))
            ),
            Some(DbValue::Str(String::new())),
            "a 100+n slot read into a string variable is empty"
        );
        assert_eq!(
            cell(
                &mut game,
                &op(read, 0, 100, 0, 0x51000, None, Some(1_600_005))
            ),
            Some(DbValue::Str(String::new())),
            "a 1_600_005 string slot is empty, not a numeric zero"
        );
        assert_eq!(game.stats.database_slots, 2);
        // Once a script writes the slot it reads back, so a battle can keep its own rows.
        cell(
            &mut game,
            &op(
                write,
                0,
                100,
                0,
                0x50004,
                Some(DbValue::Str("slot".into())),
                None,
            ),
        );
        assert_eq!(
            cell(
                &mut game,
                &op(read, 0, 100, 0, 0x51000, None, Some(3_000_005))
            ),
            Some(DbValue::Str("slot".into()))
        );
        // A row that is inside the table but not one of the 100+n slots stays unanswered
        // rather than pretending to be empty: that is a drifted address, not a slot.
        assert_eq!(
            cell(
                &mut game,
                &op(read, 0, 40, 0, 0x51000, None, Some(3_000_005))
            ),
            None
        );
    }

    #[test]
    fn a_column_past_the_field_count_reads_as_the_empty_cell() {
        // The battle template reads columns this game's .dat does not carry:
        // 戦闘時一時ステータス (CData type 10) has 16 fields, but CE191 asks for
        // 装備中の武器 at column 17 and 装備中の防具1..4 at 27..30. The engine answers
        // a Variant default for a field it does not hold, so the read is empty, not a
        // broken label (docs/BATTLE.md section 2.2).
        let Some(root) = have_data() else { return };
        let mut game = Game::new(&root).expect("game");
        let read = wolf_vm::DbDirection::Read;
        let fields = game
            .databases
            .field_count(crate::db::Container::CData, 10)
            .expect("戦闘時一時ステータス exists");
        assert!(fields >= 16, "the game ships 16 fields, got {fields}");
        let column = i32::try_from(fields).unwrap(); // one past the last field
        assert_eq!(
            cell(
                &mut game,
                &op(read, 10, 0, column, 0x51000, None, Some(1_600_005))
            ),
            Some(DbValue::Str(String::new())),
            "a 1_600_005 string slot past the field count is empty"
        );
        assert_eq!(
            cell(
                &mut game,
                &op(read, 10, 0, column, 0x51000, None, Some(3_000_005))
            ),
            Some(DbValue::Str(String::new())),
            "a string read past the field count is empty"
        );
        assert_eq!(game.stats.database_out_of_schema, 2);
        // A column the table DOES hold still answers, so the guard is not too wide.
        assert!(
            cell(
                &mut game,
                &op(read, 10, 0, 0, 0x51000, None, Some(3_000_005))
            )
            .is_some(),
            "an in-range string column still reads"
        );
    }

    fn sound(channel: SoundChannel, action: SoundAction, file: &str, volume: i32) -> SoundCmd {
        SoundCmd {
            channel,
            action,
            file: file.to_owned(),
            volume,
            ..SoundCmd::default()
        }
    }

    #[test]
    fn pending_sounds_are_drained_into_the_frame_packet() {
        let Some(root) = have_data() else { return };
        let mut game = Game::new(&root).expect("game");
        game.auto_events.set_enabled(false);
        game.pending_sounds.push(sound(
            SoundChannel::Bgm,
            SoundAction::Play,
            "BGM/test.ogg",
            80,
        ));
        game.pending_sounds
            .push(sound(SoundChannel::Bgs, SoundAction::Stop, "", 0));
        let before = game.stats.sounds;
        game.frame();
        assert_eq!(game.sounds.len(), 2);
        assert_eq!(game.stats.sounds - before, 2);
        assert_eq!(game.sounds[0].channel, SoundChannel::Bgm);
        assert_eq!(game.sounds[0].action, SoundAction::Play);
    }

    #[test]
    fn a_queued_load_flushes_bgm_into_the_same_frame() {
        let Some(root) = have_data() else { return };
        let path = root.join("Save").join("SaveData01.sav");
        if !path.is_file() {
            return;
        }
        let mut game = Game::new(&root).expect("game");
        game.auto_events.set_enabled(false);
        game.save_requests
            .push(crate::savegame::SaveRequest::Load(path));
        let before = game.stats.sounds;
        game.frame();
        assert_eq!(game.stats.sounds - before, 2);
        assert_eq!(game.sounds.len(), 2);
        assert_eq!(game.sounds[0].channel, SoundChannel::Bgm);
        assert_eq!(game.sounds[0].action, SoundAction::Play);
        assert_eq!(
            game.sounds[1].channel,
            SoundChannel::Bgs,
            "a load must also stop the previous scene's BGS"
        );
        assert_eq!(game.sounds[1].action, SoundAction::Stop);
        assert_eq!(
            game.current_bgm,
            Some(("BGM/none.mp3".to_owned(), 70)),
            "the loaded save's track is visible immediately"
        );
    }

    #[test]
    fn a_queued_silent_load_flushes_a_bgm_stop() {
        let Some(root) = have_data() else { return };
        let source = root.join("Save").join("SaveData01.sav");
        if !source.is_file() {
            return;
        }
        let mut save = crate::savegame::read_save(&source).expect("save");
        save.part2.bgm = None;
        let mut game = Game::new(&root).expect("game");
        game.auto_events.set_enabled(false);
        crate::savegame::apply(&mut game, &save);
        assert_eq!(game.pending_sounds.len(), 2);
        assert_eq!(game.pending_sounds[0].channel, SoundChannel::Bgm);
        assert_eq!(game.pending_sounds[0].action, SoundAction::Stop);
        assert_eq!(game.pending_sounds[1].channel, SoundChannel::Bgs);
        assert_eq!(game.pending_sounds[1].action, SoundAction::Stop);
        game.flush_pending_sounds();
        assert_eq!(game.sounds.len(), 2);
        assert_eq!(game.sounds[0].channel, SoundChannel::Bgm);
        assert_eq!(game.sounds[0].action, SoundAction::Stop);
        assert_eq!(game.sounds[1].channel, SoundChannel::Bgs);
        assert_eq!(game.sounds[1].action, SoundAction::Stop);
    }

    #[test]
    fn loading_a_save_queues_one_bgm_play_and_a_bgs_stop() {
        let (root, mut game) = synthetic_game("load-queue-bgm", Vec::new());
        let save = crate::savegame::synthetic_save_with_bgm_for_tests("BGM/theme.ogg", 80);
        crate::savegame::apply(&mut game, &save);

        let bgm_plays = game
            .pending_sounds
            .iter()
            .filter(|cmd| cmd.channel == SoundChannel::Bgm && cmd.action == SoundAction::Play)
            .count();
        assert_eq!(bgm_plays, 1, "the BGM Play must be queued exactly once");
        assert!(
            game.pending_sounds.iter().any(|cmd| {
                cmd.channel == SoundChannel::Bgm
                    && cmd.action == SoundAction::Play
                    && cmd.file == "BGM/theme.ogg"
                    && cmd.volume == 80
            }),
            "the restored track must carry the saved file and volume: {:?}",
            game.pending_sounds
        );
        assert!(
            game.pending_sounds
                .iter()
                .any(|cmd| { cmd.channel == SoundChannel::Bgs && cmd.action == SoundAction::Stop }),
            "a load must stop the previous scene's BGS: {:?}",
            game.pending_sounds
        );
        assert_eq!(game.pending_sounds.len(), 2);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(feature = "audio")]
    fn write_test_wav(path: &std::path::Path, rate: u32, samples: &[i16]) {
        let data_len = (samples.len() * 2) as u32;
        let mut bytes = Vec::with_capacity(44 + data_len as usize);
        bytes.extend_from_slice(b"RIFF");
        bytes.extend_from_slice(&(36 + data_len).to_le_bytes());
        bytes.extend_from_slice(b"WAVEfmt ");
        bytes.extend_from_slice(&16u32.to_le_bytes());
        bytes.extend_from_slice(&1u16.to_le_bytes()); // PCM
        bytes.extend_from_slice(&1u16.to_le_bytes()); // mono
        bytes.extend_from_slice(&rate.to_le_bytes());
        bytes.extend_from_slice(&(rate * 2).to_le_bytes());
        bytes.extend_from_slice(&2u16.to_le_bytes());
        bytes.extend_from_slice(&16u16.to_le_bytes());
        bytes.extend_from_slice(b"data");
        bytes.extend_from_slice(&data_len.to_le_bytes());
        for sample in samples {
            bytes.extend_from_slice(&sample.to_le_bytes());
        }
        std::fs::create_dir_all(path.parent().expect("parent")).expect("create wav dir");
        std::fs::write(path, &bytes).expect("write wav");
    }

    #[test]
    #[cfg(feature = "audio")]
    fn loading_a_save_stops_the_playing_bgs_on_the_internal_audio_engine() {
        let (root, mut game) = synthetic_game("load-audio-bgs", Vec::new());
        write_test_wav(
            &root.join("BGS").join("ambient.wav"),
            8_000,
            &[26_214; 8_000],
        );
        write_test_wav(&root.join("BGM").join("theme.wav"), 8_000, &[10_000; 8_000]);

        let mut engine = wolf_audio::Engine::null_with_overlays(&root, Vec::new());
        engine
            .play_bgs_with_fade("BGS/ambient.wav", true, 1.0, 0)
            .expect("play bgs");
        game.audio = Some(engine);
        let before = game.audio.as_ref().expect("audio").render_offline(64);
        assert!(
            before.iter().any(|sample| sample.abs() > 0.5),
            "the BGS must be audible before the load: {before:?}"
        );

        let save = crate::savegame::synthetic_save_with_bgm_for_tests("BGM/theme.wav", 80);
        crate::savegame::apply(&mut game, &save);

        assert!(
            game.pending_sounds.is_empty(),
            "the engine already consumed the commands; queuing them again would run the BGM twice: {:?}",
            game.pending_sounds
        );
        let after = game.audio.as_ref().expect("audio").render_offline(256);
        // The saved BGM plays at 80/100 * 10_000/32_767 ≈ 0.24; the stopped BGS was ~0.8.
        assert!(
            after.iter().any(|sample| sample.abs() > 0.2),
            "the loaded save's BGM must be playing: {after:?}"
        );
        assert!(
            after.iter().all(|sample| sample.abs() < 0.4),
            "the previous scene's BGS must be stopped: {after:?}"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn wheel_and_mouse_deltas_reach_opcode_124_fields_10_to_12() {
        let Some(root) = have_data() else { return };
        let mut game = Game::new(&root).expect("game");
        game.auto_events.set_enabled(false);
        game.wheel = 3;
        game.mouse = [13, 25];
        game.previous_mouse = [10, 20];
        {
            let mut host = host(&mut game);
            assert_eq!(host.engine_state(11), Some(3));
            assert_eq!(host.engine_state(12), Some(5));
        }
        game.frame();
        assert_eq!(game.frame_wheel_delta, 3);
        let mut host = host(&mut game);
        assert_eq!(host.engine_state(10), Some(3));
        assert_eq!(host.engine_state(20), Some(13), "absolute X stays put");
        assert_eq!(host.engine_state(21), Some(25), "absolute Y stays put");
    }

    #[test]
    fn ce223_owns_the_wheel_only_while_its_window_picture_is_visible() {
        let Some(root) = have_data() else { return };
        let mut game = Game::new(&root).expect("game");
        assert!(game.vm.start_event(223).is_some(), "CE223 must exist");
        game.wheel = 2;
        game.key_bits = 0;
        let injected = game.apply_wheel();
        assert_eq!(
            injected,
            key::UP,
            "a dormant CE223 must not swallow the wheel"
        );
        assert_eq!(game.key_bits, key::UP);
        assert_eq!(game.frame_wheel_delta, 2, "the query still sees the notch");

        let mut picture = crate::picture::Picture::new(100_000);
        picture.opacity = 0;
        game.screen.insert(picture);
        game.key_bits = 0;
        game.wheel = 2;
        let injected = game.apply_wheel();
        assert_eq!(
            injected,
            key::UP,
            "a fully transparent CE223 window must not swallow the wheel"
        );
        assert_eq!(game.key_bits, key::UP);

        game.screen.get_mut(100_000).expect("CE223 window").hidden = true;
        game.key_bits = 0;
        game.wheel = 2;
        let injected = game.apply_wheel();
        assert_eq!(
            injected,
            key::UP,
            "a hidden CE223 window must not swallow the wheel"
        );
        assert_eq!(game.key_bits, key::UP);

        let picture = game.screen.get_mut(100_000).expect("CE223 window");
        picture.hidden = false;
        picture.opacity = 255;
        game.key_bits = 0;
        game.wheel = 2;
        let injected = game.apply_wheel();
        assert_eq!(injected, 0);
        assert_eq!(game.key_bits, 0, "no UP/DOWN may be injected for CE223");
        assert_eq!(game.frame_wheel_delta, 2, "the query still sees the notch");
    }

    #[test]
    fn a_reserved_event_starts_with_its_arguments_when_the_foreground_is_idle() {
        let Some(root) = have_data() else { return };
        let mut game = Game::new(&root).expect("game");
        game.auto_events.set_enabled(false);
        host(&mut game).reserve_with_args(269, &[11, 22], &["greeting".to_owned()]);
        host(&mut game).reserve_with_args(269, &[33], &[]);
        assert_eq!(game.reserved_events.len(), 2);
        game.frame();
        assert_eq!(
            game.reserved_events.len(),
            1,
            "one reservation per frame, so it cannot loop"
        );
        let instance = game
            .vm
            .instances()
            .iter()
            .find(|instance| instance.event == 269)
            .expect("reserved event started");
        assert_eq!(instance.self_vars.get(wolf_vm::magic::SELF_ARG_BASE), 11);
        assert_eq!(
            instance.self_vars.get(wolf_vm::magic::SELF_ARG_BASE + 1),
            22
        );
        assert_eq!(
            instance
                .self_vars
                .get_str(wolf_vm::exec::SELF_ARG_STRING_BASE),
            "greeting"
        );
        let bank = game
            .vm
            .vars
            .common_self
            .get(&269)
            .expect("common-self bank");
        assert_eq!(bank.get(0), 11);
        assert_eq!(bank.get(1), 22);
        assert_eq!(bank.get_str(0), "greeting");
    }

    #[test]
    fn a_reserved_event_waits_for_a_busy_foreground_instance() {
        let Some(root) = have_data() else { return };
        let mut game = Game::new(&root).expect("game");
        game.auto_events.set_enabled(false);
        let id = game.vm.start_event(269).expect("event");
        game.vm.instance_mut(id).expect("instance").wait = WaitState::Frames(100);
        host(&mut game).reserve_with_args(270, &[1], &[]);
        game.frame();
        assert_eq!(game.reserved_events.len(), 1);
        assert!(
            game.vm
                .instances()
                .iter()
                .all(|instance| instance.event != 270),
            "a busy foreground stack must hold the reservation"
        );
    }

    #[test]
    fn return_to_title_resets_the_game_after_the_vm_step() {
        let Some(root) = have_data() else { return };
        let mut game = Game::new(&root).expect("game");
        game.auto_events.set_enabled(false);
        host(&mut game).return_to_title();
        assert!(game.pending_return_to_title);
        game.frame();
        assert!(!game.pending_return_to_title);
        assert!(game.boot_map_active, "boot() reinstalls the title map");
        assert!(
            game.vm
                .instances()
                .iter()
                .any(|instance| instance.event == BOOT_EVENT),
            "the boot event is running again"
        );
    }

    #[test]
    fn character_state_reads_real_map_event_coordinates() {
        let Some(root) = have_data() else { return };
        let mut game = Game::new(&root).expect("game");
        let bytes = game
            .read("MapData/SampleMapA.mps")
            .expect("SampleMapA ships with the game");
        let map = Map::parse(&bytes).expect("map parses");
        let event = map
            .events
            .iter()
            .find(|event| event.id == 1)
            .expect("SampleMapA event 1");
        let (tile_x, tile_y) = (event.x as i32, event.y as i32);
        game.current_map = Some(map);
        let mut host = host(&mut game);
        assert_eq!(host.character_state(1, 2), Some(tile_x));
        assert_eq!(host.character_state(1, 3), Some(tile_y));
        assert_eq!(
            host.character_state(1, 6),
            Some(tile_x * crate::tilemap::TILE_PX as i32)
        );
        assert_eq!(
            host.character_state(1, 7),
            Some(tile_y * crate::tilemap::TILE_PX as i32)
        );
        assert_eq!(host.character_state(1, 99), None, "unknown field");
        assert_eq!(host.character_state(9_999, 2), None, "unknown event");
        assert_eq!(host.character_state(-1, 2), None, "no player model");
    }

    #[test]
    fn missing_database_cells_answer_empty_strings_for_string_destinations() {
        let Some(root) = have_data() else { return };
        let mut game = Game::new(&root).expect("game");
        let read = wolf_vm::DbDirection::Read;
        // Event self string slot 5 (magic 1_600_005) and a common-self string
        // slot (15_026_905 = event 269 slot 5) both want Str(""), not Num(0).
        assert_eq!(
            cell(
                &mut game,
                &op(read, 0, 100, 0, 0x51000, None, Some(1_600_005))
            ),
            Some(DbValue::Str(String::new()))
        );
        assert_eq!(
            cell(
                &mut game,
                &op(read, 0, 100, 0, 0x51000, None, Some(15_026_905))
            ),
            Some(DbValue::Str(String::new()))
        );
        assert_eq!(
            cell(
                &mut game,
                &op(read, 0, 100, 0, 0x51000, None, Some(1_600_000))
            ),
            Some(DbValue::Num(0)),
            "numeric slots still read zero"
        );
    }

    #[test]
    fn picture_vars_read_cself_from_the_owner_event_but_keep_global_strings() {
        use crate::textpic::Vars as _;
        use wolf_format::messagetext::VarBank;

        let mut vars = wolf_vm::Variables::new();
        vars.set_str(5, "global");
        let bank = vars.common_self.entry(269).or_default();
        bank.set(0, 42);
        bank.set_str(0, "sister");
        let picture = PictureVars {
            vars: &vars,
            owner_event: Some(269),
        };
        assert_eq!(picture.text_in(VarBank::CommonSelf, 5), "sister");
        assert_eq!(picture.text_in(VarBank::SelfVar, 5), "sister");
        assert_eq!(picture.text_in(VarBank::CommonSelf, 0), "42");
        assert_eq!(picture.text_in(VarBank::SelfVar, 0), "42");
        assert_eq!(
            picture.text_in(VarBank::Str, 5),
            "global",
            "\\s[n] keeps reading the global string bank"
        );
    }

    #[test]
    fn a_text_picture_gets_its_measured_size_and_picture_state_reports_it() {
        let Some(root) = have_data() else { return };
        let mut game = Game::new(&root).expect("game");
        let cmd = wolf_vm::PictureCmd {
            number: 27000,
            kind: 2,
            action: wolf_vm::PictureAction::Draw,
            file: String::new(),
            text: "\\f[24]21:40".to_owned(),
            args: vec![10, 20, 100, 100, 255, 0, 0],
            anchor: 0,
            scale_mode: 0,
            animate: Vec::new(),
            keep_shift: false,
            relative: false,
            owner_event: Some(270),
            span: None,
        };
        let (width, height) = {
            let mut host = host(&mut game);
            host.picture(&cmd);
            let width = host.picture_state(27000, 2).expect("width");
            let height = host.picture_state(27000, 3).expect("height");
            assert!(width > 1 && height > 1, "{width}x{height}");
            assert_eq!(host.picture_state(27000, 10), Some(1));
            (width, height)
        };
        assert_eq!(
            game.screen.get(27000).expect("picture").text_size,
            Some((width, height))
        );
    }

    #[test]
    fn a_streaming_balloon_lifts_the_nameplate_through_the_text_cache() {
        let Some(root) = have_data() else { return };
        let mut game = Game::new(&root).expect("game");
        game.screen.clear();

        let mut frame = crate::picture::Picture::new(BALLOON_FRAME_PICTURE);
        frame.kind = PictureKind::WindowFile;
        frame.anchor = 1;
        frame.x = 512;
        frame.y = 300;
        frame.window = Some((320, BALLOON_FRAME_MIN_HEIGHT));
        game.screen.insert(frame);

        let mut body = crate::picture::Picture::new(BALLOON_BODY_TEXT_PICTURE);
        body.kind = PictureKind::Text;
        body.text = "一行".to_owned();
        body.text_size = Some((160, 24));
        body.window = Some((160, 24));
        body.x = 512;
        body.y = 420;
        game.screen.insert(body);

        let mut name = crate::picture::Picture::new(BALLOON_NAME_TEXT_PICTURE);
        name.kind = PictureKind::Text;
        name.text = "妹妹".to_owned();
        name.text_size = Some((48, 20));
        name.window = Some((48, 20));
        name.x = 276;
        name.y = 456;
        game.screen.insert(name);

        let nameplate_y = |game: &Game| {
            game.text_quads()
                .into_iter()
                .find(|quad| quad.number == BALLOON_NAME_TEXT_PICTURE && quad.text.contains('妹'))
                .expect("speaker name quad")
                .rect[1]
        };

        let one_line_y = nameplate_y(&game);
        // The body grows from one line to a three-line block; its frame is still at
        // the one-line height, so `balloon_frame_growth()` becomes 19 px. The name
        // keeps the same text, position and font, which is exactly the cache key that
        // used to hide the lift from the nameplate.
        game.screen
            .get_mut(BALLOON_BODY_TEXT_PICTURE)
            .expect("balloon body")
            .text_size = Some((160, 69));
        let growth = game.balloon_frame_growth();
        assert!(growth > 0.0, "the body must have grown the frame");
        let wrapped_y = nameplate_y(&game);
        assert!(
            (one_line_y - wrapped_y - growth).abs() < 0.01,
            "nameplate must follow the balloon frame growth: one-line y={one_line_y}, \
             wrapped y={wrapped_y}, growth={growth}"
        );
    }

    #[test]
    fn hud_action_points_three_digit_value_clears_stamina_column() {
        let Some(root) = have_data() else { return };
        let mut game = Game::new(&root).expect("game");
        game.screen.clear();

        let mut action = crate::picture::Picture::new(HUD_ACTION_PICTURE);
        action.kind = PictureKind::Text;
        action.text = "\\f[14]行动力100/120".to_owned();
        game.screen.insert(action);

        let quads = game.text_quads();
        let value = quads
            .iter()
            .find(|quad| quad.number == HUD_ACTION_PICTURE && quad.text == "100/120")
            .expect("action value quad");
        // `TextQuad.rect[2]` carries one extra em of glyph-wrap slack; the ink right
        // edge is the span without that padding.
        let right = value.rect[0] + value.rect[2] - value.font_px;
        assert!(
            right < 760.0,
            "a three-digit action value must finish before the stamina column: \
             value={:?} right={right}",
            value.rect
        );
        assert!(
            right > HUD_ACTION_VALUE_X - 1.0,
            "the value must stay right-anchored at its reserved column: {:?}",
            value.rect
        );
        let bar = Game::hud_action_bar_rect();
        assert_eq!(bar, [531.0, 15.0, 165.0, 14.0]);
        assert!(
            bar[0] + bar[2] <= value.rect[0],
            "the widened gauge must end before a three-digit value: bar={bar:?} value={:?}",
            value.rect
        );
    }

    #[test]
    fn picture_state_reports_the_shifted_draw_coordinate() {
        let Some(root) = have_data() else { return };
        let mut game = Game::new(&root).expect("game");
        let mut picture = crate::picture::Picture::new(12053);
        picture.x = 100;
        picture.y = 40;
        picture.shift = (320, -7);
        game.screen.insert(picture);

        let mut host = host(&mut game);
        assert_eq!(host.picture_state(12053, 0), Some(420));
        assert_eq!(host.picture_state(12053, 1), Some(33));
    }

    #[test]
    fn the_prank_pose_area_frame_is_not_a_host_action_button() {
        assert!(
            !PICTURE_ACTION_CONTROLS
                .iter()
                .any(|(slot, _, _)| *slot == 1109),
            "the whole pose/item bottom frame must not turn its empty item half \
             into a pose click"
        );
        assert!(
            PICTURE_ACTION_CONTROLS
                .iter()
                .any(|(slot, event, _)| *slot == 1110 && *event == 22),
            "the real pose icon must still open event 22"
        );
        assert!(
            PICTURE_ACTION_CONTROLS
                .iter()
                .any(|(slot, event, _)| *slot == 1117 && *event == 28),
            "pose icon 02 must still open event 28"
        );
    }

    #[test]
    fn choice_touch_layout_locks_for_open_session_when_touch_mode_changes() {
        let Some(root) = have_data() else { return };
        let mut game = Game::new(&root).expect("game");
        let options = vec!["one".to_owned(), "two".to_owned(), "three".to_owned()];

        game.set_touch_mode(true);
        {
            let mut host = host(&mut game);
            host.show_choices(&options);
        }
        assert!(game.choice_touch_layout());

        // Switching touch_mode mid-choice must not alter the open layout or hit rows.
        game.set_touch_mode(false);
        assert!(game.choice_touch_layout());

        let (ax, ay) = game.choice_anchor();
        let touch_layout =
            crate::choice::layout_at_sized_touch(&options, 0, ax, ay, game.font_px(), true, None)
                .expect("touch layout");
        let row2 = touch_layout.lines[2];
        let hit_x = (row2[0] + row2[2] * 0.5) as i32;
        let hit_y = (row2[1] + row2[3] - 2.0) as i32;
        assert_eq!(game.choice_row_at(hit_x, hit_y), Some(2));

        // Closing the prompt clears the latch; the next open picks up touch_mode=false (27px).
        game.reply(ChoiceReply::Index(2));
        {
            let mut host = host(&mut game);
            let _ = host.choice_made();
        }
        assert!(!game.choice_touch_layout());

        {
            let mut host = host(&mut game);
            host.show_choices(&options);
        }
        assert!(!game.choice_touch_layout());
        let desktop_layout =
            crate::choice::layout_at_sized_touch(&options, 0, ax, ay, game.font_px(), false, None)
                .expect("desktop layout");
        let row1 = desktop_layout.lines[1];
        assert_eq!(
            game.choice_row_at((row1[0] + row1[2] * 0.5) as i32, (row1[1] + 5.0) as i32),
            Some(1)
        );
    }

    #[test]
    fn can_idle_throttle_reflects_input_wait_and_active_animations() {
        let Some(root) = have_data() else { return };
        let mut game = Game::new(&root).expect("game");

        // Neither choice nor message active -> cannot throttle.
        assert!(!game.can_idle_throttle());

        // Active choice without animations -> can throttle.
        {
            let mut host = host(&mut game);
            host.show_choices(&["a".to_owned(), "b".to_owned()]);
        }
        assert!(game.can_idle_throttle());

        // Auto-advance / auto-choice / screen transition / flash block throttle.
        game.auto_advance = true;
        assert!(!game.can_idle_throttle());
        game.auto_advance = false;
        game.auto_choice = true;
        assert!(!game.can_idle_throttle());
        game.auto_choice = false;
        game.screen_transition.install(-1, 10);
        game.screen_transition.execute();
        assert!(!game.can_idle_throttle());
        game.screen_transition.cancel();
        game.screen_tint.set(0x01FF_FFFF, 10);
        assert!(!game.can_idle_throttle());
        game.screen_tint = ScreenTint::default();
        assert!(game.can_idle_throttle());

        // Active picture slide / tween blocks throttle.
        let mut pic = crate::picture::Picture::new(10);
        pic.transition = Some(crate::picture::Transition {
            from: crate::picture::Pose {
                x: 0,
                y: 0,
                scale: 100,
                scale_y: 100,
                opacity: 255,
            },
            to: crate::picture::Pose {
                x: 100,
                y: 0,
                scale: 100,
                scale_y: 100,
                opacity: 255,
            },
            duration: 10,
            age: 0,
        });
        game.screen.insert(pic);
        assert!(!game.can_idle_throttle());
        game.screen.clear();
        assert!(game.can_idle_throttle());

        // Active message: blocked while typing, allowed once full text is revealed.
        game.choices = None;
        game.vm.vars.set_sys(9, 60);
        game.vm.vars.set_sys(10, 5);
        {
            let mut host = host(&mut game);
            host.show_message("一二三四五六七八九十", None);
        }
        assert!(!game.can_idle_throttle());
        game.messages[0].frames = 100;
        assert!(game.can_idle_throttle());

        // Breath, running pattern, and blink effects block throttle.
        let mut breath_pic = crate::picture::Picture::new(11);
        breath_pic.breath = Some(crate::picture::Breath::new((5, 5), 30, 10));
        game.screen.insert(breath_pic);
        assert!(!game.can_idle_throttle());
        game.screen.clear();
        assert!(game.can_idle_throttle());

        let mut pattern_pic = crate::picture::Picture::new(12);
        pattern_pic.pattern = Some(crate::picture::PatternFx::new(
            crate::picture::EFFECT_PATTERN_LOOP,
            1,
            3,
            4,
            1,
        ));
        game.screen.insert(pattern_pic);
        assert!(!game.can_idle_throttle());
        game.screen.clear();
        assert!(game.can_idle_throttle());

        let mut blink_pic = crate::picture::Picture::new(13);
        blink_pic.effects.push(crate::picture::PictureEffect::new(
            crate::picture::EFFECT_BLINK,
            30,
            [50, 50, 50],
        ));
        game.screen.insert(blink_pic);
        assert!(!game.can_idle_throttle());
        game.screen.clear();
        assert!(game.can_idle_throttle());

        // A VM instance waiting on timed frames must not be throttled.
        let waiter = common_event(1, "wait_frames", vec![cmd(180, &[10], &[])]);
        game.vm = Vm::new(ProgramSet::from_common_events(&CommonEventData {
            version_header: 0x00,
            version: 0x8F,
            events: vec![waiter],
            footer: 0x8F,
        }));
        assert!(game.start_event(1));
        game.frame();
        assert!(matches!(
            game.vm.instances().first().map(|inst| &inst.wait),
            Some(wolf_vm::WaitState::Frames(_))
        ));
        assert!(!game.can_idle_throttle());
    }

    fn cmd(opcode: u32, args: &[i32], strings: &[&str]) -> wolf_format::command::Slot {
        let mut params = Vec::new();
        for arg in args {
            params.extend_from_slice(&arg.to_le_bytes());
        }
        wolf_format::command::Slot::Command(Box::new(wolf_format::command::Command {
            param_count: (args.len() + 1) as u8,
            opcode,
            params,
            branch_depth: 0,
            strings: strings.iter().map(|s| (*s).to_owned()).collect(),
            tail: wolf_format::command::Tail::None,
        }))
    }

    fn common_event(
        id: u32,
        title: &str,
        commands: Vec<wolf_format::command::Slot>,
    ) -> wolf_format::commonevent::CommonEvent {
        wolf_format::commonevent::CommonEvent {
            id,
            raw_condition: 0,
            condition_variable: 0,
            condition_value: 0,
            arg_num_count: 0,
            arg_str_count: 0,
            title: title.to_owned(),
            commands,
            memo: String::new(),
            arg_names: Vec::new(),
            arg_special_spec: Vec::new(),
            arg_string_pages: Vec::new(),
            arg_value_pages: Vec::new(),
            default_values: Vec::new(),
            color: 0,
            self_variable_names: vec![String::new(); 100],
            return_name: String::new(),
            return_value_id: 0,
        }
    }

    fn synthetic_game(
        tag: &str,
        events: Vec<wolf_format::commonevent::CommonEvent>,
    ) -> (PathBuf, Game) {
        let mut root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        root.pop();
        root.pop();
        root.push("target");
        root.push("test-scratch");
        root.push(format!("game-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let basic = root.join("BasicData");
        std::fs::create_dir_all(&basic).expect("scratch BasicData");
        // Empty CommonEvent.dat (2.00 generation: version_header=0x00, footer=0x8F).
        let mut empty_ce = Vec::with_capacity(16);
        empty_ce.extend_from_slice(&CommonEventData::MAGIC);
        empty_ce.push(0x00);
        empty_ce.extend_from_slice(&CommonEventData::MAGIC_TYPE);
        empty_ce.push(0x8F);
        empty_ce.extend_from_slice(&0u32.to_le_bytes());
        empty_ce.push(0x8F);
        std::fs::write(basic.join("CommonEvent.dat"), &empty_ce).expect("write CommonEvent.dat");

        let mut game = Game::new(&root).expect("synthetic game");
        game.auto_advance = false;
        game.auto_choice = false;
        if !events.is_empty() {
            game.vm = Vm::new(ProgramSet::from_common_events(&CommonEventData {
                version_header: 0x00,
                version: 0x8F,
                events,
                footer: 0x8F,
            }));
        }
        (root, game)
    }

    fn set_file_modified(path: &Path, modified: SystemTime) {
        let file = std::fs::OpenOptions::new()
            .write(true)
            .open(path)
            .expect("open save for timestamp");
        file.set_modified(modified).expect("set save timestamp");
    }

    /// Writes a minimal `.mps` with no tile layers and one page per event.
    ///
    /// Each page carries a single blank slot so the map runtime keeps the event (it
    /// drops events whose pages have no commands at all).
    fn synthetic_mps(width: u32, height: u32, events: &[(u32, &str, u8)]) -> Vec<u8> {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&Map::MAGIC);
        bytes.push(0x55);
        bytes.extend_from_slice(&Map::MAGIC2);
        bytes.extend_from_slice(&Map::UNKNOWN1.to_le_bytes());
        bytes.push(0x66);
        bytes.extend_from_slice(&0u32.to_le_bytes()); // name t_str: empty
        bytes.extend_from_slice(&0u32.to_le_bytes()); // tileset index
        bytes.extend_from_slice(&width.to_le_bytes());
        bytes.extend_from_slice(&height.to_le_bytes());
        bytes.extend_from_slice(&(events.len() as u32).to_le_bytes());
        bytes.extend_from_slice(&Map::EMPTY_TILE.to_le_bytes()); // no tile data
        for (id, name, trigger) in events {
            bytes.push(Map::EVENT_MAGIC);
            bytes.extend_from_slice(&Map::EVENT_MAGIC2.to_le_bytes());
            bytes.extend_from_slice(&id.to_le_bytes());
            bytes.extend_from_slice(&((name.len() + 1) as u32).to_le_bytes());
            bytes.extend_from_slice(name.as_bytes());
            bytes.push(0);
            bytes.extend_from_slice(&0u32.to_le_bytes()); // x
            bytes.extend_from_slice(&0u32.to_le_bytes()); // y
            bytes.extend_from_slice(&1u32.to_le_bytes()); // one page
            bytes.extend_from_slice(&Map::EVENT_SEPARATOR.to_le_bytes());
            bytes.push(Map::PAGE_MAGIC);
            bytes.extend_from_slice(&u32::MAX.to_le_bytes()); // graphic chip id
            bytes.extend_from_slice(&0u32.to_le_bytes()); // graphic t_str: empty
            bytes.extend_from_slice(&[2, 1, 255, 0]); // direction, frame, opacity, display type
            bytes.push(*trigger);
            bytes.extend_from_slice(&[0u8; 4]); // condition flags: none enabled
            bytes.extend_from_slice(&[0u8; 16]); // condition variables
            bytes.extend_from_slice(&[0u8; 16]); // condition values
            bytes.extend_from_slice(&[0u8; 6]); // move route header
            bytes.extend_from_slice(&0u32.to_le_bytes()); // move route commands
            bytes.extend_from_slice(&1u32.to_le_bytes()); // page commands
            bytes.extend_from_slice(&[0u8, 0, 0]); // one blank slot
            bytes.extend_from_slice(&3u32.to_le_bytes()); // features
            bytes.extend_from_slice(&[0, 0, 0]); // shadow, collision width/height
            bytes.push(Map::PAGE_FOOTER);
            bytes.push(Map::EVENT_FOOTER);
        }
        bytes.push(Map::FOOTER);
        bytes
    }

    #[test]
    fn save_target_paths_cannot_leave_the_data_root_or_save_dir() {
        let (root, mut game) = synthetic_game("save-paths", Vec::new());
        let save_dir = game.save_dir.clone();
        for path in [
            "../outside.sav",
            "Save/../../outside.sav",
            "Save/../SaveData01.sav",
            "..\\outside.sav",
            "/etc/passwd",
            "\\\\server\\share\\x.sav",
            "C:/Windows/win.ini",
            "C:SaveData01.sav",
            "Save/ok.sav\0.txt",
            "Save/.. /SaveData01.sav",
        ] {
            assert!(
                host(&mut game)
                    .save_path(&SaveTarget::Path(path.to_owned()))
                    .is_none(),
                "{path:?} must be rejected"
            );
        }
        assert_eq!(
            host(&mut game).save_path(&SaveTarget::Path("Save/SaveData01.sav".to_owned())),
            Some(save_dir.join("SaveData01.sav"))
        );
        assert_eq!(
            host(&mut game).save_path(&SaveTarget::Path("save\\SaveData02.sav".to_owned())),
            Some(save_dir.join("SaveData02.sav"))
        );
        assert_eq!(
            host(&mut game).save_path(&SaveTarget::Path("MapData/SampleMapA.mps".to_owned())),
            Some(root.join("MapData").join("SampleMapA.mps"))
        );
        assert_eq!(
            host(&mut game).save_path(&SaveTarget::Slot(3)),
            Some(save_dir.join("SaveData03.sav"))
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn reading_a_data_file_stays_inside_the_root() {
        let (root, game) = synthetic_game("read-paths", Vec::new());
        let outside = root
            .parent()
            .expect("scratch parent")
            .join(format!("wolf-outside-{}.txt", std::process::id()));
        std::fs::write(&outside, b"secret").expect("write outside");
        let outside_name = outside
            .file_name()
            .expect("file name")
            .to_string_lossy()
            .into_owned();

        assert!(game.read("BasicData/CommonEvent.dat").is_ok());
        for name in [
            format!("../{outside_name}"),
            outside.to_string_lossy().into_owned(),
            "MapData/../../escape.mps".to_owned(),
            "MapData/ok\0.mps".to_owned(),
            "C:/Windows/win.ini".to_owned(),
        ] {
            assert!(game.read(&name).is_err(), "{name:?} must be rejected");
        }

        std::fs::create_dir_all(root.join("MapData")).expect("MapData");
        std::fs::write(root.join("MapData").join("ok.mps"), b"map").expect("write map");
        assert_eq!(game.read("MapData/ok.mps").expect("map bytes"), b"map");
        let _ = std::fs::remove_file(&outside);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_mod_overriding_a_map_resumes_without_replaying_the_opening() {
        let (root, _) = synthetic_game("mod-map-resume", Vec::new());
        // Both the base install and the mod ship SampleMapA.mps with the same size and
        // event table; only the mod's event name differs, so the test can tell which
        // copy the resume installed.
        let base_bytes = synthetic_mps(64, 36, &[(0, "base", 1)]);
        let mod_bytes = synthetic_mps(64, 36, &[(0, "mod", 1)]);
        std::fs::create_dir_all(root.join("MapData")).expect("base MapData");
        std::fs::write(root.join("MapData").join("SampleMapA.mps"), &base_bytes).expect("base map");
        let overlay = root
            .parent()
            .expect("scratch parent")
            .join(format!("wolf-mod-map-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&overlay);
        std::fs::create_dir_all(overlay.join("MapData")).expect("mod MapData");
        std::fs::write(overlay.join("MapData").join("SampleMapA.mps"), &mod_bytes)
            .expect("mod map");

        let mut game = Game::with_overlays(&root, vec![overlay.clone()]).expect("layered game");
        let base_map = Map::parse(&base_bytes).expect("base map parses");
        let mut save = crate::savegame::synthetic_save_for_tests();
        let part1 = crate::savegame::part1_from_map(&base_map, None, save.file_version);
        save.set_part1(&part1).expect("part1 encodes");
        game.base_save = Some(save);

        let epoch_before = game.scene_epoch();
        let resumed = game
            .resume_loaded_map_with_fallback()
            .expect("the modded snapshot resumes");
        assert!(
            game.scene_epoch() > epoch_before,
            "resuming a loaded map must advance the scene epoch"
        );
        assert_eq!(resumed, "SampleMapA");
        assert_eq!(
            game.current_map_path.as_deref(),
            Some("MapData/SampleMapA.mps")
        );
        assert_eq!(
            game.current_map.as_ref().expect("installed map").events[0].name,
            "mod",
            "the overlay copy must shadow the base map"
        );
        // Event 0 is an autorun page: a load selects its page but must not start it.
        assert_eq!(
            game.runtime
                .active_pages(&game.vm)
                .iter()
                .find(|(event, _)| *event == 0)
                .copied(),
            Some((0, Some(0))),
            "the autorun page stays selected after the resume"
        );
        let live: Vec<u32> = game.vm.instances().iter().map(|inst| inst.event).collect();
        assert!(
            !live.contains(&0),
            "the opening autorun must not be re-triggered: live events {live:?}"
        );

        let _ = std::fs::remove_dir_all(&overlay);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_cp932_or_gbk_save_writes_its_strings_back_unchanged() {
        let (root, mut game) = synthetic_game("legacy-save-strings", Vec::new());
        // One CP932 template string (`[ｽﾃｰﾀｽ]レベル`) and one GBK fan-translation string
        // (`早泄`), the two code pages the shipped saves mix.
        let cp932 = vec![
            0x5b, 0xbd, 0xc3, 0xb0, 0xc0, 0xbd, 0x5d, 0x83, 0x8c, 0x83, 0x78, 0x83, 0x8b, 0,
        ];
        let gbk = vec![0xd4, 0xe7, 0xd0, 0xb9, 0];
        let mut save = crate::savegame::synthetic_save_for_tests();
        let mut part3 = save.part3.clone();
        part3.mds1.push(cp932.clone());
        part3.mds1.push(gbk.clone());
        part3.var4 = part3.mds1.len() as u32;
        save.set_part3(&part3).expect("part3 with strings encodes");
        crate::savegame::apply(&mut game, &save);
        assert_eq!(game.vm.vars.get_str(0), "[ｽﾃｰﾀｽ]レベル");
        assert_eq!(game.vm.vars.get_str(1), "早泄");

        let out = root.join("legacy-write-back.sav");
        game.save_to(&out).expect("save");
        let written = crate::savegame::read_save(&out).expect("written save parses");
        assert_eq!(
            written.part3.mds1[0], cp932,
            "an unedited CP932 string must keep its bytes"
        );
        assert_eq!(
            written.part3.mds1[1], gbk,
            "an unedited GBK string must keep its bytes"
        );

        // A rewritten string goes into a legacy code page that decodes back to it.
        game.vm.vars.set_str(1, "新名字");
        game.save_to(&out).expect("save the edit");
        let written = crate::savegame::read_save(&out).expect("written save parses");
        assert_eq!(
            crate::savegame::decode_save_text(crate::savegame::strip_nul(&written.part3.mds1[1])),
            "新名字"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn can_idle_throttle_blocks_on_breath_pattern_blink_and_frame_wait() {
        let waiter = common_event(1, "wait_frames", vec![cmd(180, &[10], &[])]);
        let (root, mut game) = synthetic_game("idle-throttle", vec![waiter]);
        {
            let mut host = host(&mut game);
            host.show_choices(&["a".to_owned(), "b".to_owned()]);
        }
        assert!(game.can_idle_throttle());

        let mut breath_pic = crate::picture::Picture::new(11);
        breath_pic.breath = Some(crate::picture::Breath::new((5, 5), 30, 10));
        game.screen.insert(breath_pic);
        assert!(!game.can_idle_throttle());
        game.screen.clear();

        let mut pattern_pic = crate::picture::Picture::new(12);
        pattern_pic.pattern = Some(crate::picture::PatternFx::new(
            crate::picture::EFFECT_PATTERN_LOOP,
            1,
            3,
            4,
            1,
        ));
        game.screen.insert(pattern_pic);
        assert!(!game.can_idle_throttle());
        game.screen.clear();

        let mut blink_pic = crate::picture::Picture::new(13);
        blink_pic.effects.push(crate::picture::PictureEffect::new(
            crate::picture::EFFECT_BLINK,
            30,
            [50, 50, 50],
        ));
        game.screen.insert(blink_pic);
        assert!(!game.can_idle_throttle());
        game.screen.clear();
        assert!(game.can_idle_throttle());

        assert!(game.start_event(1));
        game.frame();
        assert!(!game.can_idle_throttle());

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn active_message_exclusively_consumes_click_against_parallel_opcode123_poller() {
        let dialog = common_event(
            1,
            "dialog",
            vec![
                cmd(101, &[], &["active notice"]),
                cmd(121, &[2_000_000, 1, 0, 0], &[]),
            ],
        );
        let (root, mut game) = synthetic_game("msg-priority", vec![dialog]);
        let map = wolf_format::mps::Map {
            version_header: 0x00,
            version: 0x65,
            name: String::new(),
            tileset_index: 0,
            width: 32,
            height: 24,
            has_tile_data: false,
            layers: Vec::new(),
            events: vec![wolf_format::mps::MapEvent {
                id: 1,
                name: "poller".to_owned(),
                x: 0,
                y: 0,
                pages: vec![wolf_format::mps::MapEventPage {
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
                    route: wolf_format::command::RouteData::default(),
                    commands: vec![
                        cmd(170, &[0], &[]),
                        cmd(123, &[2_000_001, 0x91], &[]),
                        cmd(121, &[2_000_002, 1, 0, 0x100], &[]),
                        cmd(498, &[], &[]),
                    ],
                    features: 3,
                    shadow_graphic: 0,
                    collision_width: 0,
                    collision_height: 0,
                    footer: wolf_format::mps::Map::PAGE_FOOTER,
                }],
            }],
            footer: wolf_format::mps::Map::FOOTER,
        };
        game.start_pages(&map, None);
        assert!(game.start_event(1));

        // Frame 1: dialog opens the message box; parallel map poller blocks on opcode 123.
        game.frame();
        assert_eq!(game.messages.len(), 1);
        assert_eq!(game.vm.vars.get(0), 0);
        assert_eq!(game.vm.vars.get(1), 0);
        assert_eq!(game.vm.vars.get(2), 0);

        // Single left-click frame: message box must consume the click exclusively.
        game.mouse = [512, 288];
        game.mouse_buttons = 1;
        game.frame();
        game.mouse_buttons = 0;
        game.frame();

        assert!(
            game.messages.is_empty(),
            "click must dismiss the active message"
        );
        assert_eq!(game.vm.vars.get(0), 1, "dialog must advance after dismiss");
        assert_eq!(
            game.vm.vars.get(1),
            0,
            "parallel opcode 123 poller must not receive the message-dismiss click"
        );
        assert_eq!(game.vm.vars.get(2), 0);

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn reset_to_title_and_load_save_clear_transient_state_and_bump_transcript_revision() {
        let (root, mut game) = synthetic_game("transient-clear", Vec::new());
        assert_eq!(game.transcript_revision(), 0);

        let seed_transient = |game: &mut Game| {
            {
                let mut h = host(game);
                h.show_message("line", None);
                h.show_choices(&["a".to_owned(), "b".to_owned()]);
            }
            game.replies.push_back(wolf_vm::ChoiceReply::Cancel);
            game.screen_tint.set(0x01FF_FFFF, 10);
            game.screen_transition.install(-1, 10);
            game.screen_transition.execute();
            game.pending_mouse = key::OK;
            game.pending_mouse_age = 2;
            game.mouse_consumed_bits = key::OK;
            game.frame_mouse_blocked = true;
            game.text_cache.borrow_mut().hits = 4;
            game.text_cache.borrow_mut().misses = 2;
            game.text_cache.borrow_mut().pictures.insert(
                1,
                CachedTextQuads {
                    key: TextQuadKey {
                        fingerprint: 1,
                        x_bits: 0,
                        y_bits: 0,
                        anchor: 0,
                        alpha_bits: 0,
                        font_gen: 0,
                    },
                    quads: Vec::new(),
                },
            );
            game.side_panel_retract_frames = 5;
            game.side_panel_retract_armed = true;
            game.ce258_running = true;
            game.auto_saved_frames = 9;
            game.map_requests.push(MapRequest {
                target: -1,
                map: 77,
                x: 0,
                y: 0,
                options: 0,
            });
        };

        seed_transient(&mut game);
        game.base_save = Some(crate::savegame::synthetic_save_for_tests());
        game.databases
            .set_num(crate::db::Container::Data, 0, 0, 0, 4321);
        let rev_after_msg = game.transcript_revision();
        assert!(rev_after_msg > 0);
        let epoch_before_title = game.scene_epoch();
        game.reset_to_title();
        assert!(
            game.scene_epoch() > epoch_before_title,
            "returning to title must advance the scene epoch"
        );
        assert!(
            game.base_save.is_some(),
            "returning to title keeps or rebuilds the save template"
        );
        assert_eq!(
            game.databases
                .engine_num(crate::db::Container::Data, 0, 0, 0),
            None,
            "returning to title clears runtime database mutations"
        );
        assert!(game.transcript_revision() > rev_after_msg);
        assert!(game.messages.is_empty());
        assert!(game.message_history().is_empty());
        assert!(game.choices.is_none());
        assert!(game.replies.is_empty());
        assert_eq!(game.screen_tint, ScreenTint::default());
        assert!(!game.screen_transition.is_active());
        assert_eq!(game.pending_mouse, 0);
        assert_eq!(game.pending_mouse_age, 0);
        assert_eq!(game.mouse_consumed_bits, 0);
        assert!(!game.frame_mouse_blocked);
        assert!(game.map_requests.is_empty());
        assert_eq!(
            game.text_cache_stats(),
            TextCacheStats::default(),
            "returning to title must drop the text layout cache and its counters"
        );
        assert_eq!(game.side_panel_retract_frames, 0);
        assert!(!game.side_panel_retract_armed);
        assert!(!game.ce258_running);
        assert_eq!(game.auto_saved_frames, 0);
        assert!(
            game.pending_sounds
                .iter()
                .any(|cmd| { cmd.channel == SoundChannel::Se && cmd.action == SoundAction::Stop }),
            "returning to title must stop active SE: {:?}",
            game.pending_sounds
        );

        // Also verify load_save clears all transient fields and bumps transcript_revision.
        let save_path = root.join("Save").join("SaveData01.sav");
        let save = crate::savegame::synthetic_save_for_tests();
        crate::savegame::write_save(&save_path, &save).expect("write synthetic save");
        seed_transient(&mut game);
        game.base_save = Some(crate::savegame::synthetic_save_for_tests());
        game.databases
            .set_num(crate::db::Container::Data, 0, 0, 0, 4321);
        let rev_before_load = game.transcript_revision();
        game.load_save(&save_path).expect("load synthetic save");
        assert!(
            game.base_save.is_some(),
            "load installs the loaded save template"
        );
        assert_eq!(
            game.databases
                .engine_num(crate::db::Container::Data, 0, 0, 0),
            None,
            "load clears database cells the saved database does not carry"
        );
        assert!(game.transcript_revision() > rev_before_load);
        assert!(game.messages.is_empty());
        assert!(game.message_history().is_empty());
        assert!(game.choices.is_none());
        assert!(game.replies.is_empty());
        assert_eq!(game.screen_tint, ScreenTint::default());
        assert!(!game.screen_transition.is_active());
        assert_eq!(game.pending_mouse, 0);
        assert_eq!(game.pending_mouse_age, 0);
        assert_eq!(game.mouse_consumed_bits, 0);
        assert!(!game.frame_mouse_blocked);
        assert!(game.map_requests.is_empty());
        assert_eq!(
            game.text_cache_stats(),
            TextCacheStats::default(),
            "loading a save must drop the text layout cache and its counters"
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    #[cfg(feature = "audio")]
    fn reset_to_title_stops_active_se_and_clears_state_on_the_internal_audio_engine() {
        let (root, mut game) = synthetic_game("reset-audio-se", Vec::new());
        write_test_wav(&root.join("SE").join("click.wav"), 8_000, &[26_214; 8_000]);
        let mut engine = wolf_audio::Engine::null_with_overlays(&root, Vec::new());
        engine
            .play_se_with_volume("SE/click.wav", 1.0)
            .expect("play se");
        assert_eq!(engine.se_count(), 1);
        game.audio = Some(engine);
        game.text_cache.borrow_mut().hits = 3;
        game.side_panel_retract_frames = 4;
        game.side_panel_retract_armed = true;
        game.ce258_running = true;
        game.auto_saved_frames = 7;

        game.reset_to_title();

        assert_eq!(
            game.audio.as_ref().expect("audio").se_count(),
            0,
            "returning to title must silence active SE"
        );
        assert!(
            game.pending_sounds.is_empty(),
            "the engine already consumed the stops; queuing them again would run them twice: {:?}",
            game.pending_sounds
        );
        assert_eq!(game.text_cache_stats(), TextCacheStats::default());
        assert_eq!(game.side_panel_retract_frames, 0);
        assert!(!game.side_panel_retract_armed);
        assert!(!game.ce258_running);
        assert_eq!(game.auto_saved_frames, 0);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn save_grid_arrows_expand_to_44x64_in_touch_mode_and_stay_unchanged_on_desktop() {
        let arrow = [691.0, 280.0, 16.0, 16.0];
        let desktop = hover_picture_rect(arrow, 12005, false);
        assert_eq!(desktop, arrow);

        let touch = hover_picture_rect(arrow, 12005, true);
        assert!(touch[2] >= 44.0, "touch width {} < 44", touch[2]);
        assert!(touch[3] >= 64.0, "touch height {} < 64", touch[3]);
        assert!((touch[0] + touch[2] * 0.5 - (arrow[0] + arrow[2] * 0.5)).abs() < 0.01);
        assert!((touch[1] + touch[3] * 0.5 - (arrow[1] + arrow[3] * 0.5)).abs() < 0.01);

        let left_arrow = [8.0, 280.0, 16.0, 16.0];
        let touch_left = hover_picture_rect(left_arrow, 12004, true);
        assert!(touch_left[2] >= 44.0);
        assert!(touch_left[3] >= 64.0);
    }

    #[test]
    fn can_idle_throttle_ignores_invisible_effect_pictures_and_degenerate_patterns() {
        let (root, mut game) = synthetic_game("idle-invisible", Vec::new());
        {
            let mut h = host(&mut game);
            h.show_choices(&["a".to_owned(), "b".to_owned()]);
        }
        assert!(game.can_idle_throttle());

        // Opacity == 0 without active alpha fade must not block idle throttle even with effects.
        let mut invisible = crate::picture::Picture::new(10);
        invisible.opacity = 0;
        invisible.fade = 0;
        invisible.breath = Some(crate::picture::Breath::new((5, 5), 30, 10));
        invisible.pattern = Some(crate::picture::PatternFx::new(
            crate::picture::EFFECT_PATTERN_LOOP,
            1,
            3,
            4,
            1,
        ));
        invisible.effects.push(crate::picture::PictureEffect::new(
            crate::picture::EFFECT_BLINK,
            30,
            [50, 50, 50],
        ));
        game.screen.insert(invisible);
        assert!(game.can_idle_throttle());

        // An active fade-in from opacity 0 must still block throttle.
        game.screen.get_mut(10).expect("pic").fade = 10;
        game.screen.get_mut(10).expect("pic").fade_from = 255;
        assert!(!game.can_idle_throttle());

        // Visible picture with a degenerate from == to pattern allows throttle.
        game.screen.clear();
        let mut flat_pattern = crate::picture::Picture::new(11);
        flat_pattern.opacity = 255;
        flat_pattern.pattern = Some(crate::picture::PatternFx::new(
            crate::picture::EFFECT_PATTERN_LOOP,
            2,
            2,
            4,
            1,
        ));
        game.screen.insert(flat_pattern);
        assert!(game.can_idle_throttle());

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn manual_saved_flag_tracks_non_system_save_requests_for_one_frame() {
        let save_event = common_event(1, "manual_save", vec![cmd(220, &[0, 1], &[])]);
        let (root, mut game) = synthetic_game("manual-saved", vec![save_event]);
        game.base_save = Some(crate::savegame::synthetic_save_for_tests());
        assert!(!game.manual_saved());

        assert!(game.start_event(1));
        game.frame();
        assert!(game.manual_saved());
        assert!(game.save_dir().join("SaveData01.sav").is_file());

        // Resets on the following frame.
        game.frame();
        assert!(!game.manual_saved());

        // Saving System.sav via SaveRequest::Save must not set manual_saved.
        game.save_requests.push(crate::savegame::SaveRequest::Save(
            game.save_dir().join("System.sav"),
        ));
        game.frame();
        assert!(!game.manual_saved());

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn save_to_keeps_the_previous_valid_slot_as_prev() {
        let (root, mut game) = synthetic_game("save-prev", Vec::new());
        game.base_save = Some(crate::savegame::synthetic_save_for_tests());
        let path = root.join("Save").join("SaveData05.sav");
        game.save_to(&path).expect("first save");
        assert!(
            !crate::savegame::previous_save_path(&path).exists(),
            "the first save has nothing to back up"
        );
        let first = std::fs::read(&path).expect("read first save");

        game.set_playtime_frames(1234);
        game.save_to(&path).expect("second save");
        let backup = crate::savegame::previous_save_path(&path);
        assert!(crate::savegame::has_valid_previous_save(&path));
        assert_eq!(std::fs::read(&backup).expect("read .prev"), first);
        assert_ne!(
            std::fs::read(&path).expect("read second save"),
            first,
            "the new save replaced the slot with different bytes"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn save_summary_cache_stays_hot_until_invalidated_or_trimmed() {
        let (root, mut game) = synthetic_game("save-summary-cache", Vec::new());
        game.base_save = Some(crate::savegame::synthetic_save_for_tests());
        let path = game.save_dir().join("SaveData01.sav");

        game.set_playtime_frames(3600);
        game.save_to(&path).expect("first save");
        let first_bytes = std::fs::read(&path).expect("read first save");
        assert_eq!(
            game.save_summary(1).map(|summary| summary.playtime_frames),
            Some(3600)
        );

        game.set_playtime_frames(7200);
        game.save_to(&path).expect("second save");
        let second_bytes = std::fs::read(&path).expect("read second save");
        assert_eq!(
            game.save_summary(1).map(|summary| summary.playtime_frames),
            Some(7200),
            "save_to refreshes the summary immediately"
        );

        std::fs::write(&path, first_bytes.as_slice()).expect("rewrite old bytes");
        assert_eq!(
            game.save_summary(1).map(|summary| summary.playtime_frames),
            Some(7200),
            "steady reads must not restat or reread the slot"
        );
        game.invalidate_save_summaries();
        assert_eq!(
            game.save_summary(1).map(|summary| summary.playtime_frames),
            Some(3600),
            "explicit invalidation refreshes the slot"
        );

        std::fs::remove_file(&path).expect("remove slot");
        game.invalidate_save_summaries();
        assert_eq!(game.save_summary(1), None);
        std::fs::write(&path, second_bytes.as_slice()).expect("restore newer bytes");
        assert_eq!(
            game.save_summary(1),
            None,
            "missing slots stay cached until the next refresh"
        );
        game.trim_memory_caches();
        assert_eq!(
            game.save_summary(1).map(|summary| summary.playtime_frames),
            Some(7200),
            "trim_memory_caches refreshes the summary"
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn save_summary_cache_reuses_unchanged_files_and_clear_reloads() {
        let (root, _) = synthetic_game("save-summary-meta-cache", Vec::new());
        let path = root.join("Save").join("SaveData01.sav");
        std::fs::create_dir_all(path.parent().expect("save parent")).expect("save dir");
        std::fs::write(&path, b"first").expect("seed slot");

        let cache = SaveSummaryCache::default();
        let attempts = Cell::new(0u32);
        let load = || {
            attempts.set(attempts.get() + 1);
            if !path.is_file() {
                return None;
            }
            Some(SaveSummary {
                day: 0,
                weekday: 0,
                hour: 0,
                minute: 0,
                title: String::new(),
                playtime_frames: attempts.get(),
            })
        };

        assert_eq!(
            cache.get_or_load(1, &path, load).map(|s| s.playtime_frames),
            Some(1)
        );
        cache.invalidate_summaries();
        assert_eq!(
            cache.get_or_load(1, &path, load).map(|s| s.playtime_frames),
            Some(1),
            "metadata-identical stale entries reuse the parsed summary"
        );
        assert_eq!(attempts.get(), 1, "the parser runs only once");

        std::fs::write(&path, b"changed-size").expect("replace slot");
        cache.invalidate_summaries();
        assert_eq!(
            cache.get_or_load(1, &path, load).map(|s| s.playtime_frames),
            Some(2),
            "a changed file size forces a reload after stale marking"
        );

        std::fs::remove_file(&path).expect("remove slot");
        cache.invalidate_summaries();
        assert_eq!(cache.get_or_load(1, &path, load), None);
        assert_eq!(attempts.get(), 3);
        cache.invalidate_summaries();
        assert_eq!(
            cache.get_or_load(1, &path, load),
            None,
            "missing slots stay negatively cached across metadata checks"
        );
        assert_eq!(attempts.get(), 3);

        std::fs::write(&path, b"recreated").expect("recreate slot");
        cache.invalidate_summaries();
        assert_eq!(
            cache.get_or_load(1, &path, load).map(|s| s.playtime_frames),
            Some(4),
            "a recreated file invalidates the negative cache entry"
        );
        cache.invalidate();
        assert_eq!(
            cache.get_or_load(1, &path, load).map(|s| s.playtime_frames),
            Some(5),
            "inventory invalidation drops entries so writes always refresh"
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn parsed_save_cache_reuses_unchanged_files_and_clear_reloads() {
        let (root, _) = synthetic_game("parsed-save-cache", Vec::new());
        let path = root.join("Save").join("SaveData01.sav");
        std::fs::create_dir_all(path.parent().expect("save parent")).expect("save dir");
        std::fs::write(&path, b"first").expect("seed slot");

        let cache = SaveSummaryCache::default();
        let attempts = Cell::new(0u32);
        let load = || {
            attempts.set(attempts.get() + 1);
            path.is_file()
                .then(crate::savegame::synthetic_save_for_tests)
        };

        let first = cache.parsed_save(&path, load).expect("first parse");
        assert_eq!(attempts.get(), 1);
        cache.invalidate_summaries();
        let second = cache.parsed_save(&path, load).expect("cached parse");
        assert!(
            Rc::ptr_eq(&first, &second),
            "metadata-identical stale entries reuse the parsed save"
        );
        assert_eq!(attempts.get(), 1);

        std::fs::write(&path, b"changed-size").expect("replace slot");
        cache.invalidate_summaries();
        let changed = cache.parsed_save(&path, load).expect("reparsed save");
        assert!(!Rc::ptr_eq(&first, &changed));
        assert_eq!(attempts.get(), 2);

        std::fs::remove_file(&path).expect("remove slot");
        cache.invalidate_summaries();
        assert!(cache.parsed_save(&path, load).is_none());
        assert_eq!(attempts.get(), 3);
        cache.invalidate_summaries();
        assert!(
            cache.parsed_save(&path, load).is_none(),
            "missing files stay negatively cached across metadata checks"
        );
        assert_eq!(attempts.get(), 3);

        std::fs::write(&path, b"recreated").expect("recreate slot");
        cache.invalidate_summaries();
        assert!(cache.parsed_save(&path, load).is_some());
        assert_eq!(attempts.get(), 4);
        cache.invalidate();
        assert!(cache.parsed_save(&path, load).is_some());
        assert_eq!(
            attempts.get(),
            5,
            "inventory invalidation drops parsed saves so writes always refresh"
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn latest_save_slot_cache_refreshes_after_save_or_invalidation() {
        let (root, mut game) = synthetic_game("latest-save-cache", Vec::new());
        game.base_save = Some(crate::savegame::synthetic_save_for_tests());
        let slot1 = game.save_dir().join("SaveData01.sav");
        let slot2 = game.save_dir().join("SaveData02.sav");

        game.save_to(&slot1).expect("write slot 1");
        game.save_to(&slot2).expect("write slot 2");
        let base = SystemTime::now() - std::time::Duration::from_secs(120);
        set_file_modified(&slot1, base);
        set_file_modified(&slot2, base + std::time::Duration::from_secs(10));
        assert_eq!(game.latest_save_slot(), Some(2));

        std::fs::remove_file(&slot2).expect("remove newer slot");
        assert_eq!(
            game.latest_save_slot(),
            Some(2),
            "steady reads reuse the cached latest slot"
        );
        game.save_summary_cache.invalidate_summaries();
        assert_eq!(
            game.latest_save_slot(),
            Some(1),
            "a stale summary generation rescans the save directory"
        );

        std::fs::copy(&slot1, &slot2).expect("copy slot 1 to slot 2");
        set_file_modified(&slot2, base);
        game.invalidate_save_summaries();
        assert_eq!(
            game.latest_save_slot(),
            Some(1),
            "equal mtimes prefer the lower slot"
        );

        set_file_modified(&slot2, base + std::time::Duration::from_secs(20));
        game.invalidate_save_summaries();
        assert_eq!(game.latest_save_slot(), Some(2));
        game.trim_memory_caches();
        set_file_modified(&slot2, base - std::time::Duration::from_secs(5));
        assert_eq!(
            game.latest_save_slot(),
            Some(1),
            "trim_memory_caches drops the latest-slot cache"
        );

        game.save_to(&slot2).expect("overwrite slot 2");
        assert_eq!(
            game.latest_save_slot(),
            Some(2),
            "save_to invalidates the latest-slot cache"
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn save_slot_file_names_are_strictly_parsed() {
        assert_eq!(save_slot_from_file_name("SaveData01.sav"), Some(1));
        assert_eq!(save_slot_from_file_name("SaveData99.sav"), Some(99));
        assert_eq!(save_slot_from_file_name("savedata12.SAV"), Some(12));
        assert_eq!(save_slot_from_file_name("SaveData00.sav"), None);
        assert_eq!(save_slot_from_file_name("SaveData1.sav"), None);
        assert_eq!(save_slot_from_file_name("SaveData100.sav"), None);
        assert_eq!(save_slot_from_file_name("SaveData01.sav.bak"), None);
        assert_eq!(save_slot_from_file_name("System.sav"), None);
    }

    #[test]
    fn opcode_222_write_invalidates_save_summary_cache() {
        let writer = common_event(
            1,
            "write_playtime",
            vec![cmd(222, &[120, 1, 9_000_029], &[])],
        );
        let (root, mut game) = synthetic_game("save-summary-opcode222", vec![writer]);
        game.base_save = Some(crate::savegame::synthetic_save_for_tests());
        let path = game.save_dir().join("SaveData01.sav");

        game.set_playtime_frames(3600);
        game.save_to(&path).expect("seed slot");
        assert_eq!(
            game.save_summary(1).map(|summary| summary.playtime_frames),
            Some(3600)
        );

        assert!(game.start_event(1));
        game.frame();
        assert_eq!(
            game.save_summary(1).map(|summary| summary.playtime_frames),
            Some(7200),
            "opcode 222 writes must invalidate the cached summary"
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn opcode_221_uses_parsed_cache_until_save_or_invalidation_changes_it() {
        let writer = common_event(
            1,
            "write_playtime",
            vec![cmd(222, &[240, 1, 9_000_029], &[])],
        );
        let (root, mut game) = synthetic_game("save-read-opcode221", vec![writer]);
        game.base_save = Some(crate::savegame::synthetic_save_for_tests());
        let path = game.save_dir().join("SaveData01.sav");
        game.set_playtime_frames(3600);
        game.save_to(&path).expect("seed slot");

        let read_playtime = |game: &mut Game| {
            let op = SaveOp {
                opcode: 221,
                mode: 0,
                file: SaveTarget::Slot(1),
                destination: 0,
                address: 9_000_029,
                value: 0,
                flag: 0,
                owner: 0,
            };
            let answer = host(game).save_load(&op);
            match answer {
                Some(DbValue::Num(value)) => value,
                other => panic!("expected numeric 221 answer, got {other:?}"),
            }
        };

        assert_eq!(read_playtime(&mut game), 60);
        let (other_root, mut other) = synthetic_game("save-read-opcode221-other", Vec::new());
        other.base_save = Some(crate::savegame::synthetic_save_for_tests());
        other.set_playtime_frames(7200);
        let other_path = other.save_dir().join("SaveData01.sav");
        other.save_to(&other_path).expect("write changed save");
        std::fs::copy(&other_path, &path).expect("replace slot behind the cache");
        assert_eq!(
            read_playtime(&mut game),
            60,
            "steady 221 reads reuse the parsed save"
        );
        game.invalidate_save_summaries();
        assert_eq!(
            read_playtime(&mut game),
            120,
            "explicit invalidation refreshes 221 reads"
        );

        game.set_playtime_frames(10800);
        game.save_to(&path).expect("overwrite through save_to");
        assert_eq!(
            read_playtime(&mut game),
            180,
            "save_to invalidates parsed saves"
        );

        assert!(game.start_event(1));
        game.frame();
        assert_eq!(
            read_playtime(&mut game),
            240,
            "opcode 222 writes invalidate parsed saves"
        );

        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&other_root);
    }

    #[test]
    fn entering_and_paging_save_grid_refreshes_save_summary_cache() {
        let grid_event = common_event(131, "save_grid", vec![cmd(180, &[1000], &[])]);
        let (root, mut game) = synthetic_game("save-summary-grid", vec![grid_event]);
        game.base_save = Some(crate::savegame::synthetic_save_for_tests());
        let path = game.save_dir().join("SaveData01.sav");

        game.set_playtime_frames(3600);
        game.save_to(&path).expect("first save");
        let first_bytes = std::fs::read(&path).expect("read first save");
        assert_eq!(
            game.save_summary(1).map(|summary| summary.playtime_frames),
            Some(3600)
        );

        game.set_playtime_frames(7200);
        game.save_to(&path).expect("second save");
        let second_bytes = std::fs::read(&path).expect("read second save");
        assert_eq!(
            game.save_summary(1).map(|summary| summary.playtime_frames),
            Some(7200)
        );

        std::fs::write(&path, first_bytes.as_slice()).expect("swap disk to first save");
        set_file_modified(
            &path,
            SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000),
        );
        assert_eq!(
            game.save_summary(1).map(|summary| summary.playtime_frames),
            Some(7200)
        );
        assert!(game.start_event(131));
        game.frame();
        assert_eq!(
            game.save_summary(1).map(|summary| summary.playtime_frames),
            Some(3600),
            "entering the save grid refreshes summaries"
        );

        std::fs::write(&path, second_bytes.as_slice()).expect("swap disk to second save");
        set_file_modified(
            &path,
            SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_100),
        );
        assert_eq!(
            game.save_summary(1).map(|summary| summary.playtime_frames),
            Some(3600),
            "same-page frames stay on the cached summary"
        );
        assert!(game.step_save_grid_page(1));
        assert_eq!(
            game.save_summary(1).map(|summary| summary.playtime_frames),
            Some(7200),
            "turning the save-grid page refreshes summaries"
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn write_system_settings_is_atomic_and_keeps_a_previous_valid_copy() {
        let (root, mut game) = synthetic_game("system-prev", Vec::new());
        game.system_save = Some(crate::savegame::synthetic_save_for_tests());
        let path = root.join("Save").join("System.sav");
        game.write_system_settings(&path).expect("first write");
        assert!(
            !crate::savegame::previous_save_path(&path).exists(),
            "nothing to back up before the first overwrite"
        );
        let first = std::fs::read(&path).expect("read first System.sav");

        let mut part2 = game.system_save.as_ref().expect("template").part2.clone();
        part2.vars3_21[0] = 77;
        game.system_save
            .as_mut()
            .expect("template")
            .set_part2(&part2)
            .expect("update template");
        game.write_system_settings(&path).expect("second write");

        assert!(crate::savegame::has_valid_previous_save(&path));
        assert_eq!(
            std::fs::read(crate::savegame::previous_save_path(&path)).expect("read .prev"),
            first
        );
        let written = crate::savegame::read_save(&path).expect("read written System.sav");
        assert!(written.checksum_ok());
        assert_eq!(written.part2.vars3_21[0], 77);
        assert!(
            !path.with_file_name("System.sav.new").exists(),
            "the legacy .new temp file is gone"
        );
        let leftovers: Vec<_> = std::fs::read_dir(path.parent().expect("parent"))
            .expect("list save dir")
            .flatten()
            .map(|entry| entry.path())
            .filter(|entry| {
                entry
                    .file_name()
                    .is_some_and(|name| name.to_string_lossy().ends_with(".tmp"))
            })
            .collect();
        assert!(leftovers.is_empty(), "no temp files left: {leftovers:?}");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn opcode_222_writes_sys0_to_sys12_to_disk() {
        let commands: Vec<_> = (0..=12)
            .map(|index| cmd(222, &[100 + index, 1, 9_000_000 + index], &[]))
            .collect();
        let writer = common_event(1, "write_sys", commands);
        let (root, mut game) = synthetic_game("opcode-222-sys", vec![writer]);
        std::fs::create_dir_all(game.save_dir()).expect("save dir");
        let path = game.save_dir().join("SaveData01.sav");
        crate::savegame::write_save(&path, &crate::savegame::synthetic_save_for_tests())
            .expect("seed save slot");

        assert!(game.start_event(1));
        game.frame();
        let saved = crate::savegame::read_save(&path).expect("read back save");
        for index in 0..=12 {
            let address = 9_000_000 + index;
            assert_eq!(
                saved.part2.vars3_21[6 + index as usize],
                100 + index as u32,
                "Sys{index} must be encoded on disk"
            );
            assert_eq!(
                save_address(&saved, &save_op(221, address, 0)),
                Some(DbValue::Num(100 + index)),
                "Sys{index} must read back"
            );
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn saving_without_current_bgm_clears_the_template_track() {
        let (root, mut game) = synthetic_game("silent-save", Vec::new());
        let template = crate::savegame::synthetic_save_with_bgm_for_tests("BGM/old_track.mp3", 80);
        assert!(template
            .part2
            .bgm
            .as_ref()
            .is_some_and(|bgm| { !crate::savegame::strip_nul(&bgm.path1).is_empty() }));
        game.base_save = Some(template);
        game.current_bgm = None;

        let out = root.join("Save").join("SaveData03.sav");
        game.save_to(&out).expect("save");
        let written = crate::savegame::read_save(&out).expect("read written save");
        assert!(
            written
                .part2
                .bgm
                .as_ref()
                .is_none_or(|bgm| { crate::savegame::strip_nul(&bgm.path1).is_empty() }),
            "a silent session must clear the stored BGM path"
        );

        let mut reloaded = Game::new(&root).expect("reload game");
        reloaded.load_save(&out).expect("load written save");
        assert_eq!(
            reloaded.current_bgm, None,
            "the old BGM track must not be restored"
        );
        assert!(
            !reloaded.pending_sounds.iter().any(
                |sound| sound.channel == SoundChannel::Bgm && sound.action == SoundAction::Play
            ),
            "a silent save must not queue BGM Play"
        );
        assert!(
            reloaded.pending_sounds.iter().any(
                |sound| sound.channel == SoundChannel::Bgm && sound.action == SoundAction::Stop
            ),
            "a silent save must queue BGM Stop"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    fn save_template_for_reset_tests() -> wolf_save::SaveFile {
        let repo_root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
        for candidate in [
            repo_root.join("work/out/retail_saves/System.sav"),
            repo_root.join("work/Data/Save/System.sav"),
        ] {
            if let Ok(bytes) = std::fs::read(&candidate) {
                if let Ok(save) = wolf_save::SaveFile::parse(&bytes) {
                    return save;
                }
            }
        }
        crate::savegame::synthetic_save_with_bgm_for_tests("BGM/none.mp3", 70)
    }

    #[test]
    fn reset_to_title_rebuilds_base_save_and_keeps_manual_and_auto_save_working() {
        let (root, mut game) = synthetic_game("reset-title-save-template", Vec::new());
        let template = save_template_for_reset_tests();
        game.system_save = Some(template.clone());
        game.base_save = Some(template.clone());

        for round in 0..2 {
            game.base_save = Some(template.clone());
            game.boot_map_active = false;
            game.set_playtime_frames(1000 + round * 50);
            let before_title = root.join("Save").join(format!("before_title_{round}.sav"));
            game.save_to(&before_title)
                .expect("save before returning to title");

            game.reset_to_title();
            assert!(
                game.base_save.is_some(),
                "reset_to_title must rebuild base_save from the cached System.sav template"
            );

            game.boot_map_active = false;
            let manual = root.join("Save").join(format!("manual_{round}.sav"));
            let written = game
                .save_to(&manual)
                .expect("manual save after reset_to_title must succeed");
            assert!(written > 0);
            let parsed = wolf_save::SaveFile::parse(
                &std::fs::read(&manual).expect("read manual save bytes"),
            )
            .expect("manual save parses with SaveFile::parse");
            assert!(parsed.checksum_ok());

            let slot = 4 + round;
            game.set_auto_save_slot(Some(slot));
            game.ce258_running = true;
            game.auto_saved_frames = 0;
            game.sync_auto_save();
            let auto_path = game.save_dir().join(format!("SaveData{slot:02}.sav"));
            assert!(
                auto_path.is_file(),
                "CE258 auto-save must still write after reset_to_title"
            );
            let auto_save = wolf_save::SaveFile::parse(
                &std::fs::read(&auto_path).expect("read auto save bytes"),
            )
            .expect("auto save parses with SaveFile::parse");
            assert!(auto_save.checksum_ok());
            assert!(game.auto_saved_banner());
        }

        game.base_save = None;
        game.reset_to_title();
        assert!(game.base_save.is_some());

        let (fallback_root, mut fallback) = synthetic_game("reset-title-base-fallback", Vec::new());
        fallback.system_save = None;
        fallback.base_save = Some(template.clone());
        fallback.reset_to_title();
        assert!(
            fallback.base_save.is_some(),
            "without system_save, reset_to_title keeps the previous base_save template"
        );
        fallback
            .save_to(&fallback_root.join("Save").join("kept.sav"))
            .expect("preserved base_save still saves");

        let disk_system_path = fallback_root.join("Save").join("System.sav");
        crate::savegame::write_save(&disk_system_path, &template)
            .expect("write disk System.sav fixture");
        fallback.base_save = None;
        fallback.system_save = None;
        fallback.reset_to_title();
        assert!(
            fallback.base_save.is_some(),
            "without system_save and base_save, reset_to_title re-reads Save/System.sav"
        );
        fallback
            .save_to(&fallback_root.join("Save").join("from_disk.sav"))
            .expect("reloaded System.sav template saves");

        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&fallback_root);
    }

    #[test]
    fn save_to_recreates_missing_part2_bgm_after_silent_save() {
        let (root, mut game) = synthetic_game("bgm-recover", Vec::new());
        game.base_save = Some(crate::savegame::synthetic_save_with_bgm_for_tests(
            "BGM/old_track.mp3",
            80,
        ));
        game.current_bgm = None;

        let slot1 = root.join("Save").join("SaveData11.sav");
        game.save_to(&slot1).expect("slot1 silent save");
        assert!(
            game.base_save
                .as_ref()
                .expect("base_save after slot1")
                .part2
                .bgm
                .is_none(),
            "saving with current_bgm=None sets in-memory part2.bgm to None"
        );
        let slot1_parsed =
            wolf_save::SaveFile::parse(&std::fs::read(&slot1).expect("read slot1 bytes"))
                .expect("slot1 parses");
        assert!(slot1_parsed.checksum_ok());
        assert!(
            slot1_parsed
                .part2
                .bgm
                .as_ref()
                .is_none_or(|bgm| crate::savegame::strip_nul(&bgm.path1).is_empty()),
            "slot1 on disk carries no BGM track"
        );

        game.current_bgm = Some(("bgm01.ogg".to_owned(), 80));
        let slot2 = root.join("Save").join("SaveData12.sav");
        game.save_to(&slot2).expect("slot2 save with BGM");

        let in_memory_bgm = game
            .base_save
            .as_ref()
            .and_then(|save| save.part2.bgm.as_ref())
            .expect("base_save part2.bgm restored in memory");
        assert_eq!(in_memory_bgm.vars75_77[0], 80);

        let slot2_bytes = std::fs::read(&slot2).expect("read slot2 bytes");
        let slot2_parsed =
            wolf_save::SaveFile::parse(&slot2_bytes).expect("slot2 parses with SaveFile::parse");
        assert!(slot2_parsed.checksum_ok());
        let bgm = slot2_parsed
            .part2
            .bgm
            .as_ref()
            .expect("slot2 part2.bgm exists after a silent slot1");
        let track = crate::savegame::decode_save_text(crate::savegame::strip_nul(&bgm.path1));
        assert_eq!(track, "bgm01.ogg");
        assert_eq!(bgm.vars75_77, [80, 0, 1]);

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn load_save_resets_ce258_auto_save_edge_state_on_success_only() {
        let (root, mut game) = synthetic_game("ce258-load-reset", Vec::new());
        game.base_save = Some(crate::savegame::synthetic_save_with_bgm_for_tests(
            "BGM/room.ogg",
            70,
        ));
        game.set_auto_save_slot(Some(9));
        game.boot_map_active = false;
        game.pending_return_to_title = false;

        let save_path = root.join("Save").join("slot_to_load.sav");
        crate::savegame::write_save(&save_path, &crate::savegame::synthetic_save_for_tests())
            .expect("write non-CE258 fixture save");

        game.ce258_running = true;
        game.auto_saved_frames = 12;
        game.load_save(&save_path).expect("load non-CE258 save");
        assert!(!game.ce258_running);
        assert_eq!(game.auto_saved_frames, 0);
        assert!(!game.auto_saved_banner());

        game.sync_auto_save();
        let auto_path = game.save_dir().join("SaveData09.sav");
        assert!(
            !auto_path.exists(),
            "loading a non-CE258 save must not trigger a falling-edge auto-save"
        );
        assert!(!game.auto_saved_banner());
        assert!(
            !game
                .diagnostics
                .keys()
                .any(|key| key.starts_with("auto save: wrote")),
            "no auto-save diagnostic should be recorded after load"
        );

        game.ce258_running = true;
        game.auto_saved_frames = 4;
        let missing = root.join("Save").join("missing_slot.sav");
        assert!(game.load_save(&missing).is_err());
        assert!(
            game.ce258_running && game.auto_saved_frames == 4,
            "a failed load must not reset auto-save tracking"
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn reset_to_title_clears_pointer_and_key_residue_and_logs_boot_errors() {
        let (root, mut game) = synthetic_game("reset-input-residue", Vec::new());
        let mut pointer_picture = crate::picture::Picture::new(crate::pointer::POINTER_SLOT);
        pointer_picture.file = crate::pointer::POINTER_FILE.to_owned();
        game.pointer.insert(pointer_picture);
        assert!(!game.pointer.is_empty());
        game.key_hold = [7; 8];
        game.repeat_bits = key::OK | key::UP;
        game.wheel = 3;
        game.system_save = None;
        game.base_save = Some(crate::savegame::synthetic_save_for_tests());

        game.reset_to_title();

        assert!(game.pointer.is_empty(), "engine pointer sprite is cleared");
        assert_eq!(game.key_hold, [0; 8]);
        assert_eq!(game.repeat_bits, 0);
        assert_eq!(game.wheel, 0);
        assert!(
            game.stats.warnings > 0,
            "failed boot() after reset_to_title must increment warnings"
        );
        assert!(
            game.diagnostics
                .keys()
                .any(|message| message.starts_with("title: boot after reset failed:")),
            "boot() error must be recorded in diagnostics: {:?}",
            game.diagnostics.keys()
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn frame_return_to_title_drops_stale_se_and_publishes_stops_immediately() {
        let (root, mut game) = synthetic_game("frame-title-se-flush", Vec::new());
        game.pending_sounds.push(SoundCmd {
            channel: SoundChannel::Se,
            action: SoundAction::Play,
            file: "SE/stale_click.wav".to_owned(),
            volume: 100,
            frames: 0,
            pitch: 100,
        });
        game.trigger_return_to_title();

        let outcome = game.frame();

        assert!(
            !game
                .sounds
                .iter()
                .any(|cmd| cmd.channel == SoundChannel::Se && cmd.action == SoundAction::Play),
            "old-frame SE Play must not survive the return-to-title frame packet: {:?}",
            game.sounds
        );
        for (channel, action) in [
            (SoundChannel::Bgm, SoundAction::Stop),
            (SoundChannel::Bgs, SoundAction::Stop),
            (SoundChannel::Se, SoundAction::Stop),
        ] {
            assert!(
                game.sounds
                    .iter()
                    .any(|cmd| cmd.channel == channel && cmd.action == action),
                "return-to-title Stop must be in this frame's sounds packet immediately"
            );
        }
        assert!(
            game.pending_sounds.is_empty(),
            "Stops were already flushed into the frame packet"
        );
        assert_eq!(outcome.sounds, game.sounds.len());

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn load_save_resets_raid_hud_tracking_on_success_only() {
        let (root, mut game) = synthetic_game("load-save-raid-hud", Vec::new());
        let save_path = root.join("Save").join("SaveData22.sav");
        crate::savegame::write_save(&save_path, &crate::savegame::synthetic_save_for_tests())
            .expect("write synthetic save");

        game.vm.vars.set(90, 0);
        game.vm
            .vars
            .set(crate::raid_cleanup::NIGHT_INTERACTION_VAR, 0);
        game.auto_events.set_raid_gate_mask(0xFF);
        game.auto_events.set_raid_scene_active(true);

        game.load_save(&save_path).expect("load synthetic save");
        assert_eq!(
            game.auto_events.raid_gate_mask(),
            crate::raid_cleanup::current_gate_mask(&game.vm)
        );
        assert_eq!(game.auto_events.raid_gate_mask(), 0);
        assert_eq!(
            game.auto_events.raid_scene_active(),
            crate::raid_cleanup::raid_scene_running(&game.vm)
        );
        assert!(!game.auto_events.raid_scene_active());

        game.auto_events.set_raid_gate_mask(0x3C);
        let missing = root.join("Save").join("missing_raid.sav");
        assert!(game.load_save(&missing).is_err());
        assert_eq!(
            game.auto_events.raid_gate_mask(),
            0x3C,
            "failed load_save must leave raid HUD tracking untouched"
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn save_request_load_clears_raid_hud_map_requests_and_text_cache() {
        let (root, mut game) = synthetic_game("save-request-load-cleanup", Vec::new());
        let save_dir = root.join("Save");
        let save_path = save_dir.join("SaveData23.sav");
        let mut save = crate::savegame::synthetic_save_for_tests();
        // Give the synthetic save a normal-variable bank (row 0) covering the
        // raid gate vars and `v100` (all zero, matching a non-raid bedroom save).
        let mut part3 = save.part3.clone();
        part3.var3 = 1;
        part3.row_counts = vec![200];
        part3.row_words = vec![0; 200];
        save.set_part3(&part3)
            .expect("synthetic save with normal vars encodes");
        crate::savegame::write_save(&save_path, &save).expect("write initial synthetic save");
        crate::savegame::write_save(&save_path, &save).expect("overwrite synthetic save");

        let stray_temps: Vec<_> = std::fs::read_dir(&save_dir)
            .expect("list save dir")
            .flatten()
            .map(|entry| entry.path())
            .filter(|entry| {
                entry
                    .file_name()
                    .is_some_and(|name| name.to_string_lossy().ends_with(".tmp"))
            })
            .collect();
        assert!(
            stray_temps.is_empty(),
            "save/replace must not leave .tmp files behind: {stray_temps:?}"
        );

        // Seed active raid HUD, a pending map switch, and a populated text cache.
        game.vm
            .vars
            .set(crate::raid_cleanup::NIGHT_INTERACTION_VAR, 1);
        game.vm.vars.set(90, 1);
        game.vm.vars.set(154, 5);
        game.auto_events.set_raid_scene_active(true);
        game.auto_events.set_raid_gate_mask(0xFF);
        game.screen.insert(crate::picture::Picture::new(500));
        game.screen.insert(crate::picture::Picture::new(510));
        game.map_requests.push(MapRequest {
            target: -1,
            map: 99,
            x: 1,
            y: 2,
            options: 0,
        });
        game.text_cache.borrow_mut().hits = 7;
        game.text_cache.borrow_mut().misses = 3;
        game.text_cache.borrow_mut().pictures.insert(
            42,
            CachedTextQuads {
                key: TextQuadKey {
                    fingerprint: 42,
                    x_bits: 0,
                    y_bits: 0,
                    anchor: 0,
                    alpha_bits: 0,
                    font_gen: 0,
                },
                quads: Vec::new(),
            },
        );

        assert!(!game.map_requests.is_empty());
        assert!(!game.text_cache.borrow().pictures.is_empty());

        game.save_requests
            .push(crate::savegame::SaveRequest::Load(save_path));
        game.frame();

        assert!(
            !game.auto_events.raid_scene_active(),
            "SaveRequest::Load must reset raid_scene_active"
        );
        assert_eq!(
            game.auto_events.raid_gate_mask(),
            0,
            "SaveRequest::Load must reset raid_gate_mask"
        );
        assert!(game.screen.get(500).is_none());
        assert!(game.screen.get(510).is_none());
        assert!(
            game.map_requests.is_empty(),
            "SaveRequest::Load must clear pending map_requests"
        );
        assert!(
            !game
                .diagnostics
                .keys()
                .any(|key| key.starts_with("130 Teleport:")),
            "cleared pre-load map_requests must not execute after the load: {:?}",
            game.diagnostics.keys()
        );
        assert!(
            game.text_cache.borrow().pictures.is_empty(),
            "SaveRequest::Load must clear cached text pictures"
        );
        assert_eq!(
            game.text_cache_stats(),
            TextCacheStats::default(),
            "SaveRequest::Load must reset text_cache counters"
        );

        // A failed SaveRequest::Load must not wipe active raid state or text cache.
        game.vm
            .vars
            .set(crate::raid_cleanup::NIGHT_INTERACTION_VAR, 1);
        game.vm.vars.set(90, 1);
        game.auto_events.set_raid_scene_active(true);
        game.auto_events.set_raid_gate_mask(1);
        game.text_cache.borrow_mut().pictures.insert(
            99,
            CachedTextQuads {
                key: TextQuadKey {
                    fingerprint: 99,
                    x_bits: 0,
                    y_bits: 0,
                    anchor: 0,
                    alpha_bits: 0,
                    font_gen: 0,
                },
                quads: Vec::new(),
            },
        );
        let missing = save_dir.join("missing_slot.sav");
        game.save_requests
            .push(crate::savegame::SaveRequest::Load(missing));
        game.frame();
        assert!(game.auto_events.raid_scene_active());
        assert_eq!(game.auto_events.raid_gate_mask(), 1);
        assert_eq!(game.text_cache.borrow().pictures.len(), 1);

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn switch_map_keeps_current_map_coroutines_alive_when_target_missing_or_corrupt() {
        let (root, mut game) = synthetic_game("switch-map-keep-pages", Vec::new());
        std::fs::create_dir_all(root.join("MapData")).expect("MapData dir");
        std::fs::write(
            root.join("MapData").join("old.mps"),
            synthetic_mps(32, 32, &[(5, "loop", 2)]),
        )
        .expect("write old map");
        game.switch_map("MapData/old.mps")
            .expect("switch to old map");
        assert_eq!(game.runtime.len(), 1);
        let slots_before = game.runtime.slots();
        assert_eq!(slots_before.len(), 1);
        let instance_before = slots_before[0]
            .instance()
            .expect("parallel page started a coroutine");
        assert!(game.vm.instance(instance_before).is_some());

        let missing_err = game.switch_map("MapData/missing_target.mps");
        assert!(missing_err.is_err());
        assert_eq!(game.runtime.len(), 1, "failed read must not stop map pages");
        assert_eq!(game.runtime.slots().len(), 1);
        assert_eq!(game.runtime.slots()[0].instance(), Some(instance_before));
        assert!(game.vm.instance(instance_before).is_some());
        assert_eq!(game.current_map_path.as_deref(), Some("MapData/old.mps"));

        std::fs::write(root.join("MapData").join("corrupt.mps"), b"not an mps map")
            .expect("write corrupt map");
        let parse_err = game.switch_map("MapData/corrupt.mps");
        assert!(parse_err.is_err());
        assert_eq!(
            game.runtime.len(),
            1,
            "failed parse must not stop map pages"
        );
        assert_eq!(game.runtime.slots().len(), 1);
        assert_eq!(game.runtime.slots()[0].instance(), Some(instance_before));
        assert!(game.vm.instance(instance_before).is_some());
        assert_eq!(game.current_map_path.as_deref(), Some("MapData/old.mps"));

        std::fs::write(
            root.join("MapData").join("next.mps"),
            synthetic_mps(32, 32, &[(6, "next_loop", 2)]),
        )
        .expect("write next map");
        game.switch_map("MapData/next.mps")
            .expect("switch to next map succeeds");
        assert_eq!(game.current_map_path.as_deref(), Some("MapData/next.mps"));
        assert!(game.vm.instance(instance_before).is_none());
        assert_eq!(game.runtime.len(), 1);

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn settings_dirty_tracks_keyboard_bindings_and_clears_after_save() {
        let (root, mut game) = synthetic_game("settings-dirty-keys", Vec::new());
        game.system_save = Some(crate::savegame::synthetic_save_for_tests());
        game.seed_live_settings();
        assert!(
            !game.settings_dirty(),
            "freshly seeded settings must start clean"
        );

        // Editing Sys52, Sys53, or Sys54 (CE132 keyboard bindings) marks settings dirty
        // even when BGM/SE volumes remain untouched.
        for (sys_var, new_code) in [(52, 130), (53, 131), (54, 132)] {
            game.vm.vars.set_sys(sys_var, new_code);
            assert!(
                game.settings_dirty(),
                "changing Sys{sys_var} must mark settings_dirty()"
            );
            game.save_system_settings()
                .expect("persist updated key binding to System.sav");
            assert!(
                !game.settings_dirty(),
                "saving System.sav must clear settings_dirty() for Sys{sys_var}"
            );
        }

        let persisted = game.settings();
        assert_eq!(persisted.key_config[0], 130);
        assert_eq!(persisted.key_config[2], 131);
        assert_eq!(persisted.key_config[4], 132);

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn is_on_root_title_menu_distinguishes_root_title_from_submenus_and_gameplay() {
        let grid_event = common_event(131, "save_grid", vec![cmd(180, &[1000], &[])]);
        let settings_event = common_event(132, "settings", vec![cmd(180, &[1000], &[])]);
        let gallery_event = common_event(301, "gallery", vec![cmd(180, &[1000], &[])]);
        let (root, mut game) = synthetic_game(
            "root-title-menu",
            vec![grid_event, settings_event, gallery_event],
        );

        // Booting on title screen before choices appear: not yet on root title menu.
        assert!(game.on_title_screen());
        assert!(!game.is_on_root_title_menu());

        let make_choices = |opts: &[&str]| Choices {
            options: opts.iter().map(|s| (*s).to_owned()).collect(),
            sources: (0..opts.len()).collect(),
            frames: 0,
        };

        // Parked on 3-button root title menu (desktop).
        game.choices = Some(make_choices(&["menu1", "menu2", "menu3"]));
        assert!(game.in_submenu(), "in_submenu contract stays unchanged");
        assert!(game.is_on_root_title_menu());

        // Parked on 2-button root title menu (mobile/touch with quit hidden).
        game.choices = Some(make_choices(&["menu1", "menu2"]));
        assert!(game.is_on_root_title_menu());

        // Non-title choice prompt on title screen is NOT the root title menu.
        game.choices = Some(make_choices(&["はい", "いいえ"]));
        assert!(!game.is_on_root_title_menu());

        // Restore root title choices, then verify each secondary screen suppresses it.
        game.choices = Some(make_choices(&["menu1", "menu2", "menu3"]));
        assert!(game.is_on_root_title_menu());

        // Active message overlay suppresses root title menu.
        game.messages.push(Message {
            text: "notice".to_owned(),
            face: None,
            frames: 0,
        });
        assert!(!game.is_on_root_title_menu());
        game.messages.clear();
        assert!(game.is_on_root_title_menu());

        // Running CE131 (save grid), CE132 (settings), or CE301 (gallery) suppresses it.
        for ce_id in [131u32, 132, 301] {
            let inst = game.vm.start_event(ce_id).expect("start submenu CE");
            assert!(
                !game.is_on_root_title_menu(),
                "CE{ce_id} active must suppress is_on_root_title_menu()"
            );
            game.vm.stop_instance(inst);
            assert!(game.is_on_root_title_menu());
        }

        // Switching into a playable map (boot_map_active = false, current_map = Some) is not title.
        std::fs::create_dir_all(root.join("MapData")).expect("MapData dir");
        std::fs::write(
            root.join("MapData").join("play.mps"),
            synthetic_mps(32, 32, &[]),
        )
        .expect("write play map");
        game.switch_map("MapData/play.mps")
            .expect("switch to play map");
        game.choices = Some(make_choices(&["menu1", "menu2", "menu3"]));
        assert!(!game.on_title_screen());
        assert!(!game.is_on_root_title_menu());

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn add_fallback_font_metrics_slice_bumps_generation_and_measures_missing_glyphs() {
        let (root, mut game) = synthetic_game("fallback-font-metrics", Vec::new());
        let primary = crate::fontmetrics::synthetic_ttf(1000, &[('A', 600)]);
        let fallback = crate::fontmetrics::synthetic_ttf(1000, &[('A', 900), ('妹', 850)]);

        // Invalid fallback on an empty metrics slot leaves metrics None and generation unchanged.
        let gen0 = game.font_metrics_generation();
        assert!(!game.add_fallback_font_metrics_slice(b"invalid"));
        assert!(game.font_metrics.is_none());
        assert_eq!(game.font_metrics_generation(), gen0);

        // Installing primary font bumps generation; missing '妹' still uses estimated 20 px width.
        assert!(game.set_font_metrics_slice(&primary));
        let gen1 = game.font_metrics_generation();
        assert_eq!(gen1, gen0.wrapping_add(1));
        assert_eq!(
            game.font_metrics
                .as_ref()
                .expect("primary")
                .advance('A', 20.0),
            12.0
        );
        assert_eq!(
            game.font_metrics
                .as_ref()
                .expect("primary")
                .advance('妹', 20.0),
            20.0
        );

        // Invalid fallback after primary leaves metrics and generation untouched.
        assert!(!game.add_fallback_font_metrics_slice(b"corrupt"));
        assert_eq!(game.font_metrics_generation(), gen1);
        assert_eq!(
            game.font_metrics
                .as_ref()
                .expect("primary")
                .fallback_count(),
            0
        );

        // Install a right-anchored text picture containing '妹' to verify text_quads cache invalidation.
        let mut pic = crate::picture::Picture::new(10);
        pic.kind = crate::picture::PictureKind::Text;
        pic.text = "妹".to_owned();
        pic.x = 200;
        pic.y = 100;
        pic.anchor = 3; // top-right anchor shifts left by measured run width
        game.screen.insert(pic);
        let quads_before = game.text_quads();
        assert_eq!(quads_before.len(), 1);
        let x_before = quads_before[0].rect[0];

        // Valid fallback bumps generation, resolves '妹' to fallback advance (17 px vs 20 px),
        // keeps primary advance for 'A', and invalidates the cached text layout.
        assert!(game.add_fallback_font_metrics_slice(&fallback));
        let gen2 = game.font_metrics_generation();
        assert_eq!(gen2, gen1.wrapping_add(1));
        let metrics = game.font_metrics.as_ref().expect("primary + fallback");
        assert_eq!(metrics.fallback_count(), 1);
        assert_eq!(metrics.advance('A', 20.0), 12.0);
        assert_eq!(metrics.advance('妹', 20.0), 17.0);

        let quads_after = game.text_quads();
        assert_eq!(quads_after.len(), 1);
        assert!(
            quads_after[0].rect[0] > x_before,
            "right-anchored '妹' must shift right when fallback advance shrinks width ({} -> {})",
            x_before,
            quads_after[0].rect[0]
        );

        // Also verify fallback-first path when no primary font was installed yet.
        game.font_metrics = None;
        let gen3 = game.font_metrics_generation();
        assert!(game.add_fallback_font_metrics_slice(&fallback));
        assert_eq!(game.font_metrics_generation(), gen3.wrapping_add(1));
        assert_eq!(
            game.font_metrics
                .as_ref()
                .expect("fallback initialized metrics")
                .advance('妹', 20.0),
            17.0
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn set_font_metrics_slice_failure_preserves_existing_primary_fallback_and_generation() {
        let (root, mut game) = synthetic_game("invalid-primary-font-metrics", Vec::new());
        let primary = crate::fontmetrics::synthetic_ttf(1000, &[('A', 600)]);
        let fallback = crate::fontmetrics::synthetic_ttf(1000, &[('A', 900), ('妹', 850)]);

        assert!(game.set_font_metrics_slice(&primary));
        assert!(game.add_fallback_font_metrics_slice(&fallback));
        let gen_before = game.font_metrics_generation();

        assert!(!game.set_font_metrics_slice(b"not-a-valid-font"));
        assert_eq!(game.font_metrics_generation(), gen_before);
        let metrics = game
            .font_metrics
            .as_ref()
            .expect("existing primary + fallback must survive failed primary load");
        assert_eq!(metrics.fallback_count(), 1);
        assert_eq!(metrics.advance('A', 20.0), 12.0);
        assert_eq!(metrics.advance('妹', 20.0), 17.0);

        assert!(!game.set_font_metrics(b"still-invalid".to_vec()));
        assert_eq!(game.font_metrics_generation(), gen_before);
        let metrics = game
            .font_metrics
            .as_ref()
            .expect("owned setter failure must also preserve metrics");
        assert_eq!(metrics.fallback_count(), 1);
        assert_eq!(metrics.advance('A', 20.0), 12.0);
        assert_eq!(metrics.advance('妹', 20.0), 17.0);

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn diagnostics_enforces_hard_cap_and_tracks_overflow() {
        let (root, mut game) = synthetic_game("diagnostics-cap", Vec::new());
        for index in 0..1_000 {
            game.record_diagnostic(format!("diag_key_{index}"));
        }
        assert_eq!(game.diagnostics.len(), MAX_DIAGNOSTICS_ENTRIES);
        assert_eq!(
            game.diagnostics_overflow(),
            1_000 - MAX_DIAGNOSTICS_ENTRIES as u64
        );

        // Existing keys still increment without bumping overflow.
        let overflow_before = game.diagnostics_overflow();
        game.record_diagnostic("diag_key_0");
        assert_eq!(game.diagnostics.get("diag_key_0"), Some(&2));
        assert_eq!(game.diagnostics_overflow(), overflow_before);

        // Host path shares the exact same cap and overflow counter.
        {
            let mut h = host(&mut game);
            h.note("diag_key_overflow_from_host".to_owned());
            h.note("diag_key_1".to_owned());
        }
        assert_eq!(game.diagnostics.len(), MAX_DIAGNOSTICS_ENTRIES);
        assert_eq!(game.diagnostics_overflow(), overflow_before + 1);
        assert_eq!(game.diagnostics.get("diag_key_1"), Some(&2));

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn save_summary_cache_entries_stay_capped_at_256() {
        let (root, _) = synthetic_game("save-summary-cap", Vec::new());
        let cache = SaveSummaryCache::default();
        let path = root.join("Save").join("missing.sav");

        for slot in 0..400 {
            let _ = cache.get_or_load(slot, &path, || {
                Some(SaveSummary {
                    day: slot,
                    weekday: 0,
                    hour: 0,
                    minute: 0,
                    title: String::new(),
                    playtime_frames: slot as u32,
                })
            });
            assert!(cache.entries.borrow().len() <= MAX_CACHED_SAVE_SUMMARIES);
        }

        assert_eq!(cache.entries.borrow().len(), MAX_CACHED_SAVE_SUMMARIES);
        assert_eq!(
            cache.entries_order.borrow().len(),
            MAX_CACHED_SAVE_SUMMARIES
        );
        assert!(!cache.entries.borrow().contains_key(&0));
        assert!(cache.entries.borrow().contains_key(&399));

        cache.invalidate();
        assert!(cache.entries.borrow().is_empty());
        assert!(cache.entries_order.borrow().is_empty());

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn save_summary_cache_clear_parsed_saves_preserves_lightweight_summaries() {
        let (root, _) = synthetic_game("save-summary-clear-parsed", Vec::new());
        let path = root.join("Save").join("SaveData01.sav");
        std::fs::create_dir_all(path.parent().expect("save parent")).expect("save dir");
        std::fs::write(&path, b"seed").expect("seed slot");

        let cache = SaveSummaryCache::default();
        let loaded_summary = cache.get_or_load(1, &path, || {
            Some(SaveSummary {
                day: 3,
                weekday: 2,
                hour: 18,
                minute: 30,
                title: "test".to_owned(),
                playtime_frames: 3600,
            })
        });
        assert_eq!(
            loaded_summary.as_ref().map(|s| s.playtime_frames),
            Some(3600)
        );
        assert_eq!(cache.latest_slot(|| Some(1)), Some(1));
        assert!(cache
            .parsed_save(&path, || Some(crate::savegame::synthetic_save_for_tests()))
            .is_some());
        assert_eq!(cache.parsed_saves.borrow().len(), 1);
        assert!(cache.parsed_saves.borrow().capacity() > 0);

        cache.clear_parsed_saves();
        assert!(cache.parsed_saves.borrow().is_empty());
        assert_eq!(cache.parsed_saves.borrow().capacity(), 0);
        assert_eq!(cache.entries.borrow().len(), 1);
        assert_eq!(cache.entries_order.borrow().len(), 1);
        assert_eq!(
            cache
                .get_or_load(1, &path, || panic!("lightweight summary must stay cached"))
                .map(|s| s.playtime_frames),
            Some(3600)
        );
        assert_eq!(
            cache.latest_slot(|| panic!("latest_slot must stay cached")),
            Some(1)
        );

        assert!(cache
            .parsed_save(&path, || Some(crate::savegame::synthetic_save_for_tests()))
            .is_some());
        cache.invalidate();
        assert!(cache.parsed_saves.borrow().is_empty());
        assert_eq!(cache.parsed_saves.borrow().capacity(), 0);

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn save_summary_exiting_save_grid_clears_parsed_saves_and_keeps_summaries() {
        let grid_event = common_event(131, "save_grid", vec![cmd(180, &[2], &[])]);
        let (root, mut game) = synthetic_game("save-summary-exit-grid", vec![grid_event]);
        game.base_save = Some(crate::savegame::synthetic_save_for_tests());
        let path = game.save_dir().join("SaveData01.sav");
        game.set_playtime_frames(3600);
        game.save_to(&path).expect("seed slot");

        assert!(game.start_event(131));
        game.frame();
        assert!(game.save_grid_open(), "CE131 should stay open on frame 1");

        assert_eq!(game.save_summary(1).map(|s| s.playtime_frames), Some(3600));
        assert_eq!(game.latest_save_slot(), Some(1));
        let op = SaveOp {
            opcode: 221,
            mode: 0,
            file: SaveTarget::Slot(1),
            destination: 0,
            address: 9_000_029,
            value: 0,
            flag: 0,
            owner: 0,
        };
        assert_eq!(host(&mut game).save_load(&op), Some(DbValue::Num(60)));
        assert_eq!(game.save_summary_cache.parsed_saves.borrow().len(), 1);
        assert!(game.save_summary_cache.parsed_saves.borrow().capacity() > 0);

        // Advance until CE131 finishes and closes the save/load grid.
        for _ in 0..5 {
            if !game.save_grid_open() {
                break;
            }
            game.frame();
        }
        assert!(!game.save_grid_open(), "CE131 should have exited");
        assert!(
            game.save_summary_cache.parsed_saves.borrow().is_empty(),
            "exiting save/load grid must release parsed_saves"
        );
        assert_eq!(
            game.save_summary_cache.parsed_saves.borrow().capacity(),
            0,
            "exiting save/load grid must shrink parsed_saves capacity to 0"
        );
        assert!(
            game.save_summary_cache.entries.borrow().contains_key(&1),
            "lightweight summary entry must be retained after exiting save grid"
        );
        assert_eq!(game.save_summary(1).map(|s| s.playtime_frames), Some(3600));

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn mobile_low_memory_profile_and_trim_with_atlas_reclaim_non_pinned_pages() {
        let (root, mut game) = synthetic_game("mobile-profile-trim", Vec::new());
        assert_eq!(
            game.asset_cache_byte_limit(),
            crate::assets::DEFAULT_CACHE_BYTES
        );
        game.apply_mobile_low_memory_profile();
        assert_eq!(
            game.asset_cache_byte_limit(),
            crate::assets::MOBILE_LOW_MEMORY_CACHE_BYTES
        );

        let mut atlas = crate::paged_atlas::PagedAtlas::new();
        let hud = atlas
            .add(
                "hud",
                &crate::assets::ImageData::new(64, 64, vec![0x11; 64 * 64 * 4]).expect("hud"),
            )
            .expect("pinned hud");
        atlas.begin_frame();
        atlas
            .add(
                "scene",
                &crate::assets::ImageData::new(1024, 576, vec![0x22; 1024 * 576 * 4])
                    .expect("scene"),
            )
            .expect("scene page");
        assert!(atlas.entry("scene").is_some());

        game.trim_memory_caches_with_atlas(&mut atlas);
        assert_eq!(atlas.entry("hud"), Some(hud));
        assert!(atlas.entry("scene").is_none());

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn desktop_memory_profile_applies_32_mib_asset_cache_limit() {
        assert_eq!(crate::assets::DESKTOP_ASSET_CACHE_BYTES, 32 * 1024 * 1024);
        assert_eq!(crate::assets::DEFAULT_CACHE_BYTES, 256 * 1024 * 1024);

        let (root, mut game) = synthetic_game("desktop-memory-profile", Vec::new());
        assert_eq!(
            game.asset_cache_byte_limit(),
            crate::assets::DEFAULT_CACHE_BYTES
        );
        game.apply_desktop_memory_profile();
        assert_eq!(game.asset_cache_byte_limit(), 32 * 1024 * 1024);

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn apply_wheel_wraps_choice_cursor_in_constant_time() {
        let (root, mut game) = synthetic_game("apply-wheel-o1", Vec::new());
        game.choices = Some(Choices {
            options: vec!["A".to_owned(), "B".to_owned(), "C".to_owned()],
            sources: vec![0, 1, 2],
            frames: 1,
        });
        game.choice_cursor = 0;

        // Positive notch moves up (decrement mod 3): 0 -> 2.
        game.wheel = 1;
        assert_eq!(game.apply_wheel(), 0);
        assert_eq!(game.choice_cursor, 2);

        // Negative notch moves down (increment mod 3): 2 -> 0.
        game.wheel = -1;
        assert_eq!(game.apply_wheel(), 0);
        assert_eq!(game.choice_cursor, 0);

        // Multi-wrap positive and negative notches.
        game.wheel = 7;
        assert_eq!(game.apply_wheel(), 0);
        assert_eq!(game.choice_cursor, 2);

        game.wheel = -7;
        assert_eq!(game.apply_wheel(), 0);
        assert_eq!(game.choice_cursor, 0);

        // Extreme i32 bounds complete in O(1) with exact Euclidean wrapping.
        // 2147483647 % 3 == 1 => (0 - 2147483647).rem_euclid(3) == 2.
        game.choice_cursor = 0;
        game.wheel = i32::MAX;
        assert_eq!(game.apply_wheel(), 0);
        assert_eq!(game.choice_cursor, 2);

        // -2147483648 => (2 - (-2147483648)).rem_euclid(3) == (2 + 2) % 3 == 1.
        game.wheel = i32::MIN;
        assert_eq!(game.apply_wheel(), 0);
        assert_eq!(game.choice_cursor, 1);

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn blocking_system_menu_active_excludes_dialogue_choices_and_messages() {
        let grid_event = common_event(131, "save_grid", vec![cmd(180, &[1000], &[])]);
        let settings_event = common_event(132, "settings", vec![cmd(180, &[1000], &[])]);
        let gallery_event = common_event(301, "gallery", vec![cmd(180, &[1000], &[])]);
        let album_event = common_event(303, "album", vec![cmd(180, &[1000], &[])]);
        let dialogue_event = common_event(14, "dialogue", vec![cmd(180, &[1000], &[])]);
        let other_event = common_event(95, "other", vec![cmd(180, &[1000], &[])]);
        let (root, mut game) = synthetic_game(
            "blocking-system-menu",
            vec![
                grid_event,
                settings_event,
                gallery_event,
                album_event,
                dialogue_event,
                other_event,
            ],
        );
        assert!(!game.blocking_system_menu_active());

        // Ordinary choice prompt and message overlay stay non-blocking.
        game.choices = Some(Choices {
            options: vec!["はい".to_owned(), "いいえ".to_owned()],
            sources: vec![0, 1],
            frames: 0,
        });
        assert!(game.in_submenu());
        assert!(!game.blocking_system_menu_active());
        game.choices = None;
        game.messages.push(Message {
            text: "notice".to_owned(),
            face: None,
            frames: 0,
        });
        assert!(game.in_submenu());
        assert!(!game.blocking_system_menu_active());
        game.messages.clear();

        for ce_id in [14u32, 95, 131, 132, 301, 303] {
            let inst = game.vm.start_event(ce_id).expect("start system CE");
            assert!(
                game.blocking_system_menu_active(),
                "CE{ce_id} must block floating touch chrome"
            );
            assert!(game.in_submenu(), "CE{ce_id} must remain in_submenu");
            game.vm.stop_instance(inst);
            assert!(!game.blocking_system_menu_active());
        }

        // Map events sharing those numeric IDs (MAP_SELF_BASE) must NOT trip the
        // common-event save-grid or blocking system-menu guards.
        for map_ev_id in [14u32, 95, 131, 132, 301, 303] {
            let program = std::sync::Arc::new(wolf_vm::program::Program::from_slots(
                map_ev_id,
                &format!("map_{map_ev_id}"),
                vec![cmd(180, &[1000], &[])],
            ));
            let inst = game.vm.start_program(program).expect("start map event");
            assert!(
                !game.save_grid_active(),
                "map event {map_ev_id} must not activate save_grid_active"
            );
            assert!(
                !game.blocking_system_menu_active(),
                "map event {map_ev_id} must not activate blocking_system_menu_active"
            );
            game.vm.stop_instance(inst);
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn transition_active_tracks_transitions_overlays_and_cover_fades() {
        let (root, mut game) = synthetic_game("transition-active", Vec::new());
        assert!(!game.transition_active());

        // Active screen transition (`160`/`161`/`162`).
        game.screen_transition.install(-1, 10);
        game.screen_transition.execute();
        assert!(game.transition_active());
        game.screen_transition.cancel();
        assert!(!game.transition_active());

        // Active screen tint animation.
        game.screen_tint_animating = true;
        assert!(game.transition_active());
        game.screen_tint_animating = false;
        assert!(!game.transition_active());

        // Non-transparent flash ScreenOverlay (`alpha > 0.0`).
        game.screen_tint.set(0x01FF_FFFF, 10);
        assert!(game.transition_active());
        game.screen_tint = ScreenTint::default();
        assert!(!game.transition_active());

        // Active fade on a HUD cover slot (`-1` or `9000`) when visible, ignored when hidden or done.
        let mut cover = crate::picture::Picture::new(HUD_COVER_SLOTS[0]);
        cover.opacity = 255;
        cover.fade_from = 0;
        cover.fade = 10;
        cover.fade_start = 0;
        cover.age = 4;
        cover.hidden = true;
        game.screen.insert(cover);
        assert!(!game.transition_active());

        game.screen.get_mut(HUD_COVER_SLOTS[0]).unwrap().hidden = false;
        assert!(game.transition_active());

        game.screen.get_mut(HUD_COVER_SLOTS[0]).unwrap().age = 10;
        assert!(!game.transition_active());

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn dialogue_or_transition_active_respects_suppression_rules() {
        let settings_event = common_event(132, "settings", vec![cmd(180, &[1000], &[])]);
        let (root, mut game) = synthetic_game("dialogue-or-transition", vec![settings_event]);

        // Title screen suppresses even when message or transition is active.
        assert!(game.on_title_screen());
        game.messages.push(Message {
            text: "title notice".to_owned(),
            face: None,
            frames: 0,
        });
        assert!(!game.dialogue_or_transition_active());
        game.messages.clear();

        // Switch onto a playable map so `!on_title_screen()`.
        std::fs::create_dir_all(root.join("MapData")).expect("MapData dir");
        std::fs::write(
            root.join("MapData").join("play.mps"),
            synthetic_mps(32, 32, &[]),
        )
        .expect("write play map");
        game.switch_map("MapData/play.mps")
            .expect("switch to play map");
        assert!(!game.on_title_screen());
        assert!(!game.dialogue_or_transition_active());

        // Dialogue only -> true.
        game.messages.push(Message {
            text: "hello".to_owned(),
            face: None,
            frames: 0,
        });
        assert!(game.dialogue_or_transition_active());

        // Suppressed by active choices.
        game.choices = Some(Choices {
            options: vec!["yes".to_owned(), "no".to_owned()],
            sources: vec![0, 1],
            frames: 0,
        });
        assert!(!game.dialogue_or_transition_active());
        game.choices = None;
        assert!(game.dialogue_or_transition_active());

        // Suppressed during blocking system menu.
        let inst = game.vm.start_event(132).expect("start CE132");
        assert!(!game.dialogue_or_transition_active());
        game.vm.stop_instance(inst);
        assert!(game.dialogue_or_transition_active());

        // Transition only -> true, and also suppressed by choices/menu.
        game.messages.clear();
        assert!(!game.dialogue_or_transition_active());
        game.screen_transition.install(-1, 10);
        game.screen_transition.execute();
        assert!(game.dialogue_or_transition_active());

        game.choices = Some(Choices {
            options: vec!["a".to_owned()],
            sources: vec![0],
            frames: 0,
        });
        assert!(!game.dialogue_or_transition_active());
        game.choices = None;

        let inst = game.vm.start_event(132).expect("start CE132");
        assert!(!game.dialogue_or_transition_active());
        game.vm.stop_instance(inst);
        assert!(game.dialogue_or_transition_active());

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn save_grid_supports_four_pages_sixteen_slots_and_arrow_visibility() {
        let grid_event = common_event(131, "save_grid", vec![cmd(180, &[1000], &[])]);
        let (root, mut game) = synthetic_game("save-grid-four-pages", vec![grid_event]);
        let inst = game.vm.start_event(131).expect("start CE131");

        // Seed minimal template arrow and 4 row labels so arrow/layout sync runs.
        let mut arrow = crate::picture::Picture::new(12005);
        arrow.file = "<TRI-RIGHT>".to_owned();
        arrow.opacity = 255;
        game.screen.insert(arrow);
        for row in 0..4 {
            game.screen
                .insert(crate::picture::Picture::new(12052 + 20 * row));
            game.screen
                .insert(crate::picture::Picture::new(12051 + 20 * row));
        }

        // Test both explicit CE48 values (self[626]=4, self[627]=4) and fallback (self[626]=0).
        for configured_pages in [4, 0] {
            game.vm.set_instance_self_var(inst, 626, configured_pages);
            game.vm.set_instance_self_var(inst, 627, 4);
            game.vm.set_instance_self_var(inst, 610, 0);
            game.vm.set_instance_self_var(inst, 611, 0);
            game.apply_save_grid_layout();

            let expected = [
                (0, false, true, "数据 1", "数据 4"),
                (1, true, true, "数据 5", "数据 8"),
                (2, true, true, "数据 9", "数据 12"),
                (3, true, false, "数据 13", "数据 16"),
            ];
            for (index, (page, left_visible, right_visible, first_lbl, last_lbl)) in
                expected.iter().enumerate()
            {
                if index > 0 {
                    assert!(
                        game.step_save_grid_page(1),
                        "pages={configured_pages}: step forward to page {page}"
                    );
                }
                assert_eq!(game.save_grid_page(), Some(*page));
                let left_shown = game.screen.get(12004).is_some_and(|p| !p.hidden);
                let right_shown = game.screen.get(12005).is_some_and(|p| !p.hidden);
                assert_eq!(
                    left_shown, *left_visible,
                    "pages={configured_pages} page={page}: left arrow"
                );
                assert_eq!(
                    right_shown, *right_visible,
                    "pages={configured_pages} page={page}: right arrow"
                );
                assert!(
                    game.screen
                        .get(12052)
                        .expect("row 0 label")
                        .text
                        .ends_with(first_lbl),
                    "pages={configured_pages} page={page}: row 0 label"
                );
                assert!(
                    game.screen
                        .get(12112)
                        .expect("row 3 label")
                        .text
                        .ends_with(last_lbl),
                    "pages={configured_pages} page={page}: row 3 label"
                );
            }
            assert!(!game.step_save_grid_page(1), "page 3 is the last page");
            assert_eq!(game.save_grid_page(), Some(3));

            for expected_page in [2, 1, 0] {
                assert!(
                    game.step_save_grid_page(-1),
                    "pages={configured_pages}: step back to page {expected_page}"
                );
                assert_eq!(game.save_grid_page(), Some(expected_page));
            }
            assert!(!game.step_save_grid_page(-1), "page 0 is the first page");
        }

        // Row stepping clamps within 0..4 and updates blink highlight.
        assert_eq!(game.save_grid_row(), Some(0));
        assert!(!game.step_save_grid_row(-1));
        assert!(game.step_save_grid_row(1));
        assert_eq!(game.save_grid_row(), Some(1));
        assert!(game.step_save_grid_row(10));
        assert_eq!(game.save_grid_row(), Some(3));
        assert!(!game.step_save_grid_row(1));
        assert!(game
            .screen
            .get(12051 + 20 * 3)
            .expect("row 3 cursor")
            .effects
            .iter()
            .any(|e| e.kind == crate::picture::EFFECT_BLINK));
        assert!(!game
            .screen
            .get(12051)
            .expect("row 0 cursor")
            .effects
            .iter()
            .any(|e| e.kind == crate::picture::EFFECT_BLINK));

        let _ = std::fs::remove_dir_all(&root);
    }
}
