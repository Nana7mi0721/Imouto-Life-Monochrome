# M7 W5-H-PRNG: the retail random source

Status: corrected against the retail `Game.exe`; supersedes the earlier
`static_randoms`-as-runtime inference.

## 1. Retail implementation

The event VM's `op121` binary mode 6 calls `0x4174a0`, a Park–Miller MINSTD
generator:

```text
seed = seed * 16807 % 2147483647
while seed > 2000000000: seed = seed * 16807 % 2147483647
```

The function has three modes:

- mode 0: advance and return the next accepted state;
- mode 1: read the current state;
- mode 2: write the state, then fall back to `GetTickCount` if it is zero.

The initial state is `KERNEL32!GetTickCount` (IAT `0x7b40e4`). The static state
is `ds:0xa192c0`; the init flag is `ds:0xa192c4`. A direct scan of the retail
binary finds 27 `call 0x4174a0` sites.

The `op121` range site at `0x455243` computes:

```text
low  = min(a, b)
high = max(a, b)
result = low + (raw % (high - low + 1))
```

It calls the generator even when `a == b`, so a zero-width range advances the
state. The game's scripts contain 739 such draws; 11 spans exceed 127 and 17
use reversed bounds.

## 2. `Game.dat` static randoms are editor metadata

`Game.dat` ends with two 32-bit words plus a 28,942-byte editor static-random
block in this build (normally 7-bit; this patched build contains values above
127, up to 251). `_wolfref/game_dat_random.c` shows that the editor generates
that block with the MSVC CRT LCG (`state * 0x343FD + 0x269EC3`) and writes
`getNextRandom() >> 8`. The two leading words are derived generator outputs,
not runtime seeds.

The retail runtime does not consume this block for `op121`; the 27 call sites
above all use the Park–Miller function. The block is retained by
`wolf-format::gamedat` as source metadata, and `WolfRng::table_len()` still
reports its length for inspection, but it never feeds a draw.

## 3. Port implementation

`crates/wolf-vm/src/rng.rs` now owns a 32-bit Park–Miller state:

- `next_raw()` advances and rejects outputs above 2,000,000,000;
- `range(min, max)` swaps reversed bounds, calls `next_raw()` once even for
  `min == max`, then uses `raw % (span + 1)`;
- `state()` / `seed()` expose the current state and `draws()` counts
  `range()` calls;
- `from_seed(1)` reproduces 16,807 → 282,475,249 → 1,622,650,073 →
  984,943,658.

The old 7-bit multiply-high mapping is gone. It reached only 128 values for
wide ranges and had a 2× probability skew for 100 outcomes.

## 4. Seeding and save/load policy

- `Game::new` / CLI `run` parse `Game.dat` and pass `random_a` as a stable
  local seed. This is deterministic across headless runs but is not the
  retail `GetTickCount` seed.
- `from_game_with_live(..., true)` mixes a nanosecond/counter value into
  `random_a`, so two live sessions start differently.
- The retail binary stores its seed in the `SavePart3` first word
  (`0x43c543` / `0x43cf98`). This port deliberately ignores that field:
  `savegame::load_into` calls `set_cursor_with_live(playtime_frames, live)`,
  which maps the position to `normalize(playtime + 1)`. Deterministic mode
  replays one save identically; live mode XORs fresh entropy so repeated S/L
  draws differently.
- This S/L behaviour is a product policy, not the retail save-seed contract.

## 5. Not wired

The scripts in this game contain zero uses of:

- `Sys110` (`9000110`) seed read/write;
- inline random variables `8_000_000..=8_999_999`;
- floating-point `op121 bin == 6`.

Those retail paths are documented for future engine reuse but are not needed
for this title. If they are added later, `WolfRng::seed()` / `set_seed()` are
the intended hooks.

## 6. Verification

- `crates/wolf-vm/tests/rng_retail.rs`: golden Park–Miller sequence,
  rejection, wide-range coverage, chi-square uniformity, bounds, and
  zero-width advancement.
- `crates/wolf-game/tests/m25_live_rng.rs`: deterministic/live seeding and
  real `SaveData01` reload behavior.
- Regressions pin `U+FFFD` decoder behavior and `op250` labels separately;
  PRNG changes do not touch them.
