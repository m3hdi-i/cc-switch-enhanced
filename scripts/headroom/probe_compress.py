#!/usr/bin/env python3
"""Probe Headroom /v1/compress and record request/response fixtures (stdlib only)."""
import argparse, json, os, urllib.request, urllib.error


def big_logs():
    return json.dumps([
        {"ts": "2026-11-27T10:%02d:%02dZ" % (i // 60 % 60, i % 60), "level": "INFO",
         "msg": "request handled path=/api/items/%d status=200 latency_ms=%d" % (i, 10 + i % 37), "id": i}
        for i in range(400)
    ])


def post(port, body):
    req = urllib.request.Request("http://127.0.0.1:%d/v1/compress" % port,
                                 data=json.dumps(body).encode(),
                                 headers={"content-type": "application/json"})
    try:
        with urllib.request.urlopen(req, timeout=120) as r:
            return r.status, r.read().decode()
    except urllib.error.HTTPError as e:
        return e.code, e.read().decode()


def tr_msg(big, cc=False):
    blk = {"type": "tool_result", "tool_use_id": "toolu_1", "content": big}
    if cc:
        blk["cache_control"] = {"type": "ephemeral"}
    return {"role": "user", "content": [blk]}


def tu(i):
    return {"role": "assistant", "content": [{"type": "tool_use", "id": "toolu_%d" % i, "name": "shell", "input": {"cmd": "cat log.json"}}]}


def tr_i(i, big):
    return {"role": "user", "content": [{"type": "tool_result", "tool_use_id": "toolu_%d" % i, "content": big}]}


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--port", type=int, default=18787)
    ap.add_argument("--out", required=True)
    a = ap.parse_args()
    os.makedirs(a.out, exist_ok=True)
    BIG = big_logs()
    M = "claude-sonnet-4-5"

    def case1(cc=False):
        return {"model": M, "messages": [
            {"role": "user", "content": "Show me the logs"},
            {"role": "assistant", "content": [{"type": "text", "text": "Let me look."}]},
            tu(1), tr_msg(BIG, cc)], "config": {"frozen_message_count": 3}}

    cases = {}
    cases["anthropic_tail_tool_result"] = case1()
    cases["anthropic_tail_cache_control"] = case1(True)
    cases["anthropic_frozen_prefix"] = {"model": M, "messages": [
        {"role": "user", "content": "start"}, tr_i(1, BIG), tu(2), tr_i(2, BIG),
        tu(3), tr_i(3, BIG)], "config": {"frozen_message_count": 4}}
    # messages 0-3 must hold large tool results: rebuild with tool_results in 0..3
    cases["anthropic_frozen_prefix"]["messages"] = [
        tr_i(1, BIG), tu(2), tr_i(2, BIG), tr_i(3, BIG), tu(4), tr_i(4, BIG)]
    stub = {"role": "assistant", "tool_calls": [{"id": "call_1", "type": "function", "function": {"name": "shell", "arguments": "{}"}}]}
    tool = {"role": "tool", "tool_call_id": "call_1", "content": BIG}
    cases["chat_tool_role_a"] = {"model": "gpt-4o", "messages": [tool], "config": {}}
    cases["chat_tool_role_b"] = {"model": "gpt-4o", "messages": [stub, tool], "config": {"frozen_message_count": 1}}
    cases["chat_tool_role_c"] = {"model": "gpt-4o", "messages": [{"role": "user", "content": BIG}], "config": {}}
    cases["chat_user_text_small"] = {"model": "gpt-4o", "messages": [{"role": "user", "content": "hello"}], "config": {}}

    # Hand-built Codex-style Responses body
    sample = {"model": "gpt-5-codex", "instructions": "You are a coding agent.", "input": [
        {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "Look at log.json and summarise."}]},
        {"type": "reasoning", "id": "rs_1", "summary": [], "encrypted_content": "gAAAAABopaque" + "A" * 200 + "=="},
        {"type": "function_call", "call_id": "call_1", "name": "shell", "arguments": "{\"cmd\":\"cat log.json\"}"},
        {"type": "function_call_output", "call_id": "call_1", "output": BIG}]}
    with open(os.path.join(a.out, "responses_body_sample.json"), "w") as f:
        json.dump(sample, f, indent=2)
    # slot shape under test (same as variant a, chosen by case 4)
    cases["responses_slot_compress"] = {"model": "gpt-5-codex", "messages": [
        {"role": "tool", "tool_call_id": "call_1", "content": sample["input"][3]["output"]}], "config": {}}

    results = {}
    for name, req in cases.items():
        status, text = post(a.port, req)
        with open(os.path.join(a.out, name + ".request.json"), "w") as f:
            json.dump(req, f, indent=2)
        with open(os.path.join(a.out, name + ".response.json"), "w") as f:
            f.write(text)
        results[name] = text
        try:
            r = json.loads(text)
        except Exception:
            print(name, status, "NON-JSON"); continue
        n = req.get("config", {}).get("frozen_message_count", 0)
        ident = None
        if "messages" in r:
            ident = all(json.dumps(x, sort_keys=False) == json.dumps(y, sort_keys=False)
                        for x, y in zip(req["messages"][:n], r["messages"][:n])) and len(r["messages"]) >= n
        changed = "messages" in r and json.dumps(r["messages"]) != json.dumps(req["messages"])
        print("%-32s http=%s before=%s after=%s changed=%s frozen_identical=%s" % (
            name, status, r.get("tokens_before"), r.get("tokens_after"), changed, ident))

    # determinism
    s2, t2 = post(a.port, cases["anthropic_tail_tool_result"])
    print("determinism byte_identical=%s" % (t2 == results["anthropic_tail_tool_result"]))
    with open(os.path.join(a.out, "determinism.response2.json"), "w") as f:
        f.write(t2)
    with open(os.path.join(a.out, "determinism.request.json"), "w") as f:
        json.dump(cases["anthropic_tail_tool_result"], f, indent=2)


if __name__ == "__main__":
    main()
