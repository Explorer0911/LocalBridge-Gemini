//! Separate, opt-in Gemini Web file gateway with built-in tunnels and OAuth 2.1.
mod context;
pub(crate) mod gateway;
mod loopback;
mod tasks;
pub(crate) mod oauth;
pub(crate) mod tunnel;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::VecDeque,
    fs,
    io::Write,
    net::{Ipv4Addr, TcpListener, TcpStream},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    thread,
    time::Duration,
};
use tauri::{AppHandle, Emitter, Manager, State, Url};

use crate::{
    filesystem::service::FilesystemService,
    mcp::server::{HttpRequest, read_request},
};

use gateway::{
    FileChangeRecord, Gateway, LIMIT, PUBLIC_PATH, PermissionLevel, PresetCommand, Preview, RpcDispatch,
    validate_presets,
};
use oauth::{
    ApprovedClientSummary, BuiltinOAuth, PendingOAuthPreview, StaticClientCredentials, now_unix_ms,
};
use tunnel::{TailscaleEngine, TailscaleLaunch, TunnelHandle, TunnelMode, TunnelSnapshot};
use crate::credentials::SecretString;

const CONFIG_FILE_NAME: &str = "gemini-web-bridge.json";
const OAUTH_STORE_FILE_NAME: &str = "gemini-web-oauth.json";
const WEB_SESSION_STORE: &str = "gemini-web-sessions.json";
const LOCAL_SESSION_STORE: &str = "webridge-local-sessions.json";
const DEEPSEEK_SESSION_STORE: &str = "webridge-deepseek-sessions.json";
const MAX_CONCURRENT_CONNS: usize = 16;
const MAX_LOG_ENTRIES: usize = 40;
const MAX_RECENT_FOLDERS: usize = 12;

#[derive(Clone, Copy, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub(crate) enum BridgeChannel {
    #[default]
    Web,
    Local,
    DeepSeek,
}

impl BridgeChannel {
    fn label(self) -> &'static str {
        match self {
            Self::Web => "Web 桥接",
            Self::Local => "AI Studio 本机直连",
            Self::DeepSeek => "DeepSeek Web 本机直连",
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub(crate) struct SavedWebBridgeConfig {
    pub(crate) folder: String,
    local_folder: Option<String>,
    local_permission_level: Option<PermissionLevel>,
    deepseek_folder: Option<String>,
    deepseek_permission_level: Option<PermissionLevel>,
    deepseek_auto_start: Option<bool>,
    local_auto_start: Option<bool>,
    #[serde(default)]
    pub(crate) recent_folders: Vec<String>,
    #[serde(default = "default_true")]
    pub(crate) remember_folders: bool,
    pub(crate) tunnel_mode: TunnelMode,
    pub(crate) tailscale_engine: TailscaleEngine,
    pub(crate) tailscale_hostname: String,
    pub(crate) permission_level: PermissionLevel,
    #[serde(default)]
    pub(crate) shell_auto_approve: bool,
    #[serde(default)]
    local_shell_auto_approve: Option<bool>,
    deepseek_shell_auto_approve: Option<bool>,
    pub(crate) allow_list_files: bool,
    pub(crate) wake_on_approval: bool,
    #[serde(default)]
    pub(crate) auto_start: bool,
    #[serde(default)]
    pub(crate) preferred_port: Option<u16>,
    pub(crate) local_port: u16,
    #[serde(default = "default_deepseek_port")]
    pub(crate) deepseek_port: u16,
    #[serde(default)]
    pub(crate) deepseek_extension_origin: Option<String>,
    pub(crate) extension_origin: Option<String>,
    #[serde(default)]
    pub(crate) presets: Vec<PresetCommand>,
}

impl SavedWebBridgeConfig {
    fn migrate(&mut self) {
        self.local_folder.get_or_insert_with(|| self.folder.clone());
        self.local_permission_level.get_or_insert(self.permission_level);
        self.local_shell_auto_approve.get_or_insert(self.shell_auto_approve);
        if self.local_auto_start.is_none() {
            self.local_auto_start = Some(self.auto_start);
            if self.tunnel_mode == TunnelMode::Local {
                self.auto_start = false;
            }
        }
    }

    fn set_workspace(&mut self, channel: BridgeChannel, folder: &str) {
        let folder = folder.trim();
        match channel {
            BridgeChannel::Web => self.folder = folder.to_owned(),
            BridgeChannel::Local => self.local_folder = Some(folder.to_owned()),
            BridgeChannel::DeepSeek => self.deepseek_folder = Some(folder.to_owned()),
        }
        if self.remember_folders {
            record_recent_folder(self, folder);
        }
    }
}

impl Default for SavedWebBridgeConfig {
    fn default() -> Self {
        Self {
            folder: String::new(),
            local_folder: None,
            local_permission_level: None,
            deepseek_folder: None,
            deepseek_permission_level: None,
            deepseek_auto_start: None,
            local_auto_start: None,
            recent_folders: Vec::new(),
            remember_folders: true,
            tunnel_mode: TunnelMode::Tailscale,
            tailscale_engine: TailscaleEngine::Embedded,
            tailscale_hostname: default_tailscale_hostname(),
            permission_level: PermissionLevel::AutoRead,
            shell_auto_approve: false,
            local_shell_auto_approve: None,
            deepseek_shell_auto_approve: None,
            allow_list_files: true,
            wake_on_approval: true,
            auto_start: false,
            preferred_port: None,
            local_port: default_local_port(),
            deepseek_port: default_deepseek_port(),
            extension_origin: None,
            deepseek_extension_origin: None,
            presets: Vec::new(),
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct StartConfig {
    folder: String,
    #[serde(default)]
    local_folder: Option<String>,
    #[serde(default)]
    deepseek_folder: Option<String>,
    #[serde(default)]
    deepseek_permission_level: Option<PermissionLevel>,
    #[serde(default)]
    deepseek_auto_start: Option<bool>,
    #[serde(default)]
    local_permission_level: Option<PermissionLevel>,
    #[serde(default)]
    local_auto_start: Option<bool>,
    #[serde(default)]
    tunnel_mode: TunnelMode,
    #[serde(default)]
    tailscale_engine: TailscaleEngine,
    #[serde(default = "default_tailscale_hostname")]
    tailscale_hostname: String,
    #[serde(default)]
    tailscale_auth_key: Option<String>,
    #[serde(default)]
    permission_level: PermissionLevel,
    #[serde(default)]
    shell_auto_approve: bool,
    #[serde(default)]
    deepseek_shell_auto_approve: Option<bool>,
    local_shell_auto_approve: Option<bool>,
    #[serde(default = "default_true")]
    allow_list_files: bool,
    #[serde(default = "default_true")]
    wake_on_approval: bool,
    #[serde(default = "default_true")]
    remember_folders: bool,
    #[serde(default)]
    auto_start: bool,
    #[serde(default = "default_local_port")]
    local_port: u16,
    #[serde(default)]
    extension_origin: Option<String>,
    #[serde(default = "default_deepseek_port")]
    deepseek_port: u16,
    #[serde(default)]
    deepseek_extension_origin: Option<String>,
}

fn default_tailscale_hostname() -> String { "gemini-bridge".to_owned() }

fn default_local_port() -> u16 { 38450 }
fn default_deepseek_port() -> u16 { 38451 }

fn default_true() -> bool {
    true
}

impl StartConfig {
    fn apply_shared_settings(&self, saved: &mut SavedWebBridgeConfig) {
        saved.remember_folders = self.remember_folders;
        saved.allow_list_files = self.allow_list_files;
        saved.wake_on_approval = self.wake_on_approval;
    }

    fn from_saved(saved: &SavedWebBridgeConfig) -> Self {
        Self {
            folder: saved.folder.clone(),
            local_folder: saved.local_folder.clone(),
            local_permission_level: saved.local_permission_level,
            deepseek_folder: saved.deepseek_folder.clone(),
            deepseek_permission_level: saved.deepseek_permission_level,
            deepseek_auto_start: saved.deepseek_auto_start,
            local_auto_start: saved.local_auto_start,
            tunnel_mode: saved.tunnel_mode,
            tailscale_engine: saved.tailscale_engine,
            tailscale_hostname: saved.tailscale_hostname.clone(),
            tailscale_auth_key: None,
            permission_level: saved.permission_level,
            shell_auto_approve: saved.shell_auto_approve,
            local_shell_auto_approve: saved.local_shell_auto_approve,
            deepseek_shell_auto_approve: saved.deepseek_shell_auto_approve,
            allow_list_files: saved.allow_list_files,
            wake_on_approval: saved.wake_on_approval,
            remember_folders: saved.remember_folders,
            auto_start: saved.auto_start,
            local_port: saved.local_port,
            extension_origin: saved.extension_origin.clone(),
            deepseek_port: saved.deepseek_port,
            deepseek_extension_origin: saved.deepseek_extension_origin.clone(),
        }
    }
}

pub(crate) struct HttpReply {
    pub(crate) status: &'static str,
    pub(crate) content_type: &'static str,
    pub(crate) session: Option<String>,
    pub(crate) auth: Option<String>,
    pub(crate) location: Option<String>,
    pub(crate) allow: Option<&'static str>,
    pub(crate) retry_after: Option<u64>,
    pub(crate) csp: Option<String>,
    cors_origin: Option<String>,
    private_network: bool,
    pub(crate) body: Option<Vec<u8>>,
}

impl HttpReply {
    pub(crate) fn empty(status: &'static str) -> Self {
        Self {
            status,
            content_type: "application/json",
            session: None,
            auth: None,
            location: None,
            allow: None,
            retry_after: None,
            csp: None,
            cors_origin: None,
            private_network: false,
            body: None,
        }
    }

    pub(crate) fn json(body: Value) -> Self {
        Self::json_status("200 OK", body)
    }

    pub(crate) fn json_status(status: &'static str, body: Value) -> Self {
        Self {
            status,
            body: Some(body.to_string().into_bytes()),
            ..Self::empty(status)
        }
    }

    pub(crate) fn method_not_allowed(allow: &'static str) -> Self {
        Self {
            allow: Some(allow),
            ..Self::empty("405 Method Not Allowed")
        }
    }

    pub(crate) fn redirect(location: String) -> Self {
        Self {
            location: Some(location),
            ..Self::empty("302 Found")
        }
    }

    pub(crate) fn html(html: String, nonce: String) -> Self {
        Self {
            status: "200 OK",
            content_type: "text/html; charset=utf-8",
            csp: Some(format!(
                "default-src 'none'; style-src 'unsafe-inline'; script-src 'nonce-{nonce}'; connect-src 'self'; frame-ancestors 'none'"
            )),
            body: Some(html.into_bytes()),
            ..Self::empty("200 OK")
        }
    }

    pub(crate) fn send(self, stream: &mut TcpStream) -> std::io::Result<()> {
        let body = self.body.unwrap_or_default();
        write!(
            stream,
            "HTTP/1.1 {}\r\nConnection: close\r\nCache-Control: no-store\r\nPragma: no-cache\r\nContent-Type: {}\r\nX-Content-Type-Options: nosniff\r\nX-Frame-Options: DENY\r\nContent-Length: {}\r\n",
            self.status,
            self.content_type,
            body.len()
        )?;
        if let Some(session) = self.session {
            write!(stream, "Mcp-Session-Id: {session}\r\n")?;
        }
        if let Some(auth) = self.auth {
            write!(stream, "WWW-Authenticate: {auth}\r\n")?;
        }
        if let Some(location) = self.location {
            write!(stream, "Location: {location}\r\n")?;
        }
        if let Some(allow) = self.allow {
            write!(stream, "Allow: {allow}\r\n")?;
        }
        if let Some(retry) = self.retry_after {
            write!(stream, "Retry-After: {retry}\r\n")?;
        }
        if let Some(csp) = self.csp {
            write!(stream, "Content-Security-Policy: {csp}\r\n")?;
        }
        if let Some(origin) = self.cors_origin {
            write!(stream, "Access-Control-Allow-Origin: {origin}\r\nVary: Origin, Access-Control-Request-Method, Access-Control-Request-Headers, Access-Control-Request-Private-Network\r\nAccess-Control-Allow-Methods: POST, DELETE, GET, OPTIONS\r\nAccess-Control-Allow-Headers: {}\r\nAccess-Control-Expose-Headers: Mcp-Session-Id\r\n", loopback::HEADERS.join(", "))?;
            if self.private_network {
                write!(stream, "Access-Control-Allow-Private-Network: true\r\n")?;
            }
        }
        stream.write_all(b"\r\n")?;
        stream.write_all(&body)
    }
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct LogEntry {
    ts_ms: u64,
    message: String,
}

fn push_log(logs: &Mutex<VecDeque<LogEntry>>, message: &str) {
    if let Ok(mut guard) = logs.lock() {
        let now = now_unix_ms();
        let trimmed: String = message.chars().take(240).collect();
        if trimmed == "建立新的 MCP 会话"
            && let Some(last) = guard.back_mut()
            && now.saturating_sub(last.ts_ms) <= 60_000
        {
            if last.message == trimmed {
                last.message = format!("{trimmed} (×2)");
                last.ts_ms = now;
                return;
            }
            if let Some(rest) = last.message.strip_prefix("建立新的 MCP 会话 (×")
                && let Some(num_str) = rest.strip_suffix(')')
                && let Ok(n) = num_str.parse::<u32>()
            {
                last.message = format!("{trimmed} (×{})", n.saturating_add(1));
                last.ts_ms = now;
                return;
            }
        }
        while guard.len() >= MAX_LOG_ENTRIES {
            guard.pop_front();
        }
        guard.push_back(LogEntry {
            ts_ms: now,
            message: trimmed,
        });
    }
}

fn split_request_target(raw: &str) -> (&str, &str) {
    match raw.split_once('?') {
        Some((p, q)) => (p, q),
        None => (raw, ""),
    }
}

fn host_authority(base_url: &str) -> Option<String> {
    let parsed = Url::parse(base_url).ok()?;
    let host = parsed.host_str()?;
    Some(
        parsed
            .port()
            .map_or_else(|| host.to_owned(), |p| format!("{host}:{p}")),
    )
}

fn host_matches(req: &HttpRequest, port: u16, public_base: Option<&str>) -> Result<bool, ()> {
    let host = req.unique_header("Host")?;
    let Some(h) = host else {
        return Ok(false);
    };
    if h.eq_ignore_ascii_case(&format!("127.0.0.1:{port}"))
        || h.eq_ignore_ascii_case(&format!("localhost:{port}"))
    {
        return Ok(true);
    }
    if let Some(base) = public_base
        && let Some(authority) = host_authority(base)
        && h.eq_ignore_ascii_case(&authority)
    {
        return Ok(true);
    }
    Ok(false)
}

#[allow(clippy::too_many_arguments)]
fn handle_request(
    req: HttpRequest,
    gateway: &Mutex<Gateway>,
    auth: Option<&BuiltinOAuth>,
    port: u16,
    public_base: Option<&str>,
    local: Option<&loopback::Access>,
    on_new_oauth: &dyn Fn(&str),
    on_new_ticket: &dyn Fn(&str),
    on_log: &dyn Fn(&str),
    stopping: &AtomicBool,
) -> HttpReply {
    let host_base = if local.is_some() { None } else { public_base };
    let Ok(host_ok) = host_matches(&req, port, host_base) else {
        return HttpReply::empty("400 Bad Request");
    };
    if !host_ok {
        let host_label = req.unique_header("Host").ok().flatten().unwrap_or("-");
        on_log(&format!("拒绝不匹配的 Host 请求 (421): {host_label}"));
        return HttpReply::empty("421 Misdirected Request");
    }

    let (path, query) = split_request_target(&req.path);
    if let Some(local) = local {
        return local.handle(&req, path, query, gateway, on_new_ticket, on_log, stopping);
    }
    let Some(auth) = auth else {
        return HttpReply::empty("503 Service Unavailable");
    };
    let fallback_base = format!("http://127.0.0.1:{port}");
    let effective_base = public_base.unwrap_or(&fallback_base);

    if let Some(reply) = auth.handle_route(&req, path, query, effective_base, on_new_oauth, on_log)
    {
        return reply;
    }

    if path != PUBLIC_PATH {
        return HttpReply::empty("404 Not Found");
    }

    // The MCP endpoint is server-to-server only; reject browser Origin requests.
    if !matches!(req.unique_header("Origin"), Ok(None)) {
        on_log("拒绝携带 Origin 头的 /mcp 请求 (403)");
        return HttpReply::empty("403 Forbidden");
    }

    let Ok(header) = req.unique_header("Authorization") else {
        return HttpReply::empty("400 Bad Request");
    };
    if req.body.len() > LIMIT * 8 {
        return HttpReply::empty("413 Content Too Large");
    }
    let principal = match auth.authenticate_bearer(&req, header) {
        Ok(Some(p)) => p,
        Ok(None) => {
            on_log("拒绝未授权或已失效的 /mcp Bearer 请求 (401)");
            return HttpReply {
                auth: Some(format!(
                    "Bearer resource_metadata=\"{}\", scope=\"{}\"",
                    auth.metadata_url(effective_base),
                    oauth::SCOPE_FILES
                )),
                ..HttpReply::empty("401 Unauthorized")
            };
        }
        Err(retry_after) => {
            on_log("触发 Bearer 鉴权失败速率限制 (429)");
            let mut reply = HttpReply::json_status(
                "429 Too Many Requests",
                json!({ "error": "rate_limited", "error_description": "Too many failed authentication attempts" }),
            );
            reply.retry_after = Some(retry_after);
            return reply;
        }
    };

    dispatch_rpc(&req, gateway, &principal, on_new_ticket, on_log, stopping)
}

fn dispatch_rpc(
    req: &HttpRequest,
    gateway: &Mutex<Gateway>,
    principal: &str,
    on_new_ticket: &dyn Fn(&str),
    on_log: &dyn Fn(&str),
    stopping: &AtomicBool,
) -> HttpReply {
    let dispatch = match gateway.lock() {
        Ok(mut gateway) if !stopping.load(Ordering::Acquire) => {
            gateway.rpc(req, principal, on_new_ticket, on_log)
        }
        _ => return HttpReply::empty("503 Service Unavailable"),
    };
    match dispatch {
        RpcDispatch::Reply(reply) => reply,
        RpcDispatch::Command(command) => command.execute(stopping, on_log),
    }
}

struct ConnGuard(Arc<AtomicUsize>);

impl Drop for ConnGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

enum Endpoint {
    Web {
        auth: BuiltinOAuth,
        tunnel: Arc<TunnelHandle>,
    },
    Local {
        access: loopback::Access,
    },
}

type Logs = Arc<Mutex<VecDeque<LogEntry>>>;

struct Running {
    gateway: Arc<Mutex<Gateway>>,
    endpoint: Arc<Endpoint>,
    listener_worker: Option<thread::JoinHandle<()>>,
    ready: Option<std::sync::mpsc::Sender<()>>,
    stop: Arc<AtomicBool>,
    port: u16,
    folder: String,
}

impl Running {
    fn web_endpoint(&self) -> Option<(&BuiltinOAuth, &TunnelHandle)> {
        match self.endpoint.as_ref() {
            Endpoint::Web { auth, tunnel } => Some((auth, tunnel)),
            Endpoint::Local { .. } => None,
        }
    }

    fn use_workspace(
        &mut self,
        workspace: context::Workspace,
        folder: String,
    ) -> Result<(), String> {
        if !self.folder.eq_ignore_ascii_case(&folder) {
            let mut gateway = self.gateway.lock().map_err(|_| "无法读取网关状态")?;
            gateway.set_workspace(workspace.fs);
            gateway.set_workspace_root(workspace.root);
        }
        self.folder = folder;
        Ok(())
    }

    fn activate(&mut self) {
        if let Some(ready) = self.ready.take() {
            let _ = ready.send(());
        }
    }

    fn request_stop(&self) {
        self.stop.store(true, Ordering::Release);
        if let Ok(gateway) = self.gateway.lock() {
            gateway.stop_tasks();
        }
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        self.request_stop();
        self.ready.take();
        if let Some(worker) = self.listener_worker.take() {
            let _ = worker.join();
        }
        if let Some((_, tunnel)) = self.web_endpoint() {
            tunnel.stop_now();
        }
    }
}

#[derive(Default)]
struct ChannelState {
    running: Option<Running>,
    logs: Logs,
}

impl ChannelState {
    fn active(&self) -> Option<&Running> {
        self.running
            .as_ref()
            .filter(|r| !r.stop.load(Ordering::Acquire))
    }
    fn snapshot(&self) -> Result<(bool, Vec<LogEntry>), String> {
        Ok((self.active().is_some(), self.log_snapshot()?))
    }

    fn require_active(&self) -> Result<&Running, String> {
        self.active().ok_or_else(|| "该通道未启动".into())
    }

    fn log_snapshot(&self) -> Result<Vec<LogEntry>, String> {
        Ok(self
            .logs
            .lock()
            .map_err(|_| "无法读取诊断日志")?
            .iter()
            .cloned()
            .collect())
    }
}

#[derive(Default)]
struct Channels {
    web: ChannelState,
    local: ChannelState,
    deepseek: ChannelState,
}

impl Channels {
    fn get(&self, channel: BridgeChannel) -> &ChannelState {
        match channel {
            BridgeChannel::Web => &self.web,
            BridgeChannel::Local => &self.local,
            BridgeChannel::DeepSeek => &self.deepseek,
        }
    }

    fn get_mut(&mut self, channel: BridgeChannel) -> &mut ChannelState {
        match channel {
            BridgeChannel::Web => &mut self.web,
            BridgeChannel::Local => &mut self.local,
            BridgeChannel::DeepSeek => &mut self.deepseek,
        }
    }

    fn stop(&mut self, channel: Option<BridgeChannel>) {
        let selected = [BridgeChannel::Web, BridgeChannel::Local, BridgeChannel::DeepSeek]
            .into_iter()
            .filter(|target| channel.is_none_or(|channel| *target == channel));
        for target in selected.clone() {
            if let Some(running) = &self.get(target).running {
                running.request_stop();
            }
        }
        for target in selected {
            let slot = self.get_mut(target);
            if slot.running.take().is_some() {
                push_log(&slot.logs, &format!("已停止{}", target.label()));
            }
        }
    }
}

#[derive(Default)]
pub(crate) struct WebBridgeState(Mutex<Channels>);

impl WebBridgeState {
    pub(crate) fn stop_sync(&self) {
        if let Ok(mut channels) = self.0.lock() {
            channels.stop(None);
        }
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Status {
    web_running: bool,
    local_running: bool,
    deepseek_running: bool,
    local_folder: String,
    deepseek_folder: String,
    local_permission_level: PermissionLevel,
    deepseek_permission_level: PermissionLevel,
    local_shell_auto_approve: bool,
    deepseek_shell_auto_approve: bool,
    local_auto_start: bool,
    deepseek_auto_start: bool,
    local_logs: Vec<LogEntry>,
    deepseek_logs: Vec<LogEntry>,
    local_recent_changes: Vec<FileChangeRecord>,
    deepseek_recent_changes: Vec<FileChangeRecord>,
    local_pending: Vec<Preview>,
    deepseek_pending: Vec<Preview>,
    local_preset_tasks: Vec<Value>,
    deepseek_preset_tasks: Vec<Value>,
    port: u16,
    folder: String,
    recent_folders: Vec<String>,
    remember_folders: bool,
    permission_level: PermissionLevel,
    shell_auto_approve: bool,
    allow_list_files: bool,
    auto_start: bool,
    presets: Vec<PresetCommand>,
    tunnel: TunnelSnapshot,
    tailscale_engine: TailscaleEngine,
    mcp_url: Option<String>,
    local_mcp_url: Option<String>,
    deepseek_mcp_url: Option<String>,
    preset_tasks: Vec<Value>,
    #[serde(rename = "pendingOAuth")]
    pending_oauth: Vec<PendingOAuthPreview>,
    approved_clients: Vec<ApprovedClientSummary>,
    pending: Vec<Preview>,
    recent_changes: Vec<FileChangeRecord>,
    logs: Vec<LogEntry>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct StatusProjection {
    bridge: Option<Status>,
    idle_logs: Vec<LogEntry>,
    local_idle_logs: Vec<LogEntry>,
    deepseek_idle_logs: Vec<LogEntry>,
}

fn config_file_path(app: &AppHandle) -> Result<PathBuf, String> {
    app.path()
        .app_data_dir()
        .map(|dir| dir.join(CONFIG_FILE_NAME))
        .map_err(|_| "无法定位应用数据目录".to_owned())
}

fn load_saved_config(path: &Path) -> SavedWebBridgeConfig {
    let mut saved: SavedWebBridgeConfig = fs::read(path)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default();
    saved.migrate();
    saved
}

fn write_saved_config(path: &Path, config: &SavedWebBridgeConfig) -> Result<(), String> {
    let error = |e: &dyn std::fmt::Display| format!("无法保存网页桥接设置：{e}");
    let parent = path.parent().ok_or("无法定位网页桥接设置目录")?;
    fs::create_dir_all(parent).map_err(|e| error(&e))?;
    let bytes = serde_json::to_vec_pretty(config).map_err(|e| error(&e))?;
    let tmp = parent.join(format!("{CONFIG_FILE_NAME}.tmp.{}", std::process::id()));
    let result = fs::write(&tmp, &bytes).and_then(|()| fs::rename(&tmp, path));
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result.map_err(|e| error(&e))
}

fn record_recent_folder(saved: &mut SavedWebBridgeConfig, folder: &str) {
    let normalized = folder.trim();
    if normalized.is_empty() {
        return;
    }
    saved
        .recent_folders
        .retain(|item| !item.eq_ignore_ascii_case(normalized));
    saved.recent_folders.insert(0, normalized.to_owned());
    saved.recent_folders.truncate(MAX_RECENT_FOLDERS);
}

fn remove_recent_folder(saved: &mut SavedWebBridgeConfig, folder: &str) {
    let normalized = folder.trim();
    saved
        .recent_folders
        .retain(|item| !item.eq_ignore_ascii_case(normalized));
}
fn notify_ui(app: Option<&AppHandle>, wake_window: bool) {
    let Some(handle) = app else {
        return;
    };
    let _ = handle.emit("gemini-web-changed", ());
    if wake_window {
        let _ = crate::tray::ensure_main_window(handle);
    }
}

#[tauri::command]
pub(crate) fn gemini_web_load_config(app: AppHandle) -> Result<SavedWebBridgeConfig, String> {
    let path = config_file_path(&app)?;
    Ok(load_saved_config(&path))
}

#[tauri::command]
pub(crate) async fn gemini_web_choose_folder() -> Result<Option<String>, String> {
    tauri::async_runtime::spawn_blocking(crate::commands::onboarding::pick_windows_workspace_folder)
        .await
        .map_err(|_| "无法打开文件夹选择器".to_string())?
        .map_err(|_| "无法选择文件夹".to_string())
}

fn start_bridge_inner(
    app: &AppHandle,
    state: &WebBridgeState,
    mut config: StartConfig,
    channel: Option<BridgeChannel>,
) -> Result<u16, String> {
    if crate::privilege::current_process_is_elevated().unwrap_or(true) {
        return Err("请以普通 Windows 用户启动 GeminiWebBridge".into());
    }
    let mut channels = state.0.lock().map_err(|_| "无法读取服务状态")?;
    let selected: &[_] = match channel {
        Some(BridgeChannel::Web) => &[BridgeChannel::Web],
        Some(BridgeChannel::Local) => &[BridgeChannel::Local],
        Some(BridgeChannel::DeepSeek) => &[BridgeChannel::DeepSeek],
        None if config.tunnel_mode == TunnelMode::Local => &[BridgeChannel::Local],
        None => &[BridgeChannel::Local, BridgeChannel::Web],
    };
    for &channel in selected {
        let slot = channels.get_mut(channel);
        if slot.active().is_some() {
            return Err(format!("请先停止{}", channel.label()));
        }
        slot.running.take();
    }

    let app_data_dir = app
        .path()
        .app_data_dir()
        .map_err(|_| "无法定位应用数据目录")?;
    let cfg_path = app_data_dir.join(CONFIG_FILE_NAME);
    let mut saved = load_saved_config(&cfg_path);
    config.apply_shared_settings(&mut saved);
    saved.presets = validate_presets(saved.presets).unwrap_or_default();

    let mut started = Vec::new();
    for &channel in selected {
        let (folder, permission, shell_auto) = match channel {
            BridgeChannel::Web => {
                saved.auto_start = config.auto_start;
                saved.tailscale_engine = config.tailscale_engine;
                if config.tailscale_engine == TailscaleEngine::Embedded {
                    config.tailscale_hostname =
                        tunnel::validate_hostname(&config.tailscale_hostname)?;
                }
                saved.tailscale_hostname = config.tailscale_hostname.clone();
                saved.permission_level = config.permission_level;
                saved.shell_auto_approve = config.shell_auto_approve;
                (config.folder.trim(), config.permission_level, config.shell_auto_approve)
            }
            BridgeChannel::Local => {
                let folder = config
                    .local_folder
                    .as_deref()
                    .unwrap_or(&config.folder)
                    .trim();
                let permission = config
                    .local_permission_level
                    .unwrap_or(config.permission_level);
                let shell_auto = config
                    .local_shell_auto_approve
                    .unwrap_or(config.shell_auto_approve);
                saved.local_permission_level = Some(permission);
                saved.local_shell_auto_approve = Some(shell_auto);
                saved.local_auto_start = Some(config.local_auto_start.unwrap_or(false));
                saved.extension_origin =
                    loopback::validate_extension_origin(config.extension_origin.as_deref())?;
                saved.local_port = config.local_port;
                (folder, permission, shell_auto)
            }
            BridgeChannel::DeepSeek => {
                let folder = config.deepseek_folder.as_deref().unwrap_or(&config.folder).trim();
                let permission = config.deepseek_permission_level.unwrap_or(config.permission_level);
                let shell_auto = config.deepseek_shell_auto_approve.unwrap_or(config.shell_auto_approve);
                saved.deepseek_folder = Some(folder.to_owned());
                saved.deepseek_permission_level = Some(permission);
                saved.deepseek_shell_auto_approve = Some(shell_auto);
                saved.deepseek_auto_start = Some(config.deepseek_auto_start.unwrap_or(false));
                saved.deepseek_extension_origin = loopback::validate_extension_origin(config.deepseek_extension_origin.as_deref())?;
                saved.deepseek_port = config.deepseek_port;
                (folder, permission, shell_auto)
            }
        };
        let workspace = open_workspace(folder)?;
        let port_hint = match channel {
            BridgeChannel::Web => saved
                .preferred_port
                .filter(|port| *port != saved.local_port)
                .unwrap_or(0),
            BridgeChannel::Local => saved.local_port,
            BridgeChannel::DeepSeek => saved.deepseek_port,
        };
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, port_hint))
            .or_else(|err| match channel {
                BridgeChannel::Web if port_hint != 0 => TcpListener::bind((Ipv4Addr::LOCALHOST, 0)),
                _ => Err(err),
            })
            .map_err(|_| format!("{}端口 {port_hint} 无法绑定", channel.label()))?;
        let port = listener
            .local_addr()
            .map_err(|_| "无法读取监听端口")?
            .port();
        listener
            .set_nonblocking(true)
            .map_err(|_| "无法初始化监听")?;
        let logs = Arc::clone(&channels.get(channel).logs);
        let (endpoint, store) = match channel {
            BridgeChannel::Web => {
                let launch = match saved.tailscale_engine {
                    TailscaleEngine::System => TailscaleLaunch::System,
                    TailscaleEngine::Embedded => {
                        let auth_key = config
                            .tailscale_auth_key
                            .take()
                            .map(|value| value.trim().to_owned())
                            .filter(|value| !value.is_empty())
                            .map(|value| {
                                if value.len() > 512 || value.chars().any(char::is_whitespace) {
                                    return Err("Tailscale Auth Key 格式无效");
                                }
                                SecretString::new(value).map_err(|_| "Tailscale Auth Key 格式无效")
                            })
                            .transpose()?;
                        TailscaleLaunch::Embedded {
                            state_dir: tailscale_state_path(app)?,
                            hostname: saved.tailscale_hostname.clone(),
                            auth_key,
                        }
                    }
                };
                saved.preferred_port = Some(port);
                let tunnel_logs = Arc::clone(&logs);
                let tunnel_app = app.clone();
                let tunnel = TunnelHandle::start(
                    launch,
                    port,
                    Arc::new(move |msg| {
                        push_log(&tunnel_logs, msg);
                        notify_ui(Some(&tunnel_app), false);
                    }),
                );
                let auth = BuiltinOAuth::load_or_new(app_data_dir.join(OAUTH_STORE_FILE_NAME));
                (Endpoint::Web { auth, tunnel }, WEB_SESSION_STORE)
            }
            BridgeChannel::Local => {
                let access = loopback::Access::load(saved.extension_origin.clone())?;
                (Endpoint::Local { access }, LOCAL_SESSION_STORE)
            }
            BridgeChannel::DeepSeek => {
                let access = loopback::Access::load_deepseek(saved.deepseek_extension_origin.clone())?;
                (Endpoint::Local { access }, DEEPSEEK_SESSION_STORE)
            }
        };
        let mut gateway = Gateway::with_session_store(
            workspace.fs,
            permission,
            saved.allow_list_files,
            Some(app_data_dir.join(store)),
        );
        gateway.set_workspace_root(workspace.root);
        gateway.set_presets(saved.presets.clone());
        gateway.set_shell_auto_approve(shell_auto);

        let worker_app = app.clone();
        let wake_on_approval = saved.wake_on_approval;
        let notify = Arc::new(move |wake| notify_ui(Some(&worker_app), wake && wake_on_approval));
        let running = start_listener(
            listener,
            port,
            folder.to_owned(),
            gateway,
            endpoint,
            logs,
            notify,
        )?;
        saved.set_workspace(channel, folder);
        started.push((channel, running));
    }

    saved.tunnel_mode = if selected.contains(&BridgeChannel::Web) {
        TunnelMode::Tailscale
    } else {
        TunnelMode::Local
    };
    write_saved_config(&cfg_path, &saved)?;
    let port = started.last().ok_or("未选择桥接通道")?.1.port;
    for (channel, mut running) in started {
        let slot = channels.get_mut(channel);
        push_log(
            &slot.logs,
            &format!("已启动{}监听 127.0.0.1:{}", channel.label(), running.port),
        );
        running.activate();
        slot.running = Some(running);
    }
    notify_ui(Some(app), false);
    Ok(port)
}

#[allow(clippy::too_many_arguments)]
fn start_listener(
    listener: TcpListener,
    port: u16,
    folder: String,
    gateway: Gateway,
    endpoint: Endpoint,
    logs: Logs,
    notify: Arc<dyn Fn(bool) + Send + Sync>,
) -> Result<Running, String> {
    let gateway = Arc::new(Mutex::new(gateway));
    let endpoint = Arc::new(endpoint);
    let stop = Arc::new(AtomicBool::new(false));
    let worker_gateway = Arc::clone(&gateway);
    let worker_endpoint = Arc::clone(&endpoint);
    let worker_stop = Arc::clone(&stop);
    let (ready, wait_for_config) = std::sync::mpsc::channel();
    let listener_worker = thread::Builder::new()
        .name("gemini-mcp-listener".into())
        .spawn(move || {
            if wait_for_config.recv().is_err() {
                return;
            }
            let active_conns = Arc::new(AtomicUsize::new(0));
            while !worker_stop.load(Ordering::Acquire) {
                let mut stream = match listener.accept() {
                    Ok((stream, _)) => stream,
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(20));
                        continue;
                    }
                    Err(error) => {
                        worker_stop.store(true, Ordering::Release);
                        if let Ok(gateway) = worker_gateway.lock() {
                            gateway.stop_tasks();
                        }
                        push_log(&logs, &format!("本地桥接监听已停止：{error}"));
                        notify(false);
                        break;
                    }
                };
                if active_conns.load(Ordering::Acquire) >= MAX_CONCURRENT_CONNS {
                    let _ = stream.set_nonblocking(false);
                    let _ = stream.set_write_timeout(Some(Duration::from_secs(1)));
                    let _ = HttpReply::empty("503 Service Unavailable").send(&mut stream);
                    continue;
                }
                if stream.set_nonblocking(false).is_err()
                    || stream
                        .set_read_timeout(Some(Duration::from_secs(15)))
                        .is_err()
                    || stream
                        .set_write_timeout(Some(Duration::from_secs(15)))
                        .is_err()
                {
                    continue;
                }
                active_conns.fetch_add(1, Ordering::AcqRel);
                let guard = ConnGuard(Arc::clone(&active_conns));
                let gw = Arc::clone(&worker_gateway);
                let endpoint = Arc::clone(&worker_endpoint);
                let logs = Arc::clone(&logs);
                let stop = Arc::clone(&worker_stop);
                let notify = Arc::clone(&notify);
                let _ = thread::Builder::new()
                    .name("gemini-mcp-connection".into())
                    .spawn(move || {
                        let _conn_guard = guard;
                        let (auth, public_base, local) = match endpoint.as_ref() {
                            Endpoint::Web { auth, tunnel } => {
                                (Some(auth), tunnel.public_base_url(), None)
                            }
                            Endpoint::Local { access } => (None, None, Some(access)),
                        };
                        let on_new = |_: &str| notify(true);
                        let on_log = |msg: &str| push_log(&logs, msg);
                        let reply = match read_request(&mut stream) {
                            Ok(req) if !stop.load(Ordering::Acquire) => handle_request(
                                req,
                                &gw,
                                auth,
                                port,
                                public_base.as_deref(),
                                local,
                                &on_new,
                                &on_new,
                                &on_log,
                                &stop,
                            ),
                            _ => HttpReply::empty("400 Bad Request"),
                        };
                        if !stop.load(Ordering::Acquire) {
                            let _ = reply.send(&mut stream);
                        }
                    });
            }
        })
        .map_err(|_| "无法启动桥接监听")?;

    Ok(Running {
        gateway,
        endpoint,
        listener_worker: Some(listener_worker),
        ready: Some(ready),
        stop,
        port,
        folder,
    })
}

pub(crate) fn auto_start_if_configured(app: &AppHandle) {
    let Ok(cfg_path) = config_file_path(app) else {
        return;
    };
    let saved = load_saved_config(&cfg_path);
    let Some(state) = app.try_state::<WebBridgeState>() else {
        return;
    };
    for (channel, enabled) in [
        // Keep AI Studio loopback opt-in on startup even when Web auto-start is enabled.
        (BridgeChannel::Local, saved.local_auto_start == Some(true)),
        (BridgeChannel::Web, saved.auto_start),
    ] {
        if !enabled {
            continue;
        }
        let Ok(logs) = state
            .0
            .lock()
            .map(|channels| Arc::clone(&channels.get(channel).logs))
        else {
            continue;
        };
        push_log(&logs, &format!("正在自动启动{}", channel.label()));
        if let Err(error) =
            start_bridge_inner(app, &state, StartConfig::from_saved(&saved), Some(channel))
        {
            push_log(&logs, &format!("自动启动失败：{error}"));
            notify_ui(Some(app), false);
        }
    }
}

#[tauri::command]
pub(crate) fn gemini_web_start(
    app: AppHandle,
    state: State<'_, WebBridgeState>,
    config: StartConfig,
    channel: Option<BridgeChannel>,
) -> Result<u16, String> {
    start_bridge_inner(&app, &state, config, channel)
}

fn tailscale_state_path(app: &AppHandle) -> Result<PathBuf, String> {
    app.path().app_local_data_dir().map(|dir| dir.join(tunnel::NODE_STATE_DIRECTORY))
        .map_err(|_| "无法定位内置 Tailscale 状态目录".to_owned())
}

#[tauri::command]
pub(crate) fn gemini_web_open_url(state: State<'_, WebBridgeState>, url: String) -> Result<(), String> {
    use std::{os::windows::ffi::OsStrExt, ptr::null};
    use windows_sys::Win32::UI::Shell::ShellExecuteW;
    if !tunnel::is_login_url(&url) {
        return Err("只允许打开 Tailscale 登录地址".into());
    }
    let running = state.0.lock().map_err(|_| "无法读取服务状态")?;
    let active = running.web.active().and_then(Running::web_endpoint)
        .and_then(|(_, tunnel)| tunnel.snapshot().auth_url);
    if active.as_deref() != Some(url.as_str()) {
        return Err("Tailscale 登录地址已失效，请查看当前连接状态".into());
    }
    drop(running);
    let wide: Vec<u16> = std::ffi::OsStr::new(&url).encode_wide().chain(Some(0)).collect();
    let status = unsafe { ShellExecuteW(std::ptr::null_mut(), null(), wide.as_ptr(), null(), null(), 1) };
    if status as isize <= 32 {
        return Err("无法打开系统浏览器".into());
    }
    Ok(())
}

#[tauri::command]
pub(crate) fn gemini_web_tailscale_reset(
    app: AppHandle,
    state: State<'_, WebBridgeState>,
) -> Result<bool, String> {
    let running = state.0.lock().map_err(|_| "无法读取服务状态")?;
    if running.web.active().is_some() {
        return Err("请先停止网页桥接再重置 Tailscale 登录".into());
    }
    let path = tailscale_state_path(&app)?;
    if !tunnel::validate_state_directory(&path)? {
        return Ok(false);
    }
    let parent = path.parent().ok_or("无法定位 Tailscale 状态目录")?;
    let canonical_parent = parent.canonicalize().map_err(|_| "无法定位 Tailscale 状态目录")?;
    if path.canonicalize().ok().as_deref().and_then(Path::parent) != Some(canonical_parent.as_path()) {
        return Err("Tailscale 状态目录超出应用目录".into());
    }
    let retired = canonical_parent.join(crate::security::random_prefixed_id("tsnet-reset-"));
    fs::rename(&path, &retired).map_err(|error| format!("无法重置 Tailscale 登录：{error}"))?;
    fs::remove_dir_all(&retired).map_err(|error| format!("旧节点身份已停用，但移除旧状态失败：{error}"))?;
    Ok(true)
}

#[tauri::command]
pub(crate) async fn gemini_web_stop(
    app: AppHandle,
    channel: Option<BridgeChannel>,
) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<WebBridgeState>();
        let mut channels = state.0.lock().map_err(|_| "无法读取服务状态".to_owned())?;
        channels.stop(channel);
        drop(channels);
        notify_ui(Some(&app), false);
        Ok(())
    })
    .await
    .map_err(|_| "停止桥接任务未完成".to_owned())?
}

fn context_workspace(
    state: &WebBridgeState,
    folder: &str,
    channel: Option<BridgeChannel>,
) -> Result<context::Workspace, String> {
    let folder = folder.trim();
    let channels = state.0.lock().map_err(|_| "无法读取服务状态")?;
    let matches_folder = |r: &&Running| r.folder.eq_ignore_ascii_case(folder);
    let running = match channel {
        Some(channel) => channels.get(channel).active(),
        None => channels
            .local
            .active()
            .filter(matches_folder)
            .or_else(|| channels.web.active().filter(matches_folder)),
    };
    if let Some(r) = running {
        if !matches_folder(&r) {
            return Err("工作目录已切换，请重新选择导出范围".into());
        }
        let gateway = r.gateway.lock().map_err(|_| "无法读取工作目录")?;
        let mut workspace = gateway.context_workspace().ok_or("无法读取工作目录")?;
        workspace.bridge_stopped = Some(Arc::clone(&r.stop));
        return Ok(workspace);
    }
    if channel.is_none() && (channels.local.active().is_some() || channels.deepseek.active().is_some() || channels.web.active().is_some()) {
        return Err("工作目录已切换，请重新选择导出范围".into());
    }
    drop(channels);
    open_workspace(folder)
}

fn open_workspace(folder: &str) -> Result<context::Workspace, String> {
    if folder.is_empty() {
        return Err("请先选择工作目录".into());
    }
    let authority = crate::workspace::WorkspaceResolver::active_workspace(Path::new(folder))
        .map_err(|_| "请选择一个有效的本地工作目录")?;
    let root = authority
        .canonical_root()
        .map(Path::to_path_buf)
        .ok_or("无法读取工作目录")?;
    let fs = FilesystemService::from_authority(authority).map_err(|_| "无法读取工作目录")?;
    Ok(context::Workspace {
        fs,
        root,
        preset_names: Vec::new(),
        cancelled: Arc::new(AtomicBool::new(false)),
        bridge_stopped: None,
    })
}

#[tauri::command]
pub(crate) async fn gemini_web_context_bundle(
    app: AppHandle,
    state: State<'_, WebBridgeState>,
    folder: String,
    options: context::Options,
    channel: Option<BridgeChannel>,
) -> Result<context::Bundle, String> {
    let mut workspace = context_workspace(&state, &folder, channel)?;
    if workspace.preset_names.is_empty() {
        let saved = load_saved_config(&config_file_path(&app)?);
        workspace.preset_names = saved.presets.into_iter().map(|preset| preset.name).collect();
    }
    tauri::async_runtime::spawn_blocking(move || workspace.bundle(options))
        .await.map_err(|_| "打包任务未完成".to_owned())?
}

#[tauri::command]
pub(crate) async fn gemini_web_context_summary(
    app: AppHandle,
    state: State<'_, WebBridgeState>,
    folder: String,
    channel: Option<BridgeChannel>,
) -> Result<String, String> {
    let mut workspace = context_workspace(&state, &folder, channel)?;
    if workspace.preset_names.is_empty() {
        let saved = load_saved_config(&config_file_path(&app)?);
        workspace.preset_names = saved.presets.into_iter().map(|preset| preset.name).collect();
    }
    tauri::async_runtime::spawn_blocking(move || workspace.summary())
        .await.map_err(|_| "无法读取工作区速览".to_owned())
}

#[tauri::command]
pub(crate) async fn gemini_web_context_save(app: AppHandle, markdown: String) -> Result<bool, String> {
    let owner = app.get_webview_window(crate::tray::MAIN_WINDOW_LABEL)
        .and_then(|window| window.hwnd().ok()).map_or(0, |hwnd| hwnd.0 as usize);
    tauri::async_runtime::spawn_blocking(move || context::save_markdown(&markdown, owner))
        .await.map_err(|_| "保存任务未完成".to_owned())?
}

#[tauri::command]
pub(crate) fn gemini_web_loopback_connection(
    state: State<'_, WebBridgeState>,
    channel: Option<BridgeChannel>,
) -> Result<loopback::Connection, String> {
    let channels = state.0.lock().map_err(|_| "无法读取服务状态")?;
    let target = channel.unwrap_or(BridgeChannel::Local);
    let r = channels.get(target).require_active()?;
    let Endpoint::Local { access } = r.endpoint.as_ref() else {
        return Err(format!("{}未启动", target.label()));
    };
    Ok(match target {
        BridgeChannel::DeepSeek => access.deepseek_connection(r.port),
        _ => access.connection(r.port),
    })
}

#[tauri::command]
pub(crate) fn gemini_web_cancel_preset_task(
    app: AppHandle,
    state: State<'_, WebBridgeState>,
    task_id: String,
    channel: Option<BridgeChannel>,
) -> Result<(), String> {
    let channels = state.0.lock().map_err(|_| "无法读取服务状态")?;
    let r = channels.get(channel.unwrap_or_default()).require_active()?;
    r.gateway
        .lock()
        .map_err(|_| "无法读取任务状态")?
        .preset_tasks
        .cancel_local(&task_id)?;
    drop(channels);
    notify_ui(Some(&app), false);
    Ok(())
}

#[tauri::command]
pub(crate) fn gemini_web_clear_logs(
    app: AppHandle,
    state: State<'_, WebBridgeState>,
    channel: Option<BridgeChannel>,
) -> Result<(), String> {
    let channels = state.0.lock().map_err(|_| "无法读取服务状态")?;
    channels
        .get(channel.unwrap_or_default())
        .logs
        .lock()
        .map_err(|_| "无法清空诊断日志")?
        .clear();
    drop(channels);
    notify_ui(Some(&app), false);
    Ok(())
}

#[derive(Default)]
struct GatewayActivity {
    pending: Vec<Preview>,
    recent_changes: Vec<FileChangeRecord>,
    preset_tasks: Vec<Value>,
}

fn gateway_activity(running: Option<&Running>) -> Result<GatewayActivity, String> {
    let Some(running) = running else {
        return Ok(GatewayActivity::default());
    };
    let mut gateway = running.gateway.lock().map_err(|_| "无法读取审批状态")?;
    gateway.expire();
    Ok(GatewayActivity {
        pending: gateway
            .tickets
            .values()
            .filter(|ticket| ticket.result.is_none())
            .map(|ticket| ticket.preview.clone())
            .collect(),
        recent_changes: gateway.changes.iter().cloned().collect(),
        preset_tasks: gateway.preset_tasks.summaries(),
    })
}

#[tauri::command]
pub(crate) fn gemini_web_status(
    app: AppHandle,
    state: State<'_, WebBridgeState>,
) -> Result<StatusProjection, String> {
    let channels = state.0.lock().map_err(|_| "无法读取服务状态")?;
    let logs = channels.web.log_snapshot()?;
    let local_logs = channels.local.log_snapshot()?;
    let deepseek_logs = channels.deepseek.log_snapshot()?;
    let (web, local, deepseek) = (channels.web.active(), channels.local.active(), channels.deepseek.active());
    if web.is_none() && local.is_none() && deepseek.is_none() {
        return Ok(StatusProjection {
            bridge: None,
            idle_logs: logs,
            local_idle_logs: local_logs,
            deepseek_idle_logs: deepseek_logs,
        });
    }
    let saved = load_saved_config(&config_file_path(&app)?);
    let web_activity = gateway_activity(web)?;
    let local_activity = gateway_activity(local)?;
    let _deepseek_activity = gateway_activity(deepseek)?;
    let (tunnel, pending_oauth, approved_clients) = match web.and_then(Running::web_endpoint) {
        Some((auth, tunnel)) => {
            let (pending, approved) = auth.snapshot();
            (tunnel.snapshot(), pending, approved)
        }
        None => (TunnelSnapshot::local(), Vec::new(), Vec::new()),
    };
    let local_mcp_url = local.map(|r| format!("http://127.0.0.1:{}{PUBLIC_PATH}", r.port));
    let deepseek_mcp_url = deepseek.map(|r| format!("http://127.0.0.1:{}/deepseek{PUBLIC_PATH}", r.port));
    let mcp_url = match web {
        Some(_) if tunnel.state == "ready" => tunnel
            .public_base_url
            .as_ref()
            .map(|base| format!("{base}{PUBLIC_PATH}")),
        Some(_) => None,
        None => local_mcp_url.clone(),
    };
    let bridge = Status {
        web_running: web.is_some(),
        local_running: local.is_some(),
        deepseek_running: deepseek.is_some(),
        port: web.or(local).or(deepseek).map_or(0, |r| r.port),
        folder: saved.folder,
        local_folder: saved.local_folder.unwrap_or_default(),
        deepseek_folder: saved.deepseek_folder.unwrap_or_default(),
        recent_folders: saved.recent_folders,
        remember_folders: saved.remember_folders,
        permission_level: saved.permission_level,
        shell_auto_approve: saved.shell_auto_approve,
        local_permission_level: saved.local_permission_level.unwrap_or_default(),
        deepseek_permission_level: saved.deepseek_permission_level.unwrap_or_default(),
        local_shell_auto_approve: saved.local_shell_auto_approve.unwrap_or(false),
        deepseek_shell_auto_approve: saved.deepseek_shell_auto_approve.unwrap_or(false),
        allow_list_files: saved.allow_list_files,
        auto_start: saved.auto_start,
        local_auto_start: saved.local_auto_start.unwrap_or(false),
        deepseek_auto_start: saved.deepseek_auto_start.unwrap_or(false),
        presets: saved.presets,
        tunnel,
        tailscale_engine: saved.tailscale_engine,
        mcp_url,
        local_mcp_url,
        deepseek_mcp_url,
        pending_oauth,
        approved_clients,
        preset_tasks: web_activity.preset_tasks,
        pending: web_activity.pending,
        recent_changes: web_activity.recent_changes,
        logs,
        local_preset_tasks: local_activity.preset_tasks,
        deepseek_preset_tasks: _deepseek_activity.preset_tasks,
        local_pending: local_activity.pending,
        deepseek_pending: _deepseek_activity.pending,
        local_recent_changes: local_activity.recent_changes,
        deepseek_recent_changes: _deepseek_activity.recent_changes,
        local_logs,
        deepseek_logs,
    };
    Ok(StatusProjection {
        bridge: Some(bridge),
        idle_logs: Vec::new(),
        local_idle_logs: Vec::new(),
        deepseek_idle_logs: Vec::new(),
    })
}

#[tauri::command]
pub(crate) fn gemini_web_set_permission(
    app: AppHandle,
    state: State<'_, WebBridgeState>,
    permission_level: PermissionLevel,
    channel: Option<BridgeChannel>,
) -> Result<String, String> {
    let channels = state.0.lock().map_err(|_| "无法读取服务状态")?;
    let channel = channel.unwrap_or_default();
    let slot = channels.get(channel);
    let mut gateway = slot
        .active()
        .map(|r| r.gateway.lock())
        .transpose()
        .map_err(|_| "无法读取网关状态")?;
    let cfg_path = config_file_path(&app)?;
    let mut saved = load_saved_config(&cfg_path);
    match channel {
        BridgeChannel::Web => saved.permission_level = permission_level,
        BridgeChannel::Local => saved.local_permission_level = Some(permission_level),
        BridgeChannel::DeepSeek => saved.deepseek_permission_level = Some(permission_level),
    }
    write_saved_config(&cfg_path, &saved)?;
    if let Some(gateway) = &mut gateway {
        gateway.set_permission(permission_level);
    }
    let label = match permission_level {
        PermissionLevel::Approval => "审批模式（读写均需确认）",
        PermissionLevel::AutoRead => "自动读 · 写审批",
        PermissionLevel::DirectReadWrite => "直接读写（含一键撤销）",
    };
    push_log(&slot.logs, &format!("已切换权限模式: {label}"));
    notify_ui(Some(&app), false);
    Ok(format!("已切换为{label}"))
}

#[tauri::command]
pub(crate) fn gemini_web_set_shell_auto_approve(
    app: AppHandle,
    state: State<'_, WebBridgeState>,
    enabled: bool,
    channel: Option<BridgeChannel>,
) -> Result<String, String> {
    let channels = state.0.lock().map_err(|_| "无法读取服务状态")?;
    let channel = channel.unwrap_or_default();
    let slot = channels.get(channel);
    let mut gateway = slot
        .active()
        .map(|r| r.gateway.lock())
        .transpose()
        .map_err(|_| "无法读取网关状态")?;
    let cfg_path = config_file_path(&app)?;
    let mut saved = load_saved_config(&cfg_path);
    match channel {
        BridgeChannel::Web => saved.shell_auto_approve = enabled,
        BridgeChannel::Local => saved.local_shell_auto_approve = Some(enabled),
        BridgeChannel::DeepSeek => saved.deepseek_shell_auto_approve = Some(enabled),
    }
    write_saved_config(&cfg_path, &saved)?;
    if let Some(gateway) = &mut gateway {
        gateway.set_shell_auto_approve(enabled);
    }
    let msg = if enabled {
        format!("已开启 {} PowerShell 直接执行（免审批）", channel.label())
    } else {
        format!("已恢复 {} PowerShell 逐条审批模式", channel.label())
    };
    push_log(&slot.logs, &msg);
    notify_ui(Some(&app), false);
    Ok(msg)
}

#[tauri::command]
pub(crate) fn gemini_web_set_folder(
    app: AppHandle,
    state: State<'_, WebBridgeState>,
    folder: String,
    channel: Option<BridgeChannel>,
) -> Result<String, String> {
    let folder = folder.trim();
    let workspace = open_workspace(folder)?;
    let mut channels = state.0.lock().map_err(|_| "无法读取服务状态")?;
    let channel = channel.unwrap_or_default();
    let slot = channels.get_mut(channel);
    let cfg_path = config_file_path(&app)?;
    let mut saved = load_saved_config(&cfg_path);
    saved.set_workspace(channel, folder);
    write_saved_config(&cfg_path, &saved)?;
    if let Some(running) = slot
        .running
        .as_mut()
        .filter(|r| !r.stop.load(Ordering::Acquire))
    {
        if !running.folder.eq_ignore_ascii_case(folder) {
            push_log(
                &slot.logs,
                &format!("已切换工作目录（已清空旧目录待审与撤销记录）: {folder}"),
            );
        }
        running.use_workspace(workspace, folder.to_owned())?;
    }
    notify_ui(Some(&app), false);
    Ok(format!("当前工作目录: {folder}"))
}

#[tauri::command]
pub(crate) fn gemini_web_save_folder(
    app: AppHandle,
    state: State<'_, WebBridgeState>,
    folder: String,
) -> Result<Vec<String>, String> {
    let trimmed = folder.trim().to_owned();
    if trimmed.is_empty() {
        return Err("请选择一个有效的本地工作目录".into());
    }
    let _ = crate::workspace::WorkspaceResolver::active_workspace(Path::new(&trimmed))
        .map_err(|_| "请选择一个有效的本地工作目录")?;

    let _channels = state.0.lock().map_err(|_| "无法读取服务状态")?;
    let cfg_path = config_file_path(&app)?;
    let mut saved = load_saved_config(&cfg_path);
    record_recent_folder(&mut saved, &trimmed);
    write_saved_config(&cfg_path, &saved)?;
    let saved_list = saved.recent_folders;
    notify_ui(Some(&app), false);
    Ok(saved_list)
}

#[tauri::command]
pub(crate) fn gemini_web_remove_saved_folder(
    app: AppHandle,
    state: State<'_, WebBridgeState>,
    folder: String,
) -> Result<Vec<String>, String> {
    let trimmed = folder.trim().to_owned();
    let _channels = state.0.lock().map_err(|_| "无法读取服务状态")?;
    let cfg_path = config_file_path(&app)?;
    let mut saved = load_saved_config(&cfg_path);
    remove_recent_folder(&mut saved, &trimmed);
    write_saved_config(&cfg_path, &saved)?;
    let saved_list = saved.recent_folders;
    notify_ui(Some(&app), false);
    Ok(saved_list)
}

#[tauri::command]
pub(crate) fn gemini_web_set_remember_folders(
    app: AppHandle,
    state: State<'_, WebBridgeState>,
    enabled: bool,
) -> Result<String, String> {
    let _channels = state.0.lock().map_err(|_| "无法读取服务状态")?;
    let cfg_path = config_file_path(&app)?;
    let mut saved = load_saved_config(&cfg_path);
    saved.remember_folders = enabled;
    write_saved_config(&cfg_path, &saved)?;
    notify_ui(Some(&app), false);
    Ok(if enabled {
        "已开启工作目录自动记忆".into()
    } else {
        "已关闭工作目录自动记忆".into()
    })
}
#[tauri::command]
pub(crate) fn gemini_web_set_auto_start(
    app: AppHandle,
    state: State<'_, WebBridgeState>,
    enabled: bool,
    channel: Option<BridgeChannel>,
) -> Result<String, String> {
    let channels = state.0.lock().map_err(|_| "无法读取服务状态")?;
    let cfg_path = config_file_path(&app)?;
    let mut saved = load_saved_config(&cfg_path);
    let channel = channel.unwrap_or_default();
    match channel {
        BridgeChannel::Web => saved.auto_start = enabled,
        BridgeChannel::Local => saved.local_auto_start = Some(enabled),
        BridgeChannel::DeepSeek => saved.deepseek_auto_start = Some(enabled),
    }
    write_saved_config(&cfg_path, &saved)?;
    let message = format!("已{} {} 应用启动时自动运行", if enabled { "开启" } else { "关闭" }, channel.label());
    push_log(&channels.get(channel).logs, &message);
    notify_ui(Some(&app), false);
    Ok(message)
}

#[tauri::command]
pub(crate) fn gemini_web_set_presets(
    app: AppHandle,
    state: State<'_, WebBridgeState>,
    presets: Vec<PresetCommand>,
) -> Result<String, String> {
    let cleaned = validate_presets(presets)?;
    let channels = state.0.lock().map_err(|_| "无法读取服务状态")?;
    let cfg_path = config_file_path(&app)?;
    let mut saved = load_saved_config(&cfg_path);
    saved.presets = cleaned.clone();
    write_saved_config(&cfg_path, &saved)?;
    let count = cleaned.len();
    for slot in [&channels.web, &channels.local] {
        if let Some(r) = slot.active() {
            r.gateway.lock().map_err(|_| "无法读取网关状态")?.set_presets(cleaned.clone());
            push_log(&slot.logs, &format!("已更新白名单预设命令（共 {count} 条）"));
        }
    }
    notify_ui(Some(&app), false);
    Ok(format!("已保存 {count} 条白名单预设命令"))
}

#[tauri::command]
pub(crate) fn gemini_web_review_all(
    app: AppHandle,
    state: State<'_, WebBridgeState>,
    approve: bool,
    channel: Option<BridgeChannel>,
) -> Result<String, String> {
    let channels = state.0.lock().map_err(|_| "无法读取服务状态")?;
    let slot = channels.get(channel.unwrap_or_default());
    let r = slot.require_active()?;

    let count = {
        let mut gateway = r.gateway.lock().map_err(|_| "无法读取审批状态")?;
        gateway.review_all(approve)
    };
    let msg = if approve {
        format!("已批量批准并处理 {count} 个文件请求")
    } else {
        format!("已批量拒绝 {count} 个文件请求")
    };
    push_log(&slot.logs, &msg);
    notify_ui(Some(&app), false);
    Ok(msg)
}

#[tauri::command]
pub(crate) fn gemini_web_revert_change(
    app: AppHandle,
    state: State<'_, WebBridgeState>,
    id: String,
    channel: Option<BridgeChannel>,
) -> Result<String, String> {
    let channels = state.0.lock().map_err(|_| "无法读取服务状态")?;
    let slot = channels.get(channel.unwrap_or_default());
    let r = slot.require_active()?;

    let msg = {
        let mut gateway = r.gateway.lock().map_err(|_| "无法读取变更历史")?;
        gateway.revert_change(&id)?
    };
    push_log(&slot.logs, &msg);
    notify_ui(Some(&app), false);
    Ok(msg)
}

#[tauri::command]
pub(crate) fn gemini_web_review(
    app: AppHandle,
    state: State<'_, WebBridgeState>,
    id: String,
    approve: bool,
    channel: Option<BridgeChannel>,
) -> Result<String, String> {
    let channel = channel.unwrap_or_default();
    let (outcome, gateway_arc, stop_arc, logs_arc) = {
        let channels = state.0.lock().map_err(|_| "无法读取服务状态")?;
        let slot = channels.get(channel);
        let r = slot.require_active()?;
        let outcome = {
            let mut gateway = r.gateway.lock().map_err(|_| "无法读取审批状态")?;
            gateway.review_ticket(&id, approve)?
        };
        (
            outcome,
            Arc::clone(&r.gateway),
            Arc::clone(&r.stop),
            Arc::clone(&slot.logs),
        )
    };
    let reply = match outcome {
        gateway::ReviewOutcome::Immediate(msg) => {
            push_log(
                &logs_arc,
                &format!("审批请求 {id}: {}", if approve { msg } else { "已拒绝" }),
            );
            msg.to_owned()
        }
        gateway::ReviewOutcome::RunShell(job) => {
            let summary = gateway::shell_log_summary(&job.shell.command);
            push_log(&logs_arc, &format!("已批准执行 PowerShell: {summary}"));
            let app_handle = app.clone();
            let thread_logs = Arc::clone(&logs_arc);
            let thread_gateway = Arc::clone(&gateway_arc);
            if thread::Builder::new()
                .name("gemini-shell-review".into())
                .spawn(move || {
                    let on_log = |msg: &str| push_log(&thread_logs, msg);
                    gateway::run_approved_shell(&thread_gateway, job, &stop_arc, &on_log);
                    notify_ui(Some(&app_handle), false);
                })
                .is_err()
            {
                if let Ok(mut gw) = gateway_arc.lock() {
                    gw.fail_running_shell_ticket(&id, "无法创建命令执行线程");
                }
                notify_ui(Some(&app), false);
                return Err("无法启动命令执行线程".into());
            }
            "已批准，正在后台执行命令".to_owned()
        }
    };
    notify_ui(Some(&app), false);
    Ok(reply)
}

#[tauri::command]
pub(crate) fn gemini_web_oauth_decide(
    app: AppHandle,
    state: State<'_, WebBridgeState>,
    req_id: String,
    approve: bool,
) -> Result<String, String> {
    let channels = state.0.lock().map_err(|_| "无法读取服务状态")?;
    let slot = &channels.web;
    let r = slot.require_active()?;
    let (auth, _) = r.web_endpoint().ok_or("网页桥接未启动")?;
    let msg = auth.decide(&req_id, approve)?;
    push_log(&slot.logs, &msg);
    notify_ui(Some(&app), false);
    Ok(msg)
}

#[tauri::command]
pub(crate) fn gemini_web_oauth_revoke(
    app: AppHandle,
    state: State<'_, WebBridgeState>,
    client_id: Option<String>,
) -> Result<String, String> {
    let channels = state.0.lock().map_err(|_| "无法读取服务状态")?;
    let slot = &channels.web;
    let r = slot.require_active()?;
    let (auth, _) = r.web_endpoint().ok_or("网页桥接未启动")?;
    let revoked_ids: Vec<String> = match client_id.as_ref() {
        Some(id) if !id.is_empty() => vec![id.clone()],
        _ => auth.snapshot().1.into_iter().map(|client| client.id).collect(),
    };
    let msg = match client_id {
        Some(id) if !id.is_empty() => auth.revoke_client(&id)?,
        _ => auth.revoke_all()?,
    };
    if let Ok(gateway) = r.gateway.lock() {
        for id in revoked_ids {
            gateway.preset_tasks.cancel_owner(&oauth::sha256_hex(&format!("builtin\n{id}")));
        }
    }
    push_log(&slot.logs, &msg);
    notify_ui(Some(&app), false);
    Ok(msg)
}

#[tauri::command]
pub(crate) fn gemini_web_oauth_create_static_client(
    app: AppHandle,
    state: State<'_, WebBridgeState>,
    name: String,
    redirect_uri: String,
) -> Result<StaticClientCredentials, String> {
    let channels = state.0.lock().map_err(|_| "无法读取服务状态")?;
    let slot = &channels.web;
    let r = slot.require_active()?;
    let (auth, _) = r.web_endpoint().ok_or("网页桥接未启动")?;
    let creds = auth.create_static_client(&name, &redirect_uri)?;
    push_log(&slot.logs, &format!("已生成静态 OAuth 客户端: {}", creds.name));
    notify_ui(Some(&app), false);
    Ok(creds)
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::Engine;
    use sha2::{Digest, Sha256};
    use std::io::Read;

    struct TempDir(PathBuf);
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn temp_workspace() -> (TempDir, PathBuf) {
        let temp = TempDir(
            std::env::temp_dir().join(crate::security::random_prefixed_id("gemini-web-test-")),
        );
        let root = temp.0.join("authorized");
        fs::create_dir_all(&root).unwrap();
        (temp, root)
    }

    fn send_http(
        addr: std::net::SocketAddr,
        raw_request: &str,
        gateway: &Mutex<Gateway>,
        auth: &BuiltinOAuth,
        public_base: Option<&str>,
    ) -> (String, String) {
        let _ = addr;
        send_http_with_control(raw_request, gateway, auth, public_base, None, &|_| {}, &AtomicBool::new(false))
    }

    fn send_http_with_control(
        raw_request: &str,
        gateway: &Mutex<Gateway>,
        auth: &BuiltinOAuth,
        public_base: Option<&str>,
        local: Option<&loopback::Access>,
        on_log: &dyn Fn(&str),
        stopping: &AtomicBool,
    ) -> (String, String) {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let actual_addr = listener.local_addr().unwrap();
        let mut client = TcpStream::connect(actual_addr).unwrap();
        client
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        let raw_request = raw_request.replace("Host: loopback.test\r\n", &format!("Host: {actual_addr}\r\n"));
        client.write_all(raw_request.as_bytes()).unwrap();
        let (mut peer, _) = listener.accept().unwrap();
        peer.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
        let req = read_request(&mut peer).unwrap();
        let noop = |_: &str| {};
        let reply = handle_request(
            req,
            gateway,
            Some(auth),
            actual_addr.port(),
            public_base,
            local,
            &noop,
            &noop,
            on_log,
            stopping,
        );
        reply.send(&mut peer).unwrap();
        drop(peer);
        let mut wire = String::new();
        client.read_to_string(&mut wire).unwrap();
        let (head, body) = wire.split_once("\r\n\r\n").unwrap();
        (head.to_owned(), body.to_owned())
    }

    #[test]
    fn loopback_preflight_requires_exact_origin_and_mcp_requests_require_a_token() {
        let (_temp, root) = temp_workspace();
        let file = root.join("demo.rs");
        let original = "pub fn demo() {}\n";
        fs::write(&file, original).unwrap();
        let gateway = Mutex::new(Gateway::new(
            FilesystemService::active_workspace(&root).unwrap(),
            PermissionLevel::AutoRead,
            true,
        ));
        let auth = BuiltinOAuth::new();
        let origin = "chrome-extension://abcdefghijklmnopabcdefghijklmnop";
        let local = loopback::Access::for_test("local-test-token", origin);
        let stopping = AtomicBool::new(false);
        let logs = Mutex::new(Vec::new());
        let log = |message: &str| logs.lock().unwrap().push(message.to_owned());
        let send = |req: &str, local| {
            send_http_with_control(req, &gateway, &auth, None, local, &log, &stopping)
        };
        let preflight = |origin: &str| {
            format!(
                "OPTIONS /mcp HTTP/1.1\r\nHost: loopback.test\r\nOrigin: {origin}\r\nAccess-Control-Request-Method: POST\r\nAccess-Control-Request-Headers: authorization, content-type, mcp-session-id, Last-Event-ID, cache-control\r\nAccess-Control-Request-Private-Network: true\r\n\r\n"
            )
        };
        let (head, _) = send(&preflight(origin), Some(&local));
        assert!(head.starts_with("HTTP/1.1 204"));
        assert!(head.contains(&format!("Access-Control-Allow-Origin: {origin}")));
        assert!(head.contains("Access-Control-Expose-Headers: Mcp-Session-Id"));
        assert!(head.contains("Access-Control-Allow-Private-Network: true"));
        assert!(head.contains("last-event-id, cache-control"));
        let rejected = preflight(origin).replace("Last-Event-ID", "x-unsupported");
        let (head, _) = send(&rejected, Some(&local));
        assert!(head.starts_with("HTTP/1.1 403"));
        assert!(logs.lock().unwrap().iter().any(|entry| {
            entry.contains("CORS 预检拒绝") && entry.contains("x-unsupported")
        }));
        let (head, _) = send(
            &preflight("chrome-extension://aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"),
            Some(&local),
        );
        assert!(head.starts_with("HTTP/1.1 403"));
        assert!(logs.lock().unwrap().iter().any(|entry| {
            entry.contains("CORS 拒绝")
                && entry.contains("chrome-extension://aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa")
        }));
        let (head, _) = send(&preflight(origin), None);
        assert!(head.starts_with("HTTP/1.1 403"));
        assert!(!head.contains("Access-Control-Allow-Origin"));

        let post = |path: &str, bearer: &str, body: Value| {
            let body = body.to_string();
            format!(
                "POST {path} HTTP/1.1\r\nHost: loopback.test\r\nOrigin: https://aistudio.google.com\r\n{bearer}Content-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
                body.len(),
            )
        };
        let init = json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25"}});
        let (head, _) = send(&post("/mcp", "", init.clone()), Some(&local));
        assert!(head.starts_with("HTTP/1.1 401"));
        let (head, _) = send(&post("/mcp/local-test-token", "", init), Some(&local));
        assert!(head.starts_with("HTTP/1.1 200"));
        let session = head
            .lines()
            .find_map(|line| line.strip_prefix("Mcp-Session-Id: "))
            .unwrap();
        let headers =
            format!("Authorization: Bearer local-test-token\r\nMcp-Session-Id: {session}\r\n");
        let (head, body) = send(
            &post(
                "/mcp",
                &headers,
                json!({"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}),
            ),
            Some(&local),
        );
        assert!(head.starts_with("HTTP/1.1 200"));
        assert!(body.contains("read_files"));
        assert!(
            logs.lock()
                .unwrap()
                .iter()
                .any(|entry| entry == "建立新的 MCP 会话")
        );

        let call = |name: &str, arguments: Value| {
            let (head, body) = send(
                &post(
                    "/mcp",
                    &headers,
                    json!({
                        "jsonrpc":"2.0", "id":3, "method":"tools/call",
                        "params":{"name":name, "arguments":arguments}
                    }),
                ),
                Some(&local),
            );
            assert!(head.starts_with("HTTP/1.1 200"));
            serde_json::from_str::<Value>(&body).unwrap()["result"].clone()
        };
        let read = call("read_files", json!({"paths":["demo.rs"]}));
        assert_eq!(read["isError"], false);
        assert!(
            read["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains("pub fn demo()")
        );
        let outline = call("file_outline", json!({"path":"demo.rs"}));
        assert_eq!(outline["isError"], false);
        assert!(
            outline["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains("pub fn demo()")
        );

        let edit = json!({"path":"demo.rs", "old_text":"fn demo", "new_text":"fn updated"});
        assert_eq!(call("edit_file", edit.clone())["isError"], true);
        assert_eq!(fs::read_to_string(&file).unwrap(), original);
        gateway
            .lock()
            .unwrap()
            .set_permission(PermissionLevel::DirectReadWrite);
        assert_eq!(call("edit_file", edit)["isError"], false);
        assert_eq!(fs::read_to_string(&file).unwrap(), "pub fn updated() {}\n");
        let mut gateway = gateway.lock().unwrap();
        let change_id = gateway.changes[0].id.clone();
        gateway.revert_change(&change_id).unwrap();
        assert_eq!(fs::read_to_string(&file).unwrap(), original);
    }

    #[test]
    fn approvals_over_http_create_read_and_replace_chinese_text() {
        let (temp, root) = temp_workspace();
        fs::write(temp.0.join("outside.txt"), "secret").unwrap();
        let gateway = Mutex::new(Gateway::new(
            FilesystemService::active_workspace(&root).unwrap(),
            PermissionLevel::Approval,
            true,
        ));
        let auth = Arc::new(BuiltinOAuth::new());
        let base = "https://demo.trycloudflare.com";
        let owner_token = mint_test_token(&gateway, &auth, base);
        let other_token = mint_test_token(&gateway, &auth, base);
        let addr = "127.0.0.1:0".parse().unwrap();

        let exchange = |bearer: &str, session: &str, method: &str, params: Value| {
            let body = json!({"jsonrpc":"2.0","id":1,"method":method,"params":params}).to_string();
            let session_header = if session.is_empty() {
                String::new()
            } else {
                format!("Mcp-Session-Id: {session}\r\n")
            };
            let request = format!(
                "POST /mcp HTTP/1.1\r\nHost: demo.trycloudflare.com\r\nContent-Type: application/json\r\nAuthorization: Bearer {bearer}\r\n{session_header}Content-Length: {}\r\n\r\n{body}",
                body.len()
            );
            let (head, body) = send_http(addr, &request, &gateway, &auth, Some(base));
            (
                head.to_owned(),
                serde_json::from_str::<Value>(&body).unwrap_or(Value::Null),
            )
        };

        assert!(
            exchange("denied", "", "initialize", json!({}))
                .0
                .starts_with("HTTP/1.1 401")
        );
        let (head, _) = exchange(
            &owner_token,
            "",
            "initialize",
            json!({"protocolVersion":"2025-11-25"}),
        );
        let session = head
            .lines()
            .find_map(|l| l.strip_prefix("Mcp-Session-Id: "))
            .unwrap()
            .trim();
        assert!(
            exchange(&other_token, session, "tools/list", json!({}))
                .0
                .starts_with("HTTP/1.1 404")
        );
        assert_eq!(
            exchange(&owner_token, session, "tools/list", json!({})).1["result"]["tools"]
                .as_array()
                .unwrap()
                .len(),
            6
        );
        let call = |name, arguments| {
            exchange(
                &owner_token,
                session,
                "tools/call",
                json!({"name":name,"arguments":arguments}),
            )
            .1["result"]
                .clone()
        };
        let unpack = |v: Value| {
            serde_json::from_str::<Value>(v["content"][0]["text"].as_str().unwrap()).unwrap()
        };
        assert_eq!(
            call("request_file_read", json!({"path":"../outside.txt"}))["isError"],
            true
        );
        assert_eq!(call("command", json!({"path":"test.txt"}))["isError"], true);
        let result = unpack(call(
            "request_file_create",
            json!({"path":"test.txt","content":"第一版"}),
        ));
        let key = result["request_id"].as_str().unwrap();
        assert!(!root.join("test.txt").exists());
        gateway.lock().unwrap().review(key, true).unwrap();
        assert_eq!(fs::read_to_string(root.join("test.txt")).unwrap(), "第一版");
        let result = unpack(call("request_file_read", json!({"path":"test.txt"})));
        let key = result["request_id"].as_str().unwrap();
        let check = |key| unpack(call("check_file_request", json!({"request_id":key})));
        assert!(check(key).get("content").is_none());
        gateway.lock().unwrap().review(key, true).unwrap();
        let result = check(key);
        assert_eq!(result["content"], "第一版");
        let change = unpack(call(
            "request_file_replace",
            json!({"path":"test.txt","content":"第二版","expected_sha256":result["sha256"]}),
        ));
        let key = change["request_id"].as_str().unwrap();
        gateway.lock().unwrap().review(key, true).unwrap();
        assert_eq!(check(key)["state"], "applied");
        let change = unpack(call(
            "request_file_replace",
            json!({"path":"test.txt","content":"不应覆盖","expected_sha256":oauth::sha256_hex("第二版")}),
        ));
        let key = change["request_id"].as_str().unwrap();
        fs::write(root.join("test.txt"), "用户在审批期间修改").unwrap();
        gateway.lock().unwrap().review(key, true).unwrap();
        assert_eq!(check(key)["state"], "failed");
        assert_eq!(
            fs::read_to_string(root.join("test.txt")).unwrap(),
            "用户在审批期间修改"
        );
    }

    #[test]
    fn builtin_oauth_full_pkce_flow_refresh_revocation_and_static_client() {
        let (_temp, root) = temp_workspace();
        let gateway = Mutex::new(Gateway::new(
            FilesystemService::active_workspace(&root).unwrap(),
            PermissionLevel::Approval,
            true,
        ));
        let builtin = Arc::new(BuiltinOAuth::new());
        let auth = Arc::clone(&builtin);
        let base = "https://demo-tunnel.trycloudflare.com";
        let dummy_addr: std::net::SocketAddr = "127.0.0.1:0".parse().unwrap();

        // 1. Metadata discovery
        let (head, body) = send_http(
            dummy_addr,
            "GET /.well-known/oauth-protected-resource/mcp HTTP/1.1\r\nHost: demo-tunnel.trycloudflare.com\r\n\r\n",
            &gateway,
            &auth,
            Some(base),
        );
        assert!(head.starts_with("HTTP/1.1 200"));
        let prm: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(prm["resource"], format!("{base}/mcp"));
        assert_eq!(prm["authorization_servers"][0], base);

        let (_, body) = send_http(
            dummy_addr,
            "GET /.well-known/oauth-authorization-server HTTP/1.1\r\nHost: demo-tunnel.trycloudflare.com\r\n\r\n",
            &gateway,
            &auth,
            Some(base),
        );
        let as_meta: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(as_meta["issuer"], base);
        assert_eq!(as_meta["code_challenge_methods_supported"][0], "S256");

        // 2. Dynamic Client Registration
        let reg_body = json!({
            "client_name": "Gemini Web",
            "redirect_uris": ["https://gemini.google.com/oauth/callback"],
            "token_endpoint_auth_method": "client_secret_post",
            "scope": "gemini.files"
        })
        .to_string();
        let (head, body) = send_http(
            dummy_addr,
            &format!(
                "POST /oauth/register HTTP/1.1\r\nHost: demo-tunnel.trycloudflare.com\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{reg_body}",
                reg_body.len()
            ),
            &gateway,
            &auth,
            Some(base),
        );
        assert!(head.starts_with("HTTP/1.1 201"));
        let reg: Value = serde_json::from_str(&body).unwrap();
        let client_id = reg["client_id"].as_str().unwrap().to_owned();
        let client_secret = reg["client_secret"].as_str().unwrap().to_owned();

        // 3. Authorization GET -> pending popup -> desktop decide(true) -> complete 302
        let verifier = "abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789-._~";
        let challenge = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .encode(Sha256::digest(verifier.as_bytes()));
        let auth_req = format!(
            "GET /oauth/authorize?client_id={client_id}&response_type=code&redirect_uri=https%3A%2F%2Fgemini.google.com%2Foauth%2Fcallback&state=st123&code_challenge={challenge}&code_challenge_method=S256&scope=gemini.files HTTP/1.1\r\nHost: demo-tunnel.trycloudflare.com\r\nOrigin: https://gemini.google.com\r\n\r\n"
        );
        let (head, body) = send_http(dummy_addr, &auth_req, &gateway, &auth, Some(base));
        assert!(head.starts_with("HTTP/1.1 200"));
        assert!(body.contains("Gemini Web"));

        let (pending, _) = builtin.snapshot();
        assert_eq!(pending.len(), 1);
        let req_id = pending[0].req_id.clone();

        let (_, status_body) = send_http(
            dummy_addr,
            &format!(
                "GET /oauth/authorize/status?req_id={req_id} HTTP/1.1\r\nHost: demo-tunnel.trycloudflare.com\r\n\r\n"
            ),
            &gateway,
            &auth,
            Some(base),
        );
        assert_eq!(
            serde_json::from_str::<Value>(&status_body).unwrap()["status"],
            "pending"
        );

        builtin.decide(&req_id, true).unwrap();

        let (head, _) = send_http(
            dummy_addr,
            &format!(
                "GET /oauth/authorize/complete?req_id={req_id} HTTP/1.1\r\nHost: demo-tunnel.trycloudflare.com\r\n\r\n"
            ),
            &gateway,
            &auth,
            Some(base),
        );
        assert!(head.starts_with("HTTP/1.1 302"));
        let location = head
            .lines()
            .find_map(|l| l.strip_prefix("Location: "))
            .unwrap()
            .trim();
        let parsed_loc = Url::parse(location).unwrap();
        let code = parsed_loc
            .query_pairs()
            .find(|(k, _)| k == "code")
            .unwrap()
            .1
            .into_owned();
        assert_eq!(
            parsed_loc
                .query_pairs()
                .find(|(k, _)| k == "state")
                .unwrap()
                .1,
            "st123"
        );

        // 4. Token exchange (wrong PKCE fails, valid PKCE succeeds)
        let bad_form = format!(
            "grant_type=authorization_code&code={code}&client_id={client_id}&client_secret={client_secret}&redirect_uri=https%3A%2F%2Fgemini.google.com%2Foauth%2Fcallback&code_verifier=wrongverifier"
        );
        let (head, _) = send_http(
            dummy_addr,
            &format!(
                "POST /oauth/token HTTP/1.1\r\nHost: demo-tunnel.trycloudflare.com\r\nContent-Type: application/x-www-form-urlencoded\r\nContent-Length: {}\r\n\r\n{bad_form}",
                bad_form.len()
            ),
            &gateway,
            &auth,
            Some(base),
        );
        assert!(head.starts_with("HTTP/1.1 401"));

        // Code is single-use, so get a fresh code via static client flow or re-authorize:
        let auth_req2 = format!(
            "GET /oauth/authorize?client_id={client_id}&response_type=code&redirect_uri=https%3A%2F%2Fgemini.google.com%2Foauth%2Fcallback&state=st2&code_challenge={challenge}&code_challenge_method=S256 HTTP/1.1\r\nHost: demo-tunnel.trycloudflare.com\r\n\r\n"
        );
        send_http(dummy_addr, &auth_req2, &gateway, &auth, Some(base));
        let req_id2 = builtin.snapshot().0[0].req_id.clone();
        builtin.decide(&req_id2, true).unwrap();
        let (head2, _) = send_http(
            dummy_addr,
            &format!(
                "GET /oauth/authorize/complete?req_id={req_id2} HTTP/1.1\r\nHost: demo-tunnel.trycloudflare.com\r\n\r\n"
            ),
            &gateway,
            &auth,
            Some(base),
        );
        let loc2 = head2
            .lines()
            .find_map(|l| l.strip_prefix("Location: "))
            .unwrap()
            .trim();
        let code2 = Url::parse(loc2)
            .unwrap()
            .query_pairs()
            .find(|(k, _)| k == "code")
            .unwrap()
            .1
            .into_owned();

        let ok_form = format!(
            "grant_type=authorization_code&code={code2}&client_id={client_id}&client_secret={client_secret}&redirect_uri=https%3A%2F%2Fgemini.google.com%2Foauth%2Fcallback&code_verifier={verifier}"
        );
        let (head, body) = send_http(
            dummy_addr,
            &format!(
                "POST /oauth/token HTTP/1.1\r\nHost: demo-tunnel.trycloudflare.com\r\nContent-Type: application/x-www-form-urlencoded\r\nContent-Length: {}\r\n\r\n{ok_form}",
                ok_form.len()
            ),
            &gateway,
            &auth,
            Some(base),
        );
        assert!(head.starts_with("HTTP/1.1 200"));
        let tok: Value = serde_json::from_str(&body).unwrap();
        let access_token = tok["access_token"].as_str().unwrap().to_owned();
        let refresh_token = tok["refresh_token"].as_str().unwrap().to_owned();

        // 5. Call /mcp with Bearer token
        let init_body = json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25"}}).to_string();
        let (head, _) = send_http(
            dummy_addr,
            &format!(
                "POST /mcp?foo=bar HTTP/1.1\r\nHost: demo-tunnel.trycloudflare.com\r\nAuthorization: Bearer {access_token}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{init_body}",
                init_body.len()
            ),
            &gateway,
            &auth,
            Some(base),
        );
        assert!(head.starts_with("HTTP/1.1 200"));

        // 6. Refresh token works
        let ref_form = format!(
            "grant_type=refresh_token&refresh_token={refresh_token}&client_id={client_id}&client_secret={client_secret}"
        );
        let (head, body) = send_http(
            dummy_addr,
            &format!(
                "POST /oauth/token HTTP/1.1\r\nHost: demo-tunnel.trycloudflare.com\r\nContent-Type: application/x-www-form-urlencoded\r\nContent-Length: {}\r\n\r\n{ref_form}",
                ref_form.len()
            ),
            &gateway,
            &auth,
            Some(base),
        );
        assert!(head.starts_with("HTTP/1.1 200"));
        let tok2: Value = serde_json::from_str(&body).unwrap();
        let access_token2 = tok2["access_token"].as_str().unwrap().to_owned();

        // 7. Revoke client invalidates access token
        builtin.revoke_client(&client_id).unwrap();
        let (head, _) = send_http(
            dummy_addr,
            &format!(
                "POST /mcp HTTP/1.1\r\nHost: demo-tunnel.trycloudflare.com\r\nAuthorization: Bearer {access_token2}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{init_body}",
                init_body.len()
            ),
            &gateway,
            &auth,
            Some(base),
        );
        assert!(head.starts_with("HTTP/1.1 401"));

        // 8. Static client creation
        let static_creds = builtin
            .create_static_client("Manual Gemini", "https://gemini.google.com/callback")
            .unwrap();
        assert!(static_creds.client_id.starts_with("gwb_static_"));
        assert!(static_creds.client_secret.starts_with("gwb_sec_"));
    }

    #[test]
    fn gateway_protocol_secret_guard_and_list_workspace_files() {
        let (_temp, root) = temp_workspace();
        fs::create_dir_all(root.join("src")).unwrap();
        fs::create_dir_all(root.join("node_modules/pkg")).unwrap();
        fs::write(root.join("src/main.ts"), "console.log('hi');").unwrap();
        fs::write(root.join(".env"), "SECRET=1").unwrap();
        fs::write(root.join("credentials.json"), "{}").unwrap();
        fs::write(root.join("server.pem"), "key").unwrap();
        fs::write(root.join("node_modules/pkg/index.js"), "x").unwrap();

        let gateway = Mutex::new(Gateway::new(
            FilesystemService::active_workspace(&root).unwrap(),
            PermissionLevel::Approval,
            true,
        ));
        let builtin = Arc::new(BuiltinOAuth::new());
        let static_creds = builtin
            .create_static_client("Test", "https://example.com/cb")
            .unwrap();
        // Mint an access token directly via helper by authorizing a dummy request:
        let verifier = "abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789-._~";
        let challenge = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .encode(Sha256::digest(verifier.as_bytes()));
        let auth = Arc::clone(&builtin);
        let dummy_addr: std::net::SocketAddr = "127.0.0.1:0".parse().unwrap();
        let base = "https://demo.trycloudflare.com";
        send_http(
            dummy_addr,
            &format!(
                "GET /oauth/authorize?client_id={}&response_type=code&redirect_uri=https%3A%2F%2Fexample.com%2Fcb&code_challenge={challenge}&code_challenge_method=S256 HTTP/1.1\r\nHost: demo.trycloudflare.com\r\n\r\n",
                static_creds.client_id
            ),
            &gateway,
            &auth,
            Some(base),
        );
        let req_id = builtin.snapshot().0[0].req_id.clone();
        builtin.decide(&req_id, true).unwrap();
        let (head, _) = send_http(
            dummy_addr,
            &format!("GET /oauth/authorize/complete?req_id={req_id} HTTP/1.1\r\nHost: demo.trycloudflare.com\r\n\r\n"),
            &gateway,
            &auth,
            Some(base),
        );
        let loc = head.lines().find_map(|l| l.strip_prefix("Location: ")).unwrap().trim();
        let code = Url::parse(loc).unwrap().query_pairs().find(|(k, _)| k == "code").unwrap().1.into_owned();
        let form = format!(
            "grant_type=authorization_code&code={code}&client_id={}&client_secret={}&redirect_uri=https%3A%2F%2Fexample.com%2Fcb&code_verifier={verifier}",
            static_creds.client_id, static_creds.client_secret
        );
        let (_, tok_body) = send_http(
            dummy_addr,
            &format!("POST /oauth/token HTTP/1.1\r\nHost: demo.trycloudflare.com\r\nContent-Type: application/x-www-form-urlencoded\r\nContent-Length: {}\r\n\r\n{form}", form.len()),
            &gateway,
            &auth,
            Some(base),
        );
        let token = serde_json::from_str::<Value>(&tok_body).unwrap()["access_token"].as_str().unwrap().to_owned();

        // Origin rejected on /mcp
        let (head, _) = send_http(
            dummy_addr,
            &format!("GET /mcp HTTP/1.1\r\nHost: demo.trycloudflare.com\r\nOrigin: https://evil.example\r\nAuthorization: Bearer {token}\r\n\r\n"),
            &gateway,
            &auth,
            Some(base),
        );
        assert!(head.starts_with("HTTP/1.1 403"));

        // GET /mcp -> 405 Allow: POST, DELETE
        let (head, _) = send_http(
            dummy_addr,
            &format!("GET /mcp HTTP/1.1\r\nHost: demo.trycloudflare.com\r\nAuthorization: Bearer {token}\r\n\r\n"),
            &gateway,
            &auth,
            Some(base),
        );
        assert!(head.starts_with("HTTP/1.1 405"));
        assert!(head.contains("Allow: POST, DELETE"));

        // Initialize session & call list_workspace_files + Secret Guard checks
        let init_body = json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25"}}).to_string();
        let (head, _) = send_http(
            dummy_addr,
            &format!("POST /mcp HTTP/1.1\r\nHost: demo.trycloudflare.com\r\nAuthorization: Bearer {token}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{init_body}", init_body.len()),
            &gateway,
            &auth,
            Some(base),
        );
        let session = head.lines().find_map(|l| l.strip_prefix("Mcp-Session-Id: ")).unwrap().trim();

        let list_body = json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"list_workspace_files","arguments":{}}}).to_string();
        let (_, body) = send_http(
            dummy_addr,
            &format!("POST /mcp HTTP/1.1\r\nHost: demo.trycloudflare.com\r\nAuthorization: Bearer {token}\r\nMcp-Session-Id: {session}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{list_body}", list_body.len()),
            &gateway,
            &auth,
            Some(base),
        );
        let res_text = serde_json::from_str::<Value>(&body).unwrap()["result"]["content"][0]["text"].as_str().unwrap().to_owned();
        let listed: Value = serde_json::from_str(&res_text).unwrap();
        let paths: Vec<&str> = listed["entries"].as_array().unwrap().iter().filter_map(|e| e["path"].as_str()).collect();
        assert!(paths.contains(&"src/main.ts"));
        assert!(!paths.iter().any(|p| p.contains(".env") || p.contains("credentials.json") || p.contains("server.pem") || p.contains("node_modules")));

        for secret in [".env", "credentials.json", "server.pem"] {
            let read_body = json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"request_file_read","arguments":{"path":secret}}}).to_string();
            let (_, body) = send_http(
                dummy_addr,
                &format!("POST /mcp HTTP/1.1\r\nHost: demo.trycloudflare.com\r\nAuthorization: Bearer {token}\r\nMcp-Session-Id: {session}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{read_body}", read_body.len()),
                &gateway,
                &auth,
                Some(base),
            );
            assert_eq!(serde_json::from_str::<Value>(&body).unwrap()["result"]["isError"], true);
        }
    }

    #[test]
    fn tunnel_modes_migrate_and_local_mode_has_no_public_url() {
        for legacy in ["cloudflare", "external"] {
            let mode = serde_json::from_value::<TunnelMode>(json!(legacy)).unwrap();
            assert_eq!(mode, TunnelMode::Tailscale);
        }
        let mode = serde_json::from_value::<TunnelMode>(json!("local")).unwrap();
        assert_eq!(mode, TunnelMode::Local);
        let snapshot = TunnelSnapshot::local();
        assert_eq!(snapshot.mode, TunnelMode::Local);
        assert_eq!(snapshot.state, "local");
        assert!(snapshot.public_base_url.is_none());
    }

    #[test]
    fn status_json_contract_matches_frontend_camel_case_keys() {
        let status = Status {
            web_running: true,
            local_running: true,
            deepseek_running: false,
            local_folder: r"D:\work\local".into(),
            local_permission_level: PermissionLevel::Approval,
            local_shell_auto_approve: true,
            local_auto_start: false,
            local_logs: Vec::new(),
            local_recent_changes: Vec::new(),
            local_pending: Vec::new(),
            local_preset_tasks: Vec::new(),
            deepseek_folder: String::new(),
            deepseek_permission_level: PermissionLevel::default(),
            deepseek_shell_auto_approve: false,
            deepseek_auto_start: false,
            deepseek_logs: Vec::new(),
            deepseek_recent_changes: Vec::new(),
            deepseek_pending: Vec::new(),
            deepseek_preset_tasks: Vec::new(),
            port: 12345,
            folder: r"D:\work\demo".into(),
            recent_folders: vec![r"D:\work\demo".into()],
            remember_folders: false,
            permission_level: PermissionLevel::DirectReadWrite,
            shell_auto_approve: false,
            allow_list_files: true,
            auto_start: true,
            presets: vec![PresetCommand {
                name: "test".into(),
                command: "cargo".into(),
                args: vec!["test".into()],
                description: "Run tests".into(),
            }],
            tailscale_engine: TailscaleEngine::Embedded,
            tunnel: TunnelSnapshot {
                mode: TunnelMode::Tailscale,
                state: "ready".into(),
                public_base_url: Some("https://demo.ts.net".into()),
                auth_url: None,
                detail: Some("Tailscale Funnel 已就绪".into()),
                severity: None,
            },
            mcp_url: Some("https://demo.ts.net/mcp".into()),
            local_mcp_url: Some("http://127.0.0.1:38450/mcp".into()),
            deepseek_mcp_url: None,
            preset_tasks: Vec::new(),
            pending_oauth: vec![PendingOAuthPreview {
                req_id: "req-1".into(),
                verify_code: "ABC-234".into(),
                client_id: "client-1".into(),
                client_name: "Gemini".into(),
                client_uri: String::new(),
                redirect_host: "gemini.google.com".into(),
                redirect_uri: "https://gemini.google.com/cb".into(),
                scope: "gemini.files".into(),
                is_loopback: false,
                created_at_ms: 1000,
                expires_at_ms: 2000,
            }],
            approved_clients: vec![ApprovedClientSummary {
                id: "client-1".into(),
                name: "Gemini".into(),
                client_uri: String::new(),
                redirect_hosts: vec!["gemini.google.com".into()],
                scope: "gemini.files".into(),
                authorized_at_ms: 1000,
                last_used_at_ms: Some(1500),
                access_expires_at_ms: Some(9000),
                has_refresh_token: true,
                is_static: false,
            }],
            pending: vec![Preview {
                id: "gb-file-1".into(),
                action: "replace",
                path: "notes.txt".into(),
                before: Some("a".into()),
                after: Some("b".into()),
                created_at_ms: 1000,
                expires_at_ms: 2000,
            }],
            recent_changes: vec![FileChangeRecord {
                id: "gb-chg-1".into(),
                action: "edit",
                path: "notes.txt".into(),
                before: Some("a".into()),
                after: "b".into(),
                after_sha256: oauth::sha256_hex("b"),
                created_at_ms: 1000,
                reverted: false,
            }],
            logs: vec![LogEntry {
                ts_ms: 1000,
                message: "ready".into(),
            }],
        };

        let val = serde_json::to_value(&status).unwrap();
        let obj = val.as_object().unwrap();
        for key in [
            "port",
            "folder",
            "recentFolders",
            "rememberFolders",
            "permissionLevel",
            "shellAutoApprove",
            "allowListFiles",
            "autoStart",
            "presets",
            "tunnel",
            "tailscaleEngine",
            "mcpUrl",
            "localMcpUrl",
            "presetTasks",
            "webRunning",
            "localRunning",
            "localFolder",
            "localPermissionLevel",
            "localShellAutoApprove",
            "localAutoStart",
            "localLogs",
            "localRecentChanges",
            "localPending",
            "localPresetTasks",
            "pendingOAuth",
            "approvedClients",
            "pending",
            "recentChanges",
            "logs",
        ] {
            assert!(obj.contains_key(key), "missing Status key {key}");
        }
        assert!(!obj.contains_key("pendingOauth"));
        assert_eq!(val["permissionLevel"], "directReadWrite");
        assert_eq!(val["rememberFolders"], false);
        assert!(val["tunnel"].get("publicBaseUrl").is_some());
        assert!(val["pendingOAuth"][0].get("verifyCode").is_some());
        assert!(val["approvedClients"][0].get("redirectHosts").is_some());
        assert!(val["pending"][0].get("expiresAtMs").is_some());
        assert!(val["recentChanges"][0].get("afterSha256").is_some());
        assert!(val["logs"][0].get("tsMs").is_some());
    }

    fn init_session_and_call(
        gateway: &Mutex<Gateway>,
        auth: &BuiltinOAuth,
        token: &str,
        base: &str,
        method: &str,
        params: Value,
    ) -> Value {
        let addr: std::net::SocketAddr = "127.0.0.1:0".parse().unwrap();
        let init_body = json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25"}}).to_string();
        let (head, _) = send_http(
            addr,
            &format!(
                "POST /mcp HTTP/1.1\r\nHost: demo.trycloudflare.com\r\nAuthorization: Bearer {token}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{init_body}",
                init_body.len()
            ),
            gateway,
            auth,
            Some(base),
        );
        let session = head
            .lines()
            .find_map(|l| l.strip_prefix("Mcp-Session-Id: "))
            .unwrap()
            .trim();
        let call_body = json!({"jsonrpc":"2.0","id":2,"method":method,"params":params}).to_string();
        let (_, body) = send_http(
            addr,
            &format!(
                "POST /mcp HTTP/1.1\r\nHost: demo.trycloudflare.com\r\nAuthorization: Bearer {token}\r\nMcp-Session-Id: {session}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{call_body}",
                call_body.len()
            ),
            gateway,
            auth,
            Some(base),
        );
        serde_json::from_str(&body).unwrap()
    }

    fn mint_test_token(gateway: &Mutex<Gateway>, builtin: &Arc<BuiltinOAuth>, base: &str) -> String {
        let auth = Arc::clone(builtin);
        let addr: std::net::SocketAddr = "127.0.0.1:0".parse().unwrap();
        let static_creds = builtin
            .create_static_client("Test", "https://example.com/cb")
            .unwrap();
        let verifier = "abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789-._~";
        let challenge = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .encode(Sha256::digest(verifier.as_bytes()));
        send_http(
            addr,
            &format!(
                "GET /oauth/authorize?client_id={}&response_type=code&redirect_uri=https%3A%2F%2Fexample.com%2Fcb&code_challenge={challenge}&code_challenge_method=S256 HTTP/1.1\r\nHost: demo.trycloudflare.com\r\n\r\n",
                static_creds.client_id
            ),
            gateway,
            &auth,
            Some(base),
        );
        let req_id = builtin.snapshot().0[0].req_id.clone();
        builtin.decide(&req_id, true).unwrap();
        let (head, _) = send_http(
            addr,
            &format!("GET /oauth/authorize/complete?req_id={req_id} HTTP/1.1\r\nHost: demo.trycloudflare.com\r\n\r\n"),
            gateway,
            &auth,
            Some(base),
        );
        let loc = head.lines().find_map(|l| l.strip_prefix("Location: ")).unwrap().trim();
        let code = Url::parse(loc).unwrap().query_pairs().find(|(k, _)| k == "code").unwrap().1.into_owned();
        let form = format!(
            "grant_type=authorization_code&code={code}&client_id={}&client_secret={}&redirect_uri=https%3A%2F%2Fexample.com%2Fcb&code_verifier={verifier}",
            static_creds.client_id, static_creds.client_secret
        );
        let (_, tok_body) = send_http(
            addr,
            &format!("POST /oauth/token HTTP/1.1\r\nHost: demo.trycloudflare.com\r\nContent-Type: application/x-www-form-urlencoded\r\nContent-Length: {}\r\n\r\n{form}", form.len()),
            gateway,
            &auth,
            Some(base),
        );
        serde_json::from_str::<Value>(&tok_body).unwrap()["access_token"]
            .as_str()
            .unwrap()
            .to_owned()
    }

    #[test]
    fn listeners_isolate_workspace_permissions_approvals_undo_sessions_and_logs() {
        let (temp, web_root) = temp_workspace();
        let (_local_temp, local_root) = temp_workspace();
        let (_next_temp, next_root) = temp_workspace();
        fs::write(web_root.join("web.txt"), "web original").unwrap();
        fs::write(local_root.join("studio.txt"), "studio original").unwrap();
        fs::write(next_root.join("next.txt"), "next workspace").unwrap();

        let start = |root: &Path, endpoint, store, permission| {
            let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
            listener.set_nonblocking(true).unwrap();
            let port = listener.local_addr().unwrap().port();
            let mut gateway = Gateway::with_session_store(
                FilesystemService::active_workspace(root).unwrap(),
                permission,
                true,
                Some(temp.0.join(store)),
            );
            gateway.set_workspace_root(root.to_path_buf());
            let slot = ChannelState::default();
            let mut running = start_listener(
                listener,
                port,
                root.to_str().unwrap().to_owned(),
                gateway,
                endpoint,
                Arc::clone(&slot.logs),
                Arc::new(|_| {}),
            )
            .unwrap();
            running.activate();
            ChannelState {
                running: Some(running),
                ..slot
            }
        };

        let auth = Arc::new(BuiltinOAuth::new());
        let web_token = mint_test_token(
            &Mutex::new(Gateway::new(
                FilesystemService::active_workspace(&web_root).unwrap(),
                PermissionLevel::DirectReadWrite,
                true,
            )),
            &auth,
            "https://demo.trycloudflare.com",
        );
        let auth = Arc::try_unwrap(auth).ok().unwrap();
        let web = start(
            &web_root,
            Endpoint::Web {
                auth,
                tunnel: TunnelHandle::ready_for_test("https://demo.trycloudflare.com"),
            },
            WEB_SESSION_STORE,
            PermissionLevel::DirectReadWrite,
        );
        let origin = "chrome-extension://abcdefghijklmnopabcdefghijklmnop";
        let local_token = "local-test-token";
        let local = start(
            &local_root,
            Endpoint::Local {
                access: loopback::Access::for_test(local_token, origin),
            },
            LOCAL_SESSION_STORE,
            PermissionLevel::AutoRead,
        );
        let mut channels = Channels { web, local, deepseek: ChannelState::default() };
        let (web, local) = (&mut channels.web, &channels.local);
        let web_port = web.require_active().unwrap().port;
        let local_port = local.require_active().unwrap().port;
        let post = |port, token: &str, session: Option<&str>, method, params| {
            let addr = (Ipv4Addr::LOCALHOST, port);
            let mut stream = TcpStream::connect(addr).unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(3)))
                .unwrap();
            let host = if port == web_port {
                "demo.trycloudflare.com".to_owned()
            } else {
                format!("127.0.0.1:{port}")
            };
            let session_header = session
                .map(|id| format!("Mcp-Session-Id: {id}\r\n"))
                .unwrap_or_default();
            let body = json!({"jsonrpc":"2.0","id":1,"method":method,"params":params}).to_string();
            write!(
                stream,
                "POST /mcp HTTP/1.1\r\nHost: {host}\r\nAuthorization: Bearer {token}\r\n{session_header}Content-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
                body.len(),
            ).unwrap();
            let mut wire = String::new();
            stream.read_to_string(&mut wire).unwrap();
            let (head, body) = wire.split_once("\r\n\r\n").unwrap();
            (head.to_owned(), body.to_owned())
        };
        let initialize = |port, token: &str| {
            let (head, _) = post(
                port,
                token,
                None,
                "initialize",
                json!({"protocolVersion":"2025-11-25"}),
            );
            assert!(head.starts_with("HTTP/1.1 200"), "{head}");
            head.lines()
                .find_map(|line| line.strip_prefix("Mcp-Session-Id: "))
                .unwrap()
                .to_owned()
        };
        let web_session = initialize(web_port, &web_token);
        let local_session = initialize(local_port, local_token);
        assert!(
            post(
                web_port,
                &web_token,
                Some(&local_session),
                "tools/list",
                json!({})
            )
            .0
            .starts_with("HTTP/1.1 404")
        );
        assert!(
            post(
                local_port,
                local_token,
                Some(&web_session),
                "tools/list",
                json!({})
            )
            .0
            .starts_with("HTTP/1.1 404")
        );
        let web_store = fs::read_to_string(temp.0.join(WEB_SESSION_STORE)).unwrap();
        let local_store = fs::read_to_string(temp.0.join(LOCAL_SESSION_STORE)).unwrap();
        let web_session_hash = oauth::sha256_hex(&web_session);
        let local_session_hash = oauth::sha256_hex(&local_session);
        assert!(web_store.contains(&web_session_hash) && !web_store.contains(&local_session_hash));
        assert!(
            local_store.contains(&local_session_hash) && !local_store.contains(&web_session_hash)
        );

        let call = |port, token, session, name, arguments| {
            let (head, body) = post(
                port,
                token,
                Some(session),
                "tools/call",
                json!({"name":name,"arguments":arguments}),
            );
            assert!(head.starts_with("HTTP/1.1 200"), "{head}");
            serde_json::from_str::<Value>(&body).unwrap()
        };
        let web_call = |name, args| call(web_port, &web_token, &web_session, name, args);
        let local_call = |name, args| call(local_port, local_token, &local_session, name, args);
        assert!(
            web_call("read_files", json!({"paths":["web.txt"]}))
                .to_string()
                .contains("web original")
        );
        assert!(
            local_call("read_files", json!({"paths":["studio.txt"]}))
                .to_string()
                .contains("studio original")
        );
        let web_edit = json!({"path":"web.txt","old_text":"original","new_text":"changed"});
        let local_edit = json!({"path":"studio.txt","old_text":"original","new_text":"changed"});
        assert_eq!(web_call("edit_file", web_edit)["result"]["isError"], false);

        local_call("edit_file", local_edit.clone());
        assert_eq!(
            fs::read_to_string(local_root.join("studio.txt")).unwrap(),
            "studio original"
        );
        let local_runtime = local.require_active().unwrap();
        local_runtime
            .gateway
            .lock()
            .unwrap()
            .set_permission(PermissionLevel::DirectReadWrite);
        assert_eq!(
            local_call("edit_file", local_edit)["result"]["isError"],
            false
        );
        assert_eq!(
            fs::read_to_string(web_root.join("web.txt")).unwrap(),
            "web changed"
        );
        assert_eq!(
            fs::read_to_string(local_root.join("studio.txt")).unwrap(),
            "studio changed"
        );
        assert!(!web_root.join("studio.txt").exists());
        assert!(!local_root.join("web.txt").exists());

        let python = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .join("runtime/python/python.exe");
        let preset = PresetCommand {
            name: "long-test".into(),
            command: python.to_string_lossy().into_owned(),
            args: vec!["-c".into(), "import time; time.sleep(30)".into()],
            description: String::new(),
        };
        for slot in [&*web, local] {
            slot.require_active()
                .unwrap()
                .gateway
                .lock()
                .unwrap()
                .set_presets(vec![preset.clone()]);
        }
        let start_task = |result: Value| {
            assert_eq!(result["result"]["isError"], false, "{result}");
            let task: Value =
                serde_json::from_str(result["result"]["content"][0]["text"].as_str().unwrap())
                    .unwrap();
            task["task_id"].as_str().unwrap().to_owned()
        };
        let task_args = json!({"name":"long-test","request_key":"channel-task"});
        let web_task = start_task(web_call("start_preset_task", task_args.clone()));
        let local_task = start_task(local_call("start_preset_task", task_args));
        assert_ne!(web_task, local_task);
        web.require_active()
            .unwrap()
            .gateway
            .lock()
            .unwrap()
            .set_permission(PermissionLevel::Approval);
        local_runtime
            .gateway
            .lock()
            .unwrap()
            .set_permission(PermissionLevel::Approval);
        web_call("request_file_read", json!({"path":"web.txt"}));
        local_call("request_file_read", json!({"path":"studio.txt"}));
        let web_activity = gateway_activity(web.active()).unwrap();
        let local_activity = gateway_activity(local.active()).unwrap();
        assert_eq!(web_activity.pending.len(), 1);
        assert_eq!(local_activity.pending.len(), 1);
        assert_eq!(web_activity.pending[0].path, "web.txt");
        assert_eq!(local_activity.pending[0].path, "studio.txt");
        assert_eq!(web_activity.recent_changes[0].path, "web.txt");
        assert_eq!(local_activity.recent_changes[0].path, "studio.txt");
        {
            let mut web_gateway = web.require_active().unwrap().gateway.lock().unwrap();
            assert!(
                web_gateway
                    .review(&local_activity.pending[0].id, true)
                    .is_err()
            );
            assert!(
                web_gateway
                    .revert_change(&local_activity.recent_changes[0].id)
                    .is_err()
            );
        }
        for (slot, own, other) in [
            (&*web, "web.txt", "studio.txt"),
            (local, "studio.txt", "web.txt"),
        ] {
            let logs = slot.log_snapshot().unwrap();
            assert!(logs.iter().any(|log| log.message.starts_with("直接编辑文件") && log.message.contains(own)));
            assert!(logs.iter().all(|log| !log.message.contains(other)));
        }

        let next_folder = next_root.to_str().unwrap();
        web.running
            .as_mut()
            .unwrap()
            .use_workspace(open_workspace(next_folder).unwrap(), next_folder.to_owned())
            .unwrap();
        let switched = gateway_activity(web.active()).unwrap();
        assert!(
            switched.pending.is_empty()
                && switched.recent_changes.is_empty()
                && switched.preset_tasks.is_empty()
        );
        channels.stop(Some(BridgeChannel::Web));
        assert!(channels.web.active().is_none());
        assert!(
            post(
                local_port,
                local_token,
                Some(&local_session),
                "tools/list",
                json!({})
            )
            .0
            .starts_with("HTTP/1.1 200")
        );
        let local_runtime = channels.local.require_active().unwrap();
        let unchanged = gateway_activity(Some(local_runtime)).unwrap();
        assert_eq!(unchanged.pending[0].id, local_activity.pending[0].id);
        assert_eq!(
            unchanged.recent_changes[0].id,
            local_activity.recent_changes[0].id
        );
        assert_eq!(unchanged.preset_tasks.len(), 1);
        assert_eq!(unchanged.preset_tasks[0]["task_id"], local_task);
        assert_eq!(
            unchanged.preset_tasks[0]["terminal"], false,
            "{:?}",
            unchanged.preset_tasks
        );
        assert_eq!(unchanged.preset_tasks[0]["cancellation_requested"], false);
        {
            let mut gateway = local_runtime.gateway.lock().unwrap();
            gateway.review(&unchanged.pending[0].id, true).unwrap();
            gateway
                .revert_change(&unchanged.recent_changes[0].id)
                .unwrap();
            gateway.preset_tasks.cancel_local(&local_task).unwrap();
        }
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        loop {
            let activity = gateway_activity(Some(local_runtime)).unwrap();
            if activity.preset_tasks[0]["terminal"] == true {
                assert_eq!(activity.preset_tasks[0]["state"], "cancelled");
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "preset cancellation timed out"
            );
            thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(
            fs::read_to_string(local_root.join("studio.txt")).unwrap(),
            "studio original"
        );
        assert_eq!(
            fs::read_to_string(web_root.join("web.txt")).unwrap(),
            "web changed"
        );
    }

    #[test]
    fn endpoint_credentials_and_task_owners_are_bound_to_their_principals() {
        let (_temp, root) = temp_workspace();
        fs::write(root.join("shared.txt"), "original").unwrap();
        let gateway = Mutex::new(Gateway::new(
            FilesystemService::active_workspace(&root).unwrap(), PermissionLevel::DirectReadWrite, true,
        ));
        gateway.lock().unwrap().set_workspace_root(root.clone());
        gateway.lock().unwrap().set_presets(vec![PresetCommand {
            name: "echo-test".into(), command: "cmd.exe".into(),
            args: vec!["/d".into(), "/c".into(), "echo bridge-test".into()],
            description: String::new(),
        }]);
        let auth = Arc::new(BuiltinOAuth::new());
        let base = "https://demo.trycloudflare.com";
        let web_token = mint_test_token(&gateway, &auth, base);
        let local = loopback::Access::for_test("local-test-token", "chrome-extension://abcdefghijklmnopabcdefghijklmnop");
        let stopping = AtomicBool::new(false);
        let request = |token: &str, session: Option<&str>, method: &str, params: Value| {
            let body = json!({"jsonrpc":"2.0","id":1,"method":method,"params":params}).to_string();
            let session = session.map(|id| format!("Mcp-Session-Id: {id}\r\n")).unwrap_or_default();
            format!("POST /mcp HTTP/1.1\r\nHost: loopback.test\r\nAuthorization: Bearer {token}\r\n{session}Content-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}", body.len())
        };
        let send = |request: &str, local_access: Option<&loopback::Access>| {
            send_http_with_control(request, &gateway, &auth, Some(base), local_access, &|_| {}, &stopping)
        };
        let init = json!({"protocolVersion":"2025-11-25"});
        assert!(send(&request("local-test-token", None, "initialize", init.clone()), None).0.starts_with("HTTP/1.1 401"));
        assert!(send(&request(&web_token, None, "initialize", init.clone()), Some(&local)).0.starts_with("HTTP/1.1 401"));
        let session_id = |head: String| head.lines().find_map(|l| l.strip_prefix("Mcp-Session-Id: ")).unwrap().to_owned();
        let web_session = session_id(send(&request(&web_token, None, "initialize", init.clone()), None).0);
        let local_session = session_id(send(&request("local-test-token", None, "initialize", init.clone()), Some(&local)).0);
        assert_ne!(web_session, local_session);
        assert!(send(&request(&web_token, Some(&local_session), "tools/list", json!({})), None).0.starts_with("HTTP/1.1 404"));
        let call = |token: &str, session: &str, local_access: Option<&loopback::Access>, name: &str, arguments: Value| {
            let (_, body)=send(&request(token,Some(session),"tools/call",json!({"name":name,"arguments":arguments})),local_access);
            serde_json::from_str::<Value>(&body).unwrap()["result"].clone()
        };
        let changed=call("local-test-token",&local_session,Some(&local),"edit_file",
            json!({"path":"shared.txt","old_text":"original","new_text":"updated"}));
        assert_eq!(changed["isError"],false);
        let read=call(&web_token,&web_session,None,"read_file",json!({"path":"shared.txt"}));
        assert!(read["content"][0]["text"].as_str().unwrap().contains("updated"));
        let started=call(&web_token,&web_session,None,"start_preset_task",json!({"name":"echo-test","request_key":"dual-task"}));
        assert_eq!(started["isError"],false);
        let started:Value=serde_json::from_str(started["content"][0]["text"].as_str().unwrap()).unwrap();
        let id=started["task_id"].as_str().unwrap();
        assert_eq!(call("local-test-token",&local_session,Some(&local),"get_preset_task",json!({"task_id":id}))["isError"],true);
        let reconnected=session_id(send(&request(&web_token,None,"initialize",init),None).0);
        let deadline=std::time::Instant::now()+Duration::from_secs(5);
        loop {
            let state=call(&web_token,&reconnected,None,"get_preset_task",json!({"task_id":id}));
            assert_eq!(state["isError"],false);
            let state:Value=serde_json::from_str(state["content"][0]["text"].as_str().unwrap()).unwrap();
            if state["terminal"]==true {assert_eq!(state["state"],"succeeded");break;}
            assert!(std::time::Instant::now()<deadline);
            thread::sleep(Duration::from_millis(20));
        }
        let output=call(&web_token,&reconnected,None,"read_preset_output",json!({"task_id":id,"stream":"stdout"}));
        assert!(output["content"][0]["text"].as_str().unwrap().contains("bridge-test"));
    }

    #[test]
    fn direct_read_write_tools_search_edit_and_undo_revert() {
        let (_temp, root) = temp_workspace();
        fs::write(root.join("notes.md"), "line1\nline2\nline3\n").unwrap();
        fs::write(root.join(".env"), "SECRET=abc").unwrap();

        let gateway = Mutex::new(Gateway::new(
            FilesystemService::active_workspace(&root).unwrap(),
            PermissionLevel::DirectReadWrite,
            true,
        ));
        let builtin = Arc::new(BuiltinOAuth::new());
        let base = "https://demo.trycloudflare.com";
        let token = mint_test_token(&gateway, &builtin, base);
        let auth = Arc::clone(&builtin);

        let call = |name: &str, args: Value| {
            let res = init_session_and_call(
                &gateway,
                &auth,
                &token,
                base,
                "tools/call",
                json!({ "name": name, "arguments": args }),
            )["result"]
                .clone();
            let text = res["content"][0]["text"].as_str().unwrap();
            (res["isError"].as_bool().unwrap_or(false), serde_json::from_str::<Value>(text).unwrap())
        };

        // read_file with line range
        let (err, read_val) = call("read_file", json!({"path": "notes.md", "start_line": 2, "end_line": 3}));
        assert!(!err);
        assert_eq!(read_val["content"], "2|line2\n3|line3");

        // Secret Guard still blocks .env even in DirectReadWrite
        let (err, _) = call("read_file", json!({"path": ".env"}));
        assert!(err);

        // search_files finds notes.md but ignores .env
        let (err, search_val) = call("search_files", json!({"query": "line2"}));
        assert!(!err);
        assert_eq!(search_val["matches"][0]["path"], "notes.md");
        let (_, secret_search) = call("search_files", json!({"query": "SECRET"}));
        assert_eq!(secret_search["matches"].as_array().unwrap().len(), 0);

        // write_file creates nested directory & file + Undo deletes it cleanly
        let (err, write_val) = call("write_file", json!({"path": "sub/dir/hello.txt", "content": "hello world"}));
        assert!(!err);
        assert_eq!(write_val["created"], true);
        assert_eq!(fs::read_to_string(root.join("sub/dir/hello.txt")).unwrap(), "hello world");

        // edit_file (search/replace + line-range) + Undo restores prior text
        let (err, _) = call("edit_file", json!({"path": "notes.md", "old_text": "line2", "new_text": "line2_edited"}));
        assert!(!err);
        assert_eq!(fs::read_to_string(root.join("notes.md")).unwrap(), "line1\nline2_edited\nline3\n");

        let (err, _) = call("edit_file", json!({"path": "notes.md", "start_line": 3, "end_line": 3, "new_text": "line3_range"}));
        assert!(!err);
        assert_eq!(fs::read_to_string(root.join("notes.md")).unwrap(), "line1\nline2_edited\nline3_range\n");

        let change_ids: Vec<String> = gateway
            .lock()
            .unwrap()
            .changes
            .iter()
            .map(|c| c.id.clone())
            .collect();
        assert_eq!(change_ids.len(), 3);
        // Revert latest edit (line3_range -> line3), then middle edit (line2_edited -> line2), then created file
        gateway.lock().unwrap().revert_change(&change_ids[0]).unwrap();
        assert_eq!(fs::read_to_string(root.join("notes.md")).unwrap(), "line1\nline2_edited\nline3\n");
        gateway.lock().unwrap().revert_change(&change_ids[1]).unwrap();
        assert_eq!(fs::read_to_string(root.join("notes.md")).unwrap(), "line1\nline2\nline3\n");
        gateway.lock().unwrap().revert_change(&change_ids[2]).unwrap();
        assert!(!root.join("sub/dir/hello.txt").exists());
    }

    #[test]
    fn cross_session_check_file_request_and_lru_session_eviction() {
        let (_temp, root) = temp_workspace();
        fs::write(root.join("a.txt"), "alpha").unwrap();

        let gateway = Mutex::new(Gateway::new(
            FilesystemService::active_workspace(&root).unwrap(),
            PermissionLevel::Approval,
            true,
        ));
        let builtin = Arc::new(BuiltinOAuth::new());
        let base = "https://demo.trycloudflare.com";
        let token = mint_test_token(&gateway, &builtin, base);
        let auth = Arc::clone(&builtin);

        // Create ticket in Session A
        let req_res = init_session_and_call(
            &gateway,
            &auth,
            &token,
            base,
            "tools/call",
            json!({ "name": "request_file_read", "arguments": { "path": "a.txt" } }),
        );
        let req_id = serde_json::from_str::<Value>(
            req_res["result"]["content"][0]["text"].as_str().unwrap(),
        )
        .unwrap()["request_id"]
            .as_str()
            .unwrap()
            .to_owned();

        gateway.lock().unwrap().review(&req_id, true).unwrap();

        // Check ticket from a brand-new Session B (as Gemini Web does)
        let check_res = init_session_and_call(
            &gateway,
            &auth,
            &token,
            base,
            "tools/call",
            json!({ "name": "check_file_request", "arguments": { "request_id": req_id } }),
        );
        let payload = serde_json::from_str::<Value>(
            check_res["result"]["content"][0]["text"].as_str().unwrap(),
        )
        .unwrap();
        assert_eq!(payload["state"], "approved");
        assert_eq!(payload["content"], "alpha");

        // Opening 140 sessions succeeds cleanly via LRU eviction (never 503)
        for _ in 0..140 {
            let list_res = init_session_and_call(&gateway, &auth, &token, base, "tools/list", json!({}));
            assert!(list_res["result"]["tools"].is_array());
        }
    }

    #[test]
    fn live_permission_switch_updates_tools_list() {
        let (_temp, root) = temp_workspace();
        let gateway = Mutex::new(Gateway::new(
            FilesystemService::active_workspace(&root).unwrap(),
            PermissionLevel::Approval,
            true,
        ));
        let builtin = Arc::new(BuiltinOAuth::new());
        let base = "https://demo.trycloudflare.com";
        let token = mint_test_token(&gateway, &builtin, base);
        let auth = Arc::clone(&builtin);

        let tool_names = || -> Vec<String> {
            let res = init_session_and_call(&gateway, &auth, &token, base, "tools/list", json!({}));
            res["result"]["tools"]
                .as_array()
                .unwrap()
                .iter()
                .map(|t| t["name"].as_str().unwrap().to_owned())
                .collect()
        };

        assert!(tool_names().contains(&"request_file_read".to_owned()));
        assert!(!tool_names().contains(&"read_file".to_owned()));

        gateway.lock().unwrap().set_permission(PermissionLevel::AutoRead);
        assert!(tool_names().contains(&"read_file".to_owned()));
        assert!(tool_names().contains(&"request_file_create".to_owned()));
        assert!(!tool_names().contains(&"write_file".to_owned()));

        gateway.lock().unwrap().set_permission(PermissionLevel::DirectReadWrite);
        assert!(tool_names().contains(&"write_file".to_owned()));
        assert!(tool_names().contains(&"edit_file".to_owned()));
    }

    #[test]
    fn builtin_oauth_persists_clients_and_tokens_across_restart_and_honors_revocation() {
        let (temp, root) = temp_workspace();
        let store_path = temp.0.join("app_data").join(OAUTH_STORE_FILE_NAME);
        let gateway = Mutex::new(Gateway::new(
            FilesystemService::active_workspace(&root).unwrap(),
            PermissionLevel::AutoRead,
            true,
        ));
        let base = "https://demo-persist.ts.net";
        let addr: std::net::SocketAddr = "127.0.0.1:0".parse().unwrap();

        let (client_id, client_secret, access_token, refresh_token) = {
            let builtin = Arc::new(BuiltinOAuth::load_or_new(store_path.clone()));
            let auth = Arc::clone(&builtin);
            let reg_body = json!({
                "client_name": "Google",
                "redirect_uris": ["https://oauth-redirect.googleusercontent.com/r/demo"],
                "token_endpoint_auth_method": "client_secret_post",
                "scope": "gemini.files"
            })
            .to_string();
            let (head, body) = send_http(
                addr,
                &format!(
                    "POST /oauth/register HTTP/1.1\r\nHost: demo-persist.ts.net\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{reg_body}",
                    reg_body.len()
                ),
                &gateway,
                &auth,
                Some(base),
            );
            assert!(head.starts_with("HTTP/1.1 201"));
            let reg: Value = serde_json::from_str(&body).unwrap();
            let cid = reg["client_id"].as_str().unwrap().to_owned();
            let csec = reg["client_secret"].as_str().unwrap().to_owned();

            let verifier = "abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789-._~";
            let challenge = base64::engine::general_purpose::URL_SAFE_NO_PAD
                .encode(Sha256::digest(verifier.as_bytes()));
            send_http(
                addr,
                &format!(
                    "GET /oauth/authorize?client_id={cid}&response_type=code&redirect_uri=https%3A%2F%2Foauth-redirect.googleusercontent.com%2Fr%2Fdemo&code_challenge={challenge}&code_challenge_method=S256 HTTP/1.1\r\nHost: demo-persist.ts.net\r\n\r\n"
                ),
                &gateway,
                &auth,
                Some(base),
            );
            let req_id = builtin.snapshot().0[0].req_id.clone();
            builtin.decide(&req_id, true).unwrap();
            let (head, _) = send_http(
                addr,
                &format!(
                    "GET /oauth/authorize/complete?req_id={req_id} HTTP/1.1\r\nHost: demo-persist.ts.net\r\n\r\n"
                ),
                &gateway,
                &auth,
                Some(base),
            );
            let loc = head
                .lines()
                .find_map(|l| l.strip_prefix("Location: "))
                .unwrap()
                .trim();
            let code = Url::parse(loc)
                .unwrap()
                .query_pairs()
                .find(|(k, _)| k == "code")
                .unwrap()
                .1
                .into_owned();
            let form = format!(
                "grant_type=authorization_code&code={code}&client_id={cid}&client_secret={csec}&redirect_uri=https%3A%2F%2Foauth-redirect.googleusercontent.com%2Fr%2Fdemo&code_verifier={verifier}"
            );
            let (_, tok_body) = send_http(
                addr,
                &format!(
                    "POST /oauth/token HTTP/1.1\r\nHost: demo-persist.ts.net\r\nContent-Type: application/x-www-form-urlencoded\r\nContent-Length: {}\r\n\r\n{form}",
                    form.len()
                ),
                &gateway,
                &auth,
                Some(base),
            );
            let tok: Value = serde_json::from_str(&tok_body).unwrap();
            (
                cid,
                csec,
                tok["access_token"].as_str().unwrap().to_owned(),
                tok["refresh_token"].as_str().unwrap().to_owned(),
            )
        };

        // Ensure disk store contains no plaintext secrets or tokens
        let disk_text = fs::read_to_string(&store_path).unwrap();
        assert!(!disk_text.contains(&client_secret));
        assert!(!disk_text.contains(&access_token));
        assert!(!disk_text.contains(&refresh_token));
        assert!(disk_text.contains(&client_id));

        // Simulate full app restart by loading a fresh BuiltinOAuth from disk
        let new_access = {
            let reloaded = Arc::new(BuiltinOAuth::load_or_new(store_path.clone()));
            let auth = Arc::clone(&reloaded);

            let init_body = json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25"}}).to_string();
            let (head, _) = send_http(
                addr,
                &format!(
                    "POST /mcp HTTP/1.1\r\nHost: demo-persist.ts.net\r\nAuthorization: Bearer {access_token}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{init_body}",
                    init_body.len()
                ),
                &gateway,
                &auth,
                Some(base),
            );
            assert!(head.starts_with("HTTP/1.1 200"));

            let ref_form = format!(
                "grant_type=refresh_token&refresh_token={refresh_token}&client_id={client_id}&client_secret={client_secret}"
            );
            let (head, body) = send_http(
                addr,
                &format!(
                    "POST /oauth/token HTTP/1.1\r\nHost: demo-persist.ts.net\r\nContent-Type: application/x-www-form-urlencoded\r\nContent-Length: {}\r\n\r\n{ref_form}",
                    ref_form.len()
                ),
                &gateway,
                &auth,
                Some(base),
            );
            assert!(head.starts_with("HTTP/1.1 200"));
            let new_at = serde_json::from_str::<Value>(&body).unwrap()["access_token"]
                .as_str()
                .unwrap()
                .to_owned();

            // Revoke client and ensure revocation persists across another restart
            reloaded.revoke_client(&client_id).unwrap();
            new_at
        };

        let third = Arc::new(BuiltinOAuth::load_or_new(store_path));
        let auth = third;
        let init_body = json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25"}}).to_string();
        let (head, _) = send_http(
            addr,
            &format!(
                "POST /mcp HTTP/1.1\r\nHost: demo-persist.ts.net\r\nAuthorization: Bearer {new_access}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{init_body}",
                init_body.len()
            ),
            &gateway,
            &auth,
            Some(base),
        );
        assert!(head.starts_with("HTTP/1.1 401"));
    }

    #[test]
    fn hot_workspace_switch_swaps_fs_clears_old_tickets_and_changes_keeps_sessions() {
        let (_temp_a, root_a) = temp_workspace();
        let (_temp_b, root_b) = temp_workspace();
        fs::write(root_a.join("a.txt"), "from workspace A").unwrap();
        fs::write(root_b.join("b.txt"), "from workspace B").unwrap();

        let auth_a = crate::workspace::WorkspaceResolver::active_workspace(&root_a).unwrap();
        let fs_a = FilesystemService::from_authority(auth_a).unwrap();
        let gateway = Mutex::new(Gateway::new(fs_a, PermissionLevel::AutoRead, true));

        let builtin = Arc::new(BuiltinOAuth::new());
        let base = "https://demo.trycloudflare.com";
        let token = mint_test_token(&gateway, &builtin, base);
        let auth = Arc::clone(&builtin);
        let addr: std::net::SocketAddr = "127.0.0.1:0".parse().unwrap();

        let init_body = json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25"}}).to_string();
        let (head, _) = send_http(
            addr,
            &format!(
                "POST /mcp HTTP/1.1\r\nHost: demo.trycloudflare.com\r\nAuthorization: Bearer {token}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{init_body}",
                init_body.len()
            ),
            &gateway,
            &auth,
            Some(base),
        );
        let session = head
            .lines()
            .find_map(|l| l.strip_prefix("Mcp-Session-Id: "))
            .unwrap()
            .trim()
            .to_owned();

        // Read from workspace A and create a pending write ticket + an applied change record in A.
        let read_a_body = json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"read_file","arguments":{"path":"a.txt"}}}).to_string();
        let (_, body) = send_http(
            addr,
            &format!(
                "POST /mcp HTTP/1.1\r\nHost: demo.trycloudflare.com\r\nAuthorization: Bearer {token}\r\nMcp-Session-Id: {session}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{read_a_body}",
                read_a_body.len()
            ),
            &gateway,
            &auth,
            Some(base),
        );
        let resp: Value = serde_json::from_str(&body).unwrap();
        assert!(resp["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("from workspace A"));

        let write_a_body = json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"request_file_create","arguments":{"path":"pending.txt","content":"hold"}}}).to_string();
        send_http(
            addr,
            &format!(
                "POST /mcp HTTP/1.1\r\nHost: demo.trycloudflare.com\r\nAuthorization: Bearer {token}\r\nMcp-Session-Id: {session}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{write_a_body}",
                write_a_body.len()
            ),
            &gateway,
            &auth,
            Some(base),
        );
        {
            let mut gw = gateway.lock().unwrap();
            assert_eq!(gw.tickets.len(), 1);
            gw.set_permission(PermissionLevel::DirectReadWrite);
        }
        let direct_a_body = json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"write_file","arguments":{"path":"done.txt","content":"saved"}}}).to_string();
        send_http(
            addr,
            &format!(
                "POST /mcp HTTP/1.1\r\nHost: demo.trycloudflare.com\r\nAuthorization: Bearer {token}\r\nMcp-Session-Id: {session}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{direct_a_body}",
                direct_a_body.len()
            ),
            &gateway,
            &auth,
            Some(base),
        );
        assert_eq!(gateway.lock().unwrap().changes.len(), 1);

        // Hot-switch workspace to B.
        let auth_b = crate::workspace::WorkspaceResolver::active_workspace(&root_b).unwrap();
        let fs_b = FilesystemService::from_authority(auth_b).unwrap();
        {
            let mut gw = gateway.lock().unwrap();
            gw.set_workspace(fs_b);
            assert!(gw.tickets.is_empty());
            assert!(gw.changes.is_empty());
        }

        // Reuse the SAME MCP session & bearer token to read b.txt and confirm a.txt is no longer visible.
        let read_b_body = json!({"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"read_file","arguments":{"path":"b.txt"}}}).to_string();
        let (head, body) = send_http(
            addr,
            &format!(
                "POST /mcp HTTP/1.1\r\nHost: demo.trycloudflare.com\r\nAuthorization: Bearer {token}\r\nMcp-Session-Id: {session}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{read_b_body}",
                read_b_body.len()
            ),
            &gateway,
            &auth,
            Some(base),
        );
        assert!(head.starts_with("HTTP/1.1 200"));
        let resp: Value = serde_json::from_str(&body).unwrap();
        assert!(resp["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("from workspace B"));

        let missing_a_body = json!({"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"name":"read_file","arguments":{"path":"a.txt"}}}).to_string();
        let (_, body) = send_http(
            addr,
            &format!(
                "POST /mcp HTTP/1.1\r\nHost: demo.trycloudflare.com\r\nAuthorization: Bearer {token}\r\nMcp-Session-Id: {session}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{missing_a_body}",
                missing_a_body.len()
            ),
            &gateway,
            &auth,
            Some(base),
        );
        let resp: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(resp["result"]["isError"], true);
    }

    #[test]
    fn persisted_sessions_require_original_owner_and_live_authorization() {
        let (temp, root) = temp_workspace();
        let session_store = temp.0.join("app_data").join(WEB_SESSION_STORE);
        let host = "demo.trycloudflare.com";
        let base = format!("https://{host}");
        let addr: std::net::SocketAddr = "127.0.0.1:0".parse().unwrap();

        let builtin = Arc::new(BuiltinOAuth::new());
        let auth = Arc::clone(&builtin);
        let gw1 = Mutex::new(Gateway::with_session_store(
            FilesystemService::active_workspace(&root).unwrap(),
            PermissionLevel::AutoRead,
            true,
            Some(session_store.clone()),
        ));
        let token_a = mint_test_token(&gw1, &builtin, &base);
        let client_a = builtin.snapshot().1[0].id.clone();
        let token_b = mint_test_token(&gw1, &builtin, &base);

        // Initialize session A and verify disk persistence stores only SHA-256 hash
        let init_body = json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25"}}).to_string();
        let (head, _) = send_http(
            addr,
            &format!(
                "POST /mcp HTTP/1.1\r\nHost: {host}\r\nAuthorization: Bearer {token_a}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{init_body}",
                init_body.len()
            ),
            &gw1,
            &auth,
            Some(&base),
        );
        assert!(head.starts_with("HTTP/1.1 200"));
        let session_a = head
            .lines()
            .find_map(|l| l.strip_prefix("Mcp-Session-Id: "))
            .unwrap()
            .trim()
            .to_owned();
        let disk_text = fs::read_to_string(&session_store).unwrap();
        assert!(!disk_text.contains(&session_a));
        assert!(disk_text.contains(&oauth::sha256_hex(&session_a)));

        // Simulate full restart with a new Gateway loading the persisted session store
        drop(gw1);
        let gw2 = Mutex::new(Gateway::with_session_store(
            FilesystemService::active_workspace(&root).unwrap(),
            PermissionLevel::AutoRead,
            true,
            Some(session_store.clone()),
        ));
        let list_body = json!({"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}).to_string();
        let (head, body) = send_http(
            addr,
            &format!(
                "POST /mcp HTTP/1.1\r\nHost: {host}\r\nAuthorization: Bearer {token_a}\r\nMcp-Session-Id: {session_a}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{list_body}",
                list_body.len()
            ),
            &gw2,
            &auth,
            Some(&base),
        );
        assert!(head.starts_with("HTTP/1.1 200"));
        assert!(serde_json::from_str::<Value>(&body).unwrap()["result"]["tools"].is_array());

        // Cross-owner access to session A is strictly rejected with 404
        let (head, _) = send_http(
            addr,
            &format!(
                "POST /mcp HTTP/1.1\r\nHost: {host}\r\nAuthorization: Bearer {token_b}\r\nMcp-Session-Id: {session_a}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{list_body}",
                list_body.len()
            ),
            &gw2,
            &auth,
            Some(&base),
        );
        assert!(head.starts_with("HTTP/1.1 404"));

        // An authenticated caller still needs a new initialize when ownership is unknown.
        let unknown_session = "gb-session-stale-after-eviction";
        let (head, _) = send_http(
            addr,
            &format!(
                "POST /mcp HTTP/1.1\r\nHost: {host}\r\nAuthorization: Bearer {token_a}\r\nMcp-Session-Id: {unknown_session}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{list_body}",
                list_body.len()
            ),
            &gw2,
            &auth,
            Some(&base),
        );
        assert!(head.starts_with("HTTP/1.1 404"));
        let disk_text_after = fs::read_to_string(&session_store).unwrap();
        assert!(!disk_text_after.contains(&oauth::sha256_hex(unknown_session)));

        builtin.revoke_client(&client_a).unwrap();
        let (head, _) = send_http(
            addr,
            &format!(
                "POST /mcp HTTP/1.1\r\nHost: {host}\r\nAuthorization: Bearer {token_a}\r\nMcp-Session-Id: {session_a}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{list_body}",
                list_body.len()
            ),
            &gw2,
            &auth,
            Some(&base),
        );
        assert!(head.starts_with("HTTP/1.1 401"));
    }

    #[test]
    fn embedded_tailscale_preferences_persist_without_auth_key() {
        let config: StartConfig = serde_json::from_value(json!({
            "folder": r"D:\work\demo",
            "tailscaleEngine": "embedded",
            "tailscaleHostname": "my-bridge",
            "tailscaleAuthKey": "one-use-test-key"
        })).unwrap();
        assert_eq!(config.tailscale_auth_key.as_deref(), Some("one-use-test-key"));
        let mut saved = SavedWebBridgeConfig::default();
        config.apply_shared_settings(&mut saved);
        saved.tailscale_engine = config.tailscale_engine;
        saved.tailscale_hostname = config.tailscale_hostname.clone();
        let wire = serde_json::to_string(&saved).unwrap();
        assert!(!wire.contains("tailscaleAuthKey"));
        assert!(!wire.contains("one-use-test-key"));
        let saved = serde_json::from_str::<SavedWebBridgeConfig>(&wire).unwrap();
        let restored = StartConfig::from_saved(&saved);
        assert_eq!(restored.tailscale_engine, TailscaleEngine::Embedded);
        assert_eq!(restored.tailscale_hostname, "my-bridge");
        assert!(restored.tailscale_auth_key.is_none());
    }

    #[test]
    fn saved_config_round_trips_auto_start_and_preferred_port() {
        let (temp, _) = temp_workspace();
        let cfg_path = temp.0.join(CONFIG_FILE_NAME);
        let cfg = SavedWebBridgeConfig {
            folder: r"D:\work\demo".into(),
            auto_start: true,
            preferred_port: Some(45678),
            presets: vec![PresetCommand {
                name: "unit-test".into(),
                command: "cargo".into(),
                args: vec!["test".into()],
                description: "Run cargo test".into(),
            }],
            ..SavedWebBridgeConfig::default()
        };
        write_saved_config(&cfg_path, &cfg).unwrap();
        let loaded = load_saved_config(&cfg_path);
        assert!(loaded.auto_start);
        assert_eq!(loaded.preferred_port, Some(45678));
        assert_eq!(loaded.presets.len(), 1);
        assert_eq!(loaded.presets[0].name, "unit-test");
    }

    #[test]
    fn start_config_accepts_the_desktop_form_and_defaults_for_old_settings() {
        let config: StartConfig = serde_json::from_value(json!({
            "folder": r"D:\work\demo",
            "tunnelMode": "local",
            "permissionLevel": "autoRead",
            "allowListFiles": true,
            "wakeOnApproval": true,
            "rememberFolders": false,
            "autoStart": true
        }))
        .unwrap();
        assert_eq!(config.tunnel_mode, TunnelMode::Local);
        assert!(!config.remember_folders);
        assert!(config.auto_start);

        let old: SavedWebBridgeConfig = serde_json::from_value(json!({
            "folder": r"D:\work\demo",
            "tunnelMode": "external",
            "recentFolders": [r"D:\work\demo"]
        }))
        .unwrap();
        assert_eq!(old.tunnel_mode, TunnelMode::Tailscale);
        assert!(old.remember_folders);
        assert_eq!(old.recent_folders, [r"D:\work\demo"]);
    }

    #[test]
    fn legacy_config_migrates_each_channel_and_then_keeps_settings_independent() {
        let (temp, _) = temp_workspace();
        let path = temp.0.join(CONFIG_FILE_NAME);
        for (mode, web_auto_start) in [("local", false), ("tailscale", true)] {
            fs::write(
                &path,
                json!({
                    "folder": r"D:\work\old",
                    "tunnelMode": mode,
                    "permissionLevel": "approval",
                    "autoStart": true,
                })
                .to_string(),
            )
            .unwrap();
            let mut saved = load_saved_config(&path);
            assert_eq!(saved.local_folder.as_deref(), Some(r"D:\work\old"));
            assert_eq!(
                saved.local_permission_level,
                Some(PermissionLevel::Approval)
            );
            assert_eq!(saved.local_auto_start, Some(true));
            assert_eq!(saved.auto_start, web_auto_start);

            saved.set_workspace(BridgeChannel::Web, r"D:\work\web");
            saved.set_workspace(BridgeChannel::Local, r"D:\work\studio");
            saved.local_auto_start = Some(false);
            saved.local_permission_level = Some(PermissionLevel::AutoRead);
            write_saved_config(&path, &saved).unwrap();
            let saved = load_saved_config(&path);
            assert_eq!(saved.folder, r"D:\work\web");
            assert_eq!(saved.local_folder.as_deref(), Some(r"D:\work\studio"));
            assert_eq!(saved.recent_folders, [r"D:\work\studio", r"D:\work\web"]);
            assert_eq!(saved.permission_level, PermissionLevel::Approval);
            assert_eq!(
                saved.local_permission_level,
                Some(PermissionLevel::AutoRead)
            );
            assert_eq!(saved.auto_start, web_auto_start);
            assert_eq!(saved.local_auto_start, Some(false));
        }
    }

    #[test]
    fn workspace_memory_keeps_manual_entries_and_honors_automatic_recording() {
        let (temp, _) = temp_workspace();
        let cfg_path = temp.0.join(CONFIG_FILE_NAME);
        let mut cfg = SavedWebBridgeConfig::default();
        for index in 0..=MAX_RECENT_FOLDERS {
            cfg.set_workspace(BridgeChannel::Web, &format!(r"D:\work\project-{index}"));
        }
        assert_eq!(cfg.recent_folders.len(), MAX_RECENT_FOLDERS);
        assert!(!cfg.recent_folders.iter().any(|path| path.ends_with("-0")));

        cfg.set_workspace(BridgeChannel::Web, r" d:\work\PROJECT-2 ");
        assert_eq!(cfg.recent_folders[0], r"d:\work\PROJECT-2");
        assert_eq!(
            cfg.recent_folders
                .iter()
                .filter(|path| path.eq_ignore_ascii_case(r"D:\work\project-2"))
                .count(),
            1
        );
        cfg.remember_folders = false;
        let previous = cfg.recent_folders.clone();
        cfg.set_workspace(BridgeChannel::Web, r"D:\work\temporary");
        assert_eq!(cfg.recent_folders, previous);
        assert_eq!(cfg.folder, r"D:\work\temporary");

        let current = cfg.folder.clone();
        record_recent_folder(&mut cfg, &current);
        write_saved_config(&cfg_path, &cfg).unwrap();
        let mut loaded = load_saved_config(&cfg_path);
        assert!(!loaded.remember_folders);
        assert_eq!(loaded.recent_folders[0], current);
        remove_recent_folder(&mut loaded, r"d:\WORK\temporary");
        write_saved_config(&cfg_path, &loaded).unwrap();

        let reloaded = load_saved_config(&cfg_path);
        assert_eq!(reloaded.folder, current);
        assert!(!reloaded.recent_folders.contains(&current));
    }

    #[test]
    fn batch_read_files_and_file_outline_work_and_respect_secret_guard() {
        let (_temp, root) = temp_workspace();
        fs::create_dir_all(root.join("src")).unwrap();
        fs::write(
            root.join("src/lib.rs"),
            "pub struct Demo {\n    x: i32,\n}\n\nimpl Demo {\n    pub fn run(&self) {}\n}\n",
        )
        .unwrap();
        fs::write(root.join("README.md"), "# Title\n\n## Usage\nbody\n").unwrap();
        fs::write(root.join("config.json"), "{\n  \"name\": \"demo\",\n  \"version\": \"1.0\"\n}\n")
            .unwrap();
        fs::write(root.join(".env"), "API_KEY=secret").unwrap();

        let gateway = Mutex::new(Gateway::new(
            FilesystemService::active_workspace(&root).unwrap(),
            PermissionLevel::AutoRead,
            true,
        ));
        let builtin = Arc::new(BuiltinOAuth::new());
        let base = "https://demo.trycloudflare.com";
        let token = mint_test_token(&gateway, &builtin, base);
        let auth = Arc::clone(&builtin);

        let call = |name: &str, args: Value| {
            let res = init_session_and_call(
                &gateway,
                &auth,
                &token,
                base,
                "tools/call",
                json!({ "name": name, "arguments": args }),
            )["result"]
                .clone();
            let text = res["content"][0]["text"].as_str().unwrap();
            (
                res["isError"].as_bool().unwrap_or(false),
                serde_json::from_str::<Value>(text).unwrap(),
            )
        };

        let (err, batch) = call("read_files", json!({ "paths": ["README.md", ".env"] }));
        assert!(!err);
        let files = batch["files"].as_array().unwrap();
        assert_eq!(files.len(), 2);
        assert!(files[0]["content"].as_str().unwrap().contains("1|# Title"));
        assert!(files[1].get("error").is_some());

        let (err, ranged) = call(
            "read_files",
            json!({ "ranges": [{ "path": "src/lib.rs", "start_line": 5, "end_line": 7 }] }),
        );
        assert!(!err);
        assert!(ranged["files"][0]["content"]
            .as_str()
            .unwrap()
            .contains("5|impl Demo"));

        let (err, rs_outline) = call("file_outline", json!({ "path": "src/lib.rs" }));
        assert!(!err);
        let kinds: Vec<&str> = rs_outline["entries"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|e| e["kind"].as_str())
            .collect();
        assert!(kinds.contains(&"struct"));
        assert!(kinds.contains(&"impl"));
        assert!(kinds.contains(&"fn"));

        let (err, md_outline) = call("file_outline", json!({ "path": "README.md" }));
        assert!(!err);
        assert_eq!(md_outline["entries"].as_array().unwrap().len(), 2);

        let (err, json_outline) = call("file_outline", json!({ "path": "config.json" }));
        assert!(!err);
        assert_eq!(json_outline["entries"].as_array().unwrap().len(), 2);

        let (err, _) = call("file_outline", json!({ "path": ".env" }));
        assert!(err);
    }

    #[test]
    fn batch_edit_file_applies_bottom_up_rejects_overlaps_and_records_single_undo() {
        let (_temp, root) = temp_workspace();
        let original = "line1\nline2\nline3\nline4\nline5\n";
        fs::write(root.join("notes.txt"), original).unwrap();

        let gateway = Mutex::new(Gateway::new(
            FilesystemService::active_workspace(&root).unwrap(),
            PermissionLevel::DirectReadWrite,
            true,
        ));
        let builtin = Arc::new(BuiltinOAuth::new());
        let base = "https://demo.trycloudflare.com";
        let token = mint_test_token(&gateway, &builtin, base);
        let auth = Arc::clone(&builtin);

        let call = |name: &str, args: Value| {
            let res = init_session_and_call(
                &gateway,
                &auth,
                &token,
                base,
                "tools/call",
                json!({ "name": name, "arguments": args }),
            )["result"]
                .clone();
            let text = res["content"][0]["text"].as_str().unwrap();
            (
                res["isError"].as_bool().unwrap_or(false),
                serde_json::from_str::<Value>(text).unwrap(),
            )
        };

        // Overlapping ranges rejected atomically
        let (err, _) = call(
            "edit_file",
            json!({
                "path": "notes.txt",
                "edits": [
                    { "start_line": 1, "end_line": 3, "new_text": "A" },
                    { "start_line": 3, "end_line": 4, "new_text": "B" }
                ]
            }),
        );
        assert!(err);
        assert_eq!(fs::read_to_string(root.join("notes.txt")).unwrap(), original);

        // Non-overlapping batch + insert_after_line applies bottom-up with a single Undo snapshot
        let (err, res) = call(
            "edit_file",
            json!({
                "path": "notes.txt",
                "edits": [
                    { "start_line": 2, "end_line": 2, "new_text": "line2_a\nline2_b" },
                    { "insert_after_line": 4, "new_text": "line4_inserted" }
                ]
            }),
        );
        assert!(!err);
        assert_eq!(res["edits_applied"], 2);
        assert_eq!(
            fs::read_to_string(root.join("notes.txt")).unwrap(),
            "line1\nline2_a\nline2_b\nline3\nline4\nline4_inserted\nline5\n"
        );

        let change_id = {
            let gw = gateway.lock().unwrap();
            assert_eq!(gw.changes.len(), 1);
            gw.changes[0].id.clone()
        };
        gateway.lock().unwrap().revert_change(&change_id).unwrap();
        assert_eq!(fs::read_to_string(root.join("notes.txt")).unwrap(), original);
    }

    #[cfg(windows)]
    #[test]
    fn preset_execution_keeps_gateway_available_and_cancels_on_workspace_switch() {
        let (_temp, root) = temp_workspace();
        let (_next_temp, next_root) = temp_workspace();
        let mut gateway = Gateway::new(
            FilesystemService::active_workspace(&root).unwrap(),
            PermissionLevel::AutoRead,
            true,
        );
        gateway.set_workspace_root(root);
        let python = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .join("runtime/python/python.exe");
        gateway.set_presets(vec![PresetCommand {
            name: "long-test".into(),
            command: python.to_string_lossy().into_owned(),
            args: vec!["-c".into(), "import time; time.sleep(30)".into()],
            description: String::new(),
        }]);
        let gateway = Mutex::new(gateway);
        let auth = Arc::new(BuiltinOAuth::new());
        let base = "https://demo.trycloudflare.com";
        let token = mint_test_token(&gateway, &auth, base);
        let init = json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25"}}).to_string();
        let (headers, _) = send_http(
            "127.0.0.1:0".parse().unwrap(),
            &format!(
                "POST /mcp HTTP/1.1\r\nHost: demo.trycloudflare.com\r\nAuthorization: Bearer {token}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{init}",
                init.len()
            ),
            &gateway,
            &auth,
            Some(base),
        );
        let session = headers.lines()
            .find_map(|line| line.strip_prefix("Mcp-Session-Id: "))
            .unwrap().trim();
        let stopping = AtomicBool::new(false);
        let (started, wait_started) = std::sync::mpsc::channel();
        let (advance, wait_advance) = std::sync::mpsc::channel();
        let body = json!({
            "jsonrpc": "2.0", "id": 2, "method": "tools/call",
            "params": {"name": "run_preset", "arguments": {"name": "long-test"}}
        })
        .to_string();
        let request = format!(
            "POST /mcp HTTP/1.1\r\nHost: demo.trycloudflare.com\r\nAuthorization: Bearer {token}\r\nContent-Type: application/json\r\nMcp-Session-Id: {session}\r\nContent-Length: {}\r\n\r\n{body}",
            body.len(),
        );

        thread::scope(|scope| {
            let gateway_ref = &gateway;
            let worker = scope.spawn(move || {
                send_http_with_control(
                    &request,
                    gateway_ref,
                    &auth,
                    Some(base),
                    None,
                    &|message| {
                        if message.starts_with("执行预设命令:") {
                            started.send(()).unwrap();
                            wait_advance.recv_timeout(Duration::from_secs(3)).unwrap();
                        }
                    },
                    &stopping,
                )
            });
            wait_started.recv_timeout(Duration::from_secs(3)).unwrap();
            let mut live_gateway = gateway.try_lock().expect("preset held the gateway lock");
            live_gateway.set_workspace(FilesystemService::active_workspace(&next_root).unwrap());
            live_gateway.set_workspace_root(next_root);
            drop(live_gateway);
            advance.send(()).unwrap();
            let (head, body) = worker.join().unwrap();
            assert!(head.starts_with("HTTP/1.1 200"));
            let response: Value = serde_json::from_str(&body).unwrap();
            assert_eq!(response["result"]["isError"], true);
            assert!(
                response["result"]["content"][0]["text"]
                    .as_str()
                    .unwrap()
                    .contains("cancelled before execution")
            );
        });
    }

    #[test]
    fn allowlisted_run_preset_executes_without_shell_and_validates_definitions() {
        assert!(
            validate_presets(vec![PresetCommand {
                name: "bad".into(),
                command: "echo && calc".into(),
                args: vec![],
                description: String::new(),
            }])
            .is_err()
        );

        let (_temp, root) = temp_workspace();
        let mut gw = Gateway::new(
            FilesystemService::active_workspace(&root).unwrap(),
            PermissionLevel::AutoRead,
            true,
        );
        gw.set_workspace_root(root.clone());
        #[cfg(windows)]
        let preset = PresetCommand {
            name: "echo-ok".into(),
            command: "cmd".into(),
            args: vec!["/C".into(), "echo".into(), "preset-ok".into()],
            description: "Echo test".into(),
        };
        #[cfg(not(windows))]
        let preset = PresetCommand {
            name: "echo-ok".into(),
            command: "sh".into(),
            args: vec!["-c".into(), "echo preset-ok".into()],
            description: "Echo test".into(),
        };
        gw.set_presets(validate_presets(vec![preset]).unwrap());

        let gateway = Mutex::new(gw);
        let builtin = Arc::new(BuiltinOAuth::new());
        let base = "https://demo.trycloudflare.com";
        let token = mint_test_token(&gateway, &builtin, base);
        let auth = Arc::clone(&builtin);

        let list = init_session_and_call(&gateway, &auth, &token, base, "tools/list", json!({}));
        let names: Vec<&str> = list["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|t| t["name"].as_str())
            .collect();
        assert!(names.contains(&"run_preset"));
        assert!(names.contains(&"read_files"));
        assert!(names.contains(&"file_outline"));

        let res = init_session_and_call(
            &gateway,
            &auth,
            &token,
            base,
            "tools/call",
            json!({ "name": "run_preset", "arguments": { "name": "echo-ok" } }),
        )["result"]
            .clone();
        assert!(!res["isError"].as_bool().unwrap_or(false));
        let payload: Value = serde_json::from_str(res["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(payload["success"], true);
        assert!(payload["stdout"].as_str().unwrap().contains("preset-ok"));

        let bad_res = init_session_and_call(
            &gateway,
            &auth,
            &token,
            base,
            "tools/call",
            json!({ "name": "run_preset", "arguments": { "name": "not-configured" } }),
        )["result"]
            .clone();
        assert_eq!(bad_res["isError"], true);
    }

    #[test]
    fn enhanced_search_find_trailing_ws_edit_delete_move_and_readonly_git_work() {
        let (_temp, root) = temp_workspace();
        fs::create_dir_all(root.join("src")).unwrap();
        fs::write(
            root.join("src/app.rs"),
            "fn alpha() {   \n    let target = 1;\n    let after = 2;\n}\n",
        )
        .unwrap();
        fs::write(root.join("README.md"), "target mentioned in docs\n").unwrap();

        let mut gw = Gateway::new(
            FilesystemService::active_workspace(&root).unwrap(),
            PermissionLevel::DirectReadWrite,
            true,
        );
        gw.set_workspace_root(root.clone());
        let gateway = Mutex::new(gw);
        let builtin = Arc::new(BuiltinOAuth::new());
        let base = "https://demo.trycloudflare.com";
        let token = mint_test_token(&gateway, &builtin, base);
        let auth = Arc::clone(&builtin);

        let call = |name: &str, args: Value| {
            let res = init_session_and_call(
                &gateway,
                &auth,
                &token,
                base,
                "tools/call",
                json!({ "name": name, "arguments": args }),
            )["result"]
                .clone();
            let text = res["content"][0]["text"].as_str().unwrap();
            (
                res["isError"].as_bool().unwrap_or(false),
                serde_json::from_str::<Value>(text).unwrap(),
            )
        };

        // 1. search_files with file_pattern + context_lines + files_only
        let (err, s1) = call(
            "search_files",
            json!({ "query": "target", "file_pattern": "*.rs", "context_lines": 1 }),
        );
        assert!(!err);
        let m1 = s1["matches"].as_array().unwrap();
        assert_eq!(m1.len(), 1);
        assert_eq!(m1[0]["path"], "src/app.rs");
        assert_eq!(m1[0]["before"].as_array().unwrap().len(), 1);
        assert_eq!(m1[0]["after"].as_array().unwrap().len(), 1);

        let (err, s2) = call("search_files", json!({ "query": "target", "files_only": true }));
        assert!(!err);
        assert_eq!(s2["matches"].as_array().unwrap().len(), 2);

        // 2. find_files glob matching
        let (err, f1) = call("find_files", json!({ "pattern": "*.rs" }));
        assert!(!err);
        assert_eq!(f1["files"][0]["path"], "src/app.rs");

        // 3. Trailing-whitespace-insensitive edit_file match
        let (err, _) = call(
            "edit_file",
            json!({
                "path": "src/app.rs",
                "old_text": "fn alpha() {\n    let target = 1;",
                "new_text": "fn alpha() {\n    let target = 42;"
            }),
        );
        assert!(!err);
        assert!(fs::read_to_string(root.join("src/app.rs"))
            .unwrap()
            .contains("target = 42"));

        // 4. move_file + delete_file with 1-click Undo restore
        let (err, _) = call(
            "move_file",
            json!({ "from": "README.md", "to": "docs/README.md" }),
        );
        assert!(!err);
        assert!(!root.join("README.md").exists());
        assert!(root.join("docs/README.md").exists());

        let (err, _) = call("delete_file", json!({ "path": "docs/README.md" }));
        assert!(!err);
        assert!(!root.join("docs/README.md").exists());
        let del_change_id = gateway.lock().unwrap().changes[0].id.clone();
        gateway.lock().unwrap().revert_change(&del_change_id).unwrap();
        assert_eq!(
            fs::read_to_string(root.join("docs/README.md")).unwrap(),
            "target mentioned in docs\n"
        );

        // 5. Read-only git tools (when git is available in PATH)
        if std::process::Command::new("git")
            .args(["init"])
            .current_dir(&root)
            .output()
            .is_ok_and(|o| o.status.success())
        {
            let _ = std::process::Command::new("git")
                .args(["config", "user.email", "test@example.com"])
                .current_dir(&root)
                .output();
            let _ = std::process::Command::new("git")
                .args(["config", "user.name", "Test"])
                .current_dir(&root)
                .output();
            let _ = std::process::Command::new("git")
                .args(["add", "."])
                .current_dir(&root)
                .output();
            let _ = std::process::Command::new("git")
                .args(["commit", "-m", "init"])
                .current_dir(&root)
                .output();
            fs::write(root.join("docs/README.md"), "updated docs\n").unwrap();

            let (err, st) = call("git_status", json!({}));
            assert!(!err);
            assert_eq!(st["success"], true);
            assert!(st["output"].as_str().unwrap().contains("docs/README.md"));

            let (err, df) = call("git_diff", json!({}));
            assert!(!err);
            assert_eq!(df["success"], true);
            assert!(df["diff"].as_str().unwrap().contains("+updated docs"));

            let (err, lg) = call("git_log", json!({ "limit": 5 }));
            assert!(!err);
            assert_eq!(lg["success"], true);
            assert!(lg["log"].as_str().unwrap().contains("init"));
        }
    }

    #[test]
    fn push_log_coalesces_consecutive_session_creation_entries() {
        let logs = Mutex::new(VecDeque::with_capacity(MAX_LOG_ENTRIES));
        push_log(&logs, "建立新的 MCP 会话");
        push_log(&logs, "建立新的 MCP 会话");
        push_log(&logs, "建立新的 MCP 会话");
        push_log(&logs, "MCP 工具调用: list_workspace_files");
        push_log(&logs, "建立新的 MCP 会话");

        let entries: Vec<String> = logs
            .lock()
            .unwrap()
            .iter()
            .map(|e| e.message.clone())
            .collect();
        assert_eq!(
            entries,
            vec![
                "建立新的 MCP 会话 (×3)",
                "MCP 工具调用: list_workspace_files",
                "建立新的 MCP 会话",
            ]
        );
    }

    #[test]
    fn powershell_tool_approval_flow_skips_batch_approve_and_executes_off_lock() {
        let (_temp, root) = temp_workspace();
        let mut gw = Gateway::new(
            FilesystemService::active_workspace(&root).unwrap(),
            PermissionLevel::DirectReadWrite,
            true,
        );
        gw.set_workspace_root(root.clone());
        let gateway = Arc::new(Mutex::new(gw));
        let builtin = Arc::new(BuiltinOAuth::new());
        let base = "https://demo.trycloudflare.com";
        let token = mint_test_token(&gateway, &builtin, base);
        let auth = Arc::clone(&builtin);

        // Even in DirectReadWrite, run_powershell defaults to approval mode and exposes check_file_request.
        let list_res =
            init_session_and_call(&gateway, &auth, &token, base, "tools/list", json!({}));
        let names: Vec<String> = list_res["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["name"].as_str().unwrap().to_owned())
            .collect();
        assert!(names.contains(&"run_powershell".to_owned()));
        assert!(names.contains(&"check_file_request".to_owned()));

        // Enqueue a command that gets rejected.
        let rej_res = init_session_and_call(
            &gateway,
            &auth,
            &token,
            base,
            "tools/call",
            json!({ "name": "run_powershell", "arguments": { "command": "Write-Output 'never'" } }),
        );
        let rej_payload: Value =
            serde_json::from_str(rej_res["result"]["content"][0]["text"].as_str().unwrap())
                .unwrap();
        assert_eq!(rej_payload["state"], "pending");
        let rej_id = rej_payload["request_id"].as_str().unwrap().to_owned();

        // Batch approve ("全部批准") must NOT execute shell commands.
        assert_eq!(gateway.lock().unwrap().review_all(true), 0);
        assert!(gateway
            .lock()
            .unwrap()
            .tickets
            .get(&rej_id)
            .unwrap()
            .result
            .is_none());

        assert!(matches!(
            gateway.lock().unwrap().review_ticket(&rej_id, false),
            Ok(gateway::ReviewOutcome::Immediate("已拒绝"))
        ));
        let checked_rej = init_session_and_call(
            &gateway,
            &auth,
            &token,
            base,
            "tools/call",
            json!({ "name": "check_file_request", "arguments": { "request_id": rej_id } }),
        );
        let checked_rej_json: Value =
            serde_json::from_str(checked_rej["result"]["content"][0]["text"].as_str().unwrap())
                .unwrap();
        assert_eq!(checked_rej_json["state"], "rejected");

        // Enqueue a command, approve it, observe "running" while off-lock, then execute and check completion.
        let ok_res = init_session_and_call(
            &gateway,
            &auth,
            &token,
            base,
            "tools/call",
            json!({ "name": "run_powershell", "arguments": { "command": "Write-Output 'approved-ok'" } }),
        );
        let ok_payload: Value =
            serde_json::from_str(ok_res["result"]["content"][0]["text"].as_str().unwrap())
                .unwrap();
        let ok_id = ok_payload["request_id"].as_str().unwrap().to_owned();
        let job = match gateway.lock().unwrap().review_ticket(&ok_id, true).unwrap() {
            gateway::ReviewOutcome::RunShell(job) => job,
            _ => panic!("expected ReviewOutcome::RunShell"),
        };

        let running_check = init_session_and_call(
            &gateway,
            &auth,
            &token,
            base,
            "tools/call",
            json!({ "name": "check_file_request", "arguments": { "request_id": ok_id } }),
        );
        let running_json: Value = serde_json::from_str(
            running_check["result"]["content"][0]["text"]
                .as_str()
                .unwrap(),
        )
        .unwrap();
        assert_eq!(running_json["state"], "running");

        let stopping = AtomicBool::new(false);
        gateway::run_approved_shell(&gateway, job, &stopping, &|_| {});

        let done_check = init_session_and_call(
            &gateway,
            &auth,
            &token,
            base,
            "tools/call",
            json!({ "name": "check_file_request", "arguments": { "request_id": ok_id } }),
        );
        let done_json: Value =
            serde_json::from_str(done_check["result"]["content"][0]["text"].as_str().unwrap())
                .unwrap();
        assert_eq!(done_json["state"], "completed");
        assert_eq!(done_json["success"], true);
        assert_eq!(done_json["exit_code"], 0);
        assert!(done_json["stdout"]
            .as_str()
            .unwrap()
            .contains("approved-ok"));

        // Enabling direct execution drops check_file_request and the 8 overlapping read-only
        // discovery tools in DirectReadWrite mode while keeping core file tools and legacy call compatibility.
        const OVERLAPPING_READONLY: [&str; 8] = [
            "list_workspace_files",
            "read_files",
            "file_outline",
            "search_files",
            "find_files",
            "git_status",
            "git_diff",
            "git_log",
        ];
        for tool in OVERLAPPING_READONLY {
            assert!(names.contains(&tool.to_owned()), "expected {tool} when shell approval is required");
        }

        gateway.lock().unwrap().set_shell_auto_approve(true);
        let list_direct =
            init_session_and_call(&gateway, &auth, &token, base, "tools/list", json!({}));
        let direct_names: Vec<String> = list_direct["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["name"].as_str().unwrap().to_owned())
            .collect();
        for kept in ["read_file", "write_file", "edit_file", "delete_file", "move_file", "run_powershell"] {
            assert!(direct_names.contains(&kept.to_owned()), "expected {kept} to stay exposed");
        }
        assert!(!direct_names.contains(&"check_file_request".to_owned()));
        for hidden in OVERLAPPING_READONLY {
            assert!(!direct_names.contains(&hidden.to_owned()), "expected {hidden} to be hidden");
        }

        // Legacy sessions that have not refreshed tools/list can still invoke hidden read-only tools.
        let legacy_list_call = init_session_and_call(
            &gateway,
            &auth,
            &token,
            base,
            "tools/call",
            json!({ "name": "list_workspace_files", "arguments": {} }),
        );
        assert!(!legacy_list_call["result"]["isError"].as_bool().unwrap_or(false));

        // AutoRead + direct PowerShell also hides the 8 overlapping read-only tools while keeping read_file + approval writes.
        gateway.lock().unwrap().set_permission(PermissionLevel::AutoRead);
        let list_autoread_direct =
            init_session_and_call(&gateway, &auth, &token, base, "tools/list", json!({}));
        let autoread_names: Vec<String> = list_autoread_direct["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["name"].as_str().unwrap().to_owned())
            .collect();
        for kept in ["read_file", "request_file_create", "request_file_replace", "check_file_request", "run_powershell"] {
            assert!(autoread_names.contains(&kept.to_owned()), "expected {kept} in AutoRead");
        }
        for hidden in OVERLAPPING_READONLY {
            assert!(!autoread_names.contains(&hidden.to_owned()), "expected {hidden} hidden in AutoRead");
        }

        // Approval + direct PowerShell hides list_workspace_files while keeping approval file tools.
        gateway.lock().unwrap().set_permission(PermissionLevel::Approval);
        let list_approval_direct =
            init_session_and_call(&gateway, &auth, &token, base, "tools/list", json!({}));
        let approval_names: Vec<String> = list_approval_direct["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["name"].as_str().unwrap().to_owned())
            .collect();
        assert!(!approval_names.contains(&"list_workspace_files".to_owned()));
        for kept in ["request_file_read", "request_file_create", "request_file_replace", "check_file_request", "run_powershell"] {
            assert!(approval_names.contains(&kept.to_owned()), "expected {kept} in Approval");
        }

        // Disabling direct PowerShell restores all 8 read-only tools.
        gateway.lock().unwrap().set_permission(PermissionLevel::DirectReadWrite);
        gateway.lock().unwrap().set_shell_auto_approve(false);
        let list_restored =
            init_session_and_call(&gateway, &auth, &token, base, "tools/list", json!({}));
        let restored_names: Vec<String> = list_restored["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["name"].as_str().unwrap().to_owned())
            .collect();
        for tool in OVERLAPPING_READONLY {
            assert!(restored_names.contains(&tool.to_owned()), "expected {tool} restored");
        }
    }

    #[test]
    fn powershell_direct_mode_executes_utf8_clips_output_validates_cwd_and_isolates_channels() {
        let (_temp, root) = temp_workspace();
        fs::create_dir_all(root.join("sub")).unwrap();
        fs::create_dir_all(root.join(".git")).unwrap();

        let mut gw = Gateway::new(
            FilesystemService::active_workspace(&root).unwrap(),
            PermissionLevel::AutoRead,
            true,
        );
        gw.set_workspace_root(root.clone());
        gw.set_shell_auto_approve(true);
        let gateway = Mutex::new(gw);
        let builtin = Arc::new(BuiltinOAuth::new());
        let base = "https://demo.trycloudflare.com";
        let token = mint_test_token(&gateway, &builtin, base);
        let auth = Arc::clone(&builtin);

        // 1. UTF-8 output + explicit relative subdirectory cwd
        let res = init_session_and_call(
            &gateway,
            &auth,
            &token,
            base,
            "tools/call",
            json!({
                "name": "run_powershell",
                "arguments": {
                    "command": "Write-Output ('中文正常-' + (Split-Path -Leaf (Get-Location)))",
                    "cwd": "sub"
                }
            }),
        );
        assert!(!res["result"]["isError"].as_bool().unwrap_or(false));
        let payload: Value =
            serde_json::from_str(res["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(payload["success"], true);
        assert_eq!(payload["cwd"], "sub");
        assert!(payload["stdout"]
            .as_str()
            .unwrap()
            .contains("中文正常-sub"));

        // 2. Reject escaping / hidden / nonexistent cwd
        for bad_cwd in ["../outside", "C:\\Windows", ".git", "does-not-exist"] {
            let err_res = init_session_and_call(
                &gateway,
                &auth,
                &token,
                base,
                "tools/call",
                json!({
                    "name": "run_powershell",
                    "arguments": { "command": "Write-Output ok", "cwd": bad_cwd }
                }),
            );
            assert_eq!(err_res["result"]["isError"], true, "cwd {bad_cwd} must fail");
        }

        // 3. ANSI stripping + 12 KiB head/tail output clipping
        let clip_res = init_session_and_call(
            &gateway,
            &auth,
            &token,
            base,
            "tools/call",
            json!({
                "name": "run_powershell",
                "arguments": {
                    "command": "$e=[char]27; Write-Output ($e + '[32mHEAD' + $e + '[0m'); 1..1500 | ForEach-Object { Write-Output ('LINE_' + $_ + '_' + ('x'*20)) }; Write-Output 'TAIL_END'"
                }
            }),
        );
        let clip_json: Value =
            serde_json::from_str(clip_res["result"]["content"][0]["text"].as_str().unwrap())
                .unwrap();
        assert_eq!(clip_json["success"], true);
        assert_eq!(clip_json["truncated"], true);
        let out = clip_json["stdout"].as_str().unwrap();
        assert!(!out.contains("\x1b["));
        assert!(out.contains("HEAD"));
        assert!(out.contains("... [truncated"));
        assert!(out.contains("TAIL_END"));

        // 4. Config persistence defaults & keeps Web vs AI Studio shell_auto_approve independent
        let mut cfg: SavedWebBridgeConfig = serde_json::from_str("{}").unwrap();
        cfg.migrate();
        assert!(!cfg.shell_auto_approve);
        assert_eq!(cfg.local_shell_auto_approve, Some(false));
        cfg.local_shell_auto_approve = Some(true);
        let round_trip: SavedWebBridgeConfig =
            serde_json::from_str(&serde_json::to_string(&cfg).unwrap()).unwrap();
        assert!(!round_trip.shell_auto_approve);
        assert_eq!(round_trip.local_shell_auto_approve, Some(true));
    }

    #[test]
    fn startup_autostart_respects_web_without_auto_starting_local_ai_studio() {
        let (_temp, root) = temp_workspace();
        let cfg_path = root.join(CONFIG_FILE_NAME);
        let mut saved = SavedWebBridgeConfig::default();
        saved.set_workspace(BridgeChannel::Web, root.to_str().unwrap());
        saved.set_workspace(BridgeChannel::Local, root.to_str().unwrap());
        saved.auto_start = true;
        saved.local_auto_start = Some(false);
        write_saved_config(&cfg_path, &saved).unwrap();

        let reloaded = load_saved_config(&cfg_path);
        assert!(reloaded.auto_start);
        assert_eq!(reloaded.local_auto_start, Some(false));
    }

    #[test]
    fn powershell_utf8_defaults_compact_payload_instructions_and_independent_concurrency() {
        let (_temp, root) = temp_workspace();
        fs::write(root.join("cn.txt"), "第一行：中文UTF8读取正常\n第二行：测试\n").unwrap();

        let mut gw = Gateway::new(
            FilesystemService::active_workspace(&root).unwrap(),
            PermissionLevel::DirectReadWrite,
            true,
        );
        gw.set_workspace_root(root.clone());
        gw.set_shell_auto_approve(true);
        let gateway = Mutex::new(gw);
        let builtin = Arc::new(BuiltinOAuth::new());
        let base = "https://demo.trycloudflare.com";
        let token = mint_test_token(&gateway, &builtin, base);
        let auth = Arc::clone(&builtin);

        // 1. Initialize instructions reflect direct PowerShell guidance.
        let addr: std::net::SocketAddr = "127.0.0.1:0".parse().unwrap();
        let init_body = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": { "protocolVersion": "2025-11-25" }
        })
        .to_string();
        let (_, init_reply_body) = send_http(
            addr,
            &format!(
                "POST /mcp HTTP/1.1\r\nHost: demo.trycloudflare.com\r\nAuthorization: Bearer {token}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{init_body}",
                init_body.len()
            ),
            &gateway,
            &auth,
            Some(base),
        );
        let init_json: Value = serde_json::from_str(&init_reply_body).unwrap();
        let instructions = init_json["result"]["instructions"].as_str().unwrap();
        assert!(instructions.contains("Direct"), "instructions={instructions}");
        assert!(instructions.contains("1-click Undo"), "instructions={instructions}");

        // 2. Holding preset_slot (e.g. an active preset task) must NOT block run_powershell.
        let preset_slot = Arc::clone(&gateway.lock().unwrap().preset_slot);
        let _preset_guard = preset_slot.lock().unwrap();

        // 3. Get-Content reads UTF-8 Chinese without explicit -Encoding, Write-Host has no CLIXML stderr,
        //    and compact JSON omits empty stderr + false timed_out/cancelled/truncated flags.
        let res = init_session_and_call(
            &gateway,
            &auth,
            &token,
            base,
            "tools/call",
            json!({
                "name": "run_powershell",
                "arguments": {
                    "command": "Write-Host \"标题:正常\"; (Get-Content cn.txt | Select-Object -First 1)"
                }
            }),
        );
        assert!(!res["result"]["isError"].as_bool().unwrap_or(false));
        let payload: Value =
            serde_json::from_str(res["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(payload["success"], true);
        let stdout = payload["stdout"].as_str().unwrap();
        assert!(stdout.contains("标题:正常"), "stdout={stdout:?}");
        assert!(stdout.contains("第一行：中文UTF8读取正常"), "stdout={stdout:?}");
        assert!(payload.get("stderr").is_none(), "empty stderr should be omitted: {payload}");
        assert!(payload.get("timed_out").is_none(), "false timed_out should be omitted");
        assert!(payload.get("cancelled").is_none(), "false cancelled should be omitted");
        assert!(payload.get("truncated").is_none(), "false truncated should be omitted");

        // 4. Non-empty stderr is included and clean (no CLIXML noise).
        let err_res = init_session_and_call(
            &gateway,
            &auth,
            &token,
            base,
            "tools/call",
            json!({
                "name": "run_powershell",
                "arguments": {
                    "command": "[Console]::Error.WriteLine('err-中文信息'); exit 2"
                }
            }),
        );
        let err_payload: Value =
            serde_json::from_str(err_res["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(err_payload["success"], false);
        assert_eq!(err_payload["exit_code"], 2);
        let stderr = err_payload["stderr"].as_str().unwrap();
        assert!(stderr.contains("err-中文信息"), "stderr={stderr:?}");
        assert!(!stderr.contains("CLIXML"), "stderr={stderr:?}");
    }

    #[test]
    fn large_file_slice_read_edit_and_compact_schema_budget() {
        let (_temp, root) = temp_workspace();
        // ~320 KiB file: exceeds 256 KiB full-read limit, fits in 512 KiB edit & 2 MiB slice limits.
        let line_text = "x".repeat(95);
        let mut big = String::with_capacity(330 * 1024);
        for i in 1..=3200 {
            big.push_str(&format!("L{i:04}:{line_text}\n"));
        }
        assert!(big.len() > LIMIT && big.len() < 512 * 1024);
        fs::write(root.join("big.txt"), &big).unwrap();
        // >2 MiB file: rejected even when sliced.
        fs::write(root.join("huge.txt"), vec![b'a'; 2 * 1024 * 1024 + 16]).unwrap();

        let mut gw = Gateway::new(
            FilesystemService::active_workspace(&root).unwrap(),
            PermissionLevel::DirectReadWrite,
            true,
        );
        gw.set_workspace_root(root.clone());
        gw.set_shell_auto_approve(true);
        let gateway = Mutex::new(gw);
        let builtin = Arc::new(BuiltinOAuth::new());
        let base = "https://demo.trycloudflare.com";
        let token = mint_test_token(&gateway, &builtin, base);
        let auth = Arc::clone(&builtin);

        // 1. Compact tools/list schema in DirectReadWrite + shellAutoApprove stays under 3.6 KiB.
        let list_res =
            init_session_and_call(&gateway, &auth, &token, base, "tools/list", json!({}));
        let schema_bytes = serde_json::to_string(&list_res["result"]).unwrap().len();
        assert!(
            schema_bytes < 3600,
            "expected compact schema < 3600 bytes, got {schema_bytes}"
        );

        // 2. Un-sliced read_file on >256 KiB file fails with slice hint.
        let full_err = init_session_and_call(
            &gateway,
            &auth,
            &token,
            base,
            "tools/call",
            json!({ "name": "read_file", "arguments": { "path": "big.txt" } }),
        );
        assert_eq!(full_err["result"]["isError"], true);
        assert!(full_err["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("start_line/end_line"));

        // 3. Sliced read_file on ~320 KiB file succeeds.
        let slice_ok = init_session_and_call(
            &gateway,
            &auth,
            &token,
            base,
            "tools/call",
            json!({
                "name": "read_file",
                "arguments": { "path": "big.txt", "start_line": 2500, "end_line": 2502 }
            }),
        );
        assert!(!slice_ok["result"]["isError"].as_bool().unwrap_or(false));
        let slice_payload: Value =
            serde_json::from_str(slice_ok["result"]["content"][0]["text"].as_str().unwrap())
                .unwrap();
        assert_eq!(slice_payload["total_lines"], 3200);
        assert_eq!(slice_payload["start_line"], 2500);
        assert_eq!(slice_payload["end_line"], 2502);
        let content = slice_payload["content"].as_str().unwrap();
        assert!(content.contains("2500|L2500:"));
        assert!(content.contains("2502|L2502:"));

        // 4. edit_file on ~320 KiB file succeeds and supports 1-click Undo.
        let edit_ok = init_session_and_call(
            &gateway,
            &auth,
            &token,
            base,
            "tools/call",
            json!({
                "name": "edit_file",
                "arguments": {
                    "path": "big.txt",
                    "start_line": 2501,
                    "end_line": 2501,
                    "new_text": "L2501:UPDATED"
                }
            }),
        );
        assert!(!edit_ok["result"]["isError"].as_bool().unwrap_or(false));
        assert!(fs::read_to_string(root.join("big.txt"))
            .unwrap()
            .contains("L2501:UPDATED"));
        let change_id = gateway.lock().unwrap().changes.front().unwrap().id.clone();
        gateway.lock().unwrap().revert_change(&change_id).unwrap();
        assert!(!fs::read_to_string(root.join("big.txt"))
            .unwrap()
            .contains("L2501:UPDATED"));

        // 5. File >2 MiB is rejected even with start_line/end_line.
        let huge_err = init_session_and_call(
            &gateway,
            &auth,
            &token,
            base,
            "tools/call",
            json!({
                "name": "read_file",
                "arguments": { "path": "huge.txt", "start_line": 1, "end_line": 5 }
            }),
        );
        assert_eq!(huge_err["result"]["isError"], true);
        assert!(huge_err["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("2 MiB"));
    }

    #[test]
    fn real_powershell_timeout_cancellation_and_concurrency_cap_enforced() {
        let (_temp, root) = temp_workspace();
        let mut gw = Gateway::new(
            FilesystemService::active_workspace(&root).unwrap(),
            PermissionLevel::DirectReadWrite,
            true,
        );
        gw.set_workspace_root(root.clone());
        gw.set_shell_auto_approve(true);
        let gateway = Arc::new(Mutex::new(gw));
        let builtin = Arc::new(BuiltinOAuth::new());
        let base = "https://demo.trycloudflare.com";
        let token = mint_test_token(&gateway, &builtin, base);
        let auth = Arc::clone(&builtin);

        // 1. Timeout enforces bounded runtime and reports timed_out cleanly.
        let timed_out = init_session_and_call(
            &gateway,
            &auth,
            &token,
            base,
            "tools/call",
            json!({
                "name": "run_powershell",
                "arguments": { "command": "Start-Sleep -Seconds 10", "timeout_sec": 5 }
            }),
        );
        let to_payload: Value =
            serde_json::from_str(timed_out["result"]["content"][0]["text"].as_str().unwrap())
                .unwrap();
        assert_eq!(to_payload["timed_out"], true);

        // 2. Workspace cancellation aborts queued/running PowerShell commands promptly.
        let cancelled_flag = gateway.lock().unwrap().workspace_cancelled.clone();
        cancelled_flag.store(true, Ordering::Release);
        let cancel_res = init_session_and_call(
            &gateway,
            &auth,
            &token,
            base,
            "tools/call",
            json!({
                "name": "run_powershell",
                "arguments": { "command": "Write-Output should_not_run" }
            }),
        );
        assert_eq!(cancel_res["result"]["isError"], true);
        cancelled_flag.store(false, Ordering::Release);

        // 3. Concurrency gate allows up to 2 simultaneous commands and rejects the 3rd.
        let slots = gateway.lock().unwrap().shell_slots.clone();
        let _s1 = slots.try_acquire().expect("slot 1");
        let _s2 = slots.try_acquire().expect("slot 2");
        let cap_err = init_session_and_call(
            &gateway,
            &auth,
            &token,
            base,
            "tools/call",
            json!({ "name": "run_powershell", "arguments": { "command": "Write-Output cap" } }),
        );
        assert_eq!(cap_err["result"]["isError"], true);
        assert!(cap_err["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("max 2"));
    }
}
