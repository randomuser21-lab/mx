# Review — registry & JSON

## Verdict

Writes are atomic and a corrupt record is skipped, better than the brief feared. But the
hand-rolled parser has no depth cap, so one deeply nested file in workers/ aborts
(SIGABRT, exit 134) every command that reads the registry, MCP included. And lock() is
taken at one call site, so other read-modify-write paths silently lose fields.

## Findings (ranked by severity)

### [S5] Unbounded parser recursion: one file aborts every mx command
- src/registry.rs:388 → :486/:494 and :504/:517 — JsonParser::value dispatches to
  array/object, which call self.value() again with no depth counter. Json::parse
  (:318-323) sets no budget, so the only limit is the 8 MiB main-thread stack.
- Failing input: `python3 -c "n=15000; open('.multiplexeur/workers/deep.json','w').write('['*n+']'*n)"`
  then `mx --root R --socket S worker list`. Observed `thread 'main' has overflowed its
  stack`, `fatal runtime error: stack overflow, aborting`, exit 134. Expected: the record
  skipped like any other unparseable file.
- Bisected: target/debug/mx 14,960 exits 0, 14,970 aborts (~550 bytes per value() frame);
  target/release/mx 74,765 ok, 74,843 aborts.
- Blast radius: the same file kills doctor, spawn, and kill --forget — the documented
  recovery path for a bad file (src/worker.rs:337-341) — plus the TUI (src/main.rs:849,
  :893) and MCP list_workers (src/mcp.rs:143-144). tools/list still answers since it
  never reads the registry, isolating the fault to parsing. The abort cannot be caught
  in-stack, so callers get no Err and no message.
- Contrast that sharpens it: a truncated file (`{"name":"trunc"`) yields "No workers
  yet", exit 0, because list drops parse errors at :97-99. Parse errors are tolerated;
  recursion is not.
- Fix: thread `depth: usize` through value/array/object and return an Err past 64.
  Skipping then falls out of the existing `let Ok(..) else { continue }`.

### [S5] RegistryLock is decorative: unlocked read-modify-write loses fields
- src/registry.rs:51-52 promises a lock "around read-modify-write sequences", but lock()
  (:57-69) is called only from worker::spawn (src/worker.rs:97). Every other mutator
  reads a whole Worker, edits one field, and rewrites the record.
- Unlocked: cmd_send (src/main.rs:582-590), set_status (src/worker.rs:398-402), kill
  (:356, :358-361), respawn_record (:282, :300), and the MCP paths that funnel into
  set_status (src/mcp.rs:212, :232-240, :265-267).
- Failing input: two processes that both find before either saves. Reproduced with two
  threads doing exactly that: final record is status=running updated=100 although the
  logically later write set status=done updated=200. Deterministic, 5/5 runs.
- Impact: last writer wins with stale values. mx send can erase a concurrent done; a
  restart can resurrect killed. Bytes are never torn, but updates are lost.
- Fix: hold registry::lock(root) across find-modify-save in set_status, cmd_send, kill,
  and respawn_record. flock dies with the process, so this is cheap.

### [S5] Legacy agents/ copy outranks the canonical one in list
- src/registry.rs:100 tests canonical against dir, the directory being scanned, not
  workers_dir(root). A legacy copy also scores 1, so :105-110 breaks the tie on
  worker.updated and a newer agents/ record wins — the reverse of the comment at :77-79.
- Failing input: workers/<stem>.json with updated:1000, status:"running" and
  agents/<stem>.json with updated:5000, status:"error", same name. Observed list: session
  mx-dup-old, status error, updated 5000.
- Impact: after an upgrade the dashboard and MCP show a stale session and status, and
  find disagrees with list (:133-137 prefers the direct workers/ read), so mx send and
  the dashboard target different records. A later save promotes the stale struct.
- Fix: compare against workers_dir(root).join(...), or stop merging legacy in list.

### [S5] Non-UTF-8 directory is silently rewritten on save
- :246 uses to_string_lossy(): dir b"/tmp/bad-\xff\xfe" round-trips to
  b"/tmp/bad-\xef\xbf\xbd\xef\xbf\xbd". Low impact (env::args panics on such a path
  first, src/main.rs:61), but it changes the stored shape.

## Concurrency map

| mutator | lock? | write mechanism |
|---|---|---|
| worker::spawn (src/worker.rs:97, :243) | yes (:97) | save → atomic_write |
| worker::restart / respawn_record (:282, :300) | no | remove + save |
| worker::kill (:356, :361) | no | remove / save |
| worker::set_status (:398-402) | no | save → atomic_write |
| MCP set_worker_status (src/mcp.rs:265-267) | no | → set_status |
| MCP message_worker/_parent/_children (:212, :232-240) | no | → set_status |
| cmd_send (src/main.rs:587-590) | no | save → atomic_write |
| TUI refresh_statuses (src/main.rs:793-822) | no (read) | none, status never persisted |
| registry::save / remove | no | atomic_write / remove_file |

atomic_write (src/util.rs:438-464) is sound: temp is <stem>.tmp.<pid>.<6-hex random>, so
writers never collide; write_all + sync_all precede rename, the directory is fsynced
after. with_extension drops .json, so a crashed temp file is invisible and lingers.

## Questions answered

1. Atomic, not direct: save (:141-146) calls atomic_write and never takes the lock. The
   temp name is pid + random_id(), unique per writer, renamed in place.
2. Decorative except spawn. A stale lock file is harmless — flock is released by the
   kernel on process death, and the file is opened create/truncate(false) and never
   unlinked. A hung holder blocks forever (no timeout); spawn holds the lock across
   tmux.new_session, so a slow tmux call stalls concurrent spawns.
3. Skipped: :97-99 discards unreadable or unparseable records, so one bad file cannot
   break list or find. An unreadable directory still errors (:90); legacy dirs, not (:89).
4. Escaped correctly: ", \, \n, \r, \t and all < 0x20 (:288-304). DEL and non-BMP are
   emitted raw — both legal JSON. Round-trip equal=true for newline, tab, U+1F680,
   U+007F, U+0001 and U+001F. Lone surrogates are unrepresentable.
5. Number(u64) only (:311). -1 → invalid number; 1.5 and 1e9 → unexpected trailing input
   at char 1; 18446744073709551616 → invalid number; u64::MAX OK. Leading zeros (01) are
   accepted, unreachable from our writer; raw control chars and DEL inside strings are
   accepted; trailing garbage is rejected (:325-327). Deep nesting is not — finding 1.
   Json::Array holds no elements, so array contents are discarded.
6. Terminates. The seen set (:267-271, :278-283) admits each worker once, so cycles stop
   after one pass and missing parents land in the orphan pass at depth 0. Verified
   a→b→a = [(0,0),(1,1)]. Cost is O(n²).
7. Linear scan after one direct open (:129-139); legacy presence changes the answer via
   list, which is where find and list diverge (finding 3). file_stem (:177-182) is a
   40-char slug plus full 64-bit FNV-1a, and find re-checks the name (:134), so two stems
   cannot both match one name short of a hash collision.
8. remove matches on stem or parsed name (:148-175) and so handles renamed files
   (tests/integration.rs:370-387); children go via worker::kill's descendants walk
   (src/worker.rs:348-363).
