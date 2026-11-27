//! Headroom binary detection and child-process lifecycle.

use super::client::{CompressConfig, CompressRequest, HeadroomClient};
use super::config::HeadroomConfig;
use serde::Serialize;
use std::collections::VecDeque;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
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
const STOP_GRACE: Duration = Duration::from_secs(5);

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
}

pub struct HeadroomProcess {
    inner: Arc<Inner>,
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

    fn set(&self, st: HeadroomStatus) {
        *self.status.lock().unwrap() = st.clone();
        let cb = self.on_change.lock().unwrap().clone();
        if let Some(cb) = cb {
            cb(st);
        }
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
        let tx = self.stop_tx.lock().unwrap().take();
        if let Some(tx) = tx {
            let (ack_tx, ack_rx) = oneshot::channel();
            if tx.send(ack_tx).is_ok() {
                let _ = ack_rx.await;
            }
        }
        *self.pid.lock().unwrap() = None;
    }
}

impl HeadroomProcess {
    pub fn new() -> Self {
        Self {
            inner: Arc::new(Inner {
                status: Mutex::new(HeadroomStatus::Stopped {
                    crashed: false,
                    last_stderr: vec![],
                }),
                stderr: Mutex::new(VecDeque::new()),
                pid: Mutex::new(None),
                stop_tx: Mutex::new(None),
                on_change: Mutex::new(None),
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

    pub async fn start(
        &self,
        bin: &HeadroomBinary,
        port: u16,
        on_change: impl Fn(HeadroomStatus) + Send + Sync + 'static,
    ) -> HeadroomStatus {
        let inner = self.inner.clone();
        // Claim the Starting slot atomically so concurrent starts are no-ops.
        {
            let mut cur = inner.status.lock().unwrap();
            if matches!(
                &*cur,
                HeadroomStatus::Starting | HeadroomStatus::Running { .. }
            ) {
                return cur.clone();
            }
            *cur = HeadroomStatus::Starting;
        }
        *inner.on_change.lock().unwrap() = Some(Arc::new(on_change));
        inner.stderr.lock().unwrap().clear();
        inner.set(HeadroomStatus::Starting);

        let client = HeadroomClient::new(port);
        if client.healthy().await {
            let st = HeadroomStatus::Running {
                pid: None,
                port,
                external: true,
            };
            inner.set(st.clone());
            return st;
        }

        let mut cmd = tokio::process::Command::new(&bin.path);
        cmd.args(["proxy", "--host", "127.0.0.1", "--port", &port.to_string()])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true);
        let mut child = match cmd.spawn() {
            Ok(c) => c,
            Err(e) => return self.fail(format!("failed to spawn headroom: {e}")),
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

        // Wait for health; the supervisor flips status away from Starting if the child dies.
        let deadline = tokio::time::Instant::now() + HEALTH_DEADLINE;
        loop {
            if self.status() != HeadroomStatus::Starting {
                return self.status();
            }
            if client.healthy().await {
                break;
            }
            if tokio::time::Instant::now() >= deadline {
                inner.terminate_child().await;
                return self.fail("headroom did not become healthy within 120s".into());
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
            if self.status() != HeadroomStatus::Starting {
                return self.status();
            }
            inner.terminate_child().await;
            return self.fail(format!("headroom warm-up failed: {}", e.reason()));
        }

        let pid = *inner.pid.lock().unwrap();
        let st = HeadroomStatus::Running {
            pid,
            port,
            external: false,
        };
        if inner.set_if(|s| *s == HeadroomStatus::Starting, st.clone()) {
            st
        } else {
            self.status()
        }
    }

    fn fail(&self, message: String) -> HeadroomStatus {
        let st = HeadroomStatus::Error {
            message,
            last_stderr: self.inner.lines(),
        };
        self.inner.set(st.clone());
        st
    }

    pub async fn stop(&self) -> HeadroomStatus {
        match self.status() {
            HeadroomStatus::Running { external: true, .. } => return self.status(),
            HeadroomStatus::Running { .. } | HeadroomStatus::Starting => {}
            other => return other,
        }
        // Mark intent first so the supervisor's exit is not reported as a crash.
        self.inner.terminate_child().await;
        let st = HeadroomStatus::Stopped {
            crashed: false,
            last_stderr: self.inner.lines(),
        };
        self.inner.set(st.clone());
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
            .start(&bogus("/nonexistent/headroom"), port, move |s| {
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
        assert_eq!(p.stop().await, want);
        assert_eq!(p.status(), want);
        assert_eq!(seen.lock().unwrap().last(), Some(&want));
    }

    #[tokio::test]
    async fn start_with_missing_binary_errors() {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        drop(l);
        let p = HeadroomProcess::new();
        let st = p.start(&bogus("/nonexistent/headroom"), port, |_| {}).await;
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
