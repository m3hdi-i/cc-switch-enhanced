//! Compressible "slots" of an OpenAI Responses body, exposed to Headroom as
//! chat-shaped pseudo-messages (RESPONSES_SLOT_SHAPE variant (a), see the
//! Headroom 0.45 contract notes) and written back by position.

use serde_json::Value;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SlotKind {
    CallOutputString,
    CallOutputPart(usize),
    UserString,
    UserTextPart(usize),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Slot {
    pub item: usize,
    pub kind: SlotKind,
}

fn is_call_output(item: &Value) -> bool {
    item.get("type")
        .and_then(Value::as_str)
        .is_some_and(|t| t.ends_with("_call_output"))
}

fn is_user_message(item: &Value) -> bool {
    item.get("role").and_then(Value::as_str) == Some("user")
        && matches!(
            item.get("type").and_then(Value::as_str),
            None | Some("message")
        )
}

type PartKind = fn(usize) -> SlotKind;
type Spec = (&'static str, SlotKind, PartKind, &'static [&'static str]);

/// Compressible slots among items with index >= `from`.
pub fn slots(items: &[Value], from: usize) -> Vec<Slot> {
    let mut out = Vec::new();
    for (i, item) in items.iter().enumerate().skip(from) {
        let (field, string_kind, part_kind, part_types): Spec = if is_call_output(item) {
            (
                "output",
                SlotKind::CallOutputString,
                SlotKind::CallOutputPart,
                &["input_text", "output_text", "text"],
            )
        } else if is_user_message(item) {
            (
                "content",
                SlotKind::UserString,
                SlotKind::UserTextPart,
                &["input_text"],
            )
        } else {
            continue;
        };
        match item.get(field) {
            Some(Value::String(_)) => out.push(Slot {
                item: i,
                kind: string_kind,
            }),
            Some(Value::Array(parts)) => {
                for (j, p) in parts.iter().enumerate() {
                    let ty = p.get("type").and_then(Value::as_str).unwrap_or("");
                    if part_types.contains(&ty) && p.get("text").is_some_and(Value::is_string) {
                        out.push(Slot {
                            item: i,
                            kind: part_kind(j),
                        });
                    }
                }
            }
            _ => {}
        }
    }
    out
}

fn field(kind: SlotKind) -> &'static str {
    match kind {
        SlotKind::CallOutputString | SlotKind::CallOutputPart(_) => "output",
        SlotKind::UserString | SlotKind::UserTextPart(_) => "content",
    }
}

pub fn slot_text<'a>(items: &'a [Value], slot: &Slot) -> Option<&'a str> {
    let v = items.get(slot.item)?.get(field(slot.kind))?;
    match slot.kind {
        SlotKind::CallOutputString | SlotKind::UserString => v.as_str(),
        SlotKind::CallOutputPart(j) | SlotKind::UserTextPart(j) => v.get(j)?.get("text")?.as_str(),
    }
}

/// One pseudo-message per slot (variant a: no assistant stubs).
pub fn to_messages(items: &[Value], slots: &[Slot]) -> Vec<Value> {
    slots
        .iter()
        .map(|s| {
            let text = slot_text(items, s).unwrap_or("");
            match s.kind {
                SlotKind::CallOutputString | SlotKind::CallOutputPart(_) => {
                    let call_id = items[s.item]
                        .get("call_id")
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    serde_json::json!({"role": "tool", "tool_call_id": call_id, "content": text})
                }
                SlotKind::UserString | SlotKind::UserTextPart(_) => {
                    serde_json::json!({"role": "user", "content": text})
                }
            }
        })
        .collect()
}

/// Number of leading stub messages `to_messages` emits (always 0 for variant a).
pub fn frozen_stub_count(_slots: &[Slot]) -> usize {
    0
}

/// Write each returned message's text back into its slot. All-or-nothing.
pub fn apply(items: &mut [Value], slots: &[Slot], returned: &[Value]) -> Result<(), &'static str> {
    if slots.len() != returned.len() {
        return Err("count");
    }
    let mut texts = Vec::with_capacity(slots.len());
    for (s, r) in slots.iter().zip(returned) {
        let text = r.get("content").and_then(Value::as_str).ok_or("shape")?;
        if slot_text(items, s).is_none() {
            return Err("shape");
        }
        texts.push(text);
    }
    for (s, text) in slots.iter().zip(texts) {
        let slot_val = &mut items[s.item][field(s.kind)];
        match s.kind {
            SlotKind::CallOutputString | SlotKind::UserString => *slot_val = Value::from(text),
            SlotKind::CallOutputPart(j) | SlotKind::UserTextPart(j) => {
                slot_val[j]["text"] = Value::from(text)
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn sample() -> Vec<Value> {
        let body: Value =
            serde_json::from_str(include_str!("testdata/responses_body_sample.json")).unwrap();
        body["input"].as_array().unwrap().clone()
    }

    #[test]
    fn slots_pick_call_outputs_and_user_text_only() {
        let mut items = sample();
        items.push(json!({"type":"message","role":"assistant","content":[{"type":"output_text","text":"hi"}]}));
        items.push(json!({"type":"function_call_output","call_id":"c2","output":[{"type":"input_text","text":"p0"},{"type":"input_image","image_url":"x"},{"type":"input_text","text":"p2"}]}));
        items.push(json!({"type":"message","role":"user","content":"plain user"}));
        let s = slots(&items, 0);
        let kinds: Vec<_> = s.iter().map(|x| (x.item, x.kind)).collect();
        assert_eq!(
            kinds,
            vec![
                (0, SlotKind::UserTextPart(0)),
                (3, SlotKind::CallOutputString),
                (5, SlotKind::CallOutputPart(0)),
                (5, SlotKind::CallOutputPart(2)),
                (6, SlotKind::UserString),
            ]
        );
        assert_eq!(slots(&items, 4).len(), 3);
        assert_eq!(slot_text(&items, &s[3]), Some("p2"));
        assert_eq!(frozen_stub_count(&s), 0);
    }

    #[test]
    fn to_messages_shapes() {
        let items = sample();
        let s = slots(&items, 0);
        let m = to_messages(&items, &s);
        assert_eq!(m.len(), 2);
        assert_eq!(
            m[0],
            json!({"role":"user","content":"Look at log.json and summarise."})
        );
        assert_eq!(m[1]["role"], "tool");
        assert_eq!(m[1]["tool_call_id"], "call_1");
    }

    #[test]
    fn apply_round_trips_by_position() {
        let mut items = sample();
        let before = items.clone();
        let s = slots(&items, 0);
        let returned = vec![
            json!({"role":"user","content":"U2"}),
            json!({"role":"tool","tool_call_id":"call_1","content":"\"[2]{a}\\n1,2\""}),
        ];
        apply(&mut items, &s, &returned).unwrap();
        assert_eq!(items[0]["content"][0]["text"], "U2");
        assert_eq!(items[3]["output"], "\"[2]{a}\\n1,2\"");
        assert_eq!(items[1], before[1]);
        assert_eq!(items[2], before[2]);
        assert_eq!(items[3]["call_id"], before[3]["call_id"]);
    }

    #[test]
    fn apply_rejects_count_mismatch_without_mutation() {
        let mut items = sample();
        let before = items.clone();
        let s = slots(&items, 0);
        assert_eq!(
            apply(&mut items, &s, &[json!({"role":"user","content":"x"})]),
            Err("count")
        );
        assert_eq!(items, before);
        let bad = vec![
            json!({"role":"user","content":"x"}),
            json!({"role":"tool","content":[1]}),
        ];
        assert_eq!(apply(&mut items, &s, &bad), Err("shape"));
        assert_eq!(items, before);
    }
}
