# Library review

A survey of the crates that could replace mx's hand-rolled helpers, and why the
zero-dependency rule (G1) holds. Versions/licenses checked against the crates.io
API on 2026-12-06. Nothing here was added to `Cargo.toml`; this is a decision
record, not a shopping list.

**Verdict (≤5 lines).** The rule holds. mx reimplements ten domains, but none is
a real gap: they are either trivial subsets (base64, shell-quote, random id) or
specialised, faster versions of the generic crate (Unicode width, sanitizer, key
parser). The three best gain/cost crates *if* the rule fell: `unicode-width`
(Unicode correctness), `libc` (drop the hand-rolled `unsafe` FFI), `serde_json`
(robust JSON). None justifies dropping the constraint on its own.

## 1. Unicode display width / graphemes

`src/util/width.rs`: `char_width`, `display_width`, `ClusterWalk`, ZWJ,
variation selectors (VS15/VS16), regional-indicator pairs, skin-tone modifiers,
per-cluster clipping.

| Crate | Version (date) | Licence | Cost | Verdict |
|---|---|---|---|---|
| `unicode-width` | 0.2.3 (2026-10-28), MSRV 1.66, no_std | MIT OR Apache-2.0 | ~210 Ko, 0 dep, UAX#11 tables | **Serious candidate** |
| `unicode-segmentation` | 1.13.3 (2026-06-01), MSRV 1.85 | MIT OR Apache-2.0 | ~112 Ko, 0 dep, UAX#29 | Candidate (exact graphemes) |

Keep in-house, but this is candidate #1. `unicode-width` gives correct UAX#11
width (the in-house code approximates ranges) and removes ~150 lines of tables.
Near-zero cost (no_std, 0 dep). BUT the in-house version carries specific fixes
(the ZWJ-swallows-a-padding-space note, `width.rs:188-204`) a generic crate does
not reproduce identically — migration would need testing.

## 2. ANSI sanitizer / terminal injection

`src/util/sanitize.rs`: `skip_escape` (CSI/OSC/DCS/SOS/PM/APC), tab expansion,
`\n` flattening, ASCII fast path. One injection point shared with `width.rs`.

| Crate | Version (date) | Licence | Cost | Verdict |
|---|---|---|---|---|
| `vte` | 0.15.0 (2025-02-02), MSRV 1.62 | Apache-2.0 OR MIT | ~57 Ko, 0 dep (no_std) | Keep in-house |

Keep in-house. `vte` is a terminal-emulator *state machine*, not a strip filter;
adapting it to clean untrusted text is more work than the current ~80 lines, and
the ASCII fast path is an optimisation `vte` lacks.

## 3. JSON (parse + serialize + pretty)

`src/registry/json.rs` + `scan.rs`: `Json` enum (Number kept as the raw `String`),
byte parser with a depth guard (64), `to_json`, `to_json_pretty`.

| Crate | Version (date) | Licence | Cost | Verdict |
|---|---|---|---|---|
| `serde_json` | 1.0.154 (2026-10-11), MSRV 1.71 | MIT OR Apache-2.0 | ~158 Ko + `serde_core`+`memchr`+`itoa`+`ryu` | Serious candidate |

Serious candidate *if* the rule fell. BUT the in-house code has a property
`serde_json::Value` lacks: `Json::Number(String)` **preserves the exact literal**
(exponents, big integers) for read-modify-write of shared files (`json.rs:33-35`).
`serde_json` with `arbitrary_precision` does too, but adds a feature.

## 4. TOML (subset)

`src/config/parse.rs` + `value.rs`: `[general]`/`[harnesses.X]` (any other section is rejected with a line-numbered error)
sections, multi-line arrays, comments, basic/literal strings.

| Crate | Version (date) | Licence | Cost | Verdict |
|---|---|---|---|---|
| `toml` | 1.2.3+spec-1.1.0 (2026-11-25), MSRV 1.85 | MIT OR Apache-2.0 | ~58 Ko **+ 5-6 deps** (`toml_parser`, `winnow`, `serde_core`, `toml_datetime`, `toml_writer`, `indexmap` opt) | Keep in-house |

Keep in-house. Worst gain/cost: the crate pulls at least 5-6 transitive crates
(including `winnow`, a parser framework). For a deliberately limited subset (mx
rejects unknown keys with precise messages, `parse.rs:209-214`), in-house is
smaller, compiles faster, and gives better errors. Critical on the shared x86_64 build host.

## 5. base64

`src/inbox/base64.rs`: standard alphabet, encode/decode, ~57 lines.

| Crate | Version (date) | Licence | Cost | Verdict |
|---|---|---|---|---|
| `base64` | 0.23.1 (2026-08-04), MSRV 1.71 | MIT OR Apache-2.0 | ~94 Ko, 0 dep | Keep in-house |

Keep in-house. 57 lines for an opaque need (cursor `--since`/`--json`). 94 Ko +
an engine API to encode a cursor is disproportionate.

## 6. termios / raw tty / ioctl TIOCGWINSZ / poll(2)

`src/term/sys.rs`: `extern "C"` `ioctl`/`poll`, `Winsize`/`PollFd`, non-Linux
no-op fallback, `stty` via subprocess.

| Crate | Version (date) | Licence | Cost | Verdict |
|---|---|---|---|---|
| `libc` | 0.2.191 (2026-10-16), MSRV 1.65 | MIT OR Apache-2.0 | 855 Ko source, **0 dep**, links only used symbols | Serious candidate |
| `nix` | 0.32.0 (2026-11-14) / 0.31.4, MSRV 1.69 | MIT | ~347 Ko, optional features, 0 dep by default | Candidate (safe API) |

Serious candidate (libc) to drop the `unsafe`. `libc` replaces the three
`unsafe extern "C"` blocks with correct, portable constants/types at no binary
cost (0 dep, symbols linked on use). `nix` goes further (safe wrappers) but is
heavier. The in-house code is tiny and already tested; the gain is
portability/correctness, not size.

## 7. File lock (flock)

`src/lock/acquire.rs` + `src/registry/lock.rs`: `flock(2)` via `extern "C"`,
thread-local reentrancy, 10 s timeout, FIFO tickets.

| Crate | Version (date) | Licence | Cost | Verdict |
|---|---|---|---|---|
| `fs2` | 0.4.3 (**2018-01-06, unmaintained**) | MIT/Apache-2.0 | 13 Ko, 0 dep | Keep in-house |

Keep in-house. `fs2` has not moved since 2018. The in-house lock does *more*:
reentrancy, timeout, FIFO tickets, `/proc` status. `fs2` only covers
`flock`/`try_lock`.

## 8. Terminal key parsing (escape sequences)

`src/term/key.rs`: incremental `KeyParser`, CSI/SS3, bounded bracketed-paste,
`ESC[` split across reads, stray-introducer fallback.

| Crate | Version (date) | Licence | Cost | Verdict |
|---|---|---|---|---|
| `crossterm` | 0.29.0 (2025-04-05), MSRV 1.63 | MIT | ~137 Ko **+ deps** (`mio`, `signal-hook`, `signal-hook-mio`, `bitflags`…) | Keep in-house |
| `vte` | 0.15.0 | Apache-2.0 OR MIT | 57 Ko | Partial candidate |

Keep in-house. `crossterm` is a full event library (poll, resize, mouse) that
pulls `mio`+`signal-hook` and conflicts with the in-house TUI loop. `vte` could
parse sequences but does not handle split-across-reads or bounded paste (the
delicate fixes in `key.rs`).

## 9. Shell quoting

`src/util/shell.rs`: `shell_quote` (POSIX single-quote), `first_token`. ~35 lines.

| Crate | Version (date) | Licence | Cost | Verdict |
|---|---|---|---|---|
| `shlex` | 2.0.1 (2026-05-17), MSRV 1.46 | MIT OR Apache-2.0 | 19 Ko, 0 dep | Keep in-house |

Keep in-house. `shlex` *splits* (the inverse of `shell_quote`); for quoting you
need in-house code anyway.

## 10. Random id

`src/util/id.rs`: buffered `/dev/urandom` + time/pid/counter fallback. ~33 lines.

| Crate | Version (date) | Licence | Cost | Verdict |
|---|---|---|---|---|
| `rand` | 0.10.4 (2026-11-15), MSRV 1.85 | MIT OR Apache-2.0 | ~108 Ko + `getrandom` + `chacha20` | Keep in-house |

Keep in-house. Need = 6 hex chars. `rand` pulls `getrandom`+`chacha20` (crypto
RNG) for a worker id; in-house reads `/dev/urandom` directly.

## Recommendation

**Keep the rule.** Of ten domains, seven are keep-in-house without hesitation
(base64, shell, id, lock, key parser, sanitizer, TOML); three are serious
candidates that only pay off if the constraint fell. The dominant hidden cost is
not the binary but the **build graph** (shared x86_64 host / Forge crate store): `toml` (6 deps), `crossterm`
(mio+signal-hook), `rand` (chacha20) would blow up the graph for marginal gain.

If the rule fell, top 3 gain/cost:

1. **`unicode-width` 0.2.3** — 0 dep, no_std, removes ~150 lines of approximate
   Unicode tables, gains UAX#11 correctness. Best gain for the lowest cost.
2. **`libc` 0.2.191** — 0 dep, replaces the `unsafe extern "C"` blocks
   (ioctl/poll/flock) with correct, portable bindings. Gain = safety, cost = 0.
3. **`serde_json` 1.0.154** — replaces the in-house parser, but **only** with
   `arbitrary_precision` to preserve the numeric literal (else a regression on
   read-modify-write). 4 transitive deps.

Final: keep the rule. The in-house reimplementations are either smaller than the
crate equivalent or specialised with fixes (ZWJ/padding, bounded paste, stray CSI,
JSON literal preservation) the generic crates do not offer. The only "free" crate
(0 dep, real gain) is `unicode-width` — reserve it for the day Unicode width
becomes a real bug, not before.

## Sources

All official (crates.io API = primary source for versions/licences/MSRV), read
2026-12-06. Binary-size deltas after linkage were not measured; figures are
order-of-magnitude from `crate_size` and dep count, not a comparative build.