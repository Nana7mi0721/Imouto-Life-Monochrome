//! The map event runtime: which page of which event runs, and when.
//!
//! WOLF does not run an event because the player walked into it. It picks, per
//! event, the page whose activation conditions hold, and then obeys that page's
//! trigger: 0 action key, 1 autorun, 2 parallel, 3 player touch, 4 event touch.
//! docs/FORMAT_SPEC.md §5.6.3 carries the measurement: the four condition slots
//! are variable comparisons (the trigger_switch bytes are NOT switch ids), and
//! the official manual is explicit that the HIGHEST page whose conditions hold
//! is the one that runs. Page 0 is no fallback - it usually carries conditions
//! of its own - so an event whose conditions all fail is simply not on the map.
//!
//! Two consequences shape this module:
//!
//! * Selection must be re-evaluated every frame, because a page's own commands
//!   write the very variables that select the next page (SampleMapA event 9 is a
//!   ten page state machine driven by global variable 2000062).
//! * A parallel page is a permanent coroutine: when its command stream ends the
//!   interpreter drops the instance and the page is started again next frame,
//!   which is how the click-detection events in SampleMapA stay alive.
//!
//! Self variables belong to the EVENT, not to the coroutine running one of its
//! pages: they survive a page switch, and a parallel page that ends and starts
//! again resumes with the bank it left behind. Each [EventState] therefore owns
//! one [SelfVars], copied into the fresh instance at every start and read back
//! when an instance finishes or a page changes.

use std::collections::BTreeMap;
use std::sync::Arc;

use wolf_format::mps::{Map, PageCondition, CONDITION_SLOTS};
use wolf_vm::exec::InstanceId;
use wolf_vm::{Magic, MagicKind, Program, SelfVars, Variables, Vm};

use crate::tilemap::TILE_PX;

/// The global variable the shipped map uses as the interaction-mode switch.
///
/// Magic `2000100` is ordinary variable slot 100, named `深夜1` in SysDatabase
/// type 14. CE227 (the pose submenu) rewrites it to 0 while its menu is open,
/// so it is the one condition a visible icon legitimately outlives.
const INTERACTION_MODE_MAGIC: u32 = 2_000_100;

/// What a page's trigger byte tells the runtime to do.
///
/// Measured over the 134 shipped pages: 0 appears 14 times, 1 26 times, 2 90
/// times and 3 four times (docs/FORMAT_SPEC.md §5.6). Trigger 4 exists in the
/// engine but not in this game.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Trigger {
    /// Runs when the player presses the action key while facing the event.
    ActionKey,
    /// Runs once as soon as its page becomes the active one.
    Autorun,
    /// Runs as a coroutine that restarts every time its stream ends.
    Parallel,
    /// Runs when the player touches the event's tile.
    PlayerTouch,
    /// A trigger byte no known WOLF build uses; kept so a real file never panics.
    Unknown(u8),
}

impl Trigger {
    #[must_use]
    pub fn from_byte(byte: u8) -> Self {
        match byte {
            0 => Trigger::ActionKey,
            1 => Trigger::Autorun,
            2 => Trigger::Parallel,
            3 => Trigger::PlayerTouch,
            other => Trigger::Unknown(other),
        }
    }

    /// The byte this trigger came from, for diagnostics.
    #[must_use]
    pub fn byte(self) -> u8 {
        match self {
            Trigger::ActionKey => 0,
            Trigger::Autorun => 1,
            Trigger::Parallel => 2,
            Trigger::PlayerTouch => 3,
            Trigger::Unknown(other) => other,
        }
    }

    /// True when the runtime starts the page on its own.
    ///
    /// Action key and player touch both need a player, so they stay dormant until
    /// an input or movement layer exists. [`MapRuntime::action_key_at`] is that
    /// layer for trigger 0 (a point-and-click press); trigger 3 (player touch)
    /// still has no movement model in this fixed-screen game and stays dormant,
    /// and unknown trigger bytes stay dormant rather than firing unexpectedly.
    #[must_use]
    pub fn is_automatic(self) -> bool {
        matches!(self, Trigger::Autorun | Trigger::Parallel)
    }

    /// True when the page is restarted after its stream ends.
    #[must_use]
    pub fn is_looping(self) -> bool {
        matches!(self, Trigger::Parallel)
    }
}

/// One page of a map event, precompiled and with its conditions decoded.
struct PageState {
    trigger: Trigger,
    conditions: [PageCondition; CONDITION_SLOTS],
    /// Range extension in tiles to the right and below the event tile.
    collision_width: u8,
    collision_height: u8,
    /// None for a page with an empty command stream (blank page).
    program: Option<Arc<Program>>,
}

/// One map event: its pages, and which page is active right now.
struct EventState {
    id: u32,
    name: String,
    /// Map position in tiles, as stored in the event record.
    x: i32,
    y: i32,
    pages: Vec<PageState>,
    /// Index of the active page, None when no page's conditions hold.
    active: Option<usize>,
    instance: Option<InstanceId>,
    /// Starts over the whole lifetime, for diagnostics.
    starts: u64,
    /// Starts of the CURRENT page; an autorun page runs once per activation.
    starts_on_page: u64,
    /// The event-owned self-variable bank, WOLF style. None until a page runs.
    self_vars: Option<SelfVars>,
}

/// The public view of one running map event.
pub struct PageSlot {
    pub event: u32,
    pub name: String,
    pub page: usize,
    pub trigger: Trigger,
    pub program: Arc<Program>,
    instance: Option<InstanceId>,
    /// How many times this event's page was (re)started; parallel pages grow.
    pub starts: u64,
}

impl PageSlot {
    #[must_use]
    pub fn instance(&self) -> Option<InstanceId> {
        self.instance
    }
}

/// One action-key hotspot that is currently reachable on the map.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActionKeyTarget {
    /// Event id from the map file.
    pub event: u32,
    /// Event name from the map file.
    pub name: String,
    /// Selected page index.
    pub page: usize,
    /// Pixel rectangle as `(left, top, width, height)`.
    pub rect: (i32, i32, i32, i32),
    /// True while the event owns a live VM instance.
    pub running: bool,
    /// Starts over the event's whole lifetime.
    pub starts: u64,
}

/// Every event of one map, plus the rules that keep their pages alive.
#[derive(Default)]
pub struct MapRuntime {
    events: Vec<EventState>,
    /// Total starts across all events, i.e. how much the map is doing.
    pub restarts: u64,
    /// How many times an event switched to a different page.
    pub switches: u64,
}

impl MapRuntime {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Collect the pages of every event of a map.
    #[must_use]
    pub fn collect(map: &Map) -> Self {
        Self::collect_except(map, None)
    }

    /// Same, but never collects a skipped event (the boot event is started by
    /// the caller, and collecting it too would run the title script twice).
    ///
    /// Events whose every page has an empty command stream are dropped: WOLF
    /// treats them as blank, and keeping them would burn an instance slot per
    /// frame for nothing.
    #[must_use]
    pub fn collect_except(map: &Map, skip: Option<u32>) -> Self {
        let mut events = Vec::new();
        for event in &map.events {
            if Some(event.id) == skip {
                continue;
            }
            if event.pages.iter().all(|page| page.commands.is_empty()) {
                continue;
            }
            let pages = event
                .pages
                .iter()
                .enumerate()
                .map(|(page_index, page)| {
                    let trigger = Trigger::from_byte(page.trigger);
                    if let Trigger::Unknown(raw) = trigger {
                        eprintln!(
                            "map_runtime: event {} ({:?}) page {} has unknown trigger byte {}; treating as dormant",
                            event.id, event.name, page_index, raw
                        );
                    }
                    let program = if page.commands.is_empty() {
                        None
                    } else {
                        let program =
                            Program::from_slots(event.id, &event.name, page.commands.clone());
                        Some(Arc::new(program))
                    };
                    PageState {
                        trigger,
                        conditions: page.conditions(),
                        collision_width: page.collision_width,
                        collision_height: page.collision_height,
                        program,
                    }
                })
                .collect();
            events.push(EventState {
                id: event.id,
                name: event.name.clone(),
                x: event.x as i32,
                y: event.y as i32,
                pages,
                active: None,
                instance: None,
                starts: 0,
                starts_on_page: 0,
                self_vars: None,
            });
        }
        Self {
            events,
            restarts: 0,
            switches: 0,
        }
    }

    /// How many events are tracked (not all of them are active at once).
    #[must_use]
    pub fn event_count(&self) -> usize {
        self.events.len()
    }

    /// How many events have an active page with a command stream right now.
    #[must_use]
    pub fn len(&self) -> usize {
        self.events
            .iter()
            .filter(|state| {
                state.active.is_some_and(|index| {
                    state
                        .pages
                        .get(index)
                        .is_some_and(|page| page.program.is_some())
                })
            })
            .count()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// One slot per active event, in map file order.
    #[must_use]
    pub fn slots(&self) -> Vec<PageSlot> {
        self.events
            .iter()
            .filter_map(|state| {
                let index = state.active?;
                let page = state.pages.get(index)?;
                let program = page.program.as_ref()?;
                Some(PageSlot {
                    event: state.id,
                    name: state.name.clone(),
                    page: index,
                    trigger: page.trigger,
                    program: Arc::clone(program),
                    instance: state.instance,
                    starts: state.starts,
                })
            })
            .collect()
    }

    /// Stops every coroutine this runtime owns, e.g. before switching maps.
    pub fn stop_all(&mut self, vm: &mut Vm) {
        for state in &mut self.events {
            if let Some(id) = state.instance.take() {
                vm.stop_instance(id);
            }
            state.active = None;
        }
    }

    /// Which triggers the active pages carry, for diagnostics.
    #[must_use]
    pub fn trigger_counts(&self) -> BTreeMap<u8, usize> {
        let mut counts = BTreeMap::new();
        for slot in self.slots() {
            *counts.entry(slot.trigger.byte()).or_insert(0) += 1;
        }
        counts
    }

    /// The page each tracked event would run with the current variables.
    ///
    /// Read-only, so a test or a trace can ask the question without starting
    /// anything. Self variables come from the running instance when there is
    /// one, otherwise from the event's stored bank.
    #[must_use]
    pub fn active_pages(&self, vm: &Vm) -> Vec<(u32, Option<usize>)> {
        self.events
            .iter()
            .map(|state| (state.id, select_page(state, vm)))
            .collect()
    }

    /// Enumerate the action-key pages selected by the current variables.
    ///
    /// This is the read-only companion to [`Self::action_key_at`]: it uses the
    /// same page selection and hit-rectangle rules, but never starts a page or
    /// mutates the runtime. Running events are included with `running` set so a
    /// diagnostic can tell which hotspots are currently occupied.
    #[must_use]
    pub fn action_key_targets(&self, vm: &Vm) -> Vec<ActionKeyTarget> {
        self.events
            .iter()
            .filter_map(|state| {
                let page_index = select_page(state, vm)?;
                let page = state.pages.get(page_index)?;
                if page.trigger != Trigger::ActionKey || page.program.is_none() {
                    return None;
                }
                Some(ActionKeyTarget {
                    event: state.id,
                    name: state.name.clone(),
                    page: page_index,
                    rect: hit_rect(state, page),
                    running: state.instance.is_some_and(|id| vm.instance(id).is_some()),
                    starts: state.starts,
                })
            })
            .collect()
    }

    /// Activate the action-key page under a screen point.
    ///
    /// This is the point-and-click bridge WOLF itself does not need: the shipped
    /// game has no walking player, so the 44 trigger-0 pages of SampleMapA (the
    /// save button, the day menu, the status panel, the deep-night end prompt,
    /// the sister's click handlers, ...) can never be reached through a facing
    /// tile. The caller feeds a fresh press (a left click, or the confirm key with
    /// the pointer over the map) and this starts the page whose conditions hold
    /// under that pixel.
    ///
    /// Hit area: the event record stores the position in tiles and the page stores
    /// a collision *range extension*. This port reads both as tiles and uses
    /// `(1 + collision) * TILE_PX`, anchored at the event tile's top-left corner
    /// and growing right and down. The conversion matches the shipped HUD: event 5
    /// `セーブ` sits on tile (2,33) with a 3x3 extension (64x64 px) under the
    /// bottom-left 保存 icon, and event 21 `終了仮` on (61,34) with 5x3 (96x64 px)
    /// under the bottom-right end button. The boundary points are pinned by a
    /// data-driven test in `tests/m3_map_click.rs`.
    ///
    /// Only trigger 0 is served; a live instance is never restarted (one instance
    /// per event, as in [`Self::start_pending`]), and a page is started with the
    /// event's stored self-variable bank. When several hotspots contain the point,
    /// the smallest area wins (the most specific control), ties by map order.
    /// Player-touch pages stay dormant: this game has no movement layer.
    ///
    /// Returns the event id that was started, so the caller can record the hit.
    pub fn action_key_at(&mut self, vm: &mut Vm, x: i32, y: i32) -> Option<u32> {
        self.action_key_at_excluding(vm, x, y, &[])
    }

    /// Like [`Self::action_key_at`], but ignores the named event hotspots.
    ///
    /// The HUD picture buttons have their own, tighter picture rectangles. When a
    /// visible picture owns one of those events, the engine must not keep the old
    /// tile rectangle live around it: clicking the transparent margin between the
    /// icon and the map event's collision box used to reach the button anyway.
    pub fn action_key_at_excluding(
        &mut self,
        vm: &mut Vm,
        x: i32,
        y: i32,
        excluded: &[u32],
    ) -> Option<u32> {
        // Phase 1 only reads the VM: pick the smallest action-key hotspot under
        // the point whose event is not already running.
        let mut best: Option<(i64, usize, usize)> = None;
        for (index, state) in self.events.iter().enumerate() {
            if excluded.contains(&state.id) {
                continue;
            }
            if state.instance.is_some_and(|id| vm.instance(id).is_some()) {
                continue;
            }
            let Some(page_index) = select_page(state, vm) else {
                continue;
            };
            let Some(page) = state.pages.get(page_index) else {
                continue;
            };
            if page.trigger != Trigger::ActionKey || page.program.is_none() {
                continue;
            }
            let (left, top, width, height) = hit_rect(state, page);
            if x < left || x >= left + width || y < top || y >= top + height {
                continue;
            }
            let area = i64::from(width) * i64::from(height);
            if best.is_none_or(|(area_best, index_best, _)| (area, index) < (area_best, index_best))
            {
                best = Some((area, index, page_index));
            }
        }
        let (_, index, page_index) = best?;

        self.start_action_page(vm, index, page_index)
    }

    /// Pixel rectangle of an event's active action-key page, if it has one.
    ///
    /// Used by the bedroom click bridge for poses that have no standing-art
    /// silhouette to hit-test. The page conditions are evaluated against the
    /// same VM state that [`Self::action_key_at`] uses.
    #[must_use]
    pub fn action_key_rect(&self, vm: &Vm, event: u32) -> Option<(i32, i32, i32, i32)> {
        let state = self.events.iter().find(|state| state.id == event)?;
        let page_index = select_page(state, vm)?;
        let page = state.pages.get(page_index)?;
        if page.trigger != Trigger::ActionKey || page.program.is_none() {
            return None;
        }
        Some(hit_rect(state, page))
    }

    /// Start the currently active action-key page of one event by id.
    ///
    /// Picture buttons are not placed on the event's tile rectangle: ev21's end
    /// arrow covers `(935,505) 90x70`, while its map collision box starts at
    /// `(976,544)`. The picture renderer already owns the visible rectangle, so
    /// the click bridge resolves that slot to this event and starts the same page
    /// the action-key path would have selected.
    pub fn action_key_event(&mut self, vm: &mut Vm, event: u32) -> Option<u32> {
        let index = self.events.iter().position(|state| state.id == event)?;
        let state = self.events.get(index)?;
        if state.instance.is_some_and(|id| vm.instance(id).is_some()) {
            return None;
        }
        let page_index = select_page(state, vm)?;
        let page = state.pages.get(page_index)?;
        if page.trigger != Trigger::ActionKey || page.program.is_none() {
            return None;
        }
        self.start_action_page(vm, index, page_index)
    }

    /// Start an action-key page by event id, ignoring only the interaction-mode
    /// variable.
    ///
    /// The night end arrow is a visible picture button that belongs to action page
    /// 21. Entering a touch/clothes submenu changes v100 from the top-page value 1
    /// to 10, which makes the map page selector hide event 21; the arrow is still
    /// drawn and remains the player's only visible way out of the interaction. Its
    /// event owns the confirmation UI and teardown, so the picture bridge must be
    /// able to start that page from any submenu. This is intentionally narrow:
    /// normal map hotspots keep their condition gates.
    pub fn action_key_event_ignoring_interaction_mode(
        &mut self,
        vm: &mut Vm,
        event: u32,
    ) -> Option<u32> {
        let index = self.events.iter().position(|state| state.id == event)?;
        let state = self.events.get(index)?;
        if state.instance.is_some_and(|id| vm.instance(id).is_some()) {
            return None;
        }
        let (page_index, page) = state.pages.iter().enumerate().rev().find(|(_, page)| {
            conditions_met_except(
                &page.conditions,
                state.self_vars.as_ref(),
                &vm.vars,
                Some(INTERACTION_MODE_MAGIC),
            )
        })?;
        if page.trigger != Trigger::ActionKey || page.program.is_none() {
            return None;
        }
        self.start_action_page(vm, index, page_index)
    }

    fn start_action_page(&mut self, vm: &mut Vm, index: usize, page_index: usize) -> Option<u32> {
        // Phase 2 mutates: mirror the page-switch and start bookkeeping of
        // `start_pending`, but without the autorun/once-per-page gates because an
        // action-key page runs once per press.
        let state = &mut self.events[index];
        let program = Arc::clone(state.pages.get(page_index)?.program.as_ref()?);
        if state.active != Some(page_index) {
            if let Some(id) = state.instance.take() {
                if let Some(instance) = vm.instance(id) {
                    state.self_vars = Some(instance.self_vars.clone());
                }
                vm.stop_instance(id);
            }
            if state.active.is_some() {
                self.switches += 1;
            }
            state.active = Some(page_index);
            state.starts_on_page = 0;
        }
        let self_vars = state.self_vars.clone().unwrap_or_default();
        let id = vm.start_program_with_self(program, self_vars)?;
        state.instance = Some(id);
        state.starts += 1;
        state.starts_on_page += 1;
        self.restarts += 1;
        Some(state.id)
    }

    /// Re-select every page, swap the coroutines of the pages that changed, and
    /// start whatever should be running. Returns how many were started.
    ///
    /// This is the whole per-frame contract: call it once before stepping the
    /// VM, every frame, because a page can switch itself by writing a variable
    /// that its own page selection then reads.
    pub fn start_pending(&mut self, vm: &mut Vm) -> usize {
        self.start_pending_with(vm, false)
    }

    /// Like [Self::start_pending], but for the first frame after a save load.
    ///
    /// An autorun page (trigger 1) runs once per activation. On a live map it is
    /// already in that activation, so the engine must not replay a one-shot scene
    /// (SampleMapA event 0 is the new-game opening) just because the map runtime
    /// object was rebuilt. The page still becomes the selected page, but its autorun
    /// is marked as already run; if its conditions later reactivate it, it runs then.
    pub fn start_pending_loaded(&mut self, vm: &mut Vm) -> usize {
        self.start_pending_with(vm, true)
    }

    fn start_pending_with(&mut self, vm: &mut Vm, loaded: bool) -> usize {
        // A retained instance whose program has ended still owns the bank the
        // event must keep; take it and retire the instance before selection.
        for state in &mut self.events {
            let Some(id) = state.instance else {
                continue;
            };
            let Some(instance) = vm.instance(id) else {
                state.instance = None;
                continue;
            };
            if instance.pc >= instance.program.len() {
                state.self_vars = Some(instance.self_vars.clone());
                vm.stop_instance(id);
                state.instance = None;
            }
        }

        // Phase 1 reads the VM (variables and self banks); phase 2 mutates it.
        // Splitting them keeps the borrow checker happy without cloning the VM.
        let mut wanted: Vec<Option<usize>> = Vec::with_capacity(self.events.len());
        for state in &self.events {
            wanted.push(select_page(state, vm));
        }

        let mut started = 0;
        for (state, want) in self.events.iter_mut().zip(wanted) {
            if state.active != want {
                // Deactivation while the page's coroutine is parked in a blocking
                // 210/300 CALL must wait: the call is synchronous, so the page is
                // still running its own command list and has not reached a point
                // where tearing it down is safe (e.g. SampleMapA event 1 blocked in CE245).
                // However, for Trigger::Parallel pages (e.g. SampleMapA event 17 Page 0),
                // holding off the switch while blocked deadlocks the page switch; parallel
                // pages must be stopped and switched immediately.
                let active_trigger = state
                    .active
                    .and_then(|idx| state.pages.get(idx))
                    .map(|p| p.trigger);
                if !matches!(active_trigger, Some(Trigger::Parallel)) {
                    if let Some(id) = state.instance {
                        if let Some(instance) = vm.instance(id) {
                            // A page that has not executed its first instruction yet is not
                            // mid-script: replacing it cannot skip any command. Once it has
                            // advanced (or parked on a wait) let it run to completion.
                            if instance.pc > 0 || !matches!(instance.wait, wolf_vm::WaitState::None)
                            {
                                continue;
                            }
                        }
                    }
                }
                if let Some(id) = state.instance.take() {
                    if let Some(instance) = vm.instance(id) {
                        state.self_vars = Some(instance.self_vars.clone());
                    }
                    vm.stop_instance(id);
                }
                if state.active.is_some() {
                    self.switches += 1;
                }
                state.active = want;
                state.starts_on_page = 0;
            }
            let Some(index) = state.active else {
                continue;
            };
            let Some(page) = state.pages.get(index) else {
                state.active = None;
                continue;
            };
            let trigger = page.trigger;
            let program = page.program.as_ref().map(Arc::clone);
            // Still running? Then there is nothing to do for this event.
            if let Some(id) = state.instance {
                if vm.instance(id).is_some() {
                    continue;
                }
                state.instance = None;
            }
            // On the first frame after a load, an autorun page is already in
            // the activation the saved game left it in. Mark it as run so a
            // one-shot opening scene does not replay; a later condition change
            // clears starts_on_page and lets it run normally.
            if loaded && trigger == Trigger::Autorun {
                state.starts_on_page = 1;
                continue;
            }
            if !trigger.is_automatic() {
                continue;
            }
            let Some(program) = program else {
                continue;
            };
            if state.starts_on_page > 0 && !trigger.is_looping() {
                continue;
            }
            let self_vars = state.self_vars.clone().unwrap_or_default();
            if let Some(id) = vm.start_program_with_self(program, self_vars) {
                if trigger == Trigger::Parallel {
                    vm.set_instance_parallel(id, true);
                }
                state.instance = Some(id);
                state.starts += 1;
                state.starts_on_page += 1;
                self.restarts += 1;
                started += 1;
            }
        }
        started
    }
}

/// The pixel rectangle an action-key press must land in for `state`'s page.
///
/// WOLF stores the event position in tiles plus a *range extension* (the ksy calls
/// the fields `range_extension_x`/`range_extension_y`, max 250). The port treats
/// the extension as extra tiles to the right and below the event's own tile, so
/// the rectangle is `(1 + collision) * TILE_PX` wide and tall. See
/// [`MapRuntime::action_key_at`] for the shipped-UI evidence behind the unit.
fn hit_rect(state: &EventState, page: &PageState) -> (i32, i32, i32, i32) {
    let tile = TILE_PX as i32;
    let width = (1 + i32::from(page.collision_width)) * tile;
    let height = (1 + i32::from(page.collision_height)) * tile;
    (state.x * tile, state.y * tile, width, height)
}

/// The page WOLF would display for this event right now.
fn select_page(state: &EventState, vm: &Vm) -> Option<usize> {
    let live = state
        .instance
        .and_then(|id| vm.instance(id))
        .map(|instance| &instance.self_vars);
    let self_vars = live.or(state.self_vars.as_ref());
    (0..state.pages.len())
        .rev()
        .find(|index| conditions_met(&state.pages[*index].conditions, self_vars, &vm.vars))
}

/// True when every enabled condition holds.
fn conditions_met(
    conditions: &[PageCondition; CONDITION_SLOTS],
    self_vars: Option<&SelfVars>,
    vars: &Variables,
) -> bool {
    conditions_met_except(conditions, self_vars, vars, None)
}

/// True when every enabled condition holds, except the one on `skip`.
///
/// The picture bridge reaches an action page whose only failing condition is the
/// interaction-mode variable a submenu rewrites. Skipping exactly that variable
/// keeps the page reachable without turning the bridge into a way around every
/// gate the script wrote.
fn conditions_met_except(
    conditions: &[PageCondition; CONDITION_SLOTS],
    self_vars: Option<&SelfVars>,
    vars: &Variables,
    skip: Option<u32>,
) -> bool {
    conditions.iter().all(|condition| {
        if !condition.enabled {
            return true;
        }
        if skip == Some(condition.variable) {
            return true;
        }
        condition
            .compare(condition_value(condition.variable, self_vars, vars))
            .unwrap_or(false)
    })
}

/// Resolve a WOLF magic variable number against the live banks.
///
/// A page condition may address any bank. The shipped pages use globals
/// (2000062 in the SampleMapA state machines) and exactly one self variable.
fn condition_value(magic: u32, self_vars: Option<&SelfVars>, vars: &Variables) -> i32 {
    let magic = Magic::decode(magic as i32);
    match magic.kind() {
        MagicKind::Var => vars.get(magic.index() as usize),
        MagicKind::SysVar => vars.get_sys(magic.index() as usize),
        MagicKind::SelfVar => self_vars
            .map(|self_vars| self_vars.get(magic.index() as usize))
            .unwrap_or(0),
        MagicKind::StrVar
        | MagicKind::CommonSelf
        | MagicKind::Literal
        | MagicKind::DbCell
        | MagicKind::Opaque => magic.raw(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use wolf_format::command::{Command, Slot, Tail};
    use wolf_format::mps::{MapEvent, MapEventPage};
    use wolf_vm::{Host, ProgramSet};

    fn page(trigger: u8, commands: Vec<Slot>) -> MapEventPage {
        page_with(trigger, [0; 4], [0; 4], [0; 4], commands)
    }

    fn page_collision(trigger: u8, collision: (u8, u8), commands: Vec<Slot>) -> MapEventPage {
        let mut page = page(trigger, commands);
        page.collision_width = collision.0;
        page.collision_height = collision.1;
        page
    }

    fn page_with(
        trigger: u8,
        switches: [u8; 4],
        variables: [u32; 4],
        values: [i32; 4],
        commands: Vec<Slot>,
    ) -> MapEventPage {
        MapEventPage {
            graphic_chip_id: 0,
            graphic: String::new(),
            direction: 2,
            frame: 0,
            opacity: 255,
            display_type: 0,
            trigger,
            trigger_switches: switches,
            trigger_variables: variables,
            trigger_values: values,
            route: Default::default(),
            commands,
            features: 3,
            shadow_graphic: 0,
            collision_width: 0,
            collision_height: 0,
            footer: 0x7A,
        }
    }

    fn command(opcode: u32, params: &[i32]) -> Slot {
        let mut bytes = Vec::with_capacity(params.len() * 4);
        for param in params {
            bytes.extend_from_slice(&param.to_le_bytes());
        }
        Slot::Command(Box::new(Command {
            param_count: params.len() as u8 + 1,
            opcode,
            params: bytes,
            branch_depth: 0,
            strings: Vec::new(),
            tail: Tail::None,
        }))
    }

    fn map_with(events: Vec<MapEvent>) -> Map {
        Map {
            version_header: 0,
            version: 0,
            name: String::new(),
            tileset_index: 0,
            width: 4,
            height: 4,
            has_tile_data: false,
            layers: Vec::new(),
            events,
            footer: 0x66,
        }
    }

    struct Quiet;

    impl Host for Quiet {}

    #[test]
    fn triggers_map_onto_the_four_modes() {
        assert_eq!(Trigger::from_byte(0), Trigger::ActionKey);
        assert_eq!(Trigger::from_byte(1), Trigger::Autorun);
        assert_eq!(Trigger::from_byte(2), Trigger::Parallel);
        assert_eq!(Trigger::from_byte(3), Trigger::PlayerTouch);
        assert_eq!(Trigger::from_byte(9), Trigger::Unknown(9));
        assert!(!Trigger::from_byte(0).is_automatic());
        assert!(!Trigger::from_byte(3).is_automatic());
        assert!(!Trigger::from_byte(9).is_automatic());
        assert!(Trigger::from_byte(1).is_automatic());
        assert!(Trigger::from_byte(2).is_looping());
        assert!(!Trigger::from_byte(1).is_looping());
        assert_eq!(Trigger::from_byte(2).byte(), 2);
    }

    #[test]
    fn the_highest_page_whose_conditions_hold_wins() {
        // Global variable 62 selects the page, exactly like SampleMapA event 9.
        let map = map_with(vec![MapEvent {
            id: 7,
            name: "door".to_owned(),
            x: 1,
            y: 1,
            pages: vec![
                page(2, vec![Slot::Blank]),
                page_with(
                    2,
                    [0x21, 0, 0, 0],
                    [2_000_062, 0, 0, 0],
                    [1, 0, 0, 0],
                    vec![Slot::Blank],
                ),
                page_with(
                    2,
                    [0x21, 0, 0, 0],
                    [2_000_062, 0, 0, 0],
                    [2, 0, 0, 0],
                    vec![Slot::Blank],
                ),
            ],
        }]);
        let mut runtime = MapRuntime::collect(&map);
        let mut vm = Vm::new(ProgramSet::default());
        let mut host = Quiet;

        runtime.start_pending(&mut vm);
        assert_eq!(runtime.slots()[0].page, 0, "no variable set: page 0");

        vm.vars.set(62, 1);
        runtime.start_pending(&mut vm);
        assert_eq!(runtime.slots()[0].page, 1);
        vm.vars.set(62, 2);
        runtime.start_pending(&mut vm);
        assert_eq!(runtime.slots()[0].page, 2, "highest matching page wins");

        vm.vars.set(62, 3);
        runtime.start_pending(&mut vm);
        assert_eq!(
            runtime.slots()[0].page,
            0,
            "page 0 is a page of its own, not a fallback"
        );
        assert!(runtime.slots()[0].instance().is_some());
        let _ = vm.step_frame(&mut host);
    }

    #[test]
    fn an_event_whose_conditions_all_fail_is_absent() {
        let map = map_with(vec![MapEvent {
            id: 3,
            name: "chest".to_owned(),
            x: 0,
            y: 0,
            pages: vec![page_with(
                2,
                [0x21, 0, 0, 0],
                [1_000_000, 0, 0, 0],
                [5, 0, 0, 0],
                vec![Slot::Blank],
            )],
        }]);
        let mut runtime = MapRuntime::collect(&map);
        let mut vm = Vm::new(ProgramSet::default());
        assert_eq!(runtime.start_pending(&mut vm), 0);
        assert_eq!(runtime.len(), 0);
        assert!(runtime.is_empty());
        assert_eq!(runtime.active_pages(&vm), vec![(3, None)]);
    }

    #[test]
    fn a_parallel_page_restarts_and_an_autorun_page_does_not() {
        let map = map_with(vec![
            MapEvent {
                id: 1,
                name: "loop".to_owned(),
                x: 0,
                y: 0,
                pages: vec![page(2, vec![Slot::Blank])],
            },
            MapEvent {
                id: 2,
                name: "once".to_owned(),
                x: 0,
                y: 0,
                pages: vec![page(1, vec![Slot::Blank])],
            },
        ]);
        let mut runtime = MapRuntime::collect(&map);
        let mut vm = Vm::new(ProgramSet::default());
        let mut host = Quiet;
        assert_eq!(runtime.start_pending(&mut vm), 2);
        assert_eq!(runtime.trigger_counts().get(&2), Some(&1));
        assert_eq!(runtime.trigger_counts().get(&1), Some(&1));
        for _ in 0..4 {
            let _ = vm.step_frame(&mut host);
            runtime.start_pending(&mut vm);
        }
        let starts: Vec<u64> = runtime.slots().iter().map(|slot| slot.starts).collect();
        assert!(starts[0] > 1, "parallel page never restarted: {starts:?}");
        assert_eq!(starts[1], 1, "autorun page restarted: {starts:?}");
    }

    #[test]
    fn a_page_change_stops_the_old_coroutine() {
        let map = map_with(vec![MapEvent {
            id: 5,
            name: "switch".to_owned(),
            x: 0,
            y: 0,
            pages: vec![
                page_with(
                    2,
                    [0x21, 0, 0, 0],
                    [2_000_010, 0, 0, 0],
                    [0, 0, 0, 0],
                    vec![Slot::Blank],
                ),
                page_with(
                    2,
                    [0x21, 0, 0, 0],
                    [2_000_010, 0, 0, 0],
                    [1, 0, 0, 0],
                    vec![Slot::Blank],
                ),
            ],
        }]);
        let mut runtime = MapRuntime::collect(&map);
        let mut vm = Vm::new(ProgramSet::default());
        runtime.start_pending(&mut vm);
        let first = runtime.slots()[0].instance().expect("page 0 started");
        assert!(vm.instance(first).is_some());
        vm.vars.set(10, 1);
        runtime.start_pending(&mut vm);
        assert!(
            vm.instance(first).is_none(),
            "the coroutine of the retired page is still alive"
        );
        let second = runtime.slots()[0].instance().expect("page 1 started");
        assert_ne!(first, second);
    }

    #[test]
    fn self_variables_survive_a_page_switch() {
        // Page 0 writes self[0] = 1; page 1 only exists while that value is 1.
        let map = map_with(vec![MapEvent {
            id: 7,
            name: "bank".to_owned(),
            x: 0,
            y: 0,
            pages: vec![
                page(1, vec![command(121, &[1_100_000, 1, 0, 0])]),
                page_with(
                    2,
                    [0x21, 0, 0, 0],
                    [1_100_000, 0, 0, 0],
                    [1, 0, 0, 0],
                    vec![Slot::Blank],
                ),
            ],
        }]);
        let mut runtime = MapRuntime::collect(&map);
        let mut vm = Vm::new(ProgramSet::default());
        let mut host = Quiet;

        runtime.start_pending(&mut vm);
        assert_eq!(
            runtime.slots()[0].page,
            0,
            "page 0 starts with the bank at 0"
        );
        let first = runtime.slots()[0].instance().expect("page 0 started");
        let _ = vm.step_frame(&mut host);
        assert!(vm.instance(first).is_some(), "a finished page is retained");
        assert_eq!(vm.instance(first).unwrap().self_vars.get(100), 1);

        runtime.start_pending(&mut vm);
        assert_eq!(
            runtime.slots()[0].page,
            1,
            "the page condition must read the bank the finished page left behind"
        );
    }

    #[test]
    fn a_parallel_page_keeps_its_self_bank_across_restarts() {
        let map = map_with(vec![MapEvent {
            id: 8,
            name: "counter".to_owned(),
            x: 0,
            y: 0,
            pages: vec![page(2, vec![command(121, &[1_100_000, 1, 0, 0x100])])],
        }]);
        let mut runtime = MapRuntime::collect(&map);
        let mut vm = Vm::new(ProgramSet::default());
        let mut host = Quiet;

        runtime.start_pending(&mut vm);
        let first = runtime.slots()[0].instance().expect("page started");
        let _ = vm.step_frame(&mut host);
        assert_eq!(vm.instance(first).unwrap().self_vars.get(100), 1);

        runtime.start_pending(&mut vm);
        let second = runtime.slots()[0].instance().expect("page restarted");
        assert_ne!(first, second);
        let _ = vm.step_frame(&mut host);
        assert_eq!(
            vm.instance(second).unwrap().self_vars.get(100),
            2,
            "a restarted parallel page must resume with the event's bank"
        );
    }

    #[test]
    fn action_key_rect_is_one_plus_collision_tiles_and_skips_running_pages() {
        // Event at tile (2,3) with a 2x1 extension: x 32..=79, y 48..=79.
        let map = map_with(vec![
            MapEvent {
                id: 5,
                name: "save".to_owned(),
                x: 2,
                y: 3,
                pages: vec![page_collision(0, (2, 1), vec![Slot::Blank])],
            },
            MapEvent {
                id: 6,
                name: "parallel".to_owned(),
                x: 0,
                y: 0,
                pages: vec![page(2, vec![Slot::Blank])],
            },
        ]);
        let mut runtime = MapRuntime::collect(&map);
        let mut vm = Vm::new(ProgramSet::default());

        // Outside on every edge: the rectangle is half-open.
        for (x, y) in [(31, 60), (80, 60), (40, 47), (40, 80), (0, 0)] {
            assert_eq!(
                runtime.action_key_at(&mut vm, x, y),
                None,
                "({x},{y}) must miss"
            );
        }

        // Top-left corner and inside both hit; only trigger 0 is served.
        assert_eq!(runtime.action_key_at(&mut vm, 32, 48), Some(5));
        let starts = |runtime: &MapRuntime| {
            runtime
                .slots()
                .iter()
                .find(|slot| slot.event == 5)
                .map(|slot| slot.starts)
                .unwrap_or(0)
        };
        assert_eq!(starts(&runtime), 1, "the click starts the action-key page");

        // One instance per event: a second press while the page runs is ignored.
        assert_eq!(runtime.action_key_at(&mut vm, 40, 60), None);
        assert_eq!(starts(&runtime), 1, "a live page must not restart");

        // A retired page can be activated again.
        runtime.stop_all(&mut vm);
        runtime.start_pending(&mut vm);
        assert_eq!(runtime.action_key_at(&mut vm, 79, 79), Some(5));
        assert_eq!(starts(&runtime), 2);

        // Trigger 2 (parallel) is never started by a press even though it sits
        // inside the same coordinates.
        runtime.stop_all(&mut vm);
        runtime.start_pending(&mut vm);
        assert_eq!(runtime.action_key_at(&mut vm, 5, 5), None);
    }

    #[test]
    fn action_key_targets_report_selected_pages_and_running_state() {
        let map = map_with(vec![
            MapEvent {
                id: 5,
                name: "save".to_owned(),
                x: 2,
                y: 3,
                pages: vec![
                    page_collision(0, (2, 1), vec![Slot::Blank]),
                    page_with(
                        0,
                        [0x21, 0, 0, 0],
                        [2_000_020, 0, 0, 0],
                        [1, 0, 0, 0],
                        vec![Slot::Blank],
                    ),
                ],
            },
            MapEvent {
                id: 6,
                name: "menu".to_owned(),
                x: 0,
                y: 1,
                pages: vec![page_with(
                    0,
                    [0x21, 0, 0, 0],
                    [2_000_030, 0, 0, 0],
                    [1, 0, 0, 0],
                    vec![Slot::Blank],
                )],
            },
        ]);
        let mut runtime = MapRuntime::collect(&map);
        let mut vm = Vm::new(ProgramSet::default());

        let targets = runtime.action_key_targets(&vm);
        assert_eq!(targets.len(), 1, "conditional page must stay hidden");
        assert_eq!(targets[0].event, 5);
        assert_eq!(targets[0].name, "save");
        assert_eq!(targets[0].page, 0);
        assert_eq!(targets[0].rect, (32, 48, 48, 32));
        assert!(!targets[0].running);
        assert_eq!(targets[0].starts, 0);

        vm.vars.set(20, 1);
        vm.vars.set(30, 1);
        let targets = runtime.action_key_targets(&vm);
        assert_eq!(targets.len(), 2);
        let save = targets.iter().find(|target| target.event == 5).unwrap();
        assert_eq!(save.page, 1, "highest matching ActionKey page wins");
        assert_eq!(save.rect, (32, 48, 16, 16));
        let menu = targets.iter().find(|target| target.event == 6).unwrap();
        assert_eq!(menu.page, 0);
        assert_eq!(menu.rect, (0, 16, 16, 16));

        assert_eq!(runtime.action_key_at(&mut vm, 32, 48), Some(5));
        let targets = runtime.action_key_targets(&vm);
        let save = targets.iter().find(|target| target.event == 5).unwrap();
        assert!(save.running, "started event must be marked running");
        assert_eq!(save.starts, 1);
        let menu = targets.iter().find(|target| target.event == 6).unwrap();
        assert!(!menu.running);
        assert_eq!(menu.starts, 0);

        let before = runtime.action_key_targets(&vm);
        let after = runtime.action_key_targets(&vm);
        assert_eq!(after, before, "enumeration must not start a page");

        vm.vars.set(30, 0);
        let targets = runtime.action_key_targets(&vm);
        assert!(
            targets.iter().all(|target| target.event != 6),
            "a failing condition must remove its target"
        );
    }

    #[test]
    fn action_key_targets_skip_pages_without_a_program() {
        let map = map_with(vec![MapEvent {
            id: 8,
            name: "blank-first".to_owned(),
            x: 1,
            y: 1,
            pages: vec![
                page_collision(0, (0, 0), Vec::new()),
                page_with(
                    0,
                    [0x21, 0, 0, 0],
                    [2_000_040, 0, 0, 0],
                    [1, 0, 0, 0],
                    vec![Slot::Blank],
                ),
            ],
        }]);
        let runtime = MapRuntime::collect(&map);
        let mut vm = Vm::new(ProgramSet::default());

        assert!(
            runtime.action_key_targets(&vm).is_empty(),
            "a selected blank page is not clickable"
        );

        vm.vars.set(40, 1);
        let targets = runtime.action_key_targets(&vm);
        assert_eq!(targets.len(), 1);
        assert_eq!(targets[0].event, 8);
        assert_eq!(targets[0].page, 1);
    }

    #[test]
    fn parallel_page_switches_immediately_mid_script_while_action_key_defers() {
        // Event 1: Parallel page (trigger=2), Page 0 always true, Page 1 conditional on var 10 == 1.
        // Event 2: ActionKey page (trigger=0), Page 0 always true, Page 1 conditional on var 20 == 1.
        let map = map_with(vec![
            MapEvent {
                id: 1,
                name: "parallel".to_owned(),
                x: 0,
                y: 0,
                pages: vec![
                    page(2, vec![Slot::Blank]),
                    page_with(
                        2,
                        [0x21, 0, 0, 0],
                        [2_000_010, 0, 0, 0],
                        [1, 0, 0, 0],
                        vec![Slot::Blank],
                    ),
                ],
            },
            MapEvent {
                id: 2,
                name: "action".to_owned(),
                x: 1,
                y: 1,
                pages: vec![
                    page_collision(0, (0, 0), vec![Slot::Blank, Slot::Blank]),
                    page_with(
                        0,
                        [0x21, 0, 0, 0],
                        [2_000_020, 0, 0, 0],
                        [1, 0, 0, 0],
                        vec![Slot::Blank],
                    ),
                ],
            },
        ]);
        let mut runtime = MapRuntime::collect(&map);
        let mut vm = Vm::new(ProgramSet::default());

        // Start pending: parallel page starts on Page 0.
        runtime.start_pending(&mut vm);
        assert_eq!(runtime.slots()[0].page, 0);
        let par_id = runtime.slots()[0]
            .instance()
            .expect("parallel instance started");

        // Start action key page on Page 0 by clicking at (16, 16) (tile 1,1).
        assert_eq!(runtime.action_key_at(&mut vm, 16, 16), Some(2));
        assert_eq!(runtime.slots()[1].page, 0);
        let act_id = runtime.slots()[1]
            .instance()
            .expect("action instance started");

        // Simulate both being blocked mid-script:
        // Parallel page is blocked at pc > 0 and WaitState::Frames.
        vm.instance_mut(par_id).unwrap().wait = wolf_vm::WaitState::Frames(5);
        vm.instance_mut(par_id).unwrap().pc = 1;

        // ActionKey page is blocked at pc > 0 and WaitState::Child.
        vm.instance_mut(act_id).unwrap().wait = wolf_vm::WaitState::Child(999);
        vm.instance_mut(act_id).unwrap().pc = 1;

        // Now change conditions for both so both want to switch to Page 1:
        vm.vars.set(10, 1);
        vm.vars.set(20, 1);

        runtime.start_pending(&mut vm);

        // Parallel page must have switched to Page 1 immediately, stopping old instance.
        assert_eq!(
            runtime.slots()[0].page,
            1,
            "parallel page should switch immediately despite being blocked mid-script"
        );
        assert!(
            vm.instance(par_id).is_none(),
            "old parallel instance must be stopped"
        );

        // ActionKey page must still be on Page 0 (deferred because it is mid-script).
        assert_eq!(
            runtime.slots()[1].page,
            0,
            "action key page must defer switch while blocked mid-script"
        );
        assert!(
            vm.instance(act_id).is_some(),
            "action instance must still be alive"
        );

        // Now let action instance finish:
        vm.stop_instance(act_id);
        runtime.start_pending(&mut vm);

        // Now ActionKey page can switch to Page 1!
        assert_eq!(
            runtime.slots()[1].page,
            1,
            "action key page should switch after old coroutine finishes"
        );
    }

    /// The night interface icons live on pages whose conditions name the
    /// interaction-mode variable `深夜1` (magic 2000100) next to real gates:
    /// `v176` (the stats window is up), `v69` (the forbidden stage) and `v125`
    /// (the exception handler owns the screen).
    fn gated_action_event() -> MapRuntime {
        let map = map_with(vec![MapEvent {
            id: 21,
            name: "end".to_owned(),
            x: 1,
            y: 1,
            pages: vec![page_with(
                0,
                // 0x21 is "== 1" (operator 2, enabled), 0x51 is "!= 1".
                [0x21, 0x21, 0x21, 0x51],
                [2_000_100, 2_000_176, 2_000_069, 2_000_125],
                [1, 0, 0, 1],
                vec![Slot::Blank],
            )],
        }]);
        MapRuntime::collect(&map)
    }

    #[test]
    fn the_bridge_ignores_only_the_interaction_mode_variable() {
        let mut runtime = gated_action_event();
        let mut vm = Vm::new(ProgramSet::default());
        // The pose submenu holds `深夜1` at 0 while the icon stays on screen.
        vm.vars.set(100, 0);
        vm.vars.set(176, 0);
        vm.vars.set(69, 0);
        vm.vars.set(125, 0);
        assert_eq!(
            runtime.action_key_event_ignoring_interaction_mode(&mut vm, 21),
            Some(21),
            "the page starts when only the interaction-mode variable fails"
        );
    }

    #[test]
    fn the_bridge_still_honours_the_other_page_gates() {
        // The stats window is up (`v176 == 1`): the script forbids the action.
        let mut runtime = gated_action_event();
        let mut vm = Vm::new(ProgramSet::default());
        vm.vars.set(100, 0);
        vm.vars.set(176, 1);
        vm.vars.set(69, 0);
        vm.vars.set(125, 0);
        assert_eq!(
            runtime.action_key_event_ignoring_interaction_mode(&mut vm, 21),
            None,
            "the stats gate must survive the bridge"
        );

        // The forbidden stage (`v69 == 1`): the script forbids the action.
        let mut runtime = gated_action_event();
        let mut vm = Vm::new(ProgramSet::default());
        vm.vars.set(100, 0);
        vm.vars.set(176, 0);
        vm.vars.set(69, 1);
        vm.vars.set(125, 0);
        assert_eq!(
            runtime.action_key_event_ignoring_interaction_mode(&mut vm, 21),
            None,
            "the stage gate must survive the bridge"
        );

        // The exception handler owns the screen (`v125 == 1`).
        let mut runtime = gated_action_event();
        let mut vm = Vm::new(ProgramSet::default());
        vm.vars.set(100, 0);
        vm.vars.set(176, 0);
        vm.vars.set(69, 0);
        vm.vars.set(125, 1);
        assert_eq!(
            runtime.action_key_event_ignoring_interaction_mode(&mut vm, 21),
            None,
            "the exception gate must survive the bridge"
        );
    }

    #[test]
    fn the_strict_path_still_refuses_a_page_the_interaction_mode_hides() {
        // With `深夜1` at 0 the page's own conditions fail, so the ordinary
        // selector finds nothing: this is exactly the case the bridge exists for.
        let mut runtime = gated_action_event();
        let mut vm = Vm::new(ProgramSet::default());
        vm.vars.set(100, 0);
        vm.vars.set(176, 0);
        vm.vars.set(69, 0);
        vm.vars.set(125, 0);
        assert_eq!(
            runtime.action_key_event(&mut vm, 21),
            None,
            "the strict action-key path must keep the page condition"
        );
        assert_eq!(
            runtime.action_key_event_ignoring_interaction_mode(&mut vm, 21),
            Some(21),
            "only the interaction-mode variable may be skipped"
        );
    }

    #[test]
    fn the_bridge_selects_the_highest_matching_page_and_blocks_fallthrough() {
        // Page 0: ActionKey gated on interaction mode (v100 == 1).
        // Page 1: ActionKey gated on v100 == 1 and v20 == 1 (higher matching ActionKey page).
        // Page 2: Parallel gated on v20 == 2 (higher non-ActionKey page that must mask page 0).
        let map = map_with(vec![MapEvent {
            id: 21,
            name: "multi".to_owned(),
            x: 1,
            y: 1,
            pages: vec![
                page_with(
                    0,
                    [0x21, 0, 0, 0],
                    [INTERACTION_MODE_MAGIC, 0, 0, 0],
                    [1, 0, 0, 0],
                    vec![Slot::Blank],
                ),
                page_with(
                    0,
                    [0x21, 0x21, 0, 0],
                    [INTERACTION_MODE_MAGIC, 2_000_020, 0, 0],
                    [1, 1, 0, 0],
                    vec![Slot::Blank],
                ),
                page_with(
                    2,
                    [0x21, 0, 0, 0],
                    [2_000_020, 0, 0, 0],
                    [2, 0, 0, 0],
                    vec![Slot::Blank],
                ),
            ],
        }]);
        let mut runtime = MapRuntime::collect(&map);
        let mut vm = Vm::new(ProgramSet::default());

        // Both page 0 and page 1 match (ignoring v100): highest page (1) must win.
        vm.vars.set(100, 0);
        vm.vars.set(20, 1);
        assert_eq!(
            runtime.action_key_event_ignoring_interaction_mode(&mut vm, 21),
            Some(21)
        );
        assert_eq!(
            runtime.slots()[0].page,
            1,
            "highest matching ActionKey page must win"
        );

        // When page 2 (non-ActionKey) is the highest matching page, lower ActionKey
        // pages must NOT be penetrated.
        runtime.stop_all(&mut vm);
        vm.vars.set(20, 2);
        assert_eq!(
            runtime.action_key_event_ignoring_interaction_mode(&mut vm, 21),
            None,
            "non-ActionKey highest page must not fall through to lower ActionKey page"
        );
    }

    #[test]
    fn unknown_trigger_pages_stay_dormant_on_start_pending() {
        let map = map_with(vec![MapEvent {
            id: 9,
            name: "unknown-trigger".to_owned(),
            x: 0,
            y: 0,
            pages: vec![page(9, vec![Slot::Blank])],
        }]);
        let mut runtime = MapRuntime::collect(&map);
        let mut vm = Vm::new(ProgramSet::default());
        assert_eq!(
            runtime.start_pending(&mut vm),
            0,
            "unknown trigger bytes must not auto-start"
        );
        assert_eq!(runtime.slots().len(), 1);
        assert_eq!(runtime.slots()[0].trigger, Trigger::Unknown(9));
        assert!(runtime.slots()[0].instance().is_none());
    }
}
