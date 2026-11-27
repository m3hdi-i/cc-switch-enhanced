# CC Switch Enhanced — Headroom Sidecar Design

Date: 2026-11-27
Status: Approved

## 1. Intent

Fork cc-switch into a separately named app, **CC Switch Enhanced**, and add
[Headroom](https://github.com/headroomlabs-ai/headroom) as an optional
compression step inside cc-switch's local routing proxy.

**Why:** a lower bill. Headroom compresses tool outputs, logs and file reads
before they reach the provider, so input tokens go down.

**The overriding rule:** compression must never break the provider's prompt
cache. A cache bust re-bills the whole conversation at cache-write price
(about 12.5× cache-read on Anthropic), which can wipe out the savings of many
turns. When the two conflict, cache safety wins over compression savings,
every time.

## 2. Goals, non-goals, anti-goals

**Goals**
- The app ships as "CC Switch Enhanced" and is clearly not the official CC Switch.
- Headroom can be started and stopped from a new Headroom page opened from the
  bottom-left menu of the sidebar.
- Headroom never starts on app launch. It runs only after the user presses Start.
- The page detects and shows the installed `headroom` version.
- Requests from the 4 supported tools that pass through the routing proxy are
  compressed while Headroom is running.
- Earlier messages are always forwarded byte-identical to what was sent before,
  whether Headroom is running, stopped, restarted, upgraded or crashed, and
  across app restarts.

**Supported tools (4):** Claude Code, Claude Desktop, Codex, Grok Build. They
are supported only when that tool is in Routing (or Stack) mode, because only
then does its traffic pass through the proxy. All providers behind those tools
are covered, because compression happens on the client-format body before
provider conversion.

**Non-goals**
- Bundling Headroom. The app uses the `headroom` binary already installed on
  the system.
- Gemini CLI (user's decision: 4 tools for now). Gemini requests pass through
  untouched, and the GUI says so.
  - Headroom 0.44 did not accept Gemini's `contents`.
  - 0.45 adds a "native view" for it (`gateway_native.py`). Like Responses,
    that view returns pseudo-messages in stateless mode.
  - So a later follow-up could add Gemini with the same own-slot-view approach
    used for Responses (§5.4).
- The other 13 tools (OpenCode, OpenClaw, Hermes, Pi, …) have no proxy path in
  cc-switch and are out of scope.
- CCR, Headroom's reversible "retrieve the original" tool. It would need cc-switch to
  inject a tool and intercept the model's tool calls in streams. We use
  Headroom's default marker-free mode.
- Headroom's own proxy mode (chaining `tool → cc-switch → headroom → provider`).
- Headroom's session mode (`config.session_id`); see Approaches.

**Anti-goals** (failure even if it "works")
- Any cache bust caused by us: an earlier message forwarded differently from how it
  was forwarded before.
- A request failing, or the conversation getting corrupted, because Headroom
  is missing, slow, crashed or returned something odd. Compression is an
  optimisation: every Headroom problem must fall back to forwarding without
  compression (fail open).
- Touching protocol-sensitive content: thinking blocks and their signatures,
  `reasoning.encrypted_content`, tool definitions, `system`/`instructions`,
  `tool_use`/`call_id` pairing.

## 3. Constraints

- Tauri 2 + Rust backend (`src-tauri`), React 18 + TypeScript frontend (`src`).
  Follow existing patterns. The closest model is the privacy filter
  (`src-tauri/src/proxy/privacy_filter/`, config `PrivacyFilterConfig` in
  `proxy/types.rs`, UI `src/components/settings/PrivacyFilterConfigPanel.tsx`).
- Upstream (`farion1231/cc-switch`) moves fast. Keep the new code in new
  modules with small, well-marked hook points in existing files, so upstream
  merges stay cheap.
- Headroom version on the dev machine: **0.45.0** at `~/.local/bin/headroom`
  (installed via `uv tool`). The `/v1/compress` contract below was read from
  its installed source (`headroom/proxy/handlers/openai.py::handle_compress`,
  `headroom/proxy/gateway_responses.py`).
- Process: coder subagents run on **Sonnet, medium effort**; reviewer
  subagents run on **Opus, medium effort**.
- Work happens on a feature branch. The local clone is shallow (`--depth 1`):
  unshallow it and add `upstream` before relying on history.

## 4. Approaches considered

**A. Headroom keeps the replay state (session mode).** cc-switch sends the raw
conversation plus `config.session_id`, and Headroom replays the bytes it returned
before.
- Least code.
- State lives in Headroom's memory, so it is lost on Stop/Start, crash or upgrade,
  and after 65 minutes idle. Each of those means a cache bust.
- Claude Code subagents share one session header. Headroom's source warns that this
  blends separate conversations into one replay state.
- Several of the 4 tools send no session id, and cc-switch then generates a new one
  per request, so nothing would ever replay.
- **Rejected:** it breaks the cache in ordinary use.

**B. cc-switch keeps the replay state (replay ledger). CHOSEN.** cc-switch
records, in its own SQLite database, exactly which bytes it forwarded for each
message, keyed by a content hash of the conversation up to that message. On every
request it swaps in the recorded bytes for every message it has seen before, and
asks Headroom to compress only the new tail, using stateless `/v1/compress` with
`config.frozen_message_count`.
- Survives Headroom and app restarts, and needs no session id.
- Subagents stay separate automatically.
- Keeps replaying after Stop, so stopping does not bust.
- Costs one new Rust module and one table.

**C. A + B together.** Adds complexity with no safety beyond B. Rejected.

The user picked **B**.

## 5. Design

### 5.1 Rebrand ("CC Switch Enhanced")

- Rename user-visible text: `productName` in `src-tauri/tauri.conf.json`, the
  window title, tray text, about dialog, and i18n strings that name the
  product. Update README(s) with a short fork notice that links to upstream, and
  credit Headroom.
- New bundle `identifier` (e.g. `io.github.m3hdi-i.ccswitch-enhanced`), so it
  installs side by side with the official app at OS level.
- **Updater:** the config currently points at `farion1231/cc-switch` releases
  and upstream's public key. Point the endpoint at
  `m3hdi-i/cc-switch-enhanced` releases. Leave the updater **disabled** until
  the user generates their own signing key pair, because the private key is the
  user's secret and must never be committed. Document how to turn it on.
- **Builder's call:** crate and binary names (`cc-switch`, `cc_switch_lib`) and
  internal identifiers stay as they are, to keep upstream merges cheap.
- **Separate data directory (user's decision):** `~/.cc-switch-enhanced` instead
  of `~/.cc-switch` (`config.rs:~319`). The builder must also find every other
  hard-coded `.cc-switch` path, Rust and TypeScript, and every place that
  derives paths from it (logs, backups, skills/MCP caches), and redirect them.
  - The official app and the fork never share a database, settings or ledger.
- **Import (my call):** on first launch, if `~/.cc-switch-enhanced` doesn't exist
  and `~/.cc-switch` does, offer a one-time **Import from CC Switch**. It copies,
  never moves, the official app's database and settings, and is skippable. It is
  done by copying the files before the database opens, so upstream's own
  migrations bring an older schema up to date.
- **Separate default ports (my call):** the fork's local proxy defaults to a
  different port from upstream's `15721` (e.g. `15731`), so both apps can be
  running at once. An imported config that still says `15721` is changed to
  the fork's default during import.
- **Separate deep-link scheme (my call):** `ccswitch-enhanced://` instead of
  `ccswitch://`, so the OS doesn't have two apps claiming the same scheme.
- **What "side by side" can't solve:** both apps write the same tool config
  files (`~/.claude/settings.json`, `~/.codex/…`). Two apps managing the same
  tool will overwrite each other. The README says to manage each tool from one
  app only.
- License: keep upstream MIT `LICENSE`. Headroom is only invoked as an external
  program, not redistributed, so no Apache-2.0 files are needed. Credit it in
  the README.

### 5.2 Headroom process manager (Rust, new module e.g. `src-tauri/src/headroom/`)

- **Detect:**
  1. Find `headroom` using this order: custom path from settings (optional), then
     `PATH`, then common install locations (`~/.local/bin`,
     `~/.local/share/uv/tools/headroom-ai/bin`, pipx/Homebrew locations, Windows
     `%APPDATA%\Python\Scripts` and the `uv` tool dir). Desktop-launched GUI apps
     often do not inherit the shell `PATH`, so the fixed locations matter.
  2. Run `headroom --version`, which prints `headroom, version 0.45.0`, and parse it.
  3. Re-detect when the Headroom page opens and on a Refresh button.
- **Start (user action only):** spawn `headroom proxy --host 127.0.0.1 --port <port>`
  as a child process. Default port: **8787**, Headroom's own default (user's
  decision), editable on the page. If a Headroom the user started themselves
  is already on 8787, the "Already running" rule below applies: the app uses it
  and doesn't start a second one. Env:
  - leave Headroom defaults alone (the `coding` savings profile);
  - do not set `HEADROOM_PROXY_TOKEN` (loopback only);
  - pass `HEADROOM_TELEMETRY` only if the stats need it.

  Wait until `GET /health` reports healthy before showing "Running". It always
  returns HTTP 200, so read the `status` field, not the status code. The first
  start can be slow while ML models load: show "Starting…" with a generous
  timeout, and an error with the last stderr lines if it fails.
- **Already running:** if the chosen port already answers Headroom's `/health`,
  show "Running (external)" and use it. Stop is disabled for a process we did
  not start.
- **Stop:** terminate the child, and kill it if it does not exit within a few
  seconds. Also stop it when the app exits. No auto-restart. If the child dies
  on its own, show "Stopped (crashed)" with the last stderr lines.
- **State:** expose `Not installed / Stopped / Starting / Running / Running
  (external) / Error` to the frontend via Tauri commands and events. "Running"
  is never persisted across app launches, because Headroom never auto-starts.

### 5.3 Where compression hooks into the proxy

- **Wire formats in use:**

  | Tool | Format |
  |---|---|
  | Claude Code, Claude Desktop | Anthropic Messages (`/v1/messages`) |
  | Codex | Responses (`/v1/responses`); Chat Completions on its `/chat/completions` route (`handlers.rs:1091-1116`) |
  | Grok Build | Responses (`/grokbuild/v1/responses`, `server.rs:368`, `handlers.rs:1198-1211`) |

- **Hook point: once per incoming request, before the provider/failover loop.**
  - `RequestForwarder::forward` runs once per attempt, and rectifier retries
    call it again with rewritten bodies. The Headroom step must therefore run
    in the caller, before the loop.
  - The step works on the client-format body.
  - Run the privacy filter's `client` pass immediately before it, so secrets
    are redacted before anything is stored or compressed. The filter is
    idempotent, so the existing per-attempt `client` pass can stay.
  - Every attempt, failover target and rectifier retry starts from the same
    compressed client body.
  - Per-provider transforms (model mapping, Claude Desktop normalisation,
    Bedrock optimiser and cache injector, format conversion, rectifiers) then
    run as today.
  - The builder must confirm that any transform that used to run *before* the
    old hook point (`forwarder.rs:~1642`) and now runs after the Headroom step
    is a deterministic function of the body. Any transform that is
    deterministic (all of them are expected to be) cannot cause a bust.
- **What the ledger records:** the client-format bytes produced by this step,
  before any rectifier runs. Next turn they are replayed, and the same
  deterministic per-provider transforms and rectifiers run on them again, so
  the upstream bytes repeat.
  - Recording before the upstream call succeeds is safe. If the provider never
    received the bytes, it has no cache for them to bust.
- **Applies only to these apps:** `Claude`, `ClaudeDesktop`, `Codex`, `GrokBuild`.
- **Applies only to these request kinds:** Anthropic Messages, Chat
  Completions, and Responses.
- **Skip:** Gemini routes, `/v1/responses/compact`, token counting, models,
  images and search endpoints.
- **Builder's call:** whether the step is a forwarder builder field like
  `privacy_filter(...)`, or a shared handle read from app state.

### 5.4 Replay ledger (the cache-safety core)

**Unit:**
- Anthropic and Chat bodies: one element of `messages`.
- Responses bodies: one element of `input`.
- `system` / `instructions` / `tools` are never touched or recorded.

**Identity:** a hash chain over the conversation,
`h_0 = H(app_type ‖ wire_format)` and `h_i = H(h_{i-1} ‖ canonical(message_i))`.
- `canonical(...)` is canonical JSON of the message as the client sent it
  (after the privacy filter) with every `cache_control` field removed. Claude
  Code moves its cache breakpoint each turn, and that must not change identity.
  Reuse `proxy/json_canonical.rs` if it fits.
- A collision-resistant hash (SHA-256).

**Record:** `h_i → forwarded_i`, where `forwarded_i` is the exact JSON of
message *i* as cc-switch sent it upstream, compressed or not, without
`cache_control`.
- Stored in a new table in the existing database (`~/.cc-switch/cc-switch.db`).
- Insert with first-writer-wins (`INSERT OR IGNORE`). Once a hash has a value,
  it never changes.

**Per request:**
1. Compute `h_1..h_n`. Find `k`, the length of the longest prefix whose hashes
   are all in the ledger.
2. Choose the frozen boundary: **`f = max(k, a)`**, where `a` is the index just
   after the last assistant message (Responses: the last model-output item:
   `message` with role assistant, `function_call`, `custom_tool_call`,
   `reasoning`, …), or 0 if there is none.
   - Only messages after the model's latest output are ever compressed.
   - This covers turns the ledger never saw because they went out uncompressed:
     the tool in direct mode for a while, the official CC Switch used in
     between, a mid-chain eviction, a crash between forwarding and recording,
     or Headroom started mid-conversation. The provider may have cached those
     turns, so they are frozen as sent.
   - It also guarantees the model's own previous output (including tool-call
     arguments, patches and scripts) is never rewritten.
   - On a normal turn the new tail already starts after the last assistant
     message, so this costs no savings.
3. Build the outgoing list: messages `[0, k)` replaced by their recorded
   `forwarded` bytes, `[k, n)` as sent. **Strip every `cache_control` from the
   list.** In stateless mode, Headroom refuses to compress any block that carries
   `cache_control` (`content_router.py:~8018`). Claude Code marks its newest
   tool_result every turn, so leaving the markers on would skip exactly the
   biggest fresh output. Stripping is safe because the ledger provides the
   replay guarantee that Headroom's rule exists to protect.
4. **If Headroom is Running:** compress the tail `[f, n)` (see the per-format
   rules below), then validate. Any failed check fails open: forward step 3's
   list with `[f, n)` uncompressed.

   **Validation:**
   - same message or slot count;
   - messages `[0, f)` byte-identical to what we sent;
   - every thinking/redacted-thinking block, signature,
     `reasoning`/`encrypted_content` item, tool-use id, `call_id`, `system` and
     `instructions` unchanged;
   - the response is not marked `compression_skipped`.

   **Timeout:** short enough not to stall the agent loop (builder's call;
   suggested 10 s with a cold-start allowance). On timeout, fail open.
5. **If Headroom is not Running** (stopped, crashed, not installed): steps 1–3
   still run for conversations already in the ledger (`k > 0`), so earlier
   compressed bytes keep being replayed. No compression call is made.
6. **Put the cache markers back last:** copy `cache_control` from the client's
   current message *i* onto outgoing message *i*, at the same content-block
   position. If compression changed the block layout, put it on the last
   block. This needs a dedicated test.
7. Record `h_i → forwarded_i` (without `cache_control`) for every `i ≥ k`.

**Per-format compression of the tail:**
- **Anthropic Messages / Chat Completions:** send `POST /v1/compress` with the full
  outgoing `messages` list (so Headroom has cross-message context for
  dedup), the request's `model`, and `config.frozen_message_count = f`. Use the
  default marker-free mode. Do not set `session_id`.
- **Responses (Codex, Grok Build):** Headroom's own Responses support returns
  chat-shaped pseudo-messages, not `input` items (`openai.py:~11250, ~11767`),
  and its slot rules may change between Headroom versions. So **cc-switch
  builds its own view and does not depend on Headroom's Responses code**:
  - Build one plain chat message per compressible text slot, from the tail
    items only. The slots are `*_call_output` items (`function_call_output`,
    `custom_tool_call_output`, `local_shell_call_output`,
    `apply_patch_call_output`) and user `input_text` parts. One slot is one
    message, and slots are never merged.
  - Send those as a normal `messages` body with `frozen_message_count = 0`.
  - Put the results back into the same slots by position. A count mismatch
    fails open.
  - Everything else (reasoning, model output, call items, `instructions`) is
    never sent and never changes.
  - This ties nothing to Headroom's version. It gives up cross-message dedup
    context, for Responses only.
  - The builder must check against the real Headroom 0.45 how to shape
    the pseudo-messages (e.g. role `tool` vs `user`) so the content router
    actually compresses them. This is the first task of the plan, before the
    Rust code is written.

**When the ledger is active:** while Headroom is Running (all conversations), and
for any conversation already in the ledger (`k > 0`) whether or not Headroom is
running. Traffic that never touched Headroom is not recorded.

**Storage location:** a **separate SQLite file** (e.g.
`<data dir>/headroom-ledger.db`), not a table in `cc-switch.db`.
- No `SCHEMA_VERSION` bump. Bumping it (`database/mod.rs:58`) would make the
  official app refuse a shared database, and would collide with upstream's next
  migration.
- No growth in the main database.
- Exclude the ledger from backups and WebDAV/S3 export
  (`database/backup.rs:~146,158`). It holds conversation content and is
  disposable: losing it only means older history gets frozen raw.

**Pruning:** delete entries not used for **48 hours**. That is longer than any
provider cache TTL: Anthropic is 1 h at most; OpenAI extended retention is up
to 24 h. Also cap total size (builder's call, e.g. 256 MB, evicting least
recently used first). An entry pruned after the provider's cache has expired
cannot cause a bust.

**Concurrency:** parallel requests (subagents, retries) may race on the same
new tail. Use first-writer-wins. After compressing, if a hash already has a
value, use the recorded value instead of the new one.

### 5.5 GUI

**Sidebar:** add a **Headroom** item in the bottom-left group, next to Apps
and Settings (`src/components/shell/Sidebar.tsx`, the compact row at the
bottom). Show a small dot when Headroom is running. The builder may rearrange
that row if three compact items don't fit at the expanded width.

**Headroom page:**

```
Headroom                                        [ Refresh ]
───────────────────────────────────────────────────────────
Status      ● Running  (pid 41823, port 8787)    [ Stop ]
Version     0.45.0   (/home/…/.local/bin/headroom)
Binary      Auto-detect ▾   [ Choose… ]
Port        8787

Applies to (Routing or Stack mode only):
  Claude Code      ✓ routing      Codex        ✓ routing
  Claude Desktop   – direct mode  Grok Build   – direct mode
  Gemini CLI and other tools are not supported by Headroom.

This run:  412 requests · 1.8M tokens saved (31%) · 0 fail-opens
```

- **Not installed:** show the install command
  (`uv tool install "headroom-ai[proxy]"`) and a link to Headroom's docs.
- The per-tool rows reflect each tool's current mode, and explain that direct
  mode bypasses Headroom.
- **Stats:** in-memory counters for the current run (requests compressed,
  tokens before/after from `/v1/compress` responses, fail-opens with reasons,
  replays). Plus one `log::info!` line per request with
  `tokens_before → tokens_after, frozen=f, replayed=k`. These logs and cc-switch's
  existing usage records (which include cache-read tokens) are what the testing
  phase uses to confirm savings and no cache busts.
- **i18n:** add keys for English and Simplified Chinese. Other locales fall back
  to English (builder's call).

### 5.6 Settings persisted

A `HeadroomConfig` stored like the other proxy configs in the settings table:
- `binaryPath`: optional override;
- `port`;
- no "auto-start" field.

## 6. Testing

**Automated (part of implementation):**
- **Ledger unit tests:**
  - hash-chain stability;
  - `cache_control` moves between turns without changing identity;
  - markers re-applied correctly;
  - multi-turn replay is byte-identical;
  - Stop then Start keeps the prefix identical;
  - starting mid-session freezes the existing history;
  - two subagent conversations stay separate;
  - pruning;
  - first-writer-wins under concurrency.
- **Forwarder tests with a mock Headroom HTTP server:**
  - compression applied;
  - fail-open on timeout, 5xx, malformed response, changed frozen prefix,
    altered signature or `call_id`;
  - no call for skipped apps and routes;
  - compression runs once across failover attempts.
- Per format: Anthropic, Chat, Responses (with reasoning items and the slot
  accounting).
- The `f = max(k, a)` freeze: a turn missing from the ledger (sent while
  Headroom was not involved) is never rewritten.
- The newest marked tool_result gets compressed, and its marker is put back.
- Retries and failover reuse the compressed body and never call Headroom twice.
- **Process manager:** version parsing, the detection order, external-instance
  handling.
- Run the full existing test suite (Rust and Vitest) green.

**Manual / live (after implementation, directed by the user):** the user will
name the tools and providers to test. The checks are: compression ratio, and
cache-read tokens per turn with Headroom running vs. not running across a long
session, including Stop/Start mid-session and app restart mid-session.

## 7. Decisions log

- Approach B (cc-switch-owned replay ledger). User's choice.
- Lower bill is the goal, and cache safety comes before savings. User's choice.
- 4 tools supported (Gemini CLI excluded); the GUI says so. User's choice.
- Manual Start/Stop, never on app launch. User's choice.
- Separate data directory `~/.cc-switch-enhanced`. User's choice.
- Headroom port defaults to 8787. User's choice.
- Design approved by the user on 2026-11-27.

## 8. Left to the builder

- Module layout, names, and the Tauri command and event names.
- Exact timeouts, size caps, and the default port number.
- Sidebar row arrangement.
- How stats are aggregated.
- The pseudo-message shape for Responses slots, settled by the first
  verification task against real Headroom.
