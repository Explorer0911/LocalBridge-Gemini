use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;
use std::{
    path::Path,
    process::{Command, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread,
};

#[cfg(windows)]
use std::os::windows::process::CommandExt;

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Default)]
#[serde(rename_all = "camelCase")]
pub(crate) enum TunnelMode {
    #[default]
    Tailscale,
    Local,
}

impl<'de> Deserialize<'de> for TunnelMode {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let raw = String::deserialize(deserializer)?;
        match raw.trim().to_ascii_lowercase().as_str() {
            "local" => Ok(Self::Local),
            // Legacy values ("cloudflare", "external") gracefully fall back to Tailscale.
            _ => Ok(Self::Tailscale),
        }
    }
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct TunnelSnapshot {
    pub(crate) mode: TunnelMode,
    pub(crate) state: String,
    pub(crate) public_base_url: Option<String>,
    pub(crate) detail: Option<String>,
    pub(crate) severity: Option<String>,
}

pub(crate) struct TunnelHandle {
    snapshot: Arc<Mutex<TunnelSnapshot>>,
    stop: Arc<AtomicBool>,
}

impl Drop for TunnelHandle {
    fn drop(&mut self) {
        self.stop_now();
    }
}

impl TunnelHandle {
    pub(crate) fn snapshot(&self) -> TunnelSnapshot {
        self.snapshot
            .lock()
            .map(|s| s.clone())
            .unwrap_or(TunnelSnapshot {
                mode: TunnelMode::Tailscale,
                state: "error".into(),
                public_base_url: None,
                detail: Some("无法读取隧道状态".into()),
                severity: Some("error".into()),
            })
    }

    pub(crate) fn public_base_url(&self) -> Option<String> {
        self.snapshot
            .lock()
            .ok()
            .and_then(|s| s.public_base_url.clone())
    }

    pub(crate) fn stop_now(&self) {
        self.stop.store(true, Ordering::Release);
    }

    pub(crate) fn start(
        mode: TunnelMode,
        port: u16,
        notify: Arc<dyn Fn(&str) + Send + Sync>,
    ) -> Arc<Self> {
        let initial = match mode {
            TunnelMode::Local => TunnelSnapshot {
                mode,
                state: "local".into(),
                public_base_url: None,
                detail: Some("仅本机回环监听，不暴露公网地址".into()),
                severity: None,
            },
            TunnelMode::Tailscale => TunnelSnapshot {
                mode,
                state: "starting".into(),
                public_base_url: None,
                detail: Some("正在配置 Tailscale Funnel…".into()),
                severity: None,
            },
        };
        let handle = Arc::new(Self {
            snapshot: Arc::new(Mutex::new(initial)),
            stop: Arc::new(AtomicBool::new(false)),
        });

        if mode == TunnelMode::Tailscale {
            let h = Arc::clone(&handle);
            let _ = thread::Builder::new()
                .name("gwb-tailscale-tunnel".into())
                .spawn(move || {
                    run_tailscale(h, port, notify);
                });
        }
        handle
    }
}

fn update_snapshot(
    handle: &TunnelHandle,
    state: &str,
    public_base_url: Option<String>,
    detail: Option<String>,
    severity: Option<&str>,
) {
    if let Ok(mut guard) = handle.snapshot.lock() {
        guard.state = state.to_owned();
        if public_base_url.is_some() {
            guard.public_base_url = public_base_url;
        }
        guard.detail = detail;
        guard.severity = severity.map(str::to_owned);
    }
}

fn new_hidden_command(program: &Path) -> Command {
    let mut cmd = Command::new(program);
    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW);
    cmd
}

fn run_tailscale(
    handle: Arc<TunnelHandle>,
    port: u16,
    notify: Arc<dyn Fn(&str) + Send + Sync>,
) {
    if handle.stop.load(Ordering::Acquire) {
        return;
    }
    let tailscale_bin = Path::new("tailscale");
    let mut funnel_warn: Option<String> = None;
    match new_hidden_command(tailscale_bin)
        .args(["funnel", "--bg", &port.to_string()])
        .stdin(Stdio::null())
        .output()
    {
        Ok(out) if out.status.success() => {}
        Ok(out) => {
            let err = String::from_utf8_lossy(&out.stderr);
            let msg = err.lines().next().unwrap_or("tailscale funnel 执行失败").trim();
            if !msg.is_empty() {
                funnel_warn = Some(msg.to_owned());
            }
        }
        Err(_) => {
            let msg = "未找到 tailscale 命令，请先安装并登录 Tailscale".to_owned();
            update_snapshot(&handle, "error", None, Some(msg.clone()), Some("error"));
            notify(&msg);
            return;
        }
    }

    if handle.stop.load(Ordering::Acquire) {
        return;
    }

    let status_out = new_hidden_command(tailscale_bin)
        .args(["status", "--json"])
        .stdin(Stdio::null())
        .output();
    let dns_name = status_out.ok().and_then(|out| {
        if !out.status.success() {
            return None;
        }
        let val: Value = serde_json::from_slice(&out.stdout).ok()?;
        let raw = val["Self"]["DNSName"].as_str()?.trim().trim_end_matches('.');
        (!raw.is_empty()).then(|| raw.to_owned())
    });

    if let Some(host) = dns_name {
        let base = format!("https://{host}");
        let (detail, sev) = match funnel_warn {
            Some(w) => (Some(format!("Tailscale Funnel 警告: {w}")), Some("warn")),
            None => (Some("Tailscale Funnel 已就绪".into()), None),
        };
        update_snapshot(&handle, "ready", Some(base.clone()), detail, sev);
        notify(&format!("Tailscale Funnel 就绪: {base}/mcp"));
    } else {
        let msg = match funnel_warn {
            Some(w) => format!("Tailscale Funnel 配置失败：{w}"),
            None => "未检测到 Tailscale 节点域名，请确认已登录并启用 Funnel".into(),
        };
        update_snapshot(&handle, "error", None, Some(msg.clone()), Some("error"));
        notify(&msg);
    }
}
