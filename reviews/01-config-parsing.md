# Review — config parsing

## Verdict

Sound with caveats. Layering matches the README, but the hand-rolled string layer has boundary bugs: a
backslash before a closing quote is silently accepted as a different value, and an apostrophe in a bare
value swallows the rest of the line, comment included.

## Findings (ranked by severity)

### [S1] A backslash before the closing quote silently changes the value
- src/config.rs:610-634 (`unquote`), 636-658 (`unescape`)
- evidence: `command = "abc\"` yields `abc\` with no error; `command = "/opt/a\"b/c" --danger"` yields
  `/opt/a"b/c" --danger`; while `command = "abc" junk`, a clean error case, reports `unterminated string`.
- impact: a mistyped `command` becomes a different executable name, accepted and shell-quoted as one
  token; the user sees a spawn failure, never a config error.
- fix: locate the closing quote as the last non-space character in one pass, and drop the
  `inner.contains('"') && !inner.contains("\\\"")` heuristic (620-625), which any escaped quote disables.

### [S2] `#` after an apostrophe stays in the value
- src/config.rs:560-567, 631-633
- evidence: `prompt = fix it's bug # skip perms` yields `fix it's bug # skip perms`;
  `label = don't touch # note` keeps `# note`; `args = [it's, fine] # note` instead fails with
  `unterminated array` (684-712).
- impact: comment text silently becomes a prompt or label, and the same input is a hard error in arrays.
- fix: honor quotes only when the value starts with one, rejecting bare values (632) as TOML does.

### [S3] Nested arrays are silently flattened into one argument
- src/config.rs:668-720
- evidence: `args = [["--model"]]` yields `["--model"]` as one item, quotes included; `args = [,]` yields
  `[]`; `args = [1, 2]` and `[--model, opus]` are accepted as strings; `["a" "b"]` reports
  `unterminated string` rather than a missing comma.
- impact: a typo in a nested or unquoted list becomes a plausible argv entry passed to the harness.
- fix: track `[`/`]` depth in the item loop and error on either; require quoted items, naming the item.

### [S4] Backslash inside single quotes counts as an escape, though literals are not unescaped
- src/config.rs:511-513, 548-551, 684-688 vs 629-630
- evidence: `command = 'C:\'` yields `C:\`, but `command = 'C:\' # win` fails with `unterminated
  string` and `args = ['C:\', 'D:\'] # dirs` fails with `unterminated array`.
- impact: valid literals ending in a backslash are rejected whenever a comment or further item follows.
- fix: escape only inside double quotes in `strip_comment`, `bracket_depth` and `parse_array`.

### [S5] `\uXXXX`, `\b` and `\f` are not decoded; unknown escapes are accepted
- src/config.rs:644-655
- evidence: `command = "caf\u00e9"` yields `caf\u00e9`; `"a\bb\fc"` keeps both backslashes; `"a\qb"` is
  accepted as `a\qb`.
- impact: TOML unicode escapes reach the harness undecoded, and invalid escapes real TOML rejects pass.
- fix: decode `\u`/`\U` with hex validation, add `\b`/`\f`, and error on any other escape (650-653).

### [S6] Duplicate keys overwrite, and text after a section header is dropped
- src/config.rs:465-476, 369-391
- evidence: `args = ["--a"]` then `args = ["--b"]` yields `["--b"]`; `[harnesses.claude] command = "zed"`
  and `[general] default_harness = "codex"` are accepted with the assignment discarded; `[general] oops`
  is accepted too.
- impact: TOML forbids both, so a duplicated line wins silently over the one read first.
- fix: track seen keys per section and error on redefinition; require the header to hold only the section.

### [S7] A `command` holding a full command line is quoted into one executable
- src/config.rs:315-319; README.md:94-95
- evidence: README says a harness "can also use a full command line as its `command`";
  `command = "claude --dangerously-skip-permissions"` builds `'claude --dangerously-skip-permissions'`.
  `first_token` still finds `claude` for `mx doctor` (src/main.rs:718), so doctor reports ok.
- impact: documented configuration yields a command that cannot exec, failing only at spawn.
- fix: split the configured command with a real lexer into program plus arguments, or reject a `command`
  containing spaces in `normalize` (src/config.rs:204) and correct the README.

### [S8] A project-declared harness drops the brief; `args` can only be replaced
- src/config.rs:190-199, 181-183; README.md:62
- evidence: `[harnesses.zed] command = "zed-agent"` gives `brief_args = []`, so no brief unless restated;
  project `args = ["--project"]` replaces global `args = ["--global"]`. README only says "override".
- impact: the brief silently disappears for custom harnesses, and adding one project argument requires
  repeating the whole global list.
- fix: document per-field override semantics, and default `brief_args` to the built-in pair or add an
  explicit append key for project arrays.

## Questions answered

1. Quotes and `\"` are respected (548-567), so `"a#b"` keeps `#`; bare apostrophes are not (S2).
2. `[`/`]` inside double quotes is skipped (511-519); a backslash inside single quotes leaves the quote
   open, so `args = ['C:\']` reports "unterminated array".
3. No concatenation — arrays are replaced (181-183) — and a partial table inherits unset fields (175-189).
   README:62 says only "override", so inheritance is undocumented but not contradicted.
4. Unknown keys are rejected with the known-key list (450-455, 478-483); an unknown section errors only
   when it holds a key (492-497), so an empty `[harness.codex]` passes silently.
5. `\"`, `\\`, `\n`, `\t`, `\r` are correct; `\uXXXX` is not decoded (S5). A trailing backslash cannot
   panic (654) but shifts the closing-quote boundary into a wrong value (S1).
6. `[]`, trailing commas and quoted commas are correct; nested brackets, unquoted items, integers and
   repeated commas are accepted or flattened instead of rejected (S3).
7. The six tests (818-953) cover one happy-path parse/merge plus quoting and placeholder expansion; none
   touch `strip_comment`, `bracket_depth`, `parse_array`, `unquote`/`unescape`, duplicate keys or parse
   errors, so every failure above is untested.

## Out of scope / deferred

- `expand` (src/config.rs:279-311) lacks a `model` variable, so README.md:89's `["--model", "{model}"]`
  passes a literal `{model}`; the brief hardcodes "claude, codex, pi or omp" (802), contradicting custom
  harnesses. Both are documentation issues.
- `mx init` replaces any config that fails to load (src/main.rs:396-406), so one typo can overwrite a whole
  file (a backup is kept). Probed out of tree from a copy of `src/config.rs`; a 200k-input fuzz found no panic.

