# Headroom 0.45.0 `/v1/compress` contract (recorded 2026-11-27)

Version: `headroom, version 0.45.0` (installed via uv). Probe: `python3 -I scripts/headroom/probe_compress.py --port 18787 --out src-tauri/src/headroom/testdata` against `headroom proxy --host 127.0.0.1 --port 18787`. Fixtures: `src-tauri/src/headroom/testdata/<case>.{request,response}.json`.

## /health shape
`{"service":"headroom-proxy","status":"healthy","ready":true,"version":"0.45.0","timestamp":...,"uptime_seconds":...,"checks":{...},"runtime":{...}}` (`health_ok.json`). Note `checks.kompress` was `degraded`/`warming` right after start while top-level status was already `healthy`; the probe ran in that state. Gate readiness on `status == "healthy"` (and optionally `ready == true`).

## Response shape
`{"messages":[...],"tokens_before","tokens_after","tokens_saved","compression_ratio","transforms_applied":[...],"transforms_summary":{...},"ccr_hashes":[]}`. Default mode is marker-free (`ccr_hashes` empty).

## Case results (re-run after tidy; tokens differ from the first run because the tokenizer/kompress had finished warming)
| case | compressed | tokens before -> after | frozen prefix identical |
|---|---|---|---|
| anthropic_tail_tool_result (frozen=3) | yes (`router:tool_result:smart_crusher`) | 20037 -> 13652 | yes |
| anthropic_tail_cache_control (frozen=3) | NO (`router:noop`), unchanged | 20037 -> 20037 | yes |
| anthropic_frozen_prefix (7 msgs, frozen=4) | yes, msgs 4 and 6 only | 60064 -> 47294 | yes (msgs 0-3 byte-identical, incl. big tool_result at idx 2) |
| anthropic_frozen_prefix_control (same body, frozen=0) | yes, msgs 2, 4 and 6 | 60064 -> 40909 | n/a: msg 2 IS compressed, proving frozen_message_count is what protects it |
| chat_tool_role_{a,b,c}: a tool only / b stub+tool frozen=1 / c user text | all yes | a 20011 -> 13626; b 20023 -> 13638; c 20008 -> 13623 | b: yes |
| chat_user_text_small ("hello") | no, unchanged | 8 -> 8 | n/a |
| responses_slot_compress (variant a, output of responses_body_sample) | yes | 20011 -> 13626 | n/a |
| responses_body_via_compress (raw Responses body) | HTTP 200, roles system/user/assistant/tool | see fixture | n/a |
| determinism | byte-identical: yes. Run 1 = `anthropic_tail_tool_result.response.json`, run 2 = `determinism.response2.json` | | |

anthropic_frozen_prefix layout: 0 user text, 1 assistant tool_use1, 2 user tool_result1 (BIG), 3 assistant tool_use2, 4 user tool_result2 (BIG), 5 assistant tool_use3, 6 user tool_result3 (BIG). frozen_message_count stays 4 (messages 0-3). A big tool_result cannot sit at index 3 (assistant role), so the frozen big one is index 2.

Core assumption holds: with `frozen_message_count = N` the first N messages come back byte-identical, including when they contain large tool results.

## cache_control
A `tool_result` block carrying `cache_control: {"type":"ephemeral"}` is NOT compressed (noop), as the spec expected. Caller can rely on that, but should not depend on it for the frozen prefix (use frozen_message_count).

## RESPONSES_SLOT_SHAPE (chosen: variant a)
- Call-output slot: `{"role":"tool","tool_call_id":"<call_id>","content":"<output text>"}` — compresses with no assistant stub needed (variant b also works, a is simplest).
- User-text slot: `{"role":"user","content":"<text>"}` — compresses (variant c).
Response messages keep the same `role`/`tool_call_id` keys; read back `messages[i].content`.

## MIN_COMPRESSIBLE_HINT
Roughly 1000 characters (~300 tokens) of structured JSON for a worthwhile gain: 20 log objects (2560 chars) 1009 -> 704 tokens; 5 objects (635 chars) 259 -> 220 (15%). 127 chars of JSON was rewritten (59 -> 52) but the gain is negligible. Prose compresses poorly (9000 chars 2009 -> 1703). Reproduced by the `size_*` cases in the probe. "hello" is returned unchanged. Use a hint of ~1000 chars; below that, skip the call.

## Surprises
1. Compressed `content` is a JSON-quoted string literal: it begins with a literal `"` and ends with `"`, and newlines are the two-character sequence backslash-n (TOON-style table `"[400]{id:int,...}\n0,INFO,...`). It is not the original JSON text; the consumer should insert it as-is.
2. Sending a raw Responses body (`input`, `instructions`) to `/v1/compress` works (HTTP 200) but the response returns only a chat-shaped `messages` VIEW (`responses_body_via_compress.*.json`, now a probe case): system (instructions), user text, the function_call as `assistant` with `content` = arguments and `tool_call_id`, and `tool` for the output. `input` is not returned; the reasoning item (encrypted_content) is dropped from the view. Hence the pseudo-message approach (variant a per slot) and re-injection by the caller. Transforms listed `router:protected:system_message`, `smart_crusher`.
3. Case 3: only the unfrozen tail block is compressed; frozen blocks still count in tokens_before/after.
4. Health reports `healthy` while kompress is still warming.
