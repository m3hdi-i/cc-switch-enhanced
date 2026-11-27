//! Per-request Headroom runtime: replays previously forwarded history bytes
//! from the ledger (so the provider prompt cache keeps hitting) and sends only
//! the new tail to Headroom for compression. Every Headroom problem fails open.

use super::client::{CompressConfig, CompressRequest, HeadroomClient};
use super::ledger::{ChainHash, Ledger, LEDGER_FILE};
use super::process::HeadroomProcess;
use super::{responses_view, wire};
use crate::app_config::AppType;
use serde::Serialize;
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};
use wire::WireFormat;

const DEFAULT_COMPRESS_TIMEOUT: Duration = Duration::from_secs(10);
/// Minimum gap between attempts to open the ledger after a failure.
const LEDGER_RETRY_INTERVAL: Duration = Duration::from_secs(60);

/// Lazily opened ledger. A success is cached; a failure is retried later.
#[derive(Default)]
struct LedgerSlot {
    ledger: Option<Arc<Ledger>>,
    last_failed: Option<Instant>,
}

/// What `process_request` did to a body.
#[derive(Debug, Clone, PartialEq)]
pub enum Outcome {
    NotApplicable,
    Passthrough,
    Replayed {
        replayed: usize,
    },
    Compressed {
        replayed: usize,
        frozen: usize,
        tokens_before: u64,
        tokens_after: u64,
    },
    FailOpen {
        replayed: usize,
        reason: &'static str,
    },
}

impl Outcome {
    /// False only when the returned body is the untouched input.
    pub fn body_changed(&self) -> bool {
        !matches!(self, Outcome::NotApplicable | Outcome::Passthrough)
    }
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HeadroomStats {
    pub requests_compressed: u64,
    pub tokens_before: u64,
    pub tokens_after: u64,
    pub replays: u64,
    pub fail_opens: BTreeMap<String, u64>,
}

/// Process-wide Headroom state: the sidecar process plus the proxy-side
/// replay ledger and stats.
pub struct HeadroomRuntime {
    process: HeadroomProcess,
    /// Async mutex: the first request opens the ledger, concurrent ones await it.
    ledger: tokio::sync::Mutex<LedgerSlot>,
    /// Test hook: ledger file path instead of the app config dir.
    ledger_path: Option<PathBuf>,
    ledger_retry: Duration,
    compress_timeout: Duration,
    stats: Mutex<HeadroomStats>,
    /// Test hook: acts as a Running sidecar on this port.
    port_override: Option<u16>,
}

pub fn global() -> &'static HeadroomRuntime {
    static G: OnceLock<HeadroomRuntime> = OnceLock::new();
    G.get_or_init(|| HeadroomRuntime {
        process: HeadroomProcess::new(),
        ledger: tokio::sync::Mutex::new(LedgerSlot::default()),
        ledger_path: None,
        ledger_retry: LEDGER_RETRY_INTERVAL,
        compress_timeout: DEFAULT_COMPRESS_TIMEOUT,
        stats: Mutex::new(HeadroomStats::default()),
        port_override: None,
    })
}

/// Length of the leading run of ledger hits (`k`).
fn leading_known(known: &[Option<Value>]) -> usize {
    known.iter().take_while(|v| v.is_some()).count()
}

async fn ledger_get(
    ledger: &Arc<Ledger>,
    hashes: Vec<ChainHash>,
) -> Result<Vec<Option<Value>>, String> {
    let ledger = ledger.clone();
    tokio::task::spawn_blocking(move || ledger.get_many(&hashes))
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| e.to_string())
}

async fn ledger_record(
    ledger: &Arc<Ledger>,
    entries: Vec<(ChainHash, Value)>,
) -> Result<(), String> {
    let ledger = ledger.clone();
    tokio::task::spawn_blocking(move || ledger.record(&entries))
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| e.to_string())
}

impl HeadroomRuntime {
    #[cfg(test)]
    pub fn for_test(
        ledger: Arc<Ledger>,
        compress_port: Option<u16>,
        timeout: Duration,
    ) -> HeadroomRuntime {
        HeadroomRuntime {
            process: HeadroomProcess::new(),
            ledger: tokio::sync::Mutex::new(LedgerSlot {
                ledger: Some(ledger),
                last_failed: None,
            }),
            ledger_path: None,
            ledger_retry: LEDGER_RETRY_INTERVAL,
            compress_timeout: timeout,
            stats: Mutex::new(HeadroomStats::default()),
            port_override: compress_port,
        }
    }

    #[cfg(test)]
    fn for_ledger_path(path: PathBuf, retry: Duration) -> HeadroomRuntime {
        HeadroomRuntime {
            process: HeadroomProcess::new(),
            ledger: tokio::sync::Mutex::new(LedgerSlot::default()),
            ledger_path: Some(path),
            ledger_retry: retry,
            compress_timeout: DEFAULT_COMPRESS_TIMEOUT,
            stats: Mutex::new(HeadroomStats::default()),
            port_override: None,
        }
    }

    pub fn process(&self) -> &HeadroomProcess {
        &self.process
    }

    pub fn stats(&self) -> HeadroomStats {
        self.stats.lock().unwrap().clone()
    }

    pub fn reset_stats(&self) {
        *self.stats.lock().unwrap() = HeadroomStats::default();
    }

    /// The ledger, opening it off the async runtime on first use. After a failed
    /// open, no ledger is returned until `ledger_retry` has passed.
    async fn ledger(&self) -> Option<Arc<Ledger>> {
        let mut slot = self.ledger.lock().await;
        if let Some(l) = &slot.ledger {
            return Some(l.clone());
        }
        if slot
            .last_failed
            .is_some_and(|t| t.elapsed() < self.ledger_retry)
        {
            return None;
        }
        let path = self
            .ledger_path
            .clone()
            .unwrap_or_else(|| crate::config::get_app_config_dir().join(LEDGER_FILE));
        let p = path.clone();
        let opened = tokio::task::spawn_blocking(move || Ledger::open(&p))
            .await
            .map_err(|e| e.to_string())
            .and_then(|r| r.map_err(|e| e.to_string()));
        match opened {
            Ok(l) => {
                let l = Arc::new(l);
                slot.ledger = Some(l.clone());
                slot.last_failed = None;
                Some(l)
            }
            Err(e) => {
                log::warn!("[Headroom] cannot open ledger {}: {e}", path.display());
                slot.last_failed = Some(Instant::now());
                None
            }
        }
    }

    fn running_port(&self) -> Option<u16> {
        self.port_override.or_else(|| self.process.running_port())
    }

    /// Replay the known prefix from the ledger and compress only the new tail.
    /// Never fails: any problem returns the body without compression.
    pub async fn process_request(
        &self,
        app: &AppType,
        endpoint: &str,
        mut body: Value,
    ) -> (Value, Outcome) {
        let Some(format) = wire::detect(app, endpoint) else {
            return (body, Outcome::NotApplicable);
        };
        let Some(items) = wire::items(format, &body).filter(|i| !i.is_empty()) else {
            return (body, Outcome::NotApplicable);
        };
        let items = items.clone();
        let Some(ledger) = self.ledger().await else {
            return (body, Outcome::NotApplicable);
        };
        let n = items.len();
        let hashes = wire::chain_hashes(app, format, &items);
        let known = match ledger_get(&ledger, hashes.clone()).await {
            Ok(k) => k,
            Err(e) => {
                log::warn!("[Headroom] ledger read failed: {e}");
                let outcome = Outcome::FailOpen {
                    replayed: 0,
                    reason: "ledger",
                };
                self.finish(app, format, &outcome, 0);
                return (body, outcome);
            }
        };
        let k = leading_known(&known);
        let port = self.running_port();
        if port.is_none() && k == 0 {
            return (body, Outcome::Passthrough);
        }

        let a = wire::last_model_output_end(format, &items);
        let f = k.max(a);
        let mut out: Vec<Value> = items
            .iter()
            .enumerate()
            .map(|(i, item)| match known.get(i) {
                Some(Some(v)) if i < k => v.clone(),
                _ => wire::strip_cache_control(item),
            })
            .collect();

        let mut outcome = Outcome::Replayed { replayed: k };
        if let Some(port) = port.filter(|_| f < n) {
            let model = body.get("model").and_then(Value::as_str);
            let result = match model {
                Some(model) => self.compress_tail(port, format, model, &mut out, f).await,
                None => Err("model"),
            };
            outcome = match result {
                Ok(Some((tokens_before, tokens_after))) => Outcome::Compressed {
                    replayed: k,
                    frozen: f,
                    tokens_before,
                    tokens_after,
                },
                Ok(None) => outcome,
                Err(reason) => Outcome::FailOpen {
                    replayed: k,
                    reason,
                },
            };
        }

        // Race: another request may have recorded the same positions while we
        // compressed. First writer wins, so adopt its bytes.
        if k < n {
            match ledger_get(&ledger, hashes[k..].to_vec()).await {
                Ok(existing) => {
                    for (j, v) in existing.into_iter().enumerate() {
                        if let Some(v) = v {
                            out[k + j] = v;
                        }
                    }
                    let entries = (k..n).map(|i| (hashes[i], out[i].clone())).collect();
                    if let Err(e) = ledger_record(&ledger, entries).await {
                        log::warn!("[Headroom] ledger write failed: {e}");
                    }
                }
                Err(e) => log::warn!("[Headroom] ledger race check failed: {e}"),
            }
        }

        for (o, client) in out.iter_mut().zip(&items) {
            wire::reapply_cache_control(o, client);
        }
        wire::set_items(format, &mut body, out);
        self.finish(app, format, &outcome, f);
        (body, outcome)
    }

    /// Send `out[f..]` to Headroom. On `Ok(Some(..))` the tail of `out` has been
    /// replaced; on `Ok(None)` no call was needed; on `Err` `out` is untouched.
    async fn compress_tail(
        &self,
        port: u16,
        format: WireFormat,
        model: &str,
        out: &mut [Value],
        f: usize,
    ) -> Result<Option<(u64, u64)>, &'static str> {
        let client = HeadroomClient::new(port);
        match format {
            WireFormat::Anthropic | WireFormat::Chat => {
                let req = CompressRequest {
                    model: model.to_string(),
                    messages: out.to_vec(),
                    config: CompressConfig {
                        frozen_message_count: Some(f),
                    },
                };
                let resp = client
                    .compress(&req, self.compress_timeout)
                    .await
                    .map_err(|e| {
                        log::warn!("[Headroom] compress call failed: {e}");
                        e.reason()
                    })?;
                if resp.compression_skipped {
                    log::info!("[Headroom] compression skipped: {:?}", resp.skip_reason);
                    return Err("skipped");
                }
                // A "compression" that did not shrink the request is not worth applying.
                if resp.tokens_after >= resp.tokens_before {
                    return Err("no_gain");
                }
                if resp.messages.len() != out.len() {
                    return Err("count");
                }
                if resp.messages[..f] != out[..f] {
                    return Err("frozen_mismatch");
                }
                wire::tail_invariants_hold(format, &out[f..], &resp.messages[f..])?;
                for (o, r) in out[f..].iter_mut().zip(&resp.messages[f..]) {
                    *o = wire::strip_cache_control(r);
                }
                Ok(Some((resp.tokens_before, resp.tokens_after)))
            }
            WireFormat::Responses => {
                let slots = responses_view::slots(out, f);
                if slots.is_empty() {
                    return Ok(None);
                }
                let stubs = responses_view::frozen_stub_count(&slots);
                let req = CompressRequest {
                    model: model.to_string(),
                    messages: responses_view::to_messages(out, &slots),
                    config: CompressConfig {
                        frozen_message_count: (stubs > 0).then_some(stubs),
                    },
                };
                let resp = client
                    .compress(&req, self.compress_timeout)
                    .await
                    .map_err(|e| {
                        log::warn!("[Headroom] compress call failed: {e}");
                        e.reason()
                    })?;
                if resp.compression_skipped {
                    log::info!("[Headroom] compression skipped: {:?}", resp.skip_reason);
                    return Err("skipped");
                }
                // A "compression" that did not shrink the request is not worth applying.
                if resp.tokens_after >= resp.tokens_before {
                    return Err("no_gain");
                }
                let mut candidate = out.to_vec();
                responses_view::apply(&mut candidate, &slots, &resp.messages)?;
                out.clone_from_slice(&candidate);
                Ok(Some((resp.tokens_before, resp.tokens_after)))
            }
        }
    }

    fn finish(&self, app: &AppType, format: WireFormat, outcome: &Outcome, frozen: usize) {
        let mut stats = self.stats.lock().unwrap();
        match outcome {
            Outcome::Compressed {
                replayed,
                tokens_before,
                tokens_after,
                ..
            } => {
                stats.requests_compressed += 1;
                stats.tokens_before += tokens_before;
                stats.tokens_after += tokens_after;
                if *replayed > 0 {
                    stats.replays += 1;
                }
                log::info!(
                    "[Headroom] {app} {format:?} replayed={replayed} frozen={frozen} tokens {tokens_before}->{tokens_after}"
                );
            }
            Outcome::Replayed { replayed } => {
                if *replayed > 0 {
                    stats.replays += 1;
                }
                log::info!("[Headroom] {app} {format:?} replayed={replayed} frozen={frozen}");
            }
            Outcome::FailOpen { replayed, reason } => {
                if *replayed > 0 {
                    stats.replays += 1;
                }
                *stats.fail_opens.entry((*reason).to_string()).or_insert(0) += 1;
                log::warn!(
                    "[Headroom] fail-open reason={reason} {app} {format:?} replayed={replayed} frozen={frozen}"
                );
            }
            Outcome::NotApplicable | Outcome::Passthrough => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{extract::State, http::StatusCode, routing::post, Router};
    use serde_json::json;

    const BIG: &str = "BIG tool output that is long enough to be worth compressing";
    const BIG2: &str = "BIG2 another long tool output that is worth compressing";

    enum Reply {
        Json(Value),
        Status(u16),
        Raw(String),
        Slow(Duration, Value),
    }

    type Responder = Arc<dyn Fn(&Value) -> Reply + Send + Sync>;

    struct Mock {
        port: u16,
        requests: Arc<Mutex<Vec<Value>>>,
    }

    impl Mock {
        fn calls(&self) -> usize {
            self.requests.lock().unwrap().len()
        }
        fn last(&self) -> Value {
            self.requests.lock().unwrap().last().cloned().unwrap()
        }
        fn last_frozen(&self) -> Option<u64> {
            self.last()["config"]["frozen_message_count"].as_u64()
        }
    }

    #[derive(Clone)]
    struct MockState {
        requests: Arc<Mutex<Vec<Value>>>,
        responder: Responder,
    }

    async fn compress_handler(
        State(st): State<MockState>,
        body: String,
    ) -> (StatusCode, [(&'static str, &'static str); 1], String) {
        let req: Value = serde_json::from_str(&body).unwrap();
        st.requests.lock().unwrap().push(req.clone());
        let ct = [("content-type", "application/json")];
        match (st.responder)(&req) {
            Reply::Json(v) => (StatusCode::OK, ct, v.to_string()),
            Reply::Status(c) => (StatusCode::from_u16(c).unwrap(), ct, "{}".into()),
            Reply::Raw(s) => (StatusCode::OK, ct, s),
            Reply::Slow(d, v) => {
                tokio::time::sleep(d).await;
                (StatusCode::OK, ct, v.to_string())
            }
        }
    }

    async fn spawn_mock(responder: Responder) -> Mock {
        let requests = Arc::new(Mutex::new(Vec::new()));
        let app = Router::new()
            .route("/v1/compress", post(compress_handler))
            .with_state(MockState {
                requests: requests.clone(),
                responder,
            });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        Mock { port, requests }
    }

    fn frozen_of(req: &Value) -> usize {
        req["config"]["frozen_message_count"].as_u64().unwrap_or(0) as usize
    }

    /// Fake compressor: replaces tool output text at index >= frozen with "<c>".
    fn fake_compress(req: &Value) -> Vec<Value> {
        let frozen = frozen_of(req);
        let mut msgs = req["messages"].as_array().unwrap().clone();
        for m in msgs.iter_mut().skip(frozen) {
            if m["role"] == "tool" {
                m["content"] = json!("<c>");
            }
            if let Some(blocks) = m["content"].as_array_mut() {
                for b in blocks.iter_mut().filter(|b| b["type"] == "tool_result") {
                    match b["content"].clone() {
                        Value::String(_) => b["content"] = json!("<c>"),
                        Value::Array(mut parts) => {
                            for p in parts.iter_mut().filter(|p| p.get("text").is_some()) {
                                p["text"] = json!("<c>");
                            }
                            b["content"] = Value::Array(parts);
                        }
                        _ => {}
                    }
                }
            }
        }
        msgs
    }

    fn ok_reply(messages: Vec<Value>) -> Reply {
        Reply::Json(
            json!({"messages": messages, "tokens_before": 100, "tokens_after": 10, "compression_skipped": false}),
        )
    }

    fn default_responder() -> Responder {
        Arc::new(|req| ok_reply(fake_compress(req)))
    }

    fn rt(ledger: &Arc<Ledger>, port: Option<u16>) -> HeadroomRuntime {
        HeadroomRuntime::for_test(ledger.clone(), port, Duration::from_secs(5))
    }

    fn new_ledger() -> Arc<Ledger> {
        Arc::new(Ledger::open_in_memory().unwrap())
    }

    fn user(text: &str) -> Value {
        json!({"role":"user","content":[{"type":"text","text":text}]})
    }

    fn tool_use(id: &str) -> Value {
        json!({"role":"assistant","content":[{"type":"tool_use","id":id,"name":"bash","input":{"cmd":"ls"}}]})
    }

    fn tool_result(id: &str, text: &str) -> Value {
        json!({"role":"user","content":[{"type":"tool_result","tool_use_id":id,"content":[{"type":"text","text":text}]}]})
    }

    fn body(messages: Vec<Value>) -> Value {
        json!({"model":"claude-x","max_tokens":10,"system":"sys","messages":messages})
    }

    fn turn1() -> Vec<Value> {
        vec![user("hello"), tool_use("tu1"), tool_result("tu1", BIG)]
    }

    fn turn2() -> Vec<Value> {
        let mut m = turn1();
        m.push(tool_use("tu2"));
        m.push(tool_result("tu2", BIG2));
        m
    }

    async fn run(rt: &HeadroomRuntime, msgs: Vec<Value>) -> (Vec<Value>, Outcome) {
        let (b, o) = rt
            .process_request(&AppType::Claude, "/v1/messages", body(msgs))
            .await;
        (b["messages"].as_array().unwrap().clone(), o)
    }

    fn ser(v: &[Value]) -> String {
        serde_json::to_string(v).unwrap()
    }

    #[tokio::test]
    async fn not_applicable_for_gemini_and_other_apps() {
        let mock = spawn_mock(default_responder()).await;
        let r = rt(&new_ledger(), Some(mock.port));
        let b = body(turn1());
        for (app, ep) in [
            (AppType::Gemini, "/v1beta/models/x:generateContent"),
            (AppType::Gemini, "/v1/messages"),
            (AppType::OpenCode, "/v1/messages"),
            (AppType::Claude, "/v1/messages/count_tokens"),
        ] {
            let (out, o) = r.process_request(&app, ep, b.clone()).await;
            assert_eq!(o, Outcome::NotApplicable);
            assert_eq!(out, b);
        }
        assert_eq!(mock.calls(), 0);
    }

    #[tokio::test]
    async fn passthrough_when_off_and_unseen() {
        let r = rt(&new_ledger(), None);
        let b = body(turn1());
        let raw = serde_json::to_string(&b).unwrap();
        let (out, o) = r.process_request(&AppType::Claude, "/v1/messages", b).await;
        assert_eq!(o, Outcome::Passthrough);
        assert!(!o.body_changed());
        assert_eq!(serde_json::to_string(&out).unwrap(), raw);
    }

    #[tokio::test]
    async fn multi_turn_prefix_is_byte_identical() {
        let mock = spawn_mock(default_responder()).await;
        let r = rt(&new_ledger(), Some(mock.port));

        let (out1, o1) = run(&r, turn1()).await;
        assert_eq!(mock.last_frozen(), Some(2));
        assert_eq!(
            o1,
            Outcome::Compressed {
                replayed: 0,
                frozen: 2,
                tokens_before: 100,
                tokens_after: 10
            }
        );
        assert_eq!(out1[2]["content"][0]["content"][0]["text"], "<c>");

        let (out2, o2) = run(&r, turn2()).await;
        assert_eq!(mock.last_frozen(), Some(4));
        assert!(matches!(
            o2,
            Outcome::Compressed {
                replayed: 3,
                frozen: 4,
                ..
            }
        ));
        assert_eq!(ser(&out2[0..3]), ser(&out1[0..3]));
        // The new tail was compressed, the old output was not re-sent as BIG.
        assert_eq!(out2[4]["content"][0]["content"][0]["text"], "<c>");
        assert!(!mock.last().to_string().contains(BIG));
    }

    #[tokio::test]
    async fn cache_control_moves_without_identity_change() {
        let mock = spawn_mock(default_responder()).await;
        let r = rt(&new_ledger(), Some(mock.port));
        let marker = json!({"type":"ephemeral"});

        let mut t1 = turn1();
        t1[2]["content"][0]["cache_control"] = marker.clone();
        let (out1, _) = run(&r, t1).await;
        assert_eq!(out1[2]["content"][0]["cache_control"], marker);

        let mut t2 = turn2();
        t2[4]["content"][0]["cache_control"] = marker.clone();
        let (out2, _) = run(&r, t2).await;
        assert!(out2[2]["content"][0].get("cache_control").is_none());
        assert_eq!(out2[4]["content"][0]["cache_control"], marker);
        assert_eq!(out2[2]["content"][0]["content"][0]["text"], "<c>");
        assert_eq!(
            out2[2]["content"][0]["content"][0]["text"],
            out1[2]["content"][0]["content"][0]["text"]
        );
        for req in mock.requests.lock().unwrap().iter() {
            assert!(!req.to_string().contains("cache_control"));
        }
    }

    #[tokio::test]
    async fn stop_start_keeps_prefix() {
        let mock = spawn_mock(default_responder()).await;
        let ledger = new_ledger();

        let (out1, _) = run(&rt(&ledger, Some(mock.port)), turn1()).await;

        let (out2, o2) = run(&rt(&ledger, None), turn2()).await;
        assert_eq!(o2, Outcome::Replayed { replayed: 3 });
        assert_eq!(ser(&out2[0..3]), ser(&out1[0..3]));

        let mut t3 = turn2();
        t3.push(tool_use("tu3"));
        t3.push(tool_result("tu3", BIG));
        let (out3, o3) = run(&rt(&ledger, Some(mock.port)), t3).await;
        // Msgs 3-4 were forwarded as originals while stopped; they replay too.
        assert!(
            matches!(o3, Outcome::Compressed { replayed: 5, .. }),
            "{o3:?}"
        );
        assert_eq!(ser(&out3[0..3]), ser(&out1[0..3]));
        assert_eq!(ser(&out3[0..5]), ser(&out2[0..5]));
    }

    #[tokio::test]
    async fn stopped_headroom_still_replays_known_prefix() {
        let mock = spawn_mock(default_responder()).await;
        let ledger = new_ledger();
        let (out1, _) = run(&rt(&ledger, Some(mock.port)), turn1()).await;
        let calls = mock.calls();

        let (out2, o2) = run(&rt(&ledger, None), turn2()).await;
        assert_eq!(o2, Outcome::Replayed { replayed: 3 });
        assert!(o2.body_changed());
        assert_eq!(mock.calls(), calls);
        assert_eq!(ser(&out2[0..3]), ser(&out1[0..3]));
        // The unseen tail goes out as the client's originals.
        assert_eq!(ser(&out2[3..]), ser(&turn2()[3..]));
    }

    #[tokio::test]
    async fn mid_session_start_freezes_history() {
        let mock = spawn_mock(default_responder()).await;
        let r = rt(&new_ledger(), Some(mock.port));
        let msgs = vec![
            user("q1"),
            json!({"role":"assistant","content":[{"type":"text","text":"a1"}]}),
            user("q2"),
            tool_use("tu1"),
            tool_result("tu1", BIG),
        ];
        let (out, o) = run(&r, msgs.clone()).await;
        assert_eq!(mock.last_frozen(), Some(4));
        assert!(matches!(
            o,
            Outcome::Compressed {
                replayed: 0,
                frozen: 4,
                ..
            }
        ));
        assert_eq!(ser(&out[0..4]), ser(&msgs[0..4]));
        assert_eq!(out[4]["content"][0]["content"][0]["text"], "<c>");
    }

    #[tokio::test]
    async fn edited_history_never_rewrites_before_last_assistant() {
        let mock = spawn_mock(default_responder()).await;
        let r = rt(&new_ledger(), Some(mock.port));
        let with_text = |t: &str| json!({"role":"assistant","content":[{"type":"text","text":t},{"type":"tool_use","id":"tu1","name":"bash","input":{}}]});
        let t1 = vec![user("hello"), with_text("old"), tool_result("tu1", BIG)];
        run(&r, t1.clone()).await;
        let mut t2 = t1.clone();
        t2.push(tool_use("tu2"));
        t2.push(tool_result("tu2", BIG2));
        run(&r, t2).await;

        // The client edits message 1 and appends a new tail.
        let mut t3 = vec![user("hello"), with_text("EDITED"), tool_result("tu1", BIG)];
        t3.push(tool_use("tu2"));
        t3.push(tool_result("tu2", BIG2));
        t3.push(tool_use("tu3"));
        t3.push(tool_result("tu3", BIG));
        let a = 6;
        let (out, _) = run(&r, t3.clone()).await;
        assert!(mock.last_frozen().unwrap() >= a as u64);
        assert_eq!(ser(&out[1..a]), ser(&t3[1..a]));
        assert_eq!(out[a]["content"][0]["content"][0]["text"], "<c>");
    }

    #[tokio::test]
    async fn subagents_stay_separate() {
        let mock = spawn_mock(default_responder()).await;
        let r = rt(&new_ledger(), Some(mock.port));
        let conv_b = |t: &str| {
            vec![
                user("other agent task"),
                tool_use("b1"),
                tool_result("b1", t),
            ]
        };

        let hashes_a = wire::chain_hashes(&AppType::Claude, WireFormat::Anthropic, &turn1());
        let hashes_b = wire::chain_hashes(&AppType::Claude, WireFormat::Anthropic, &conv_b("x"));
        assert!(hashes_a.iter().all(|h| !hashes_b.contains(h)));

        let (a1, _) = run(&r, turn1()).await;
        let (b1, ob) = run(&r, conv_b("B-OUTPUT")).await;
        assert!(matches!(ob, Outcome::Compressed { replayed: 0, .. }));
        let (a2, oa) = run(&r, turn2()).await;
        assert!(matches!(oa, Outcome::Compressed { replayed: 3, .. }));
        assert_eq!(ser(&a2[0..3]), ser(&a1[0..3]));
        assert!(!ser(&a2).contains("other agent task"));
        assert!(!ser(&b1).contains("hello"));
    }

    #[tokio::test]
    async fn fail_open_cases() {
        type Mutate = fn(&Value) -> Reply;
        let cases: Vec<(&str, Mutate)> = vec![
            ("http", |_| Reply::Status(500)),
            ("decode", |_| Reply::Raw("not json".into())),
            ("frozen_mismatch", |req| {
                let mut m = fake_compress(req);
                m[0]["content"][0]["text"] = json!("CHANGED");
                ok_reply(m)
            }),
            ("frozen_mismatch", |req| {
                // A changed thinking signature inside the frozen region.
                let mut m = fake_compress(req);
                m[1]["content"][0]["signature"] = json!("forged");
                ok_reply(m)
            }),
            ("count", |req| {
                let mut m = fake_compress(req);
                m.pop();
                ok_reply(m)
            }),
            ("protected_block", |req| {
                let mut m = fake_compress(req);
                let last = m.len() - 1;
                m[last]["content"][0] = json!({"type":"text","text":"flattened"});
                ok_reply(m)
            }),
            ("tool_use_id", |req| {
                let mut m = fake_compress(req);
                let last = m.len() - 1;
                m[last]["content"][0]["tool_use_id"] = json!("other");
                ok_reply(m)
            }),
            ("no_gain", |req| {
                Reply::Json(
                    json!({"messages": fake_compress(req), "tokens_before":50,"tokens_after":50,"compression_skipped":false}),
                )
            }),
            ("skipped", |req| {
                Reply::Json(
                    json!({"messages": fake_compress(req), "tokens_before":1,"tokens_after":1,"compression_skipped":true,"skip_reason":"x"}),
                )
            }),
        ];
        let thinking = json!({"role":"assistant","content":[
            {"type":"thinking","thinking":"hmm","signature":"sig"},
            {"type":"tool_use","id":"tu1","name":"bash","input":{}}]});
        let msgs = vec![user("hello"), thinking, tool_result("tu1", BIG)];
        for (reason, responder) in cases {
            let mock = spawn_mock(Arc::new(responder)).await;
            let r = rt(&new_ledger(), Some(mock.port));
            let (out, o) = run(&r, msgs.clone()).await;
            assert_eq!(
                o,
                Outcome::FailOpen {
                    replayed: 0,
                    reason
                }
            );
            assert_eq!(mock.last_frozen(), Some(2));
            assert_eq!(ser(&out), ser(&msgs), "reason {reason}");
        }
    }

    #[tokio::test]
    async fn fail_open_keeps_replayed_prefix_and_cache_markers() {
        let mock = spawn_mock(default_responder()).await;
        let ledger = new_ledger();
        let (out1, _) = run(&rt(&ledger, Some(mock.port)), turn1()).await;

        let failing = spawn_mock(Arc::new(|_| Reply::Status(500))).await;
        let marker = json!({"type":"ephemeral"});
        let mut t2 = turn2();
        t2[4]["content"][0]["cache_control"] = marker.clone();
        let (out2, o2) = run(&rt(&ledger, Some(failing.port)), t2.clone()).await;
        assert_eq!(
            o2,
            Outcome::FailOpen {
                replayed: 3,
                reason: "http"
            }
        );
        assert_eq!(ser(&out2[0..3]), ser(&out1[0..3]));
        assert_eq!(ser(&out2[3..]), ser(&t2[3..]));
    }

    #[tokio::test]
    async fn missing_model_fails_open_but_replays() {
        let mock = spawn_mock(default_responder()).await;
        let ledger = new_ledger();
        let (out1, _) = run(&rt(&ledger, Some(mock.port)), turn1()).await;
        let calls = mock.calls();
        let mut b = body(turn2());
        b.as_object_mut().unwrap().remove("model");
        let (out, o) = rt(&ledger, Some(mock.port))
            .process_request(&AppType::Claude, "/v1/messages", b)
            .await;
        assert_eq!(
            o,
            Outcome::FailOpen {
                replayed: 3,
                reason: "model"
            }
        );
        assert_eq!(mock.calls(), calls);
        assert_eq!(
            ser(&out["messages"].as_array().unwrap()[0..3]),
            ser(&out1[0..3])
        );
    }

    #[tokio::test]
    async fn timeout_fails_open_with_intact_prefix() {
        let ledger = new_ledger();
        let fast = spawn_mock(default_responder()).await;
        let (out1, _) = run(&rt(&ledger, Some(fast.port)), turn1()).await;

        let slow = spawn_mock(Arc::new(|req| {
            Reply::Slow(
                Duration::from_secs(2),
                json!({"messages": fake_compress(req)}),
            )
        }))
        .await;
        let r =
            HeadroomRuntime::for_test(ledger.clone(), Some(slow.port), Duration::from_millis(200));
        let (out2, o2) = run(&r, turn2()).await;
        assert_eq!(
            o2,
            Outcome::FailOpen {
                replayed: 3,
                reason: "timeout"
            }
        );
        assert_eq!(ser(&out2[0..3]), ser(&out1[0..3]));
        assert_eq!(ser(&out2[3..]), ser(&turn2()[3..]));
    }

    #[tokio::test]
    async fn responses_compresses_only_tail_slots() {
        let mock = spawn_mock(default_responder()).await;
        let r = rt(&new_ledger(), Some(mock.port));
        let b: Value =
            serde_json::from_str(include_str!("testdata/responses_body_sample.json")).unwrap();
        let orig = b["input"].as_array().unwrap().clone();
        let (out, o) = r.process_request(&AppType::Codex, "/v1/responses", b).await;
        assert!(
            matches!(
                o,
                Outcome::Compressed {
                    replayed: 0,
                    frozen: 3,
                    ..
                }
            ),
            "{o:?}"
        );
        let out = out["input"].as_array().unwrap();
        assert_eq!(out[3]["output"], "<c>");
        assert_eq!(out[3]["call_id"], orig[3]["call_id"]);
        for i in 0..3 {
            assert_eq!(ser(&out[i..=i]), ser(&orig[i..=i]));
        }
        let req = mock.last();
        let msgs = req["messages"].as_array().unwrap();
        assert_eq!(msgs.len(), 1);
        assert_eq!(msgs[0]["role"], "tool");
        assert_eq!(msgs[0]["tool_call_id"], "call_1");
        assert!(req["config"].get("frozen_message_count").is_none());
    }

    #[tokio::test]
    async fn race_first_writer_wins() {
        let ledger = new_ledger();
        let hashes = wire::chain_hashes(&AppType::Claude, WireFormat::Anthropic, &turn1());
        let winner = user("WINNER");
        let (l, h, w) = (ledger.clone(), hashes[0], winner.clone());
        let mock = spawn_mock(Arc::new(move |req| {
            l.record(&[(h, w.clone())]).unwrap();
            ok_reply(fake_compress(req))
        }))
        .await;
        let (out, o) = run(&rt(&ledger, Some(mock.port)), turn1()).await;
        assert!(matches!(o, Outcome::Compressed { .. }));
        assert_eq!(out[0], winner);
    }

    #[tokio::test]
    async fn stats_accumulate() {
        // First call compresses, every later call gets HTTP 500.
        let calls = Arc::new(Mutex::new(0usize));
        let mock = spawn_mock(Arc::new(move |req| {
            let mut c = calls.lock().unwrap();
            *c += 1;
            if *c == 1 {
                ok_reply(fake_compress(req))
            } else {
                Reply::Status(500)
            }
        }))
        .await;
        let r = rt(&new_ledger(), Some(mock.port));
        run(&r, turn1()).await;
        run(&r, turn2()).await;
        let s = r.stats();
        assert_eq!(s.requests_compressed, 1);
        assert_eq!((s.tokens_before, s.tokens_after), (100, 10));
        assert_eq!(s.replays, 1);
        assert_eq!(s.fail_opens.get("http"), Some(&1));

        r.reset_stats();
        let s = r.stats();
        assert_eq!((s.requests_compressed, s.replays), (0, 0));
        assert!(s.fail_opens.is_empty());
    }

    #[tokio::test]
    async fn floats_survive_replay_byte_identically() {
        let mock = spawn_mock(default_responder()).await;
        let ledger = new_ledger();
        let raw = r#"{"model":"claude-x","temperature":0.7,"messages":[
            {"role":"user","content":[{"type":"text","text":"hi"}]},
            {"role":"assistant","content":[{"type":"tool_use","id":"tu1","name":"calc","input":{"a":0.1,"b":1e-7,"c":3.141592653589793}}]},
            {"role":"user","content":[{"type":"tool_result","tool_use_id":"tu1","content":[{"type":"text","text":"ok"}]}]},
            {"role":"assistant","content":[{"type":"text","text":"done"}]},
            {"role":"user","content":[{"type":"text","text":"again"}]}]}"#;
        let b: Value = serde_json::from_str(raw).unwrap();
        let (_, o1) = rt(&ledger, Some(mock.port))
            .process_request(&AppType::Claude, "/v1/messages", b.clone())
            .await;
        assert!(matches!(o1, Outcome::Compressed { .. }));
        // Replay turn with Headroom stopped.
        let (out, o2) = rt(&ledger, None)
            .process_request(&AppType::Claude, "/v1/messages", b)
            .await;
        assert_eq!(o2, Outcome::Replayed { replayed: 5 });
        let text = serde_json::to_string(&out).unwrap();
        assert!(text.contains(r#""temperature":0.7"#), "{text}");
        assert!(
            text.contains(r#""input":{"a":0.1,"b":1e-7,"c":3.141592653589793}"#),
            "{text}"
        );
    }

    #[tokio::test]
    async fn ledger_open_failure_is_retried_after_the_gate() {
        let dir = tempfile::tempdir().unwrap();
        let sub = dir.path().join("missing");
        let r = HeadroomRuntime::for_ledger_path(sub.join(LEDGER_FILE), Duration::from_millis(300));
        // Parent directory missing: open fails, request is not applicable.
        let (_, o) = run(&r, turn1()).await;
        assert_eq!(o, Outcome::NotApplicable);
        std::fs::create_dir(&sub).unwrap();
        // Inside the retry gate no new attempt is made.
        assert!(r.ledger().await.is_none());
        tokio::time::sleep(Duration::from_millis(350)).await;
        assert!(r.ledger().await.is_some());
        assert!(sub.join(LEDGER_FILE).exists());
        // A success is cached.
        assert!(r.ledger().await.is_some());
    }
}
