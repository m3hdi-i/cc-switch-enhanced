# Headroom 0.45.0 `/v1/compress` contract (recorded 2026-11-27)

Version: `headroom, version 0.45.0` (installed via uv). Probe: `python3 -I scripts/headroom/probe_compress.py --port 18787 --out src-tauri/src/headroom/testdata` against `headroom proxy --host 127.0.0.1 --port 18787`. Fixtures: `src-tauri/src/headroom/testdata/<case>.{request,response}.json`.

## /health shape
`{"service":"headroom-proxy","status":"healthy","ready":true,"version":"0.45.0","timestamp":...,"uptime_seconds":...,"checks":{...},"runtime":{...}}` (`health_ok.json`). Note `checks.kompress` was `degraded`/`warming` right after start while top-level status was already `healthy`; the probe ran in that state. Gate readiness on `status == "healthy"` (and optionally `ready == true`).

## Response shape
`{"messages":[...],"tokens_before","tokens_after","tokens_saved","compression_ratio","transforms_applied":[...],"transforms_summary":{...},"ccr_hashes":[]}`. Default mode is marker-free (`ccr_hashes` empty).

## Case results
| case | compressed | tokens before -> after | frozen prefix identical |
|---|---|---|---|
| anthropic_tail_tool_result (frozen=3) | yes (`router:tool_result:smart_crusher`) | 14952 -> 10509 | yes |
| anthropic_tail_cache_control (frozen=3) | NO (`router:noop`), unchanged | 14952 -> 14952 | yes |
| anthropic_frozen_prefix (frozen=4, msgs 0-3 big) | yes, tail only | 59689 -> 55246 | yes (msgs 0-3 byte-identical) |
| chat_tool_role_a (tool only) | yes | 16314 -> 9166 | n/a (frozen 0) |
| chat_tool_role_b (assistant stub + tool, frozen=1) | yes | 16328 -> 9180 | yes |
| chat_tool_role_c (user text = BIG) | yes | 16314 -> 9166 | n/a |
| chat_user_text_small ("hello") | no, unchanged | 9 -> 9 | n/a |
| responses_slot_compress (variant a, from responses_body_sample output) | yes | 16314 -> 9166 | n/a |
| determinism (case 1 twice) | outputs byte-identical: yes | | |

Core assumption holds: with `frozen_message_count = N` the first N messages come back byte-identical, including when they contain large tool results.

## cache_control
A `tool_result` block carrying `cache_control: {"type":"ephemeral"}` is NOT compressed (noop), as the spec expected. Caller can rely on that, but should not depend on it for the frozen prefix (use frozen_message_count).

## RESPONSES_SLOT_SHAPE (chosen: variant a)
- Call-output slot: `{"role":"tool","tool_call_id":"<call_id>","content":"<output text>"}` — compresses with no assistant stub needed (variant b also works, a is simplest).
- User-text slot: `{"role":"user","content":"<text>"}` — compresses (variant c).
Response messages keep the same `role`/`tool_call_id` keys; read back `messages[i].content`.

## MIN_COMPRESSIBLE_HINT
Roughly 1000 characters (~300 tokens) of structured JSON for a worthwhile gain: 20 log objects (2560 chars) 808 -> 466 tokens; 5 objects (635 chars) 206 -> 194 (6%). Even 127 chars of JSON was rewritten (48 -> 46) but the gain is negligible. Prose is compressed poorly (9000 chars 2258 -> 1953). "hello" is returned unchanged. Use a hint of ~1000 chars; below that, skip the call.

## Surprises
1. Compressed `content` is a JSON-quoted string literal: it begins with a literal `"` and ends with `"`, and newlines are the two-character sequence backslash-n (TOON-style table `"[400]{id:int,...}\n0,INFO,...`). It is not the original JSON text; the consumer should insert it as-is.
2. Sending a raw Responses body (`input`, `instructions`) to `/v1/compress` works (HTTP 200) but the response returns only a chat-shaped `messages` VIEW (`responses_body_via_compress.*.json`): system (instructions), user text, the function_call as `assistant` with `content` = arguments and `tool_call_id`, and `tool` for the output. `input` is not returned; the reasoning item (encrypted_content) is dropped from the view. Hence the pseudo-message approach (variant a per slot) and re-injection by the caller. Transforms listed `router:protected:system_message`, `smart_crusher`.
3. Case 3: only the unfrozen tail block is compressed; frozen blocks still count in tokens_before/after.
4. Health reports `healthy` while kompress is still warming.
