//! Headroom binary detection and child-process lifecycle.

use super::client::{CompressConfig, CompressRequest, HeadroomClient};
use super::config::HeadroomConfig;
use serde::Serialize;
use std::collections::VecDeque;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::sync::oneshot;

#[cfg(windows)]
const EXE: &str = "headroom.exe";
#[cfg(not(windows))]
const EXE: &str = "headroom";

const STDERR_LINES: usize = 50;
const HEALTH_POLL: Duration = Duration::from_millis(500);
const HEALTH_DEADLINE: Duration = Duration::from_secs(120);
const WARMUP_TIMEOUT: Duration = Duration::from_secs(120);
const VERSION_TIMEOUT: Duration = Duration::from_secs(5);
#[cfg(unix)]
const STOP_GRACE: Duration = Duration::from_secs(5);

/// How CC Switch launches the Headroom child beyond binary and port.
#[derive(Debug, Default, Clone)]
pub struct SpawnOptions {
    pub env: Vec<(String, String)>,
    pub extra_args: Vec<String>,
    /// Reset Headroom's dashboard session right before spawning (not when attaching).
    pub fresh_session: bool,
}

/// `"headroom, version 0.45.0"` -> `"0.45.0"`; scans every line.
pub fn parse_version(output: &str) -> Option<String> {
    output.lines().find_map(|l| {
        let rest = l.trim().strip_prefix("headroom, version ")?;
        let v = rest.split_whitespace().next()?;
        v.chars().next()?.is_ascii_digit().then(|| v.to_string())
    })
}

pub fn candidate_paths(
    custom: Option<&Path>,
    home: &Path,
    path_env: Option<&OsStr>,
) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = Vec::new();
    if let Some(c) = custom {
        v.push(c.to_path_buf());
    }
    if let Some(pe) = path_env {
        v.extend(std::env::split_paths(pe).map(|d| d.join(EXE)));
    }
    v.push(home.join(".local/bin").join(EXE));
    v.push(home.join(".local/share/uv/tools/headroom-ai/bin").join(EXE));
    v.push(PathBuf::from("/opt/homebrew/bin").join(EXE));
    v.push(PathBuf::from("/usr/local/bin").join(EXE));
    #[cfg(windows)]
    {
        if let Some(appdata) = std::env::var_os("APPDATA") {
            v.push(
                PathBuf::from(appdata)
                    .join("Python")
                    .join("Scripts")
                    .join(EXE),
            );
        }
        v.push(home.join(".local").join("bin").join(EXE));
    }
    let mut seen = std::collections::HashSet::new();
    v.retain(|p| seen.insert(p.clone()));
    v
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HeadroomBinary {
    pub path: PathBuf,
    pub version: String,
}

async fn probe(path: &Path) -> Option<String> {
    if !path.is_file() {
        return None;
    }
    let mut cmd = tokio::process::Command::new(path);
    cmd.arg("--version")
        .stdin(std::process::Stdio::null())
        .kill_on_drop(true);
    let out = tokio::time::timeout(VERSION_TIMEOUT, cmd.output())
        .await
        .ok()?
        .ok()?;
    if !out.status.success() {
        return None;
    }
    parse_version(&String::from_utf8_lossy(&out.stdout))
}

pub async fn detect(config: &HeadroomConfig) -> Option<HeadroomBinary> {
    let home = dirs::home_dir().unwrap_or_default();
    let path_env = std::env::var_os("PATH");
    let custom = config
        .binary_path
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(PathBuf::from);
    for path in candidate_paths(custom.as_deref(), &home, path_env.as_deref()) {
        if let Some(version) = probe(&path).await {
            return Some(HeadroomBinary { path, version });
        }
    }
    None
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(
    tag = "state",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum HeadroomStatus {
    NotInstalled,
    Stopped {
        crashed: bool,
        last_stderr: Vec<String>,
    },
    Starting,
    Running {
        pid: Option<u32>,
        port: u16,
        external: bool,
    },
    Error {
        message: String,
        last_stderr: Vec<String>,
    },
}

type OnChange = Arc<dyn Fn(HeadroomStatus) + Send + Sync>;
type StopReq = oneshot::Sender<()>;

struct Inner {
    status: Mutex<HeadroomStatus>,
    stderr: Mutex<VecDeque<String>>,
    pid: Mutex<Option<u32>>,
    stop_tx: Mutex<Option<oneshot::Sender<StopReq>>>,
    on_change: Mutex<Option<OnChange>>,
    /// Bumped (under the status lock) each time a start claims the Starting slot.
    generation: AtomicU64,
    /// True while stop() is tearing the child down; status stays Starting/Running meanwhile.
    stopping: AtomicBool,
    #[cfg(test)]
    probe_delay: Mutex<Duration>,
}

pub struct HeadroomProcess {
    inner: Arc<Inner>,
    /// Serializes spawn/teardown. Never held across the health/warm-up waits.
    lifecycle: tokio::sync::Mutex<()>,
}

impl Default for HeadroomProcess {
    fn default() -> Self {
        Self::new()
    }
}

impl Inner {
    fn lines(&self) -> Vec<String> {
        self.stderr.lock().unwrap().iter().cloned().collect()
    }

    /// Transition only if the current status satisfies `pred`; returns whether it fired.
    fn set_if(&self, pred: impl Fn(&HeadroomStatus) -> bool, st: HeadroomStatus) -> bool {
        {
            let mut cur = self.status.lock().unwrap();
            if !pred(&cur) {
                return false;
            }
            *cur = st.clone();
        }
        let cb = self.on_change.lock().unwrap().clone();
        if let Some(cb) = cb {
            cb(st);
        }
        true
    }

    /// Ask the supervisor to terminate the child and wait until it is gone.
    async fn terminate_child(&self) {
        let mine = *self.pid.lock().unwrap();
        let tx = self.stop_tx.lock().unwrap().take();
        if let Some(tx) = tx {
            let (ack_tx, ack_rx) = oneshot::channel();
            if tx.send(ack_tx).is_ok() {
                let _ = ack_rx.await;
            }
        }
        let mut pid = self.pid.lock().unwrap();
        if *pid == mine {
            *pid = None;
        }
    }

    fn fire(&self, st: HeadroomStatus) {
        let cb = self.on_change.lock().unwrap().clone();
        if let Some(cb) = cb {
            cb(st);
        }
    }

    /// True while `gen` is still the live start attempt and nobody is stopping it.
    fn live(&self, cur: &HeadroomStatus, gen: u64) -> bool {
        *cur == HeadroomStatus::Starting
            && self.generation.load(Ordering::SeqCst) == gen
            && !self.stopping.load(Ordering::SeqCst)
    }
}

impl HeadroomProcess {
    pub fn new() -> Self {
        Self {
            lifecycle: tokio::sync::Mutex::new(()),
            inner: Arc::new(Inner {
                status: Mutex::new(HeadroomStatus::Stopped {
                    crashed: false,
                    last_stderr: vec![],
                }),
                stderr: Mutex::new(VecDeque::new()),
                pid: Mutex::new(None),
                stop_tx: Mutex::new(None),
                on_change: Mutex::new(None),
                generation: AtomicU64::new(0),
                stopping: AtomicBool::new(false),
                #[cfg(test)]
                probe_delay: Mutex::new(Duration::ZERO),
            }),
        }
    }

    pub fn status(&self) -> HeadroomStatus {
        self.inner.status.lock().unwrap().clone()
    }

    pub fn running_port(&self) -> Option<u16> {
        match &*self.inner.status.lock().unwrap() {
            HeadroomStatus::Running { port, .. } => Some(*port),
            _ => None,
        }
    }

    #[cfg(test)]
    pub async fn start(
        &self,
        bin: &HeadroomBinary,
        port: u16,
        env: &[(&str, &str)],
        on_change: impl Fn(HeadroomStatus) + Send + Sync + 'static,
    ) -> HeadroomStatus {
        let opts = SpawnOptions {
            env: env
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
            ..SpawnOptions::default()
        };
        self.start_with(bin, port, opts, on_change).await
    }

    pub async fn start_with(
        &self,
        bin: &HeadroomBinary,
        port: u16,
        opts: SpawnOptions,
        on_change: impl Fn(HeadroomStatus) + Send + Sync + 'static,
    ) -> HeadroomStatus {
        let inner = self.inner.clone();
        // Claim the Starting slot atomically so concurrent starts are no-ops.
        let gen = {
            let mut cur = inner.status.lock().unwrap();
            if matches!(
                &*cur,
                HeadroomStatus::Starting | HeadroomStatus::Running { .. }
            ) {
                return cur.clone();
            }
            *cur = HeadroomStatus::Starting;
            inner.generation.fetch_add(1, Ordering::SeqCst) + 1
        };
        *inner.on_change.lock().unwrap() = Some(Arc::new(on_change));
        inner.stderr.lock().unwrap().clear();
        inner.fire(HeadroomStatus::Starting);

        // Every later write is conditional on this attempt still being live.
        let transition = |st: HeadroomStatus| -> bool {
            {
                let mut cur = inner.status.lock().unwrap();
                if !inner.live(&cur, gen) {
                    return false;
                }
                *cur = st.clone();
            }
            inner.fire(st);
            true
        };

        let client = HeadroomClient::new(port);
        let external = client.healthy().await;
        #[cfg(test)]
        {
            let d = *inner.probe_delay.lock().unwrap();
            tokio::time::sleep(d).await;
        }
        if external {
            let st = HeadroomStatus::Running {
                pid: None,
                port,
                external: true,
            };
            if transition(st.clone()) {
                return st;
            }
            return self.status();
        }

        if opts.fresh_session {
            super::session::reset_dashboard_session();
        }
        let mut cmd = tokio::process::Command::new(&bin.path);
        cmd.args(["proxy", "--host", "127.0.0.1", "--port", &port.to_string()])
            .args(&opts.extra_args)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true);
        cmd.envs(opts.env.iter().map(|(k, v)| (k.as_str(), v.as_str())));
        // Spawn section: under the lifecycle lock (so it cannot interleave with a stop's
        // teardown) and re-checking liveness, so a stop during the probe means no spawn.
        {
            let _lc = self.lifecycle.lock().await;
            let cur = inner.status.lock().unwrap();
            if !inner.live(&cur, gen) {
                return cur.clone();
            }
            let mut child = match cmd.spawn() {
                Ok(c) => c,
                Err(e) => {
                    drop(cur);
                    return self.fail(gen, format!("failed to spawn headroom: {e}"));
                }
            };
            *inner.pid.lock().unwrap() = child.id();
            if let Some(err) = child.stderr.take() {
                let i = inner.clone();
                tokio::spawn(async move {
                    let mut lines = BufReader::new(err).lines();
                    while let Ok(Some(l)) = lines.next_line().await {
                        let mut q = i.stderr.lock().unwrap();
                        if q.len() >= STDERR_LINES {
                            q.pop_front();
                        }
                        q.push_back(l);
                    }
                });
            }
            let (stop_tx, stop_rx) = oneshot::channel::<StopReq>();
            *inner.stop_tx.lock().unwrap() = Some(stop_tx);
            tokio::spawn(supervise(inner.clone(), child, stop_rx));
        }

        // Wait for health; the supervisor flips status away from Starting if the child dies.
        let deadline = tokio::time::Instant::now() + HEALTH_DEADLINE;
        loop {
            {
                let cur = inner.status.lock().unwrap();
                if !inner.live(&cur, gen) {
                    return cur.clone();
                }
            }
            if client.healthy().await {
                break;
            }
            if tokio::time::Instant::now() >= deadline {
                return self
                    .fail_and_kill(gen, "headroom did not become healthy within 120s".into())
                    .await;
            }
            tokio::time::sleep(HEALTH_POLL).await;
        }

        // /health reports healthy while the model is still warming; compress once first.
        let warm = CompressRequest {
            model: "claude-sonnet-4-5".into(),
            messages: vec![serde_json::json!({"role":"user","content":"warmup"})],
            config: CompressConfig::default(),
        };
        if let Err(e) = client.compress(&warm, WARMUP_TIMEOUT).await {
            return self
                .fail_and_kill(gen, format!("headroom warm-up failed: {}", e.reason()))
                .await;
        }

        let pid = *inner.pid.lock().unwrap();
        let st = HeadroomStatus::Running {
            pid,
            port,
            external: false,
        };
        if transition(st.clone()) {
            st
        } else {
            self.status()
        }
    }

    /// Error transition, only if this attempt is still the live Starting one.
    fn fail(&self, gen: u64, message: String) -> HeadroomStatus {
        let st = HeadroomStatus::Error {
            message,
            last_stderr: self.inner.lines(),
        };
        {
            let mut cur = self.inner.status.lock().unwrap();
            if !self.inner.live(&cur, gen) {
                return cur.clone();
            }
            *cur = st.clone();
        }
        self.inner.fire(st.clone());
        st
    }

    /// Kill the child of attempt `gen` (if it is still ours), then report the failure.
    async fn fail_and_kill(&self, gen: u64, message: String) -> HeadroomStatus {
        {
            let _lc = self.lifecycle.lock().await;
            if self.inner.generation.load(Ordering::SeqCst) == gen {
                self.inner.terminate_child().await;
            }
        }
        self.fail(gen, message)
    }

    /// Re-probe an attached external instance. If it no longer answers `/health`, move to
    /// Stopped (we never owned it, so nothing is killed) and notify listeners.
    pub async fn recheck_external(&self) -> HeadroomStatus {
        let port = match &*self.inner.status.lock().unwrap() {
            HeadroomStatus::Running {
                external: true,
                port,
                ..
            } => *port,
            other => return other.clone(),
        };
        if !HeadroomClient::new(port).healthy().await {
            let last = self.inner.lines();
            self.inner.set_if(
                |s| matches!(s, HeadroomStatus::Running { external: true, port: p, .. } if *p == port),
                HeadroomStatus::Stopped {
                    crashed: false,
                    last_stderr: last,
                },
            );
        }
        self.status()
    }

    pub async fn stop(&self) -> HeadroomStatus {
        let _lc = self.lifecycle.lock().await;
        // Status stays Starting/Running during teardown: a concurrent start() is a no-op
        // and kill_now() still hard-kills during the graceful wait.
        {
            let cur = self.inner.status.lock().unwrap();
            match &*cur {
                HeadroomStatus::Running {
                    external: false, ..
                }
                | HeadroomStatus::Starting => {
                    self.inner.stopping.store(true, Ordering::SeqCst);
                }
                HeadroomStatus::Running { external: true, .. } => {
                    // Detach only: the instance is not ours, so nothing is killed.
                    drop(cur);
                    let st = HeadroomStatus::Stopped {
                        crashed: false,
                        last_stderr: vec![],
                    };
                    *self.inner.status.lock().unwrap() = st.clone();
                    self.inner.fire(st.clone());
                    return st;
                }
                other => return other.clone(),
            }
        }
        self.inner.terminate_child().await;
        tokio::time::sleep(Duration::from_millis(50)).await;
        let st = HeadroomStatus::Stopped {
            crashed: false,
            last_stderr: self.inner.lines(),
        };
        {
            let mut cur = self.inner.status.lock().unwrap();
            *cur = st.clone();
            self.inner.stopping.store(false, Ordering::SeqCst);
        }
        self.inner.fire(st.clone());
        st
    }

    /// Synchronous, best-effort kill for app exit. Never blocks on the runtime.
    pub fn kill_now(&self) {
        let pid = self.inner.pid.lock().unwrap().take();
        let running_own = matches!(
            &*self.inner.status.lock().unwrap(),
            HeadroomStatus::Running {
                external: false,
                ..
            } | HeadroomStatus::Starting
        );
        if let (Some(pid), true) = (pid, running_own) {
            hard_kill(pid);
        }
    }
}

#[cfg(unix)]
fn hard_kill(pid: u32) {
    unsafe {
        libc::kill(pid as libc::pid_t, libc::SIGKILL);
    }
}

#[cfg(windows)]
fn hard_kill(pid: u32) {
    let _ = std::process::Command::new("taskkill")
        .args(["/PID", &pid.to_string(), "/T", "/F"])
        .output();
}

async fn graceful_stop(child: &mut tokio::process::Child) {
    #[cfg(unix)]
    {
        if let Some(pid) = child.id() {
            unsafe {
                libc::kill(pid as libc::pid_t, libc::SIGTERM);
            }
            if tokio::time::timeout(STOP_GRACE, child.wait()).await.is_ok() {
                return;
            }
        }
    }
    let _ = child.start_kill();
    let _ = child.wait().await;
}

async fn supervise(
    inner: Arc<Inner>,
    mut child: tokio::process::Child,
    stop_rx: oneshot::Receiver<StopReq>,
) {
    tokio::select! {
        req = stop_rx => {
            graceful_stop(&mut child).await;
            if let Ok(ack) = req {
                let _ = ack.send(());
            }
        }
        exit = child.wait() => {
            *inner.pid.lock().unwrap() = None;
            // Give the stderr reader a moment to drain the final lines.
            tokio::time::sleep(Duration::from_millis(50)).await;
            let last = inner.lines();
            let code = exit.ok().and_then(|s| s.code());
            let msg = format!("headroom exited during startup (code {code:?})");
            let _ = inner.set_if(
                |s| matches!(s, HeadroomStatus::Starting),
                HeadroomStatus::Error { message: msg, last_stderr: last.clone() },
            ) || inner.set_if(
                |s| matches!(s, HeadroomStatus::Running { external: false, .. }),
                HeadroomStatus::Stopped { crashed: true, last_stderr: last },
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{routing::get, Router};

    #[test]
    fn parse_version_variants() {
        assert_eq!(
            parse_version("headroom, version 0.45.0\n").as_deref(),
            Some("0.45.0")
        );
        assert_eq!(
            parse_version("warn: x\nheadroom, version 1.2.3\nmore\n").as_deref(),
            Some("1.2.3")
        );
        assert_eq!(parse_version("garbage"), None);
        assert_eq!(parse_version(""), None);
    }

    #[test]
    fn candidate_paths_without_path_env_includes_local_bin() {
        let custom = Path::new("/custom/headroom");
        let v = candidate_paths(Some(custom), Path::new("/h"), None);
        assert_eq!(v[0], PathBuf::from("/custom/headroom"));
        assert!(v.contains(&PathBuf::from("/h/.local/bin").join(EXE)));
        assert!(v.contains(&PathBuf::from("/h/.local/share/uv/tools/headroom-ai/bin").join(EXE)));
        let mut dedup = v.clone();
        dedup.sort();
        dedup.dedup();
        assert_eq!(dedup.len(), v.len());
    }

    #[test]
    fn candidate_paths_dedups_path_env_and_orders() {
        let pe = std::env::join_paths(["/a", "/h/.local/bin"]).unwrap();
        let v = candidate_paths(None, Path::new("/h"), Some(&pe));
        assert_eq!(v[0], PathBuf::from("/a").join(EXE));
        assert_eq!(v[1], PathBuf::from("/h/.local/bin").join(EXE));
        assert_eq!(
            v.iter()
                .filter(|p| **p == PathBuf::from("/h/.local/bin").join(EXE))
                .count(),
            1
        );
    }

    #[test]
    fn status_serde_shape() {
        let r = HeadroomStatus::Running {
            pid: Some(1),
            port: 8787,
            external: false,
        };
        assert_eq!(
            serde_json::to_string(&r).unwrap(),
            r#"{"state":"running","pid":1,"port":8787,"external":false}"#
        );
        let s = HeadroomStatus::Stopped {
            crashed: false,
            last_stderr: vec![],
        };
        assert_eq!(
            serde_json::to_string(&s).unwrap(),
            r#"{"state":"stopped","crashed":false,"lastStderr":[]}"#
        );
    }

    fn bogus(p: &str) -> HeadroomBinary {
        HeadroomBinary {
            path: PathBuf::from(p),
            version: "0.0.0".into(),
        }
    }

    #[tokio::test]
    async fn start_attaches_to_external_instance() {
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = l.local_addr().unwrap().port();
        let app = Router::new().route(
            "/health",
            get(|| async { include_str!("testdata/health_ok.json") }),
        );
        tokio::spawn(async move {
            axum::serve(l, app).await.unwrap();
        });
        let p = HeadroomProcess::new();
        let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let s2 = seen.clone();
        let st = p
            .start(&bogus("/nonexistent/headroom"), port, &[], move |s| {
                s2.lock().unwrap().push(s)
            })
            .await;
        let want = HeadroomStatus::Running {
            pid: None,
            port,
            external: true,
        };
        assert_eq!(st, want);
        assert_eq!(p.running_port(), Some(port));
        // Stop on an external instance only detaches.
        let stopped = HeadroomStatus::Stopped {
            crashed: false,
            last_stderr: vec![],
        };
        assert_eq!(p.stop().await, stopped);
        assert_eq!(p.status(), stopped);
        assert_eq!(seen.lock().unwrap().last(), Some(&stopped));
    }

    #[tokio::test]
    async fn recheck_external_stops_when_health_dies_and_keeps_when_healthy() {
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = l.local_addr().unwrap().port();
        let app = Router::new().route(
            "/health",
            get(|| async { include_str!("testdata/health_ok.json") }),
        );
        let server = tokio::spawn(async move {
            axum::serve(l, app).await.unwrap();
        });
        let p = HeadroomProcess::new();
        let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let s2 = seen.clone();
        p.start(&bogus("/nonexistent/headroom"), port, &[], move |s| {
            s2.lock().unwrap().push(s)
        })
        .await;
        // Healthy: unchanged.
        assert!(matches!(
            p.recheck_external().await,
            HeadroomStatus::Running { external: true, .. }
        ));
        // Server dies: transitions to Stopped and emits.
        server.abort();
        let _ = server.await;
        let st = p.recheck_external().await;
        assert!(
            matches!(st, HeadroomStatus::Stopped { crashed: false, .. }),
            "{st:?}"
        );
        assert_eq!(p.running_port(), None);
        assert!(matches!(
            seen.lock().unwrap().last(),
            Some(HeadroomStatus::Stopped { .. })
        ));
    }

    #[tokio::test]
    async fn start_with_missing_binary_errors() {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        drop(l);
        let p = HeadroomProcess::new();
        let st = p
            .start(&bogus("/nonexistent/headroom"), port, &[], |_| {})
            .await;
        assert!(matches!(st, HeadroomStatus::Error { .. }), "{st:?}");
        assert_eq!(p.running_port(), None);
    }

    #[test]
    fn initial_status_is_stopped() {
        assert_eq!(
            HeadroomProcess::new().status(),
            HeadroomStatus::Stopped {
                crashed: false,
                last_stderr: vec![]
            }
        );
    }
}

#[cfg(all(test, unix))]
mod lifecycle_tests {
    use super::*;
    use axum::extract::State;
    use axum::http::StatusCode;
    use axum::routing::{get, post};
    use axum::Router;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct MockState {
        hits: AtomicUsize,
        always_degraded: bool,
        compress_status: u16,
        ready_marker: Option<PathBuf>,
    }

    async fn mock(always_degraded: bool, compress_status: u16) -> u16 {
        mock_with_marker(always_degraded, compress_status, None).await
    }

    async fn mock_with_marker(
        always_degraded: bool,
        compress_status: u16,
        ready_marker: Option<PathBuf>,
    ) -> u16 {
        let st = Arc::new(MockState {
            hits: AtomicUsize::new(0),
            always_degraded,
            compress_status,
            ready_marker,
        });
        let app = Router::new()
            .route(
                "/health",
                get(|State(s): State<Arc<MockState>>| async move {
                    let n = s.hits.fetch_add(1, Ordering::SeqCst);
                    if s.always_degraded
                        || n == 0
                        || s.ready_marker.as_ref().is_some_and(|path| !path.exists())
                    {
                        r#"{"status":"degraded"}"#
                    } else {
                        r#"{"status":"healthy"}"#
                    }
                }),
            )
            .route(
                "/v1/compress",
                post(|State(s): State<Arc<MockState>>| async move {
                    (
                        StatusCode::from_u16(s.compress_status).unwrap(),
                        r#"{"messages":[]}"#,
                    )
                }),
            )
            .with_state(st);
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = l.local_addr().unwrap().port();
        tokio::spawn(async move {
            axum::serve(l, app).await.unwrap();
        });
        port
    }

    fn script(dir: &Path, body: &str) -> HeadroomBinary {
        use std::os::unix::fs::PermissionsExt;
        let path = dir.join("fake-headroom");
        let full = format!(
            "#!/bin/sh\necho \"$@\" > \"{d}/args\"\ntouch \"{d}/marker\"\n{body}\n",
            d = dir.display()
        );
        std::fs::write(&path, full).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        HeadroomBinary {
            path,
            version: "0.0.0".into(),
        }
    }

    const LONG_RUN: &str = "trap 'kill $! 2>/dev/null; exit 0' TERM\nsleep 60 &\nwait";

    fn alive(pid: u32) -> bool {
        unsafe { libc::kill(pid as libc::pid_t, 0) == 0 }
    }

    async fn wait_status(
        p: &HeadroomProcess,
        f: impl Fn(&HeadroomStatus) -> bool,
    ) -> HeadroomStatus {
        for _ in 0..100 {
            let s = p.status();
            if f(&s) {
                return s;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        panic!("timed out; status = {:?}", p.status());
    }

    async fn wait_lines(p: &HeadroomProcess, n: usize) {
        for _ in 0..100 {
            if p.inner.stderr.lock().unwrap().len() >= n {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("stderr never reached {n} lines");
    }

    const ENV_PROBE: &str = "echo \"${HEADROOM_BEACON-unset}|${HEADROOM_TELEMETRY-unset}|${DO_NOT_TRACK-unset}|${LITELLM_LOCAL_MODEL_COST_MAP-unset}\" > \"$(dirname \"$0\")/env\"\n";

    async fn spawned_env(env: &[(&str, &str)]) -> String {
        let dir = tempfile::tempdir().unwrap();
        let bin = script(dir.path(), &format!("{ENV_PROBE}{LONG_RUN}"));
        let port = mock(false, 200).await;
        let p = HeadroomProcess::new();
        let st = p.start(&bin, port, env, |_| {}).await;
        assert!(matches!(st, HeadroomStatus::Running { .. }), "{st:?}");
        // The script writes the file right after exec; the health probe may beat it.
        let mut seen = String::new();
        for _ in 0..100 {
            seen = std::fs::read_to_string(dir.path().join("env")).unwrap_or_default();
            if !seen.is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        p.stop().await;
        seen.trim().to_string()
    }

    #[tokio::test]
    async fn spawn_applies_given_env() {
        use crate::headroom::config::TELEMETRY_OFF_ENV;
        assert_eq!(spawned_env(&TELEMETRY_OFF_ENV).await, "off|off|1|unset");
        let all = HeadroomConfig::default().spawn_env();
        assert_eq!(spawned_env(&all).await, "off|off|1|True");
    }

    async fn spawned_args(config: &HeadroomConfig) -> String {
        let dir = tempfile::tempdir().unwrap();
        let bin = script(dir.path(), LONG_RUN);
        let port = mock(false, 200).await;
        let p = HeadroomProcess::new();
        let opts = SpawnOptions {
            extra_args: config.spawn_args().into_iter().map(String::from).collect(),
            ..SpawnOptions::default()
        };
        let st = p.start_with(&bin, port, opts, |_| {}).await;
        assert!(matches!(st, HeadroomStatus::Running { .. }), "{st:?}");
        let mut seen = String::new();
        for _ in 0..100 {
            seen = std::fs::read_to_string(dir.path().join("args")).unwrap_or_default();
            if !seen.is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        p.stop().await;
        seen
    }

    #[tokio::test]
    async fn subscription_tracking_arg_follows_config() {
        let mut c = HeadroomConfig::default();
        assert!(spawned_args(&c)
            .await
            .contains("--no-subscription-tracking"));
        c.anthropic_subscription_tracking = true;
        assert!(!spawned_args(&c)
            .await
            .contains("--no-subscription-tracking"));
    }

    #[tokio::test]
    async fn spawn_without_env_leaves_inherited_values() {
        // Whatever the runner's own env holds must pass through untouched (we add nothing).
        let inherited = |k: &str| std::env::var(k).unwrap_or_else(|_| "unset".into());
        let expected = format!(
            "{}|{}|{}|{}",
            inherited("HEADROOM_BEACON"),
            inherited("HEADROOM_TELEMETRY"),
            inherited("DO_NOT_TRACK"),
            inherited("LITELLM_LOCAL_MODEL_COST_MAP")
        );
        assert_eq!(spawned_env(&[]).await, expected);
    }

    #[tokio::test]
    async fn spawns_with_args_runs_and_sigterm_stops() {
        let dir = tempfile::tempdir().unwrap();
        let bin = script(dir.path(), LONG_RUN);
        let port = mock(false, 200).await;
        let p = HeadroomProcess::new();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let s2 = seen.clone();
        let st = p
            .start(&bin, port, &[], move |s| s2.lock().unwrap().push(s))
            .await;
        let pid = match st {
            HeadroomStatus::Running {
                pid: Some(pid),
                port: pp,
                external: false,
            } => {
                assert_eq!(pp, port);
                pid
            }
            other => panic!("{other:?}"),
        };
        assert_eq!(
            std::fs::read_to_string(dir.path().join("args"))
                .unwrap()
                .trim(),
            format!("proxy --host 127.0.0.1 --port {port}")
        );
        assert!(alive(pid));
        let st = p.stop().await;
        assert!(
            matches!(st, HeadroomStatus::Stopped { crashed: false, .. }),
            "{st:?}"
        );
        assert!(!alive(pid));
        let seen = seen.lock().unwrap();
        assert_eq!(seen.first(), Some(&HeadroomStatus::Starting));
        assert!(seen
            .iter()
            .any(|s| matches!(s, HeadroomStatus::Running { .. })));
        assert!(matches!(
            seen.last(),
            Some(HeadroomStatus::Stopped { crashed: false, .. })
        ));
    }

    #[tokio::test]
    async fn crash_after_running_is_reported() {
        let dir = tempfile::tempdir().unwrap();
        let bin = script(dir.path(), "echo boom >&2\nexec sleep 60");
        let port = mock(false, 200).await;
        let p = HeadroomProcess::new();
        let st = p.start(&bin, port, &[], |_| {}).await;
        let HeadroomStatus::Running { pid: Some(pid), .. } = st else {
            panic!("{st:?}")
        };
        wait_lines(&p, 1).await;
        unsafe {
            libc::kill(pid as libc::pid_t, libc::SIGKILL);
        }
        let st = wait_status(&p, |s| matches!(s, HeadroomStatus::Stopped { .. })).await;
        match st {
            HeadroomStatus::Stopped {
                crashed,
                last_stderr,
            } => {
                assert!(crashed);
                assert_eq!(last_stderr, vec!["boom".to_string()]);
            }
            _ => unreachable!(),
        }
        assert_eq!(p.running_port(), None);
    }

    #[tokio::test]
    async fn warmup_http_500_errors_and_kills_child() {
        let dir = tempfile::tempdir().unwrap();
        let bin = script(dir.path(), LONG_RUN);
        // A fast mock must not fail warm-up before the spawned script has run.
        let port = mock_with_marker(false, 500, Some(dir.path().join("marker"))).await;
        let p = HeadroomProcess::new();
        let st = p.start(&bin, port, &[], |_| {}).await;
        assert!(matches!(st, HeadroomStatus::Error { .. }), "{st:?}");
        assert!(dir.path().join("args").is_file());
        assert_eq!(*p.inner.pid.lock().unwrap(), None);
        // The fake script is the only process with this path; make sure it is gone.
        let out = std::process::Command::new("pgrep")
            .args([
                "-f",
                &dir.path().join("fake-headroom").display().to_string(),
            ])
            .output()
            .unwrap();
        assert!(out.stdout.is_empty(), "child still alive");
    }

    #[tokio::test]
    async fn exit_during_startup_errors_with_stderr() {
        let dir = tempfile::tempdir().unwrap();
        let bin = script(dir.path(), "echo oops >&2\nexit 3");
        let port = mock(true, 200).await;
        let p = HeadroomProcess::new();
        let st = p.start(&bin, port, &[], |_| {}).await;
        match st {
            HeadroomStatus::Error { last_stderr, .. } => {
                assert_eq!(last_stderr, vec!["oops".to_string()])
            }
            other => panic!("{other:?}"),
        }
    }

    #[tokio::test]
    async fn stderr_ring_keeps_last_50() {
        let dir = tempfile::tempdir().unwrap();
        let bin = script(
            dir.path(),
            &format!("i=1\nwhile [ $i -le 100 ]; do echo l$i >&2; i=$((i+1)); done\n{LONG_RUN}"),
        );
        let port = mock(false, 200).await;
        let p = HeadroomProcess::new();
        p.start(&bin, port, &[], |_| {}).await;
        wait_lines(&p, 50).await;
        tokio::time::sleep(Duration::from_millis(300)).await;
        match p.stop().await {
            HeadroomStatus::Stopped { last_stderr, .. } => {
                let want: Vec<String> = (51..=100).map(|i| format!("l{i}")).collect();
                assert_eq!(last_stderr, want);
            }
            other => panic!("{other:?}"),
        }
    }

    const SLOW_TERM: &str =
        "echo x >> \"$(dirname \"$0\")/spawns\"\ntrap 'kill $! 2>/dev/null; sleep 1; exit 0' TERM\nsleep 5 &\nwait";

    fn script_alive(dir: &Path) -> bool {
        let out = std::process::Command::new("pgrep")
            .args(["-f", &dir.join("fake-headroom").display().to_string()])
            .output()
            .unwrap();
        !out.stdout.is_empty()
    }

    /// Wait until the fake script has reached its trap (it logs a spawn line first).
    async fn wait_script_ready(dir: &Path) {
        for _ in 0..100 {
            if dir.join("spawns").exists() {
                tokio::time::sleep(Duration::from_millis(150)).await;
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("script never started");
    }

    #[tokio::test]
    async fn start_during_stop_teardown_does_not_spawn() {
        let dir = tempfile::tempdir().unwrap();
        let bin = script(dir.path(), SLOW_TERM);
        let port = mock(false, 200).await;
        let p = Arc::new(HeadroomProcess::new());
        let st = p.start(&bin, port, &[], |_| {}).await;
        assert!(
            matches!(
                st,
                HeadroomStatus::Running {
                    external: false,
                    ..
                }
            ),
            "{st:?}"
        );
        wait_script_ready(dir.path()).await;
        let p2 = p.clone();
        let stopper = tokio::spawn(async move { p2.stop().await });
        tokio::time::sleep(Duration::from_millis(300)).await;
        // Mid-teardown: still reads as Running, so a second start is a no-op.
        let again = p.start(&bin, port, &[], |_| {}).await;
        assert!(
            matches!(
                again,
                HeadroomStatus::Running {
                    external: false,
                    ..
                }
            ),
            "{again:?}"
        );
        let fin = stopper.await.unwrap();
        assert!(
            matches!(fin, HeadroomStatus::Stopped { crashed: false, .. }),
            "{fin:?}"
        );
        assert!(matches!(p.status(), HeadroomStatus::Stopped { .. }));
        let spawns = std::fs::read_to_string(dir.path().join("spawns")).unwrap();
        assert_eq!(spawns.lines().count(), 1);
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(!script_alive(dir.path()), "fake child still alive");
    }

    #[tokio::test]
    async fn kill_now_during_graceful_wait_hard_kills() {
        let dir = tempfile::tempdir().unwrap();
        let bin = script(dir.path(), SLOW_TERM);
        let port = mock(false, 200).await;
        let p = Arc::new(HeadroomProcess::new());
        let st = p.start(&bin, port, &[], |_| {}).await;
        let HeadroomStatus::Running { pid: Some(pid), .. } = st else {
            panic!("{st:?}")
        };
        wait_script_ready(dir.path()).await;
        let p2 = p.clone();
        let stopper = tokio::spawn(async move { p2.stop().await });
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(
            matches!(p.status(), HeadroomStatus::Running { .. }),
            "{:?}",
            p.status()
        );
        let t = std::time::Instant::now();
        p.kill_now();
        for _ in 0..20 {
            if !alive(pid) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        assert!(!alive(pid), "kill_now did not kill during graceful wait");
        assert!(t.elapsed() < Duration::from_millis(900));
        let fin = stopper.await.unwrap();
        assert!(matches!(fin, HeadroomStatus::Stopped { .. }), "{fin:?}");
    }

    #[tokio::test]
    async fn stop_during_external_probe_never_spawns() {
        let dir = tempfile::tempdir().unwrap();
        let bin = script(dir.path(), LONG_RUN);
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        drop(l);
        let p = Arc::new(HeadroomProcess::new());
        *p.inner.probe_delay.lock().unwrap() = Duration::from_millis(600);
        let p2 = p.clone();
        let task = tokio::spawn(async move { p2.start(&bin, port, &[], |_| {}).await });
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_eq!(p.status(), HeadroomStatus::Starting);
        let st = p.stop().await;
        assert!(
            matches!(st, HeadroomStatus::Stopped { crashed: false, .. }),
            "{st:?}"
        );
        let started = task.await.unwrap();
        assert!(
            matches!(started, HeadroomStatus::Stopped { .. }),
            "{started:?}"
        );
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(
            !dir.path().join("marker").exists(),
            "child was spawned after stop"
        );
        assert!(matches!(p.status(), HeadroomStatus::Stopped { .. }));
    }
}

/// Tests against the user's real installed headroom. Run explicitly:
/// `cargo test headroom_real -- --ignored --test-threads=1`
#[cfg(all(test, unix))]
mod real_tests {
    use super::*;
    use crate::headroom::client::{CompressConfig, CompressRequest};

    fn free_port() -> u16 {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        l.local_addr().unwrap().port()
    }

    async fn real_bin() -> Option<HeadroomBinary> {
        let b = detect(&HeadroomConfig::default()).await;
        if b.is_none() {
            eprintln!("SKIP: headroom not installed");
        }
        b
    }

    async fn wait_gone(port: u16) -> bool {
        for _ in 0..20 {
            if !HeadroomClient::new(port).healthy().await {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
        false
    }

    #[tokio::test]
    #[ignore]
    async fn headroom_real_start_compress_stop() {
        let Some(bin) = real_bin().await else { return };
        let port = free_port();
        assert_ne!(port, 8787);
        let p = HeadroomProcess::new();
        let st = p.start(&bin, port, &[], |_| {}).await;
        assert!(
            matches!(
                st,
                HeadroomStatus::Running {
                    external: false,
                    pid: Some(_),
                    ..
                }
            ),
            "{st:?}"
        );
        let req = CompressRequest {
            model: "claude-sonnet-4-5".into(),
            messages: vec![serde_json::json!({"role":"user","content":"hello there"})],
            config: CompressConfig::default(),
        };
        let r = HeadroomClient::new(port)
            .compress(&req, Duration::from_secs(60))
            .await
            .expect("compress 200");
        assert!(!r.messages.is_empty());
        let st = p.stop().await;
        assert!(
            matches!(st, HeadroomStatus::Stopped { crashed: false, .. }),
            "{st:?}"
        );
        assert!(
            wait_gone(port).await,
            "port {port} still answers after stop"
        );
    }

    #[tokio::test]
    #[ignore]
    async fn headroom_real_crash_detected() {
        let Some(bin) = real_bin().await else { return };
        let port = free_port();
        let p = HeadroomProcess::new();
        let st = p.start(&bin, port, &[], |_| {}).await;
        let HeadroomStatus::Running { pid: Some(pid), .. } = st else {
            panic!("{st:?}")
        };
        unsafe {
            libc::kill(pid as libc::pid_t, libc::SIGKILL);
        }
        let mut crashed = false;
        for _ in 0..50 {
            if matches!(p.status(), HeadroomStatus::Stopped { crashed: true, .. }) {
                crashed = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        assert!(crashed, "{:?}", p.status());
        // A SIGKILLed parent may leave workers behind; report whether the port is free.
        eprintln!(
            "port still answering after parent SIGKILL: {}",
            !wait_gone(port).await
        );
        p.kill_now();
    }
}
