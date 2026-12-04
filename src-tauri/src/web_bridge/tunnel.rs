use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;
use std::{
    io::{BufRead, BufReader, Read},
    os::windows::io::OwnedHandle,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};
use tauri::Url;

use crate::credentials::SecretString;

pub(crate) const NODE_STATE_DIRECTORY: &str = "tsnet-state";
const SIDECAR: &str = "runtime/tailscale-funnel/tsnet-funnel.exe";
const SHUTDOWN_GRACE: Duration = Duration::from_secs(2);
const OBSERVE_INTERVAL: Duration = Duration::from_millis(50);
const MAX_EVENT_LINE: u64 = 8192;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Default)]
#[serde(rename_all = "camelCase")]
pub(crate) enum TunnelMode {
    #[default]
    Tailscale,
    Local,
}

impl<'de> Deserialize<'de> for TunnelMode {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(deserializer)?;
        Ok(if raw.trim().eq_ignore_ascii_case("local") {
            Self::Local
        } else {
            Self::Tailscale
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub(crate) enum TailscaleEngine {
    #[default]
    Embedded,
    System,
}

pub(crate) enum TailscaleLaunch {
    System,
    Embedded {
        state_dir: PathBuf,
        hostname: String,
        auth_key: Option<SecretString>,
    },
}

#[derive(Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct TunnelSnapshot {
    pub(crate) mode: TunnelMode,
    pub(crate) state: String,
    pub(crate) public_base_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) auth_url: Option<String>,
    pub(crate) detail: Option<String>,
    pub(crate) severity: Option<String>,
}

impl TunnelSnapshot {
    pub(super) fn local() -> Self {
        Self::new(TunnelMode::Local, "local", "仅本机回环监听，不暴露公网地址")
    }

    fn new(mode: TunnelMode, state: &str, detail: &str) -> Self {
        Self {
            mode,
            state: state.into(),
            public_base_url: None,
            auth_url: None,
            detail: Some(detail.into()),
            severity: (state == "error").then(|| "error".into()),
        }
    }
}

pub(crate) struct TunnelHandle {
    shared: Arc<SharedTunnel>,
    worker: Mutex<Option<JoinHandle<()>>>,
}

type Notify = dyn Fn(&str) + Send + Sync;

struct SharedTunnel {
    snapshot: Mutex<TunnelSnapshot>,
    stop: AtomicBool,
    notify: Arc<Notify>,
}

impl SharedTunnel {
    fn stopping(&self) -> bool {
        self.stop.load(Ordering::Acquire)
    }

    fn update(&self, snapshot: TunnelSnapshot) {
        let message = snapshot.detail.clone();
        let Ok(mut current) = self.snapshot.lock() else {
            return;
        };
        if self.stopping() || *current == snapshot {
            return;
        }
        *current = snapshot;
        drop(current);
        if let Some(message) = message {
            (self.notify)(&message);
        }
    }

    fn error(&self, message: &str) {
        self.update(TunnelSnapshot::new(TunnelMode::Tailscale, "error", message));
    }
}

impl Drop for TunnelHandle {
    fn drop(&mut self) {
        self.stop_now();
    }
}

impl TunnelHandle {
    pub(crate) fn snapshot(&self) -> TunnelSnapshot {
        self.shared
            .snapshot
            .lock()
            .map(|value| value.clone())
            .unwrap_or_else(|_| {
                TunnelSnapshot::new(TunnelMode::Tailscale, "error", "无法读取隧道状态")
            })
    }

    pub(crate) fn public_base_url(&self) -> Option<String> {
        self.shared
            .snapshot
            .lock()
            .ok()
            .and_then(|value| value.public_base_url.clone())
    }

    pub(crate) fn stop_now(&self) {
        self.shared.stop.store(true, Ordering::Release);
        if let Ok(mut worker) = self.worker.lock()
            && let Some(worker) = worker.take()
        {
            let _ = worker.join();
        }
    }

    #[cfg(test)]
    pub(super) fn ready_for_test(public_base: &str) -> Arc<Self> {
        let mut snapshot = TunnelSnapshot::new(TunnelMode::Tailscale, "ready", "Test Funnel");
        snapshot.public_base_url = Some(public_base.into());
        Arc::new(Self {
            shared: Arc::new(SharedTunnel {
                snapshot: Mutex::new(snapshot),
                stop: AtomicBool::new(false),
                notify: Arc::new(|_| {}),
            }),
            worker: Mutex::new(None),
        })
    }

    pub(crate) fn start(launch: TailscaleLaunch, port: u16, notify: Arc<Notify>) -> Arc<Self> {
        let shared = Arc::new(SharedTunnel {
            snapshot: Mutex::new(TunnelSnapshot::new(
                TunnelMode::Tailscale,
                "starting",
                "正在配置 Tailscale Funnel…",
            )),
            stop: AtomicBool::new(false),
            notify,
        });
        let state = Arc::clone(&shared);
        let worker = match thread::Builder::new()
            .name("gwb-tailscale-tunnel".into())
            .spawn(move || match launch {
                TailscaleLaunch::System => run_system(&state, port),
                TailscaleLaunch::Embedded {
                    state_dir,
                    hostname,
                    auth_key,
                } => {
                    if let Err(message) =
                        run_embedded(&state, port, &state_dir, &hostname, auth_key)
                    {
                        state.error(&message);
                    }
                }
            }) {
            Ok(worker) => Some(worker),
            Err(_) => {
                shared.error("无法启动 Tailscale 隧道后台任务");
                None
            }
        };
        Arc::new(Self {
            shared,
            worker: Mutex::new(worker),
        })
    }
}

pub(crate) fn validate_hostname(value: &str) -> Result<String, String> {
    let value = value.trim().to_ascii_lowercase();
    if value.is_empty()
        || value.len() > 63
        || value.starts_with('-')
        || value.ends_with('-')
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
    {
        return Err("节点名称须为 1–63 位英文字母、数字或连字符，首尾不能是连字符".into());
    }
    Ok(value)
}

fn https_url(url: &str) -> Option<Url> {
    if url.chars().any(|ch| ch.is_whitespace() || ch.is_control()) {
        return None;
    }
    let parsed = Url::parse(url).ok()?;
    (parsed.scheme() == "https"
        && parsed.username().is_empty()
        && parsed.password().is_none()
        && parsed.port().is_none()
        && parsed.fragment().is_none())
    .then_some(parsed)
}

pub(crate) fn is_login_url(url: &str) -> bool {
    https_url(url).is_some_and(|url| {
        url.host_str() == Some("login.tailscale.com")
            && url.path().starts_with("/a/")
            && url.path().len() > 3
    })
}

fn public_base(url: &str) -> Option<String> {
    let parsed = https_url(url)?;
    let host = parsed.host_str()?;
    (parsed.path() == "/"
        && parsed.query().is_none()
        && host.ends_with(".ts.net")
        && host.split('.').count() >= 4)
        .then(|| format!("https://{host}"))
}

#[derive(Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
enum SidecarEvent {
    Starting {
        detail: String,
    },
    Reconnecting {
        detail: String,
    },
    AuthUrl {
        url: String,
    },
    Ready {
        #[serde(rename = "baseUrl")]
        base_url: String,
    },
    Error {
        detail: String,
    },
}

impl SidecarEvent {
    fn snapshot(self) -> Result<TunnelSnapshot, String> {
        let mode = TunnelMode::Tailscale;
        Ok(match self {
            Self::Starting { detail } => TunnelSnapshot::new(mode, "starting", &detail),
            Self::Reconnecting { detail } => TunnelSnapshot::new(mode, "reconnecting", &detail),
            Self::AuthUrl { url } if is_login_url(&url) => TunnelSnapshot {
                auth_url: Some(url),
                ..TunnelSnapshot::new(mode, "needs_login", "需要登录 Tailscale")
            },
            Self::AuthUrl { .. } => return Err("内置 Tailscale 返回了无效的登录地址".into()),
            Self::Ready { base_url } => TunnelSnapshot {
                public_base_url: Some(
                    public_base(&base_url).ok_or("内置 Tailscale 返回了无效的公网地址")?,
                ),
                ..TunnelSnapshot::new(mode, "ready", "内置 Tailscale Funnel 已就绪")
            },
            Self::Error { detail } => return Err(detail),
        })
    }
}

fn sidecar_path() -> Option<PathBuf> {
    let executable = std::env::current_exe().ok()?;
    let executable_dir = executable.parent()?;
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let installed = executable_dir.join(SIDECAR);
    if installed.is_file() {
        return Some(installed);
    }

    // Cargo builds in the checkout may use the staged runtime in either profile.
    // An installed release stays confined to the resources beside its executable.
    if !cfg!(debug_assertions) && !is_checkout_build(executable_dir, manifest_dir) {
        return None;
    }
    let development = manifest_dir.join("..").join(SIDECAR);
    development.is_file().then_some(development)
}

fn is_checkout_build(executable_dir: &Path, manifest_dir: &Path) -> bool {
    let Ok(cargo_target) = manifest_dir.join("target").canonicalize() else {
        return false;
    };
    executable_dir
        .canonicalize()
        .is_ok_and(|directory| directory.starts_with(cargo_target))
}

pub(crate) fn validate_state_directory(path: &Path) -> Result<bool, String> {
    use std::os::windows::fs::MetadataExt;
    use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
    match std::fs::symlink_metadata(path) {
        Ok(metadata)
            if metadata.is_dir()
                && metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0 =>
        {
            Ok(true)
        }
        Ok(_) => Err("Tailscale 状态路径不是普通目录".into()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(format!("无法检查 Tailscale 状态目录：{error}")),
    }
}

fn run_embedded(
    state: &SharedTunnel,
    port: u16,
    state_dir: &Path,
    hostname: &str,
    auth_key: Option<SecretString>,
) -> Result<(), String> {
    if state.stopping() {
        return Ok(());
    }
    let executable = sidecar_path()
        .ok_or("缺少内置 Tailscale 辅助程序，请构建或重新安装，也可切换到系统 Tailscale")?;
    validate_state_directory(state_dir)?;
    std::fs::create_dir_all(state_dir)
        .map_err(|error| format!("无法创建 Tailscale 状态目录：{error}"))?;
    let mut command = Command::new(executable);
    command
        .arg("--state-dir")
        .arg(state_dir)
        .args(["--hostname", hostname, "--target"])
        .arg(format!("http://127.0.0.1:{port}"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    for variable in [
        "TS_AUTHKEY",
        "TS_AUTH_KEY",
        "TS_CLIENT_SECRET",
        "TS_CLIENT_ID",
        "TS_ID_TOKEN",
        "TS_AUDIENCE",
        "TS_CONTROL_URL",
    ] {
        command.env_remove(variable);
    }
    if let Some(auth_key) = &auth_key {
        command.env("TS_AUTHKEY", auth_key.expose_secret());
    }
    let (mut child, job) = crate::runtime::spawn_in_kill_on_close_job(&mut command)
        .map_err(|error| format!("无法启动内置 Tailscale 辅助程序：{error}"))?;
    drop(command);
    drop(auth_key);
    let stdout = child.stdout.take().expect("piped sidecar stdout");
    let (send, receive) = mpsc::sync_channel(8);
    let reader = thread::spawn(move || {
        let mut input = BufReader::new(stdout);
        loop {
            let mut wire = Vec::new();
            match (&mut input)
                .take(MAX_EVENT_LINE)
                .read_until(b'\n', &mut wire)
            {
                Ok(0) => break,
                Ok(_) if wire.ends_with(b"\n") => {
                    if send
                        .send(serde_json::from_slice::<SidecarEvent>(&wire))
                        .is_err()
                    {
                        break;
                    }
                }
                _ => break,
            }
        }
    });

    let outcome = loop {
        if state.stopping() {
            break Ok(());
        }
        match receive.recv_timeout(OBSERVE_INTERVAL) {
            Ok(Ok(event)) => match event.snapshot() {
                Ok(snapshot) => state.update(snapshot),
                Err(message) => break Err(message),
            },
            Ok(Err(_)) => break Err("内置 Tailscale 返回了无法识别的状态".into()),
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                break Err("内置 Tailscale 辅助程序已退出".into());
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
        }
    };
    drop(receive);
    shutdown_child(child, job);
    let _ = reader.join();
    outcome
}

fn shutdown_child(mut child: Child, job: OwnedHandle) {
    drop(child.stdin.take());
    let deadline = Instant::now() + SHUTDOWN_GRACE;
    while matches!(child.try_wait(), Ok(None)) && Instant::now() < deadline {
        thread::sleep(OBSERVE_INTERVAL);
    }
    drop(job);
    let _ = child.wait();
}

fn run_system(state: &SharedTunnel, port: u16) {
    if state.stopping() {
        return;
    }
    let target = port.to_string();
    let Ok(current_dir) = std::env::current_dir() else {
        state.error("无法读取当前目录以启动系统 Tailscale");
        return;
    };
    let cli = |args: &[&str], stop: &dyn Fn() -> bool| {
        let mut command = Command::new("tailscale");
        command.args(args);
        super::gateway::run_command(
            command,
            &current_dir,
            Duration::from_secs(10),
            128 * 1024,
            4096,
            stop,
        )
    };
    let started = cli(&["funnel", "--bg", &target], &|| state.stopping());
    match started {
        Ok(output) if output.success() => {}
        Ok(output) => {
            state.error(&format!(
                "系统 Tailscale Funnel 启动失败：{}",
                output
                    .stderr
                    .lines()
                    .next()
                    .unwrap_or("请确认系统 Tailscale 已登录并启用 Funnel")
            ));
            return;
        }
        Err(_) => {
            state.error("无法运行系统 Tailscale，请确认已安装并登录");
            return;
        }
    }
    let mut next_check = Instant::now();
    while !state.stopping() {
        if Instant::now() < next_check {
            thread::sleep(OBSERVE_INTERVAL);
            continue;
        }
        let base = cli(&["status", "--json"], &|| state.stopping())
            .ok()
            .filter(|output| output.success())
            .and_then(|output| serde_json::from_str::<Value>(&output.stdout).ok())
            .filter(|value| value["BackendState"] == "Running")
            .and_then(|value| {
                value["Self"]["DNSName"]
                    .as_str()
                    .and_then(|host| public_base(&format!("https://{}", host.trim_end_matches('.'))))
            });
        let snapshot = match base {
            Some(base) => TunnelSnapshot {
                public_base_url: Some(base),
                ..TunnelSnapshot::new(TunnelMode::Tailscale, "ready", "系统 Tailscale Funnel 已就绪")
            },
            None => TunnelSnapshot::new(
                TunnelMode::Tailscale,
                "reconnecting",
                "等待系统 Tailscale 节点恢复，请确认已登录并启用 Funnel",
            ),
        };
        state.update(snapshot);
        next_check = Instant::now() + Duration::from_secs(3);
    }
    let _ = cli(&["funnel", "--bg", &target, "off"], &|| false);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_embedded_node_values_and_status_events() {
        assert_eq!(
            validate_hostname(" Gemini-Bridge ").unwrap(),
            "gemini-bridge"
        );
        for invalid in ["", "-bridge", "bridge-", "bridge.example", "节点"] {
            assert!(validate_hostname(invalid).is_err());
        }
        assert!(is_login_url("https://login.tailscale.com/a/example"));
        for invalid in [
            "http://login.tailscale.com/a/id",
            "https://login.tailscale.com.evil/a/id",
            "https://user@login.tailscale.com/a/id",
            "https://login.tailscale.com/a/",
        ] {
            assert!(!is_login_url(invalid));
        }
        let event: SidecarEvent = serde_json::from_str(
            r#"{"event":"ready","baseUrl":"https://gemini-bridge.tail12345.ts.net"}"#,
        )
        .unwrap();
        let state = event.snapshot().unwrap();
        assert_eq!(
            state.public_base_url.as_deref(),
            Some("https://gemini-bridge.tail12345.ts.net")
        );
        assert!(state.auth_url.is_none());
        assert!(public_base("https://example.org").is_none());
    }
}
