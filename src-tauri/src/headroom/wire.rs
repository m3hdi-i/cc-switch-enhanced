//! Wire-format helpers for the Headroom integration: format detection, item
//! access, the conversation chain hash, `cache_control` handling and the
//! invariants a compressed tail must satisfy. Pure functions, no I/O.

use super::ledger::ChainHash;
use crate::app_config::AppType;
use serde_json::Value;
use sha2::{Digest, Sha256};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WireFormat {
    Anthropic,
    Chat,
    Responses,
}

impl WireFormat {
    fn tag(self) -> &'static str {
        match self {
            WireFormat::Anthropic => "anthropic",
            WireFormat::Chat => "chat",
            WireFormat::Responses => "responses",
        }
    }
}

/// Detect the generation wire format for `app` + `endpoint` (query ignored).
/// Non-generation endpoints (`count_tokens`, `responses/compact`, ...) give `None`.
pub fn detect(app: &AppType, endpoint: &str) -> Option<WireFormat> {
    let path = endpoint.split('?').next().unwrap_or(endpoint);
    match app {
        AppType::Claude | AppType::ClaudeDesktop if path.ends_with("/messages") => {
            Some(WireFormat::Anthropic)
        }
        AppType::Codex if path.ends_with("/chat/completions") => Some(WireFormat::Chat),
        AppType::Codex | AppType::GrokBuild if path.ends_with("/responses") => {
            Some(WireFormat::Responses)
        }
        _ => None,
    }
}

fn items_key(format: WireFormat) -> &'static str {
    match format {
        WireFormat::Anthropic | WireFormat::Chat => "messages",
        WireFormat::Responses => "input",
    }
}

pub fn items(format: WireFormat, body: &Value) -> Option<&Vec<Value>> {
    body.get(items_key(format))?.as_array()
}

pub fn set_items(format: WireFormat, body: &mut Value, items: Vec<Value>) {
    if let Some(obj) = body.as_object_mut() {
        obj.insert(items_key(format).to_string(), Value::Array(items));
    }
}

pub fn is_model_output(format: WireFormat, item: &Value) -> bool {
    let role = item.get("role").and_then(Value::as_str);
    match format {
        WireFormat::Anthropic | WireFormat::Chat => role == Some("assistant"),
        WireFormat::Responses => {
            let ty = item.get("type").and_then(Value::as_str).unwrap_or("");
            let client = ty.ends_with("_call_output")
                || matches!(role, Some("user" | "developer" | "system"));
            !client
        }
    }
}

/// Index after the last model-output item, or 0 if there is none.
pub fn last_model_output_end(format: WireFormat, items: &[Value]) -> usize {
    items
        .iter()
        .rposition(|i| is_model_output(format, i))
        .map_or(0, |p| p + 1)
}

/// Deep copy with every `cache_control` key removed at any depth.
pub fn strip_cache_control(item: &Value) -> Value {
    match item {
        Value::Object(m) => Value::Object(
            m.iter()
                .filter(|(k, _)| k.as_str() != "cache_control")
                .map(|(k, v)| (k.clone(), strip_cache_control(v)))
                .collect(),
        ),
        Value::Array(a) => Value::Array(a.iter().map(strip_cache_control).collect()),
        other => other.clone(),
    }
}

/// Running hash over the conversation, ignoring `cache_control`.
pub fn chain_hashes(app: &AppType, format: WireFormat, items: &[Value]) -> Vec<ChainHash> {
    let mut h = Sha256::new();
    h.update(app.as_str().as_bytes());
    h.update([0u8]);
    h.update(format.tag().as_bytes());
    let mut prev: ChainHash = h.finalize().into();
    items
        .iter()
        .map(|item| {
            let mut h = Sha256::new();
            h.update(prev);
            h.update(
                crate::proxy::json_canonical::canonical_json_string(&strip_cache_control(item))
                    .as_bytes(),
            );
            prev = h.finalize().into();
            prev
        })
        .collect()
}

/// Re-place the client's `cache_control` markers onto our outgoing item.
pub fn reapply_cache_control(out: &mut Value, client: &Value) {
    if let (Some(marker), Some(o)) = (client.get("cache_control"), out.as_object_mut()) {
        o.insert("cache_control".to_string(), marker.clone());
    }
    let Some(client_blocks) = client.get("content").and_then(Value::as_array) else {
        return;
    };
    for (j, block) in client_blocks.iter().enumerate() {
        let Some(marker) = block.get("cache_control") else {
            continue;
        };
        // Convert string content to blocks only when a marker must be placed.
        if let Some(text) = out
            .get("content")
            .and_then(Value::as_str)
            .map(str::to_owned)
        {
            out["content"] = serde_json::json!([{"type": "text", "text": text}]);
        }
        let Some(blocks) = out.get_mut("content").and_then(Value::as_array_mut) else {
            continue;
        };
        let idx = if blocks.get(j).is_some_and(Value::is_object) {
            Some(j)
        } else {
            blocks.iter().rposition(Value::is_object)
        };
        if let Some(i) = idx {
            blocks[i]["cache_control"] = marker.clone();
        }
    }
}

fn block_types(item: &Value) -> Vec<&str> {
    item.get("content")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .map(|b| b.get("type").and_then(Value::as_str).unwrap_or(""))
                .collect()
        })
        .unwrap_or_default()
}

/// Check that the compressed tail kept everything the provider validates.
pub fn tail_invariants_hold(
    format: WireFormat,
    sent: &[Value],
    returned: &[Value],
) -> Result<(), &'static str> {
    if sent.len() != returned.len() {
        return Err("count");
    }
    for (s, r) in sent.iter().zip(returned) {
        if s.get("role") != r.get("role") {
            return Err("role");
        }
        match format {
            WireFormat::Anthropic => {
                if block_types(s) != block_types(r) {
                    return Err("protected_block");
                }
                let empty = Vec::new();
                let sb = s.get("content").and_then(Value::as_array).unwrap_or(&empty);
                let rb = r.get("content").and_then(Value::as_array).unwrap_or(&empty);
                for (a, b) in sb.iter().zip(rb) {
                    let differs = match a.get("type").and_then(Value::as_str) {
                        Some("thinking" | "redacted_thinking" | "tool_use") => {
                            serde_json::to_string(a).ok() != serde_json::to_string(b).ok()
                        }
                        _ => false,
                    };
                    if differs {
                        return Err("protected_block");
                    }
                    if a.get("type").and_then(Value::as_str) == Some("tool_result")
                        && a.get("tool_use_id") != b.get("tool_use_id")
                    {
                        return Err("tool_use_id");
                    }
                }
            }
            WireFormat::Chat => {
                if s.get("tool_call_id") != r.get("tool_call_id")
                    || s.get("tool_calls") != r.get("tool_calls")
                {
                    return Err("tool_call");
                }
            }
            WireFormat::Responses => {}
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn user(text: &str) -> Value {
        json!({"role":"user","content":[{"type":"text","text":text,"cache_control":{"type":"ephemeral"}}]})
    }

    #[test]
    fn detect_matrix() {
        use AppType::*;
        assert_eq!(
            detect(&Claude, "/v1/messages?beta=true"),
            Some(WireFormat::Anthropic)
        );
        assert_eq!(detect(&Claude, "/v1/messages/count_tokens"), None);
        assert_eq!(
            detect(&ClaudeDesktop, "/v1/messages"),
            Some(WireFormat::Anthropic)
        );
        assert_eq!(detect(&Codex, "/v1/responses"), Some(WireFormat::Responses));
        assert_eq!(detect(&Codex, "/v1/responses/compact"), None);
        assert_eq!(detect(&Codex, "/chat/completions"), Some(WireFormat::Chat));
        assert_eq!(
            detect(&GrokBuild, "/grokbuild/v1/responses"),
            Some(WireFormat::Responses)
        );
        assert_eq!(detect(&Gemini, "/v1beta/models/x:generateContent"), None);
        assert_eq!(detect(&OpenCode, "/v1/messages"), None);
        assert_eq!(detect(&Claude, "/v1/messages/count_tokens?x=1"), None);
    }

    #[test]
    fn hash_ignores_cache_control() {
        let a = vec![user("hello"), json!({"role":"assistant","content":"x"})];
        let mut b = a.clone();
        b[0]["content"][0]
            .as_object_mut()
            .unwrap()
            .remove("cache_control");
        let ha = chain_hashes(&AppType::Claude, WireFormat::Anthropic, &a);
        let hb = chain_hashes(&AppType::Claude, WireFormat::Anthropic, &b);
        assert_eq!(ha, hb);
        let mut c = a.clone();
        c[0]["content"][0]["text"] = json!("hellp");
        let hc = chain_hashes(&AppType::Claude, WireFormat::Anthropic, &c);
        assert_ne!(ha[0], hc[0]);
        assert_ne!(ha[1], hc[1]);
    }

    #[test]
    fn hash_differs_by_app_and_format() {
        let a = vec![json!({"role":"user","content":"hi"})];
        let h1 = chain_hashes(&AppType::Claude, WireFormat::Anthropic, &a);
        let h2 = chain_hashes(&AppType::ClaudeDesktop, WireFormat::Anthropic, &a);
        let h3 = chain_hashes(&AppType::Claude, WireFormat::Chat, &a);
        assert_ne!(h1, h2);
        assert_ne!(h1, h3);
    }

    #[test]
    fn last_model_output_end_cases() {
        let a = vec![
            json!({"role":"user","content":"a"}),
            json!({"role":"assistant","content":"b"}),
            json!({"role":"user","content":"c"}),
        ];
        assert_eq!(last_model_output_end(WireFormat::Anthropic, &a), 2);
        assert_eq!(last_model_output_end(WireFormat::Anthropic, &a[..1]), 0);
        let r = vec![
            json!({"type":"message","role":"user","content":"a"}),
            json!({"type":"reasoning","encrypted_content":"x"}),
            json!({"type":"function_call","call_id":"c","name":"n","arguments":"{}"}),
            json!({"type":"function_call_output","call_id":"c","output":"o"}),
        ];
        assert_eq!(last_model_output_end(WireFormat::Responses, &r), 3);
        let u = vec![
            json!({"type":"message","role":"user","content":"a"}),
            json!({"type":"future_thing"}),
        ];
        assert_eq!(last_model_output_end(WireFormat::Responses, &u), 2);
        assert!(is_model_output(
            WireFormat::Responses,
            &json!({"role":"assistant","content":"x"})
        ));
        assert!(!is_model_output(
            WireFormat::Responses,
            &json!({"type":"custom_tool_call_output","output":"x"})
        ));
    }

    #[test]
    fn reapply_cache_control_positions() {
        let client = json!({"role":"user","content":[
            {"type":"text","text":"a"},
            {"type":"text","text":"b","cache_control":{"type":"ephemeral"}}]});
        let mut out = json!({"role":"user","content":[
            {"type":"text","text":"a2"},{"type":"text","text":"b2"}]});
        reapply_cache_control(&mut out, &client);
        assert!(out["content"][0].get("cache_control").is_none());
        assert_eq!(out["content"][1]["cache_control"]["type"], "ephemeral");

        let mut short = json!({"role":"user","content":[{"type":"text","text":"only"}]});
        reapply_cache_control(&mut short, &client);
        assert_eq!(short["content"][0]["cache_control"]["type"], "ephemeral");

        let mut s = json!({"role":"user","content":"plain"});
        reapply_cache_control(&mut s, &client);
        assert_eq!(s["content"][0]["type"], "text");
        assert_eq!(s["content"][0]["text"], "plain");
        assert_eq!(s["content"][0]["cache_control"]["type"], "ephemeral");

        let mut s2 = json!({"role":"user","content":"plain"});
        reapply_cache_control(&mut s2, &json!({"role":"user","content":"plain"}));
        assert_eq!(s2["content"], "plain");

        let mut m = json!({"role":"user","content":"p"});
        reapply_cache_control(
            &mut m,
            &json!({"role":"user","content":"p","cache_control":{"type":"ephemeral"}}),
        );
        assert_eq!(m["cache_control"]["type"], "ephemeral");
    }

    #[test]
    fn strip_cache_control_nested() {
        let v = json!({"cache_control":{"a":1},"content":[{"type":"tool_result","content":[{"type":"text","text":"x","cache_control":{"type":"ephemeral"}}]}]});
        let s = strip_cache_control(&v);
        assert!(!serde_json::to_string(&s).unwrap().contains("cache_control"));
        assert_eq!(s["content"][0]["content"][0]["text"], "x");
    }

    #[test]
    fn tail_invariants_detect_tampering() {
        let sent = vec![
            json!({"role":"assistant","content":[
                {"type":"thinking","thinking":"t","signature":"sig"},
                {"type":"tool_use","id":"tu1","name":"n","input":{"a":1}}]}),
            json!({"role":"user","content":[
                {"type":"tool_result","tool_use_id":"tu1","content":"big output"}]}),
        ];
        let mut ok = sent.clone();
        ok[1]["content"][0]["content"] = json!("small");
        assert_eq!(
            tail_invariants_hold(WireFormat::Anthropic, &sent, &ok),
            Ok(())
        );

        let mut bad = sent.clone();
        bad[0]["content"][0]["signature"] = json!("other");
        assert_eq!(
            tail_invariants_hold(WireFormat::Anthropic, &sent, &bad),
            Err("protected_block")
        );

        let mut bad = sent.clone();
        bad[1]["content"][0]["tool_use_id"] = json!("tu2");
        assert_eq!(
            tail_invariants_hold(WireFormat::Anthropic, &sent, &bad),
            Err("tool_use_id")
        );

        assert_eq!(
            tail_invariants_hold(WireFormat::Anthropic, &sent, &sent[..1]),
            Err("count")
        );

        let mut bad = sent.clone();
        bad[1]["role"] = json!("assistant");
        assert_eq!(
            tail_invariants_hold(WireFormat::Anthropic, &sent, &bad),
            Err("role")
        );

        let csent = vec![
            json!({"role":"assistant","tool_calls":[{"id":"c1"}]}),
            json!({"role":"tool","tool_call_id":"c1","content":"x"}),
        ];
        let mut cok = csent.clone();
        cok[1]["content"] = json!("y");
        assert_eq!(tail_invariants_hold(WireFormat::Chat, &csent, &cok), Ok(()));
        let mut cbad = csent.clone();
        cbad[1]["tool_call_id"] = json!("c2");
        assert_eq!(
            tail_invariants_hold(WireFormat::Chat, &csent, &cbad),
            Err("tool_call")
        );
    }

    #[test]
    fn string_content_and_odd_shapes() {
        assert_eq!(
            items(WireFormat::Chat, &json!({"messages": []})),
            Some(&vec![])
        );
        assert_eq!(items(WireFormat::Responses, &json!({"input": "hi"})), None);
        assert_eq!(items(WireFormat::Anthropic, &json!({})), None);
        let a = vec![json!({"role":"user","content":"plain"})];
        assert_eq!(
            chain_hashes(&AppType::Claude, WireFormat::Anthropic, &a).len(),
            1
        );
        assert_eq!(strip_cache_control(&a[0]), a[0]);
        assert_eq!(last_model_output_end(WireFormat::Anthropic, &[]), 0);
        let mut body = json!({"input": []});
        set_items(WireFormat::Responses, &mut body, vec![json!({"type":"x"})]);
        assert_eq!(body["input"][0]["type"], "x");
        assert_eq!(tail_invariants_hold(WireFormat::Anthropic, &a, &a), Ok(()));
    }
}
