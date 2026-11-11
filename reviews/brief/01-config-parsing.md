# Slice 1 — Configuration parsing & layering

Project: `/home/user/multiplexeur` (Rust, zero third-party crates, binary `mx`).
You are a code REVIEWER. Read-only: do not edit `src/`, `tests/`, `README.md`. Your only write is your report file.

## Mission
Verify the hand-rolled TOML parser and the global→project config merge are correct, safe, and lossless — the project has no `toml` crate, so a bug here silently changes every harness command.

## Read first
- `src/config.rs:1-125` — types, defaults, `General`, `Harness`, `Config`, `Layer`, `HarnessLayer`
- `src/config.rs:125-267` — `impl Config` (merge/normalize/harness lookup)
- `src/config.rs:341-432` — `parse_file`, `parse` state machine, `apply_value`
- `src/config.rs:502-600` — `bracket_depth`, `strip_comment`, `split_assignment`
- `src/config.rs:602-640` — `parse_string`, `unquote`
- `src/config.rs:636-720` — `unescape`, `parse_bool`, `parse_array`
- `src/config.rs:721-838` — `default_config_text`, `orchestrator_instructions`, `brief`
- `src/config.rs:838-954` — the in-file unit tests (enumerate what they actually cover)

## Questions to answer with evidence (file:line)
1. Does `strip_comment` respect quotes and escapes? Find an input where `#` inside a quoted string is truncated or a comment is kept.
2. Can `bracket_depth` mis-track nested arrays when a string contains `[` or `]`?
3. Does the global→project merge concatenate arrays (e.g. `args`) instead of replacing, and does a project harness table inherit fields it did not set? What is the documented intent (README "Configuration") vs. actual code?
4. Are unknown keys rejected, warned, or silently dropped? Is a typo in a key invisible to the user?
5. Is `unquote`/`unescape` correct for `\"`, `\\`, `\n`, `\t`, `\uXXXX`? Can a trailing backslash panic or corrupt?
6. Is `parse_array`'s handling of `[]`, trailing commas, quoted commas, and nested brackets correct?
7. Do the unit tests in `src/config.rs` cover the failure modes above, or only happy paths?

## Definition of a real finding
An input that parses to a wrong value or is silently accepted when it should error; a merge rule that differs from the README; a panic/overflow reachable from a config file. Style opinions are not findings.

## Output
Write `reviews/01-config-parsing.md`, max 100 lines:

```
# Review — config parsing
## Verdict
(1-3 lines: sound / sound with caveats / broken, and the strongest finding)
## Findings (ranked by severity)
### [S1] Title
- file:line
- evidence: exact snippet or config input
- impact
- fix (2-4 lines)
## Questions answered
(one line each, number → answer)
## Out of scope / deferred
```

End with `mx worker status done` from your shell. Do not modify any other file.
