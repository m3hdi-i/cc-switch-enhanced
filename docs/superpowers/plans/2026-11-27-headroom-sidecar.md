# CC Switch Enhanced — Headroom Sidecar Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Rebrand the fork as "CC Switch Enhanced". Add a user-started Headroom sidecar that compresses requests from 4 routed tools without ever busting the provider's prompt cache. Ship it through a tag-triggered Linux + Windows release pipeline.

**Architecture:**
- A new Rust module `src-tauri/src/headroom/` contains four parts:
  - a process manager for the system-installed `headroom proxy`;
  - an HTTP client for its stateless `POST /v1/compress`;
  - a replay ledger, a separate SQLite file keyed by a content hash chain, that keeps already-forwarded messages byte-identical;
  - per-wire-format helpers.
- The ledger and compression run once per request, in `RequestForwarder::forward_with_retry_inner` before the provider loop.
- A new Headroom page sits in the sidebar's bottom-left row.

**Tech Stack:** Tauri 2, Rust (tokio, axum, reqwest 0.12, rusqlite 0.31, sha2, serde_json with `preserve_order`), React 18 + TypeScript, react-query, i18next, Vitest.

**Spec:** `docs/superpowers/specs/2026-11-27-headroom-sidecar-design.md`. Read it before starting any task. §5.4 is the cache-safety core.

## Global Constraints

- Product name: `CC Switch Enhanced`. Bundle identifier: `io.github.m3hdi-i.ccswitch-enhanced`. Deep-link scheme: `ccswitch-enhanced`.
- Data dir: `~/.cc-switch-enhanced`. Ledger file: `<data dir>/headroom-ledger.db`.
- Fork's local proxy default port: `15731` (upstream uses `15721`). Headroom default port: `8787`.
- Updater endpoint: `https://github.com/m3hdi-i/cc-switch-enhanced/releases/latest/download/latest.json`. The updater stays disabled until the user supplies a key.
- Headroom never starts on app launch. No auto-start setting exists. No auto-restart.
- Supported apps: `AppType::{Claude, ClaudeDesktop, Codex, GrokBuild}` only. Gemini and every other app are never touched.
- Every Headroom problem fails open: forward without compression, and never fail the request.
- Never modify `system`, `instructions` or `tools`, thinking/redacted_thinking blocks, signatures, `reasoning`/`encrypted_content` items, `tool_use` ids, `tool_call_id` or `call_id`.
- Ledger TTL: 48 h since last use. Size cap: 256 MB. Compress timeout: 10 s.
- Do not bump `SCHEMA_VERSION` (`src-tauri/src/database/mod.rs:58`). Do not rename crates, binaries or internal identifiers.
- Comments in new code: English. Follow the existing code style around each edit.
- Coder subagents: Sonnet, medium effort. Reviewer subagents: Opus, medium effort.
- Rust checks: `cd src-tauri && cargo fmt --check && cargo clippy --all-targets -- -D warnings && cargo test`. Frontend checks: `pnpm typecheck && pnpm test:unit && pnpm format:check`.

## Review Focus

1. **GUI launched from the desktop with a minimal `PATH`.** Headroom is in `~/.local/bin` and must still be detected. Pinned in Task 6: `candidate_paths_without_path_env_includes_local_bin`.
2. **The user rewinds or edits history mid-conversation** (Claude Code rewind, `/compact`, an edited message). Nothing up to the last assistant message may be rewritten. Pinned in Task 7: `edited_history_never_rewrites_before_last_assistant`.
3. **Headroom crashes or is stopped mid-session.** Conversations already in the ledger keep replaying their compressed bytes, and no compress call is made. Pinned in Task 7: `stopped_headroom_still_replays_known_prefix`.
4. **Headroom is slow on a huge tool output.** The request goes out uncompressed after 10 s, with the prefix intact. Pinned in Task 7: `timeout_fails_open_with_intact_prefix`.
5. **Odd but valid bodies:** Anthropic `content` as a plain string, an empty `messages`, Responses `input` given as a string. These must be handled without panics; unsupported shapes are not applicable. Pinned in Task 5: `string_content_and_odd_shapes`.

---

## File Structure

**New (Rust): `src-tauri/src/headroom/`**
- `mod.rs`: module wiring, `global()` runtime accessor, constants.
- `config.rs`: `HeadroomConfig` (persisted).
- `client.rs`: `HeadroomClient` (`/health`, `/v1/compress`).
- `process.rs`: binary detection, version parsing, child-process lifecycle, `HeadroomStatus`.
- `ledger.rs`: SQLite replay ledger.
- `wire.rs`: format detection, item access, hash chain, cache-marker strip/reapply, invariant checks.
- `responses_view.rs`: Responses text-slot extraction and reapplication.
- `runtime.rs`: `HeadroomRuntime::process`, the per-request algorithm, and stats.
- `testdata/`: real Headroom 0.45 request/response fixtures from Task 1.

**New (Rust), elsewhere:**
- `src-tauri/src/commands/headroom.rs`: Tauri commands.
- `src-tauri/src/upstream_import.rs`: first-launch import from `~/.cc-switch`.

**Modified (Rust):**
- `src-tauri/src/lib.rs`: module decls, command registration, import hook before `Database::init()` (~line 735), stop Headroom on exit.
- `src-tauri/src/commands/mod.rs`: `pub mod headroom` and re-exports.
- `src-tauri/src/database/dao/settings.rs`: `get_headroom_config` / `set_headroom_config`.
- `src-tauri/src/proxy/forwarder.rs`: `headroom` builder field and the once-per-request hook.
- `src-tauri/src/proxy/handler_context.rs`: pass `.headroom(...)`.
- `src-tauri/src/config.rs` and other `.cc-switch` path sites: data dir rename.
- `src-tauri/src/proxy/types.rs`, `src-tauri/src/database/schema.rs`: default port `15731`.
- `src-tauri/tauri.conf.json`: name, identifier, deep link, updater.

**New (frontend):**
- `src/lib/api/headroom.ts`
- `src/hooks/useHeadroom.ts`
- `src/components/headroom/HeadroomPage.tsx`
- `tests/components/HeadroomPage.test.tsx`

**Modified (frontend):**
- `src/lib/navigation.ts`
- `src/App.tsx`
- `src/components/shell/Sidebar.tsx`
- `src/i18n/locales/*.json`
- `src/lib/api/index.ts` (if it re-exports APIs)

---

### Task 1: Verify Headroom 0.45 `/v1/compress` contract and record fixtures

This is an investigation with committed outputs. Later tasks' tests run against these fixtures, so record real responses, not guesses.

**Files:**
- Create: `scripts/headroom/probe_compress.py` (stdlib only: `urllib`, `json`)
- Create: `src-tauri/src/headroom/testdata/*.json`
- Create: `docs/superpowers/notes/2026-11-27-headroom-045-contract.md`

**Interfaces:**
- Produces: fixture files named below, plus two decisions recorded in the notes and consumed by Task 5:
  - `RESPONSES_SLOT_SHAPE`: the exact JSON shape of a pseudo-message for a Responses call-output slot and for a user-text slot, the one Headroom actually compresses.
  - `MIN_COMPRESSIBLE_HINT`: the approximate content size below which Headroom returns the input unchanged.

- [ ] **Step 1: Prepare the branch**

Run: `git fetch --unshallow origin && git remote add upstream https://github.com/farion1231/cc-switch.git && git fetch upstream --depth=50`. Skip `remote add` if it already exists.
Expected: `git log --oneline | wc -l` > 1.

- [ ] **Step 2: Start a throwaway Headroom on a probe port**

Run: `headroom --version`. Expected: `headroom, version 0.45.0`.
Run in background: `headroom proxy --host 127.0.0.1 --port 18787`. Use 18787 so a user instance on 8787 is untouched.
Wait for `curl -s 127.0.0.1:18787/health` to return JSON with `"status": "healthy"`, and save that body to `testdata/health_ok.json`.

- [ ] **Step 3: Write `probe_compress.py`**

Usage: `python3 -I scripts/headroom/probe_compress.py --port 18787 --out src-tauri/src/headroom/testdata`.
For each case it writes `<case>.request.json` and `<case>.response.json`, and prints `tokens_before`/`tokens_after` and whether `messages[0:frozen]` came back byte-identical (compare `json.dumps(..., sort_keys=False)`).
Large content: a 400-element JSON array of log objects (`{"ts":..., "level":"INFO", "msg":"...", "id":i}`), generated deterministically.

Cases:
1. `anthropic_tail_tool_result`: 4 messages.
   - The last message is a user message whose content is one `tool_result` block (`tool_use_id: "toolu_1"`) with the large content.
   - Message 3 is an assistant `tool_use`.
   - `frozen_message_count = 3`.
2. `anthropic_tail_cache_control`: the same as case 1, but the tool_result block carries `"cache_control": {"type": "ephemeral"}`. Record whether it was compressed. The spec expects it is not.
3. `anthropic_frozen_prefix`: 6 messages where messages 0–3 also hold large tool results, `frozen_message_count = 4`. Messages 0–3 must come back identical.
4. `chat_tool_role`: Chat-shaped messages for a Responses slot. Try these variants and record which get compressed:
   - (a) `[{"role":"tool","tool_call_id":"call_1","content":BIG}]`;
   - (b) an assistant stub `{"role":"assistant","tool_calls":[{"id":"call_1","type":"function","function":{"name":"shell","arguments":"{}"}}]}` followed by (a), with `frozen_message_count=1`;
   - (c) `[{"role":"user","content":BIG}]`.
5. `chat_user_text_small`: `[{"role":"user","content":"hello"}]`. Confirms small input is returned unchanged.
6. `determinism`: run case 1 twice and record whether the outputs are byte-identical. This is informational only; the ledger makes it irrelevant.

- [ ] **Step 4: Run the probe and write the notes**

Run the command from Step 3. Expected: every case writes its two files.
Write the notes file with:
- the version;
- the `/health` shape;
- for each case: compressed yes/no, the token numbers, and whether the frozen prefix was identical;
- the chosen `RESPONSES_SLOT_SHAPE`: the simplest variant from case 4 that compresses, preferring (a), then (b), then (c);
- `MIN_COMPRESSIBLE_HINT`.

If case 3's frozen prefix is **not** identical, stop and report to the controller. The spec's premise is broken.

- [ ] **Step 5: Stop the probe Headroom and commit**

Kill the background process.
```bash
git add scripts/headroom src-tauri/src/headroom/testdata docs/superpowers/notes
git commit -m "chore(headroom): record /v1/compress 0.45 contract fixtures"
```

---

### Task 2: Rebrand to CC Switch Enhanced

**Files:**
- Modify: `src-tauri/tauri.conf.json` (`productName`, `identifier`, `plugins.deep-link.desktop.schemes`, `plugins.updater.endpoints`)
- Modify: the deep-link parser that matches the `ccswitch` scheme (find with `rg -n '"ccswitch' src-tauri/src src`)
- Modify: updater check sites (find with `rg -n 'check\(\)|updater' src-tauri/src/app_update.rs src/`)
- Modify: `src/i18n/locales/*.json`, window/tray titles in `src-tauri/src`, `README.md`
- Test: existing deep-link tests (`rg -ln 'ccswitch://' src-tauri/src tests`)

**Interfaces:**
- Produces: `pub const UPDATER_ENABLED: bool = false;` in `src-tauri/src/app_update.rs`, and the frontend mirror `export const UPDATER_ENABLED = false` wherever `useUpdate` checks for updates. Both gate the automatic and manual update checks.

- [ ] **Step 1: Update deep-link tests to the new scheme**

In every test that builds a `ccswitch://…` URL, change it to `ccswitch-enhanced://…`. Add one test asserting that a `ccswitch://v1/import?...` URL is rejected or ignored by the parser.

- [ ] **Step 2: Run them, expect failures**

Run: `cd src-tauri && cargo test deeplink`. Expected: FAIL on the scheme.

- [ ] **Step 3: Change the scheme, config and names**

- `tauri.conf.json`: `"productName": "CC Switch Enhanced"`, `"identifier": "io.github.m3hdi-i.ccswitch-enhanced"`, `"schemes": ["ccswitch-enhanced"]`, updater endpoint as in Global Constraints. Leave upstream's `pubkey` value in place. It is inert while `UPDATER_ENABLED` is false, and the README explains how to replace it.
- Deep-link parser: accept only `ccswitch-enhanced`. Update `deplink.html` if it builds the scheme.
- Updater: add `UPDATER_ENABLED`. When false, the backend command returns "no update" and the frontend never calls `check()`. The Settings → About update button shows "Updates are disabled in this build" (new i18n key `settings.updatesDisabled`).
- User-visible product name: in all 8 locale files, `src-tauri/src` window titles and tray text, replace the standalone product name `CC Switch` with `CC Switch Enhanced`. Do not touch URLs (`ccswitch.io`, GitHub links), or strings already containing `CC Switch Enhanced`. Use a regex with a negative lookahead (`CC Switch(?! Enhanced)`) and review the diff.
- `README.md`: add a top section that covers four points:
  - the fork notice, linking to `https://github.com/farion1231/cc-switch`, with MIT attribution kept;
  - Headroom credit, linking to `https://github.com/headroomlabs-ai/headroom`, noting it is invoked as an external program;
  - "Manage each tool from one app only; both apps write the same tool config files";
  - how to enable the updater: generate a key with `pnpm tauri signer generate`, put the pubkey in `tauri.conf.json`, set `UPDATER_ENABLED = true`.

- [ ] **Step 4: Run tests**

Run: `cd src-tauri && cargo test deeplink && cd .. && pnpm typecheck && pnpm test:unit`. Expected: PASS. Fix snapshots that only changed the product name with `pnpm vitest run -u` and review those snapshot diffs.

- [ ] **Step 5: Commit**

`git commit -am "feat(brand): rename to CC Switch Enhanced, own deep-link scheme, updater off"`

---

### Task 3: Separate data dir, port 15731, first-launch import

**Files:**
- Modify: `src-tauri/src/config.rs:313-330` (`get_app_config_dir`, including the legacy `HOME` fallback), plus every other place in `src-tauri/src` and `src` that hard-codes the cc-switch data dir. Find them with `rg -n '\.cc-switch\b' src-tauri/src src`. Change only the paths that mean cc-switch's own data dir; leave comments and other tools' paths alone.
- Modify: `src-tauri/src/proxy/types.rs:18` and the `listen_port … DEFAULT 15721` occurrences in `src-tauri/src/database/schema.rs` (lines ~180, ~439, ~1142), changing them to `15731`. Then update tests that assert `15721` as the *default*: `rg -ln 15721 src-tauri/src`.
- Create: `src-tauri/src/upstream_import.rs`
- Modify: `src-tauri/src/lib.rs`, before `crate::database::Database::init()` (~line 735): call the import offer. After the proxy service starts on the first launch that imported, call `crate::mode::controller::resync_routes(&state)`.

**Interfaces:**
- Produces:
  - `pub const UPSTREAM_DIR_NAME: &str = ".cc-switch";`
  - `pub const FORK_DIR_NAME: &str = ".cc-switch-enhanced";`
  - `pub fn should_offer_import(new_dir: &Path, old_dir: &Path) -> bool`: true iff `new_dir/cc-switch.db` does not exist and `old_dir/cc-switch.db` does.
  - `pub fn import_from_upstream(old_dir: &Path, new_dir: &Path) -> Result<ImportReport, AppError>`
  - `pub struct ImportReport { pub files_copied: usize, pub ports_rewritten: usize }`

- [ ] **Step 1: Write failing tests in `upstream_import.rs` (`#[cfg(test)] mod tests`, using `tempfile`)**

- `offers_import_only_when_new_missing_and_old_present`: 4 combinations of dirs with or without `cc-switch.db`.
- `import_copies_db_and_files_but_not_logs_or_ledger`: the old dir has `cc-switch.db` (a real SQLite DB with a `proxy_config` table containing one row with `listen_port = 15721` and one with `listen_port = 9999`), `settings.json`, `skills/a/SKILL.md`, `logs/x.log`, `headroom-ledger.db`. Assert:
  - the new dir has the DB, `settings.json` and `skills/a/SKILL.md`;
  - it has no `logs/` and no `headroom-ledger.db`;
  - the old dir is unchanged (same file list and DB bytes);
  - `ports_rewritten == 1`, the 15721 row is now 15731, and 9999 is untouched.
- `default_data_dir_is_fork_dir`: with `CC_SWITCH_TEST_HOME` set to a temp dir, `crate::config::get_app_config_dir()` ends with `.cc-switch-enhanced`.

- [ ] **Step 2: Run, expect failure**

Run: `cd src-tauri && cargo test upstream_import`. Expected: FAIL (module or functions missing).

- [ ] **Step 3: Implement**

- Copy the DB with rusqlite's online backup API (`rusqlite::backup::Backup`), never a raw file copy, so WAL contents are included.
- Copy other files recursively. Skip `logs/`, `*.db-wal`, `*.db-shm`, `headroom-ledger.db*`, and `cc-switch.db` itself, which is handled by the backup.
- Port rewrite: `UPDATE proxy_config SET listen_port = 15731 WHERE listen_port = 15721` on the copied DB.
- Rename the data dir in `config.rs` and the other sites. Change the defaults to 15731.
- In `lib.rs`, if `should_offer_import`, show a blocking dialog using the existing `app.dialog()…blocking_show()` pattern (`lib.rs:~2300`). Title: `Import from CC Switch?`. Body: `Copy your providers and settings from the official CC Switch (~/.cc-switch)? The original stays untouched.` Buttons: `Import` / `Start fresh`. On Import, call `import_from_upstream`. Log errors and continue fresh on failure. Set a flag so `resync_routes` runs once after the proxy starts.

- [ ] **Step 4: Run tests**

Run: `cd src-tauri && cargo test`. Expected: PASS, with default-port assertions updated.

- [ ] **Step 5: Commit**

`git commit -am "feat(brand): separate data dir ~/.cc-switch-enhanced, port 15731, import from CC Switch"`

---

### Task 4: Replay ledger

**Files:**
- Create: `src-tauri/src/headroom/mod.rs` (module decls only for now: `pub mod ledger;` and the following tasks add theirs)
- Create: `src-tauri/src/headroom/ledger.rs`
- Modify: `src-tauri/src/lib.rs` (`mod headroom;`)

**Interfaces:**
- Produces:
  - `pub type ChainHash = [u8; 32];`
  - `pub const LEDGER_FILE: &str = "headroom-ledger.db";`
  - `pub const MAX_IDLE_SECS: i64 = 48 * 3600;`
  - `pub const MAX_BYTES: u64 = 256 * 1024 * 1024;`
  - `pub struct Ledger`, which is `Send + Sync` (an inner `std::sync::Mutex<rusqlite::Connection>`):
    - `pub fn open(path: &Path) -> Result<Ledger, AppError>`: creates the file, WAL mode, schema, then runs `prune(now, MAX_IDLE_SECS, MAX_BYTES)`.
    - `pub fn open_in_memory() -> Result<Ledger, AppError>`
    - `pub fn get_many(&self, hashes: &[ChainHash]) -> Result<Vec<Option<serde_json::Value>>, AppError>`: same length and order as the input. Sets `last_used_at = now` on hits.
    - `pub fn record(&self, entries: &[(ChainHash, serde_json::Value)]) -> Result<(), AppError>`: `INSERT OR IGNORE`, one transaction. Values are stored as `serde_json::to_string` text.
    - `pub fn prune(&self, now_unix: i64, max_idle_secs: i64, max_bytes: u64) -> Result<usize, AppError>`: deletes idle rows, then the least recently used rows until the sum of `bytes` ≤ `max_bytes`. Returns the number deleted.
  - Schema: `entries(hash BLOB PRIMARY KEY, forwarded TEXT NOT NULL, bytes INTEGER NOT NULL, created_at INTEGER NOT NULL, last_used_at INTEGER NOT NULL)`, plus an index on `last_used_at`.
  - `record` also calls `prune` at most once per hour (track `Instant` in a mutex).

- [ ] **Step 1: Write failing tests (`#[cfg(test)] mod tests` in `ledger.rs`)**

- `record_then_get_many_round_trips_bytes`: record a value with nested keys in non-alphabetical order. `get_many` returns a value whose `serde_json::to_string` equals the original's.
- `first_writer_wins`: `record([(h, A)])`, then `record([(h, B)])`. `get_many([h]) == [Some(A)]`.
- `get_many_preserves_order_and_misses`: `[h1, missing, h2]` gives `[Some, None, Some]`.
- `prune_removes_idle_and_enforces_cap`: 3 rows with `last_used_at` of now-49h, now-1h and now. `prune(now, 48h, big)` deletes 1. Then a cap smaller than 2 rows deletes the oldest remaining.
- `open_creates_file_and_reopens`: a file in a tempdir survives a reopen with data intact.
- `concurrent_record_is_safe`: 8 threads record overlapping hashes with distinct values. Each hash ends up holding exactly one of the written values, and there are no errors.

- [ ] **Step 2: Run, expect failure**

Run: `cd src-tauri && cargo test headroom::ledger`. Expected: FAIL.

- [ ] **Step 3: Implement `ledger.rs`** to the interface above. Also read `src-tauri/src/services/backup_storage.rs` and `src-tauri/src/database/backup.rs`. If anything copies, zips or syncs data-dir files beyond `cc-switch.db`, exclude `headroom-ledger.db*` there and add a test for the exclusion.

- [ ] **Step 4: Run tests**

Run: `cd src-tauri && cargo test headroom::ledger`. Expected: PASS.

- [ ] **Step 5: Commit**

`git commit -am "feat(headroom): SQLite replay ledger"`

---

### Task 5: Wire-format helpers and the Responses slot view

**Files:**
- Create: `src-tauri/src/headroom/wire.rs`
- Create: `src-tauri/src/headroom/responses_view.rs`

**Interfaces:**
- Consumes: `ChainHash` (Task 4), and `RESPONSES_SLOT_SHAPE` from the Task 1 notes.
- Produces (`wire.rs`):
  - `#[derive(Clone, Copy, Debug, PartialEq, Eq)] pub enum WireFormat { Anthropic, Chat, Responses }`
  - `pub fn detect(app: &AppType, endpoint: &str) -> Option<WireFormat>`. `path` = `endpoint` before `?`.
    - `Claude | ClaudeDesktop` and `path` ends with `/messages` gives `Anthropic`. This excludes `/messages/count_tokens`.
    - `Codex` and `path` ends with `/chat/completions` gives `Chat`.
    - `Codex | GrokBuild` and `path` ends with `/responses` gives `Responses`. This excludes `/responses/compact`.
    - Anything else gives `None`.
  - `pub fn items(format: WireFormat, body: &Value) -> Option<&Vec<Value>>`: `messages` for Anthropic/Chat, `input` for Responses. `None` if absent or not an array.
  - `pub fn set_items(format: WireFormat, body: &mut Value, items: Vec<Value>)`
  - `pub fn is_model_output(format: WireFormat, item: &Value) -> bool`
    - Anthropic/Chat: `role == "assistant"`.
    - Responses: true unless the item is client-supplied. Client-supplied means `type` ends with `_call_output`, or `role` ∈ {`user`, `developer`, `system`}. Unknown types count as model output, so they stay frozen.
  - `pub fn last_model_output_end(format: WireFormat, items: &[Value]) -> usize`: the index after the last model-output item, or 0.
  - `pub fn strip_cache_control(item: &Value) -> Value`: a deep copy with every `cache_control` key removed at any depth.
  - `pub fn chain_hashes(app: &AppType, format: WireFormat, items: &[Value]) -> Vec<ChainHash>`:
    - `h0 = sha256(app.as_str() ‖ 0x00 ‖ format_tag)`;
    - `h_i = sha256(h_{i-1} ‖ crate::proxy::json_canonical::canonical_json_string(&strip_cache_control(item_i)))`.
  - `pub fn reapply_cache_control(out: &mut Value, client: &Value)`: for each `client.content[j]` carrying `cache_control`, set it on `out.content[j]` if that is an object. Otherwise set it on the last object in `out.content`. If `out.content` is a string, convert it to `[{"type":"text","text":…}]` first, and only when a marker must be placed.
  - `pub fn tail_invariants_hold(format: WireFormat, sent: &[Value], returned: &[Value]) -> Result<(), &'static str>`. Same length is required (`"count"`). For each pair:
    - `role` is equal (`"role"`);
    - Anthropic: equal block-type sequence, and byte-equal blocks of type `thinking`, `redacted_thinking`, `tool_use` (`"protected_block"`), and equal `tool_use_id` on `tool_result` (`"tool_use_id"`);
    - Chat: equal `tool_call_id` and `tool_calls` (`"tool_call"`).
- Produces (`responses_view.rs`):
  - `pub enum SlotKind { CallOutputString, CallOutputPart(usize), UserString, UserTextPart(usize) }`
  - `pub struct Slot { pub item: usize, pub kind: SlotKind }`
  - `pub fn slots(items: &[Value], from: usize) -> Vec<Slot>`:
    - `*_call_output` items: `output` as a string, or each `input_text`/`output_text`/`text` part of an `output` array;
    - user `message` items: `content` as a string, or each `input_text` part.

    Only items with index ≥ `from`.
  - `pub fn slot_text<'a>(items: &'a [Value], slot: &Slot) -> Option<&'a str>`
  - `pub fn to_messages(items: &[Value], slots: &[Slot]) -> Vec<Value>`: one pseudo-message per slot, in the `RESPONSES_SLOT_SHAPE` from Task 1. If that shape needs a preceding assistant stub (variant b), the stubs are part of the returned list. Then also produce `pub fn frozen_stub_count(slots: &[Slot]) -> usize` for the caller to pass as `frozen_message_count`.
  - `pub fn apply(items: &mut [Value], slots: &[Slot], returned: &[Value]) -> Result<(), &'static str>`: writes each returned pseudo-message's text back into its slot, by position. Returns `Err("count")` on a length mismatch, and `Err("shape")` if a returned message has no string content. On any `Err`, `items` is left unchanged: validate everything first, then write.

- [ ] **Step 1: Write failing tests (in-file `mod tests`)**

`wire.rs`:
- `detect_matrix`:
  - `(Claude, "/v1/messages?beta=true")` gives Anthropic;
  - `(Claude, "/v1/messages/count_tokens")` gives None;
  - `(ClaudeDesktop, "/v1/messages")` gives Anthropic;
  - `(Codex, "/v1/responses")` gives Responses;
  - `(Codex, "/v1/responses/compact")` gives None;
  - `(Codex, "/chat/completions")` gives Chat;
  - `(GrokBuild, "/grokbuild/v1/responses")` gives Responses;
  - `(Gemini, "/v1beta/models/x:generateContent")` gives None;
  - `(OpenCode, "/v1/messages")` gives None.
- `hash_ignores_cache_control`: the same message with and without `cache_control` on a block gives equal `chain_hashes`, and changing one text char changes `h_i` and every later hash.
- `hash_differs_by_app_and_format`.
- `last_model_output_end_cases`: Anthropic `[user, assistant, user]` gives 2; `[user]` gives 0. Responses `[message(user), reasoning, function_call, function_call_output]` gives 3. An unknown type item counts as model output.
- `reapply_cache_control_positions`: same layout puts the marker on the same block; a shorter `out` puts it on the last block; string content becomes an array plus the marker.
- `tail_invariants_detect_tampering`: changing a `thinking` signature gives `Err("protected_block")`; changing `tool_use_id` gives `Err("tool_use_id")`; dropping a message gives `Err("count")`; compressing only tool_result text gives `Ok`.
- `string_content_and_odd_shapes` (Review Focus 5):
  - `items` for `{"messages": []}` is an empty vec;
  - `{"input": "hi"}` gives `None`;
  - Anthropic content as a string hashes and strips without panic;
  - `last_model_output_end` of an empty slice is 0.

`responses_view.rs`, using `testdata/` shapes:
- `slots_pick_call_outputs_and_user_text_only`: reasoning, function_call and assistant message produce no slots.
- `apply_round_trips_by_position`: apply with modified texts changes only the slot texts. `reasoning.encrypted_content` and `call_id` are byte-equal.
- `apply_rejects_count_mismatch_without_mutation`.

- [ ] **Step 2: Run, expect failure**

Run: `cd src-tauri && cargo test headroom::wire headroom::responses_view`. Expected: FAIL.

- [ ] **Step 3: Implement both files** to the interfaces. Add `pub mod wire; pub mod responses_view;` to `headroom/mod.rs`.

- [ ] **Step 4: Run tests**

Expected: PASS.

- [ ] **Step 5: Commit**

`git commit -am "feat(headroom): wire-format helpers, hash chain, Responses slot view"`

---

### Task 6: Config, HTTP client, process manager, Tauri commands

**Files:**
- Create: `src-tauri/src/headroom/config.rs`, `client.rs`, `process.rs`
- Create: `src-tauri/src/commands/headroom.rs`
- Modify: `src-tauri/src/commands/mod.rs`; `src-tauri/src/lib.rs` (register commands next to `get_privacy_filter_config` ~line 1620, and stop Headroom in the existing exit handler: find `RunEvent::Exit`)
- Modify: `src-tauri/src/database/dao/settings.rs`: add `get_headroom_config` / `set_headroom_config` next to `get_privacy_filter_config` (~line 241), setting key `"headroom_config"`

**Interfaces:**
- Produces (`config.rs`):
  - `#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)] #[serde(rename_all = "camelCase")] pub struct HeadroomConfig { #[serde(default)] pub binary_path: Option<String>, #[serde(default = "default_port")] pub port: u16 }`. The default port is 8787, and `Default` uses it.
- Produces (`client.rs`):
  - `pub struct HeadroomClient`: built with `reqwest::Client::builder().no_proxy()`, so a system or global proxy never intercepts loopback.
  - `pub fn new(port: u16) -> Self`: base URL `http://127.0.0.1:{port}`.
  - `pub async fn healthy(&self) -> bool`: `GET /health`, true iff the JSON field `status == "healthy"`. Never trust the HTTP code alone.
  - `pub async fn compress(&self, req: &CompressRequest, timeout: Duration) -> Result<CompressResponse, CompressError>`
  - `#[derive(Serialize)] pub struct CompressRequest { pub model: String, pub messages: Vec<Value>, pub config: CompressConfig }`
  - `#[derive(Serialize, Default)] pub struct CompressConfig { #[serde(skip_serializing_if = "Option::is_none")] pub frozen_message_count: Option<usize> }`. No `mode` and no `session_id`.
  - `#[derive(Deserialize)] pub struct CompressResponse { pub messages: Vec<Value>, #[serde(default)] pub tokens_before: u64, #[serde(default)] pub tokens_after: u64, #[serde(default)] pub compression_skipped: bool, #[serde(default)] pub skip_reason: Option<String> }`
  - `pub enum CompressError { Timeout, Http(u16), Transport(String), Decode(String) }`, with `fn reason(&self) -> &'static str` returning `"timeout"`, `"http"`, `"transport"` or `"decode"`.
- Produces (`process.rs`):
  - `pub fn parse_version(output: &str) -> Option<String>`: `"headroom, version 0.45.0\n"` gives `"0.45.0"`.
  - `pub fn candidate_paths(custom: Option<&Path>, home: &Path, path_env: Option<&OsStr>) -> Vec<PathBuf>`. Order:
    1. custom;
    2. each `PATH` dir + exe name;
    3. `home/.local/bin`;
    4. `home/.local/share/uv/tools/headroom-ai/bin`;
    5. `/opt/homebrew/bin`, `/usr/local/bin`;
    6. on Windows, `%APPDATA%\Python\Scripts` and `home\.local\bin`.

    The exe name is `headroom` (`headroom.exe` on Windows). Duplicates are removed.
  - `#[derive(Debug, Clone, Serialize)] #[serde(rename_all = "camelCase")] pub struct HeadroomBinary { pub path: PathBuf, pub version: String }`
  - `pub async fn detect(config: &HeadroomConfig) -> Option<HeadroomBinary>`: the first candidate that exists and whose `--version` (5 s timeout) parses.
  - `#[derive(Debug, Clone, PartialEq, Serialize)] #[serde(tag = "state", rename_all = "camelCase", rename_all_fields = "camelCase")] pub enum HeadroomStatus { NotInstalled, Stopped { crashed: bool, last_stderr: Vec<String> }, Starting, Running { pid: Option<u32>, port: u16, external: bool }, Error { message: String, last_stderr: Vec<String> } }`
  - `pub struct HeadroomProcess`:
    - `pub fn new() -> Self` (initially `Stopped { crashed: false, .. }`);
    - `pub fn status(&self) -> HeadroomStatus`;
    - `pub fn running_port(&self) -> Option<u16>`: `Some` only in `Running`;
    - `pub async fn start(&self, bin: &HeadroomBinary, port: u16, on_change: impl Fn(HeadroomStatus) + Send + Sync + 'static) -> HeadroomStatus`;
    - `pub async fn stop(&self) -> HeadroomStatus`;
    - `pub fn kill_now(&self)`: synchronous, for app exit.

    **Start:**
    - if `HeadroomClient::new(port).healthy()` is already true, become `Running { external: true, pid: None }` without spawning;
    - otherwise spawn `bin.path proxy --host 127.0.0.1 --port {port}` with `kill_on_drop(true)`, piped stderr kept in a 50-line ring buffer, and status `Starting`;
    - poll `healthy()` every 500 ms for up to 120 s;
    - then send a warm-up `compress` with `{"model":"claude-sonnet-4-5","messages":[{"role":"user","content":"warmup"}]}` and a 120 s timeout;
    - then `Running { external: false }`.

    A failure or exit during start gives `Error { message, last_stderr }`, and the child is killed. A watcher task turns an unexpected exit while Running into `Stopped { crashed: true, last_stderr }`. Every transition calls `on_change`.

    **Stop:** for external, do nothing and return the current status. Otherwise send SIGTERM (Windows: `kill`), wait up to 5 s, then kill; status `Stopped { crashed: false }`.
- Produces (`commands/headroom.rs`): Tauri commands
  - `headroom_info() -> HeadroomInfo { status, binary: Option<HeadroomBinary>, config }`: `status` is `NotInstalled` when `binary` is `None` and the process isn't Running;
  - `headroom_start() -> HeadroomStatus`;
  - `headroom_stop() -> HeadroomStatus`;
  - `set_headroom_config(config) -> HeadroomInfo`: rejected with an error while Running.

  `headroom_stats` is added in Task 7.

  All of them go through `crate::headroom::global()` (Task 7 creates it; in this task add a minimal `global()` holding `HeadroomProcess`, which Task 7 extends). `on_change` emits the Tauri event `"headroom-status-changed"` with a `HeadroomStatus` payload.

- [ ] **Step 1: Write failing tests**

`process.rs`:
- `parse_version_variants`: with a trailing newline, with extra lines, and garbage gives `None`.
- `candidate_paths_without_path_env_includes_local_bin` (Review Focus 1): `path_env = None` and home `/h` includes `/h/.local/bin/headroom` and the uv tools path; custom comes first; no duplicates.
- `start_attaches_to_external_instance`: spin up an axum mock on `127.0.0.1:0` that answers `/health` with the bytes of `testdata/health_ok.json`. `start` with a bogus binary path gives `Running { external: true }`, and `stop` keeps it Running.
- `start_with_missing_binary_errors`: a nonexistent path on a free port gives `Error`.

`client.rs`:
- `healthy_requires_status_field`: a mock returning 200 `{"status":"degraded"}` gives false.
- `compress_parses_fixture`: a mock serving `testdata/anthropic_tail_tool_result.response.json` gives `messages.len() == 4` and `tokens_after < tokens_before`.
- `compress_timeout`: a mock that sleeps 2 s, with a 200 ms timeout, gives `Err(Timeout)`.

`config.rs`: `default_port_is_8787`, and `deserializes_empty_object` (`{}` gives the defaults).

- [ ] **Step 2: Run, expect failure**

Run: `cd src-tauri && cargo test headroom::`. Expected: FAIL.

- [ ] **Step 3: Implement** config, client, process, DAO methods, commands and registration. On `RunEvent::Exit`, call `crate::headroom::global().process().kill_now()`.

- [ ] **Step 4: Run tests and clippy**

Run: `cd src-tauri && cargo test headroom:: && cargo clippy --all-targets -- -D warnings`. Expected: PASS.

- [ ] **Step 5: Commit**

`git commit -am "feat(headroom): config, client, process manager, commands"`

---

### Task 7: Runtime — per-request replay and compression

**Files:**
- Create: `src-tauri/src/headroom/runtime.rs`
- Modify: `src-tauri/src/headroom/mod.rs`: `global()` now returns the full runtime

**Interfaces:**
- Consumes: Tasks 4, 5 and 6.
- Produces:
  - `pub struct HeadroomRuntime`, holding:
    - `HeadroomProcess`;
    - a lazily opened `Option<Ledger>` at `get_app_config_dir().join(LEDGER_FILE)`. If opening fails, log it and treat it as `None`: no ledger means no compression and no replay;
    - `compress_timeout: Duration` (10 s);
    - `Mutex<HeadroomStats>`;
    - a port override for tests.
  - `pub fn global() -> &'static HeadroomRuntime` (a `OnceLock`).
  - `pub fn for_test(ledger: Ledger, compress_port: Option<u16>, timeout: Duration) -> HeadroomRuntime`: `compress_port = Some(p)` acts as Running on `p`.
  - `pub fn process(&self) -> &HeadroomProcess`
  - `pub async fn process_request(&self, app: &AppType, endpoint: &str, body: Value) -> (Value, Outcome)`
  - `#[derive(Debug, Clone, PartialEq)] pub enum Outcome { NotApplicable, Passthrough, Replayed { replayed: usize }, Compressed { replayed: usize, frozen: usize, tokens_before: u64, tokens_after: u64 }, FailOpen { replayed: usize, reason: &'static str } }`
  - `impl Outcome { pub fn body_changed(&self) -> bool }`: false only for `NotApplicable` and `Passthrough`.
  - `#[derive(Debug, Clone, Default, Serialize)] #[serde(rename_all = "camelCase")] pub struct HeadroomStats { pub requests_compressed: u64, pub tokens_before: u64, pub tokens_after: u64, pub replays: u64, pub fail_opens: BTreeMap<String, u64> }`. Reset on each Start.
  - `pub fn stats(&self) -> HeadroomStats`

**Algorithm of `process_request`** (spec §5.4; this is the cache-safety core, so implement exactly this):
```
format = wire::detect(app, endpoint)               else → (body, NotApplicable)
items  = wire::items(format, &body)                else → (body, NotApplicable)
ledger = self.ledger()                              else → (body, NotApplicable)
hashes = wire::chain_hashes(app, format, items)
known  = ledger.get_many(&hashes)   (on Err → (body, FailOpen{0,"ledger"}))
k      = count of leading Some in known
port   = running port (or test override)
if port.is_none() && k == 0        → (body, Passthrough)        // never seen, Headroom off
a      = wire::last_model_output_end(format, items)
f      = max(k, a)
out[i] = known[i] for i < k, else strip_cache_control(items[i])
if port.is_some() && f < n:
    Anthropic|Chat: req = {model, messages: out, frozen_message_count: f}
                    resp = client.compress(req, timeout)
                    ok iff !skipped && resp.len == n && resp[0..f] == out[0..f]
                           && tail_invariants_hold(format, &out[f..], &resp[f..])
                    ok → out = resp
    Responses:      slots = responses_view::slots(&out, f); if empty → skip call
                    req = {model, messages: to_messages(&out,&slots),
                           frozen_message_count: frozen_stub_count(&slots) or None}
                    ok iff !skipped && responses_view::apply(&mut out_copy, &slots, &resp) is Ok
                    ok → out = out_copy
    any failure → outcome FailOpen{replayed:k, reason}, out unchanged from above
race:  existing = ledger.get_many(&hashes[k..]); for each Some(v): out[k+j] = v
record ledger entries (hashes[i], out[i]) for i in k..n   (out has no cache_control)
for i in 0..n: wire::reapply_cache_control(&mut out[i], &items[i])
wire::set_items(format, &mut body, out)
outcome: Compressed if the call succeeded, FailOpen if it failed, else Replayed{k}
update stats; log::info!("[Headroom] {app} {format:?} replayed={k} frozen={f} tokens {before}->{after}")
             or log::warn!("[Headroom] fail-open reason={reason} …")
```
`model` comes from `body["model"]` as a string. A missing model gives `FailOpen{reason:"model"}`, with the replay still applied.

- [ ] **Step 1: Write failing tests (in-file `mod tests`)**

Use `Ledger::open_in_memory()` and an axum mock Headroom on `127.0.0.1:0`. Each mock records every request body it receives and returns a programmable response. The default mock behaves like a fake compressor: it replaces every `tool_result` text in messages ≥ `frozen_message_count` with `"<c>"` and returns `tokens_before: 100, tokens_after: 10`. Fixture bodies come from `testdata/`.

1. `not_applicable_for_gemini_and_other_apps`: the body is returned unchanged and the mock sees 0 calls.
2. `passthrough_when_off_and_unseen`: no port, empty ledger gives `Passthrough`, and the body is byte-identical.
3. `multi_turn_prefix_is_byte_identical`:
   - turn 1 is `[user, assistant(tool_use), user(tool_result BIG)]` (n=3, a=2, so the mock gets `frozen_message_count = 2`);
   - turn 2 is the client's turn-1 originals + `[assistant(tool_use), user(tool_result BIG2)]` (n=5, k=3, a=4).
   - Assert that `serde_json::to_string` of turn 2's outgoing `messages[0..3]` equals turn 1's outgoing `messages[0..3]`.
   - Assert that turn 2 sent `frozen_message_count = 4`.
4. `cache_control_moves_without_identity_change`: turn 1 has the marker on msg 2's block; turn 2 has it on msg 4's block only. Assert:
   - turn 2's outgoing msg 2 has **no** marker, and msg 4 has the marker;
   - turn 2's outgoing msg 2 text equals turn 1's compressed text;
   - the mock received no `cache_control` anywhere.
5. `stop_start_keeps_prefix`: turn 1 runs with the port; turn 2 runs without a port (Stopped) and gives `Replayed { replayed: 3 }` with the prefix identical; turn 3 runs with the port again and the prefix is still identical.
6. `stopped_headroom_still_replays_known_prefix` (Review Focus 3): the same as the stopped turn in case 5, plus the mock receives 0 calls during the stopped turn.
7. `mid_session_start_freezes_history`: an empty ledger, the port on, and a 5-message conversation `[u, a, u, a, u(tool_result)]`. The mock receives `frozen_message_count = 4`, and outgoing msgs 0–3 equal the client's originals.
8. `edited_history_never_rewrites_before_last_assistant` (Review Focus 2): after turn 2, the client changes msg 1's text and adds a new tail. Outgoing msgs `[1, a)` equal the client's (new) originals, and the mock's `frozen_message_count ≥ a`.
9. `subagents_stay_separate`: two conversations with different first user messages interleave. Neither replays the other's bytes; check via the hashes and outgoing content.
10. `fail_open_cases`. Each mock response below gives `FailOpen` with outgoing `[0,f)` equal to the replayed bytes and `[f,n)` equal to the client's originals (cache markers reapplied):
    - HTTP 500 → `"http"`;
    - invalid JSON → `"decode"`;
    - a changed frozen message → `"frozen_mismatch"`;
    - a dropped message → `"count"`;
    - a changed `thinking` signature → `"protected_block"`;
    - `compression_skipped:true` → `"skipped"`.
11. `timeout_fails_open_with_intact_prefix` (Review Focus 4): the mock sleeps 2 s with a 200 ms runtime timeout, giving `FailOpen{reason:"timeout"}`.
12. `responses_compresses_only_tail_slots`: use the `testdata/` Responses-shaped body (`message(user)`, `reasoning{encrypted_content}`, `function_call`, `function_call_output BIG`). Only the `function_call_output` text changes, `reasoning` and `call_id` are byte-equal, and the mock received only pseudo-messages for that slot (+ stubs).
13. `race_first_writer_wins`: pre-record `hashes[k]` with value X between the compress call and the record step (inject through a mock hook that writes to the ledger when it receives the request). The outgoing msg k equals X.
14. `stats_accumulate`: after a compressed turn and a fail-open turn, `stats()` shows `requests_compressed == 1`, the tokens summed, and `fail_opens["http"] == 1`.

- [ ] **Step 2: Run, expect failure**

Run: `cd src-tauri && cargo test headroom::runtime`. Expected: FAIL.

- [ ] **Step 3: Implement `runtime.rs`** per the algorithm above, and switch `global()` to it. Make `headroom_start` reset stats. Add and register the Tauri command `headroom_stats() -> HeadroomStats` in `commands/headroom.rs`.

- [ ] **Step 4: Run tests**

Run: `cd src-tauri && cargo test headroom::`. Expected: PASS.

- [ ] **Step 5: Commit**

`git commit -am "feat(headroom): runtime with ledger replay, tail-only compression, fail-open"`

---

### Task 8: Hook the runtime into the proxy forwarder

**Files:**
- Modify: `src-tauri/src/proxy/forwarder.rs`:
  - a struct field and default (`~line 211`, `~375`);
  - a builder method next to `privacy_filter` (`~406`);
  - the hook in `forward_with_retry_inner` (`~801`), after the classifier guard and adapter lookup, before the provider loop.
- Modify: `src-tauri/src/proxy/handler_context.rs:~330`: `.headroom(crate::headroom::global())`
- Test: `src-tauri/src/proxy/forwarder/tests.rs`

**Interfaces:**
- Consumes: `HeadroomRuntime::process_request`, `Outcome::body_changed` (Task 7); `ForwardBody::from_parsed(Value, Bytes)` (`forwarder/request_body.rs:18`).
- Produces: `pub fn headroom(mut self, rt: &'static HeadroomRuntime) -> Self` on `RequestForwarder`. Tests can build a `&'static` runtime with `Box::leak(Box::new(HeadroomRuntime::for_test(..)))`.

Hook behaviour:
- If `self.headroom` is `Some` and `wire::detect(app_type, endpoint)` is `Some`:
  1. Clone `body.initial()`.
  2. Run `self.apply_privacy_filter(app_type, &mut v, "headroom")`.
  3. Call `process_request`.
  4. If `outcome.body_changed()`, replace `body` with `ForwardBody::from_parsed(new.clone(), Bytes::from(serde_json::to_vec(&new)?))`.

  A serialization error means keeping the original body, logged.
- Each attempt, failover target and rectifier retry then uses the replaced body as today. Do not touch the per-attempt `client` privacy pass. It is idempotent.

- [ ] **Step 1: Check determinism of the transforms that now run after compression**

Read `forward()` from `forwarder.rs:1450` up to the `client` privacy pass (`~1642`). List each transform: model mapping, `claude_desktop_config::normalize_upstream_request` / `map_proxy_request_model`, `map_codex_failover_model`, `normalize_thinking_type`. Confirm each is a pure function of its inputs: no time, randomness or counters. Write the conclusion as a comment above the hook. If any transform is not deterministic, stop and report to the controller.

- [ ] **Step 2: Write failing tests in `forwarder/tests.rs`**

Follow the existing test harness there for mock upstreams.
- `headroom_runs_once_across_failover`: two providers, the first returns 500. The mock Headroom counts 1 call, and both upstream attempts receive the identical compressed `messages`.
- `headroom_skips_gemini_route`: a Gemini request gives 0 calls.
- `headroom_off_leaves_bytes_untouched`: runtime with no port and an empty ledger; the upstream receives the original bytes exactly, compared as `Bytes`.
- `privacy_filter_runs_before_headroom`: with the privacy filter enabled, and an email address inside a user text in the tail. The mock Headroom never sees the raw address.

- [ ] **Step 3: Run, expect failure**

Run: `cd src-tauri && cargo test proxy::forwarder::tests::headroom`. Expected: FAIL.

- [ ] **Step 4: Implement the field, builder, hook and handler_context wiring.**

- [ ] **Step 5: Run the full Rust suite**

Run: `cd src-tauri && cargo fmt --check && cargo clippy --all-targets -- -D warnings && cargo test`. Expected: PASS.

- [ ] **Step 6: Commit**

`git commit -am "feat(proxy): run Headroom replay/compression once per request before failover"`

---

### Task 9: Headroom page and sidebar entry

**Files:**
- Create: `src/lib/api/headroom.ts`, `src/hooks/useHeadroom.ts`, `src/components/headroom/HeadroomPage.tsx`
- Modify:
  - `src/lib/navigation.ts`: add `"headroom"` to `GlobalPage` and `GLOBAL_PAGES`;
  - `src/App.tsx`: add a `case "headroom"` next to `case "apps"` (~line 1884), lazy-loaded like `SessionManagerPage`;
  - `src/components/shell/Sidebar.tsx`: the compact bottom row (~lines 357-385);
  - `src/i18n/locales/en.json`, `zh.json`.
- Test: `tests/components/HeadroomPage.test.tsx`; update any Sidebar test or snapshot under `tests/components/shell/`.

**Interfaces:**
- Consumes: commands `headroom_info`, `headroom_start`, `headroom_stop`, `set_headroom_config`, `headroom_stats`, and the event `headroom-status-changed` (Task 6/7).
- Produces (`src/lib/api/headroom.ts`):
  ```ts
  export type HeadroomStatus =
    | { state: "notInstalled" }
    | { state: "stopped"; crashed: boolean; lastStderr: string[] }
    | { state: "starting" }
    | { state: "running"; pid: number | null; port: number; external: boolean }
    | { state: "error"; message: string; lastStderr: string[] };
  export interface HeadroomConfig { binaryPath: string | null; port: number }
  export interface HeadroomInfo { status: HeadroomStatus; binary: { path: string; version: string } | null; config: HeadroomConfig }
  export interface HeadroomStats { requestsCompressed: number; tokensBefore: number; tokensAfter: number; replays: number; failOpens: Record<string, number> }
  export const headroomApi: { info(): Promise<HeadroomInfo>; start(): Promise<HeadroomStatus>; stop(): Promise<HeadroomStatus>; setConfig(c: HeadroomConfig): Promise<HeadroomInfo>; stats(): Promise<HeadroomStats> };
  export const HEADROOM_APPS = ["claude", "claude-desktop", "codex", "grokbuild"] as const;
  ```
- Produces (`src/hooks/useHeadroom.ts`): `useHeadroomInfo()` (react-query, refetch on the `headroom-status-changed` event) and `useHeadroomStats()` (polls every 5 s while running).

Page content (layout per spec §5.5 mockup):
- **Status row:** a dot and label per state, plus a Start/Stop button.
  - Start is enabled only for `stopped` and `error`.
  - Stop is enabled only for `running` with `!external`.
  - `running` + `external` shows the label "Running (external)" and Stop disabled, with the tooltip "Started outside this app".
  - Crashed or error states show the `lastStderr` lines in a collapsible `<pre>`.
- **Version and binary path:** a "Choose…" file picker sets `binaryPath`; "Auto-detect" clears it.
- **Port input:** disabled while running.
- **Applies to:** one row per `HEADROOM_APPS` entry. It shows a check with "routing" or "stack" when `useSidebarStatus().appStatus(app).mode` is `"route"` or `"stack"`. Otherwise it shows "– direct mode (not compressed)".
- **Fixed note:** "Gemini CLI and other tools are not supported by Headroom."
- **Stats line** while running: requests, tokens saved and percent, fail-opens.
- **`notInstalled`:** the install command `uv tool install "headroom-ai[proxy]"` with a copy button, and a link to `https://github.com/headroomlabs-ai/headroom`.

Sidebar: in the compact row, add a `NavItem` before Apps with icon `Minimize2` (lucide), label `t("nav.headroom")`, `dot` when status is `running`, `dotTone="success"`, `selected={view === "headroom"}`, and `onClick={() => onSelectPage("headroom")}`. If three compact items overflow at the expanded width, drop `compact` for the Headroom item and place it as the last entry of the `globals` list instead. Check visually with `pnpm tauri dev` or the existing Vitest layout tests.

i18n: add keys `nav.headroom` and `headroom.*` for every string above in `en.json` and `zh.json`. Confirm that `src/i18n/index.ts` has `fallbackLng` including `en`, so other locales fall back.

- [ ] **Step 1: Write failing tests in `tests/components/HeadroomPage.test.tsx`**

Mock `invoke` the way neighbouring tests do (see `tests/components/AppsPage.test.tsx`).
- `shows install hint when not installed`: info `{status:{state:"notInstalled"}, binary:null}` shows the text `uv tool install "headroom-ai[proxy]"`, and the Start button is disabled.
- `shows version and starts on click`: info `{status:{state:"stopped",crashed:false,lastStderr:[]}, binary:{path:"/h/.local/bin/headroom",version:"0.45.0"}}` shows "0.45.0". Clicking Start calls `invoke("headroom_start")`.
- `external instance disables stop`: running with external true shows "Running (external)", and the Stop button is disabled.
- `lists only the four supported tools and the Gemini note`: Claude Code, Claude Desktop, Codex and Grok Build rows plus the note text are present, and there is no Gemini row.
- `port input disabled while running`.

- [ ] **Step 2: Run, expect failure**

Run: `pnpm vitest run tests/components/HeadroomPage.test.tsx`. Expected: FAIL.

- [ ] **Step 3: Implement** the api, hooks, page, navigation, App route, sidebar item and i18n.

- [ ] **Step 4: Run the frontend checks**

Run: `pnpm typecheck && pnpm test:unit && pnpm format:check`. Expected: PASS. Update Sidebar snapshots only for the added item, and review the diff.

- [ ] **Step 5: Commit**

`git commit -am "feat(ui): Headroom page and sidebar entry"`

---

### Task 10: Release pipeline for the fork (Linux + Windows, no macOS)

The goal: pushing a tag `v<version>` to `m3hdi-i/cc-switch-enhanced` builds `.deb`, `.rpm`, `.AppImage` (x86_64 + arm64), and Windows `.msi` and portable `.zip` (x86_64 + arm64), and publishes them as a GitHub Release. The user decided that no macOS build is needed. GitHub Actions can't run locally, so this task is verified by static checks. The user's first real run is a manual "Run workflow" dry run, which never publishes.

**Files:**
- Modify: `.github/workflows/release.yml`
- Delete: `.github/workflows/sync-r2.yml` (it uploads to upstream's Cloudflare R2 storage with upstream's secrets)
- Delete: `.github/workflows/schema-version.yml` (it auto-closes outside PRs that change upstream's `SCHEMA_VERSION`; not relevant to the fork)
- Modify: `README.md` (new section "Building releases")

**Interfaces:**
- Consumes: the product name and repo from Global Constraints; `UPDATER_ENABLED` (Task 2).
- Produces: the release asset names `CC-Switch-Enhanced-<tag>-Linux-<arch>.{AppImage,deb,rpm}`, `CC-Switch-Enhanced-<tag>-Windows[-arm64].msi` and `CC-Switch-Enhanced-<tag>-Windows[-arm64]-Portable.zip`. The portable folder is `CC-Switch-Enhanced-Portable`.

- [ ] **Step 1: Remove macOS from `release.yml`**
  - Delete the `macos-binary` and `macos-release` jobs and every step that exists only for them (the Apple keychain, codesign and notarization steps, `lipo`, the macOS `.tar.gz`/`.zip`/`.dmg` asset steps).
  - `publish-release`: `needs: [release]`.
  - "Generate latest.json": drop the `*.tar.gz` case, the `mac_url`/`mac_sig` variables, `macOS` from the `missing` check, and the `darwin-aarch64`/`darwin-x86_64` keys.
  - Release body: drop the macOS download line.

- [ ] **Step 2: Rename assets and drop upstream branding in `release.yml`**
  - Every `CC-Switch-` asset or folder name becomes `CC-Switch-Enhanced-`. That covers the Windows msi and portable zip, the portable dir, the Linux AppImage/deb/rpm, and the release-body download list.
  - The portable marker comment text becomes `CC Switch Enhanced`.
  - The `latest.json` `case` patterns match on suffixes (`*-Windows.msi`, `*-Linux-x86_64.deb`, …), so they still work. Confirm this.
  - Release body: replace the "Only Official Website … ccswitch.io" line with a line saying this is the CC Switch Enhanced fork, linking to `https://github.com/m3hdi-i/cc-switch-enhanced`, plus a credit line to upstream `https://github.com/farion1231/cc-switch`. Remove any other upstream-only links or sponsor text in the body. Keep the platform download list for Windows and Linux.
  - Run `rg -n 'farion1231|ccswitch\.io|CC-Switch-[0-9$]|macos|darwin|APPLE_' .github/workflows`. Expected: no hits, except a deliberate upstream credit link.

- [ ] **Step 3: Delete `sync-r2.yml` and `schema-version.yml`**

- [ ] **Step 4: Static validation**
  - If `actionlint` is on `PATH`, run `actionlint .github/workflows/*.yml`. Expected: no errors.
  - Otherwise, parse every workflow with the `yaml` or `js-yaml` package already in `node_modules`, e.g. `node -e "require('yaml').parse(require('fs').readFileSync(f,'utf8'))"` for each file. Expected: no exceptions. Then check that every `needs:` entry names a job that still exists.
  - Say in the report which method was used.

- [ ] **Step 5: README "Building releases" section**

  It covers:
  1. Enable Actions on the fork, in the repo's Actions tab.
  2. Create an updater signing key once, locally: `pnpm tauri signer generate -w ~/.tauri/cc-switch-enhanced.key`. Add repo secrets `TAURI_SIGNING_PRIVATE_KEY` (the file's contents) and `TAURI_SIGNING_PRIVATE_KEY_PASSWORD`. The build requires them because `.sig` files are produced for every bundle. Never commit the private key.
  3. Optionally enable in-app updates: put the generated **public** key into `plugins.updater.pubkey` in `src-tauri/tauri.conf.json`, and set `UPDATER_ENABLED = true` in `src-tauri/src/app_update.rs` and `src/lib/updater.ts`.
  4. Per release:
     - bump `version` in `package.json`, `src-tauri/Cargo.toml` and `src-tauri/tauri.conf.json`;
     - add `src/whats-new/<version>.json` (see `src/whats-new/README.md`; `"items": []` skips the popup);
     - commit, then `git tag v<version> && git push origin v<version>`.
  5. Dry run: Actions → Release → "Run workflow" on a branch. It builds everything and uploads the workflow artifacts, but never publishes a release.
  6. The workflow uses the GitHub environment `release`. GitHub creates it on first use; it can be configured to require approval.

- [ ] **Step 6: Commit**

`git rm .github/workflows/sync-r2.yml .github/workflows/schema-version.yml && git commit -am "ci(release): Linux+Windows release for CC Switch Enhanced, drop macOS and upstream R2 sync"`

---

### Task 11: Whole-branch verification

**Files:** none new (fixes only).

- [ ] **Step 1: Run every check**

Run: `cd src-tauri && cargo fmt --check && cargo clippy --all-targets -- -D warnings && cargo test && cd .. && pnpm typecheck && pnpm test:unit && pnpm format:check`. Expected: all PASS.

- [ ] **Step 2: Build the app once**

Run: `pnpm tauri build --debug` (or `pnpm tauri dev` for a smoke run). Expected: the app opens titled "CC Switch Enhanced" with data in `~/.cc-switch-enhanced`. The Headroom page shows version 0.45.0, Start/Stop works on 8787, and the status returns to Stopped after Stop.

- [ ] **Step 3: Smoke-test compression end to end with a mock upstream (Codex and Grok Build first)**

Start Headroom from the page. Set Codex and Grok Build to Routing mode, each with a provider pointing at a local mock upstream that records the bodies it receives. Each turn is sent as Responses requests: two turns, the second resending the first plus a new `function_call` and a big `function_call_output`.

1. **Codex:** send two turns through `127.0.0.1:15731/v1/responses`, using the `testdata/responses_body_sample.json` shape. Check that:
   - the proxy log shows `[Headroom] … tokens X->Y` with Y < X;
   - the mock upstream saw `reasoning.encrypted_content`, every `call_id` and `instructions` byte-identical to what was sent;
   - turn 2's `input[0..k]` is byte-identical to turn 1's upstream `input[0..k]`;
   - only `function_call_output` text changed.
2. **Grok Build:** repeat the same two turns through `127.0.0.1:15731/grokbuild/v1/responses`, with the same checks.
3. **Codex Stop/Start:** press Stop on the Headroom page, send turn 3, and check that its upstream prefix is still byte-identical to turn 2's.
4. **Claude:** one extra check with a single Anthropic request through `/v1/messages` with a big tool_result tail; the log line shows Y < X.

- [ ] **Step 4: Request the whole-branch review**

Use superpowers:requesting-code-review with the Opus reviewer at medium effort. Address the findings, then re-run Step 1.

- [ ] **Step 5: Commit any fixes**

`git commit -am "fix: address branch review"` (only if there were fixes).

Live testing on real tools and providers is done afterwards with the user, who names the tool/provider pairs. It is not part of this plan.
