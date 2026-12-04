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
const SESSION_STORE_FILE_NAME: &str = "gemini-web-sessions.json";
const MAX_CONCURRENT_CONNS: usize = 16;
const MAX_LOG_ENTRIES: usize = 40;
const MAX_RECENT_FOLDERS: usize = 12;

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub(crate) struct SavedWebBridgeConfig {
    pub(crate) folder: String,
    #[serde(default)]
    pub(crate) recent_folders: Vec<String>,
    #[serde(default = "default_true")]
    pub(crate) remember_folders: bool,
    pub(crate) tunnel_mode: TunnelMode,
    pub(crate) tailscale_engine: TailscaleEngine,
    pub(crate) tailscale_hostname: String,
    pub(crate) permission_level: PermissionLevel,
    pub(crate) allow_list_files: bool,
    pub(crate) wake_on_approval: bool,
    #[serde(default)]
    pub(crate) auto_start: bool,
    #[serde(default)]
    pub(crate) preferred_port: Option<u16>,
    pub(crate) local_port: u16,
    pub(crate) extension_origin: Option<String>,
    #[serde(default)]
    pub(crate) presets: Vec<PresetCommand>,
}

impl SavedWebBridgeConfig {
    fn set_workspace(&mut self, folder: &str) {
        self.folder = folder.trim().to_owned();
        if self.remember_folders {
            record_recent_folder(self, folder);
        }
    }
}

impl Default for SavedWebBridgeConfig {
    fn default() -> Self {
        Self {
            folder: String::new(),
            recent_folders: Vec::new(),
            remember_folders: true,
            tunnel_mode: TunnelMode::Tailscale,
            tailscale_engine: TailscaleEngine::Embedded,
            tailscale_hostname: default_tailscale_hostname(),
            permission_level: PermissionLevel::AutoRead,
            allow_list_files: true,
            wake_on_approval: true,
            auto_start: false,
            preferred_port: None,
            local_port: default_local_port(),
            extension_origin: None,
            presets: Vec::new(),
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct StartConfig {
    folder: String,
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
}

fn default_tailscale_hostname() -> String { "gemini-bridge".to_owned() }

fn default_local_port() -> u16 { 38450 }

fn default_true() -> bool {
    true
}

impl StartConfig {
    fn to_saved(&self) -> SavedWebBridgeConfig {
        SavedWebBridgeConfig {
            folder: self.folder.clone(),
            recent_folders: Vec::new(),
            remember_folders: self.remember_folders,
            tunnel_mode: self.tunnel_mode,
            tailscale_engine: self.tailscale_engine,
            tailscale_hostname: self.tailscale_hostname.clone(),
            permission_level: self.permission_level,
            allow_list_files: self.allow_list_files,
            wake_on_approval: self.wake_on_approval,
            auto_start: self.auto_start,
            preferred_port: None,
            local_port: self.local_port,
            extension_origin: self.extension_origin.clone(),
            presets: Vec::new(),
        }
    }

    fn from_saved(saved: &SavedWebBridgeConfig) -> Self {
        Self {
            folder: saved.folder.clone(),
            tunnel_mode: saved.tunnel_mode,
            tailscale_engine: saved.tailscale_engine,
            tailscale_hostname: saved.tailscale_hostname.clone(),
            tailscale_auth_key: None,
            permission_level: saved.permission_level,
            allow_list_files: saved.allow_list_files,
            wake_on_approval: saved.wake_on_approval,
            remember_folders: saved.remember_folders,
            auto_start: saved.auto_start,
            local_port: saved.local_port,
            extension_origin: saved.extension_origin.clone(),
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
    auth: &BuiltinOAuth,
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
        Ok(mut gateway) => gateway.rpc(req, principal, on_new_ticket, on_log),
        Err(_) => return HttpReply::empty("503 Service Unavailable"),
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

struct Running {
    gateway: Arc<Mutex<Gateway>>,
    auth: Arc<BuiltinOAuth>,
    tunnel: Arc<TunnelHandle>,
    tailscale_engine: TailscaleEngine,
    local_access: Arc<loopback::Access>,
    local_port: u16,
    listener_worker: Option<thread::JoinHandle<()>>,
    logs: Arc<Mutex<VecDeque<LogEntry>>>,
    stop: Arc<AtomicBool>,
    port: u16,
    folder: String,
    recent_folders: Vec<String>,
    remember_folders: bool,
    allow_list_files: bool,
    auto_start: bool,
}

impl Drop for Running {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Ok(gateway) = self.gateway.lock() {
            gateway.stop_tasks();
        }
        if let Some(worker) = self.listener_worker.take() {
            let _ = worker.join();
        }
        self.tunnel.stop_now();
    }
}

#[derive(Default)]
pub(crate) struct WebBridgeState(Mutex<Option<Running>>, Arc<Mutex<VecDeque<LogEntry>>>);

impl WebBridgeState {
    pub(crate) fn stop_sync(&self) {
        if let Ok(mut guard) = self.0.lock() {
            guard.take();
        }
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Status {
    port: u16,
    folder: String,
    recent_folders: Vec<String>,
    remember_folders: bool,
    permission_level: PermissionLevel,
    allow_list_files: bool,
    auto_start: bool,
    presets: Vec<PresetCommand>,
    tunnel: TunnelSnapshot,
    tailscale_engine: TailscaleEngine,
    mcp_url: Option<String>,
    local_mcp_url: Option<String>,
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
}

fn config_file_path(app: &AppHandle) -> Result<PathBuf, String> {
    app.path()
        .app_data_dir()
        .map(|dir| dir.join(CONFIG_FILE_NAME))
        .map_err(|_| "无法定位应用数据目录".to_owned())
}

fn load_saved_config(path: &Path) -> SavedWebBridgeConfig {
    let Ok(bytes) = fs::read(path) else {
        return SavedWebBridgeConfig::default();
    };
    serde_json::from_slice(&bytes).unwrap_or_default()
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
) -> Result<u16, String> {
    if crate::privilege::current_process_is_elevated().unwrap_or(true) {
        return Err("请以普通 Windows 用户启动 GeminiWebBridge".into());
    }
    let mut running = state.0.lock().map_err(|_| "无法读取服务状态")?;
    if running
        .as_ref()
        .is_some_and(|r| r.stop.load(Ordering::Acquire))
    {
        running.take();
    }
    if running.is_some() {
        return Err("请先停止现有网页桥接".into());
    }

    let folder = config.folder.trim();
    let authority =
        crate::workspace::WorkspaceResolver::active_workspace(Path::new(folder))
            .map_err(|_| "请选择一个有效的本地测试项目目录")?;
    let workspace_root = authority
        .canonical_root()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from(folder));
    let fs = FilesystemService::from_authority(authority)
        .map_err(|_| "请选择一个有效的本地测试项目目录")?;

    let app_data_dir = app
        .path()
        .app_data_dir()
        .map_err(|_| "无法定位应用数据目录")?;
    let session_store_path = app_data_dir.join(SESSION_STORE_FILE_NAME);
    let auth = Arc::new(BuiltinOAuth::load_or_new(
        app_data_dir.join(OAUTH_STORE_FILE_NAME),
    ));

    let cfg_path = app_data_dir.join(CONFIG_FILE_NAME);
    let prev_saved = load_saved_config(&cfg_path);
    let launch = match (config.tunnel_mode, config.tailscale_engine) {
        (TunnelMode::Local, _) => TailscaleLaunch::Local,
        (TunnelMode::Tailscale, TailscaleEngine::System) => TailscaleLaunch::System,
        (TunnelMode::Tailscale, TailscaleEngine::Embedded) => {
            config.tailscale_hostname = tunnel::validate_hostname(&config.tailscale_hostname)?;
            let auth_key = config.tailscale_auth_key.take()
                .map(|value| value.trim().to_owned()).filter(|value| !value.is_empty())
                .map(|value| {
                    if value.len() > 512 || value.chars().any(char::is_whitespace) {
                        return Err("Tailscale Auth Key 格式无效");
                    }
                    SecretString::new(value).map_err(|_| "Tailscale Auth Key 格式无效")
                }).transpose()?;
            TailscaleLaunch::Embedded {
                state_dir: tailscale_state_path(app)?,
                hostname: config.tailscale_hostname.clone(),
                auth_key,
            }
        }
    };
    // Keep the browser credential endpoint on its own loopback listener.
    // The Funnel target never receives loopback authentication or CORS handling.
    config.extension_origin =
        loopback::validate_extension_origin(config.extension_origin.as_deref())?;
    let local_access = Arc::new(loopback::Access::load(config.extension_origin.clone())?);
    let local_listener = TcpListener::bind((Ipv4Addr::LOCALHOST, config.local_port))
        .map_err(|_| format!("本机端口 {} 无法绑定，请选择其他端口", config.local_port))?;
    let local_port = local_listener.local_addr().map_err(|_| "无法读取本机端口")?.port();
    local_listener.set_nonblocking(true).map_err(|_| "无法初始化本机监听")?;
    let mut listeners = vec![(local_listener, local_port, Some(Arc::clone(&local_access)))];
    let port = if config.tunnel_mode == TunnelMode::Local {
        local_port
    } else {
        let public_listener = prev_saved.preferred_port
            .filter(|&p| p > 0 && p != local_port)
            .and_then(|p| TcpListener::bind((Ipv4Addr::LOCALHOST, p)).ok())
            .or_else(|| TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).ok())
            .ok_or("无法绑定 Web 桥接端口")?;
        let public_port = public_listener.local_addr().map_err(|_| "无法读取 Web 桥接端口")?.port();
        public_listener.set_nonblocking(true).map_err(|_| "无法初始化 Web 桥接监听")?;
        listeners.push((public_listener, public_port, None));
        public_port
    };

    let mut saved = config.to_saved();
    saved.recent_folders = prev_saved.recent_folders;
    saved.presets = validate_presets(prev_saved.presets).unwrap_or_default();
    saved.preferred_port = if config.tunnel_mode == TunnelMode::Local { prev_saved.preferred_port } else { Some(port) };
    saved.set_workspace(folder);
    write_saved_config(&cfg_path, &saved)?;
    let (recent_folders, initial_presets) = (saved.recent_folders, saved.presets);

    let logs = Arc::new(Mutex::new(VecDeque::with_capacity(MAX_LOG_ENTRIES)));
    push_log(
        &logs,
        &format!("已启动本地回环监听 127.0.0.1:{port} ({:?})", config.tunnel_mode),
    );

    let tunnel_logs = Arc::clone(&logs);
    let tunnel_app = app.clone();
    let tunnel_notify: Arc<dyn Fn(&str) + Send + Sync> = Arc::new(move |msg: &str| {
        push_log(&tunnel_logs, msg);
        notify_ui(Some(&tunnel_app), false);
    });
    let tunnel = TunnelHandle::start(launch, port, tunnel_notify);

    let mut gw = Gateway::with_session_store(
        fs,
        config.permission_level,
        config.allow_list_files,
        Some(session_store_path),
    );
    gw.set_workspace_root(workspace_root);
    gw.set_presets(initial_presets);
    let gateway = Arc::new(Mutex::new(gw));
    let stop = Arc::new(AtomicBool::new(false));
    let active_conns = Arc::new(AtomicUsize::new(0));

    let worker_gateway = Arc::clone(&gateway);
    let worker_auth = Arc::clone(&auth);
    let worker_tunnel = Arc::clone(&tunnel);
    let worker_logs = Arc::clone(&logs);
    let worker_stop = Arc::clone(&stop);
    let wake_on_approval = config.wake_on_approval;
    let worker_app = app.clone();

    let listener_worker = thread::Builder::new()
        .name("gemini-web-mcp".into())
        .spawn(move || {
            while !worker_stop.load(Ordering::Acquire) {
                for (listener, listener_port, local) in &listeners {
                let port = *listener_port;
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        if active_conns.load(Ordering::Acquire) >= MAX_CONCURRENT_CONNS {
                            let _ = stream.set_nonblocking(false);
                            let _ = stream.set_write_timeout(Some(Duration::from_secs(1)));
                            let _ = HttpReply::empty("503 Service Unavailable").send(&mut stream);
                            continue;
                        }
                        if stream.set_nonblocking(false).is_err()
                            || stream.set_read_timeout(Some(Duration::from_secs(15))).is_err()
                            || stream.set_write_timeout(Some(Duration::from_secs(15))).is_err()
                        {
                            continue;
                        }
                        active_conns.fetch_add(1, Ordering::AcqRel);
                        let guard = ConnGuard(Arc::clone(&active_conns));
                        let gw = Arc::clone(&worker_gateway);
                        let au = Arc::clone(&worker_auth);
                        let tun = Arc::clone(&worker_tunnel);
                        let local = local.clone();
                        let lg = Arc::clone(&worker_logs);
                        let st = Arc::clone(&worker_stop);
                        let ap = worker_app.clone();
                        if thread::Builder::new()
                            .name("gwb-http-conn".into())
                            .spawn(move || {
                                let _conn_guard = guard;
                                let public_base = tun.public_base_url();
                                let on_new = |_: &str| notify_ui(Some(&ap), wake_on_approval);
                                let on_log = |msg: &str| push_log(&lg, msg);
                                let reply = match read_request(&mut stream) {
                                    Ok(req) if !st.load(Ordering::Acquire) => handle_request(
                                        req,
                                        &gw,
                                        &au,
                                        port,
                                        public_base.as_deref(),
                                        local.as_deref(),
                                        &on_new,
                                        &on_new,
                                        &on_log,
                                        &st,
                                    ),
                                    _ => HttpReply::empty("400 Bad Request"),
                                };
                                if !st.load(Ordering::Acquire) {
                                    let _ = reply.send(&mut stream);
                                }
                            })
                            .is_err()
                        {
                            // ConnGuard drops here if thread spawn fails.
                        }
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {}

                    Err(error) => {
                        worker_stop.store(true, Ordering::Release);
                        push_log(&worker_logs, &format!("本地桥接监听已停止：{error}"));
                        notify_ui(Some(&worker_app), false);
                        break;
                    }
                }
                if worker_stop.load(Ordering::Acquire) { break; }
                }
                thread::sleep(Duration::from_millis(20));
            }
            worker_stop.store(true, Ordering::Release);
        })
        .map_err(|_| "无法启动网页桥接")?;

    *running = Some(Running {
        gateway,
        auth,
        tunnel,
        tailscale_engine: config.tailscale_engine,
        local_access,
        local_port,
        listener_worker: Some(listener_worker),
        logs,
        stop,
        port,
        folder: folder.to_owned(),
        recent_folders,
        remember_folders: config.remember_folders,
        allow_list_files: config.allow_list_files,
        auto_start: config.auto_start,
    });
    notify_ui(Some(app), false);
    Ok(port)
}

pub(crate) fn auto_start_if_configured(app: &AppHandle) {
    let Ok(cfg_path) = config_file_path(app) else {
        return;
    };
    let saved = load_saved_config(&cfg_path);
    if !saved.auto_start {
        return;
    }
    let Some(state) = app.try_state::<WebBridgeState>() else {
        return;
    };
    push_log(&state.1, "正在自动启动上次运行的桥接模式");
    let result = if saved.folder.trim().is_empty() {
        Err("未配置工作目录".to_owned())
    } else {
        start_bridge_inner(app, &state, StartConfig::from_saved(&saved))
    };
    if let Err(error) = result {
        push_log(&state.1, &format!("自动启动失败：{error}"));
        notify_ui(Some(app), false);
    }
}

#[tauri::command]
pub(crate) fn gemini_web_start(
    app: AppHandle,
    state: State<'_, WebBridgeState>,
    config: StartConfig,
) -> Result<u16, String> {
    start_bridge_inner(&app, &state, config)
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
    let active = running.as_ref().filter(|r| !r.stop.load(Ordering::Acquire))
        .and_then(|r| r.tunnel.snapshot().auth_url);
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
    if running.is_some() {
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
pub(crate) async fn gemini_web_stop(app: AppHandle) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<WebBridgeState>();
        state.0.lock().map_err(|_| "无法读取服务状态".to_owned())?.take();
        Ok(())
    })
    .await.map_err(|_| "停止网页桥接任务未完成".to_owned())?
}

fn context_workspace(state: &WebBridgeState, folder: &str) -> Result<context::Workspace, String> {
    let running = state.0.lock().map_err(|_| "无法读取服务状态")?;
    if let Some(r) = running.as_ref().filter(|r| !r.stop.load(Ordering::Acquire)) {
        let gateway = r.gateway.lock().map_err(|_| "无法读取工作目录")?;
        if !r.folder.eq_ignore_ascii_case(folder.trim()) {
            return Err("工作目录已切换，请重新选择导出范围".into());
        }
        let mut workspace = gateway.context_workspace().ok_or("无法读取工作目录")?;
        workspace.bridge_stopped = Some(Arc::clone(&r.stop));
        return Ok(workspace);
    }
    drop(running);
    if folder.trim().is_empty() {
        return Err("请先选择工作目录".into());
    }
    let authority = crate::workspace::WorkspaceResolver::active_workspace(Path::new(folder.trim()))
        .map_err(|_| "请选择一个有效的本地工作目录")?;
    let root = authority.canonical_root().map(Path::to_path_buf).ok_or("无法读取工作目录")?;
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
) -> Result<context::Bundle, String> {
    let mut workspace = context_workspace(&state, &folder)?;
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
) -> Result<String, String> {
    let mut workspace = context_workspace(&state, &folder)?;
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
) -> Result<loopback::Connection, String> {
    let running = state.0.lock().map_err(|_| "无法读取服务状态")?;
    let r = running.as_ref().filter(|r| !r.stop.load(Ordering::Acquire))
        .ok_or("网页桥接未启动")?;
    Ok(r.local_access.connection(r.local_port))
}

#[tauri::command]
pub(crate) fn gemini_web_cancel_preset_task(
    app: AppHandle, state: State<'_, WebBridgeState>, task_id: String,
) -> Result<(), String> {
    let running = state.0.lock().map_err(|_| "无法读取服务状态")?;
    let r = running.as_ref().filter(|r| !r.stop.load(Ordering::Acquire)).ok_or("桥接未运行")?;
    r.gateway.lock().map_err(|_| "无法读取任务状态")?.preset_tasks.cancel_local(&task_id)?;
    drop(running);
    notify_ui(Some(&app), false);
    Ok(())
}

#[tauri::command]
pub(crate) fn gemini_web_clear_logs(
    app: AppHandle,
    state: State<'_, WebBridgeState>,
) -> Result<(), String> {
    let running = state.0.lock().map_err(|_| "无法读取服务状态")?;
    state.1.lock().map_err(|_| "无法清空诊断日志")?.clear();
    if let Some(r) = running.as_ref() {
        r.logs.lock().map_err(|_| "无法清空诊断日志")?.clear();
    }
    drop(running);
    notify_ui(Some(&app), false);
    Ok(())
}

#[tauri::command]
pub(crate) fn gemini_web_status(
    state: State<'_, WebBridgeState>,
) -> Result<StatusProjection, String> {
    let running = state.0.lock().map_err(|_| "无法读取服务状态")?;
    let mut logs: Vec<_> = state.1.lock().map_err(|_| "无法读取诊断日志")?.iter().cloned().collect();
    if let Some(r) = running.as_ref() {
        logs.extend(r.logs.lock().map_err(|_| "无法读取诊断日志")?.iter().cloned());
        logs.sort_by_key(|log| log.ts_ms);
    }
    let Some(r) = running.as_ref().filter(|r| !r.stop.load(Ordering::Acquire)) else {
        return Ok(StatusProjection {
            bridge: None,
            idle_logs: logs,
        });
    };
    let mut gateway = r.gateway.lock().map_err(|_| "无法读取审批状态")?;
    gateway.expire();
    let tunnel = r.tunnel.snapshot();
    let mcp_url = if tunnel.state == "ready" {
        tunnel
            .public_base_url
            .as_ref()
            .map(|base| format!("{base}{PUBLIC_PATH}"))
    } else if tunnel.state == "local" {
        Some(format!("http://127.0.0.1:{}{PUBLIC_PATH}", r.port))
    } else {
        None
    };
    let (pending_oauth, approved_clients) = r.auth.snapshot();
    let permission_level = gateway.permission;
    let presets = gateway.presets.clone();
    let recent_changes = gateway.changes.iter().cloned().collect();
    let bridge = Status {
        port: r.port,
        folder: r.folder.clone(),
        recent_folders: r.recent_folders.clone(),
        remember_folders: r.remember_folders,
        permission_level,
        allow_list_files: r.allow_list_files,
        auto_start: r.auto_start,
        presets,
        tunnel,
        tailscale_engine: r.tailscale_engine,
        mcp_url,
        local_mcp_url: Some(format!("http://127.0.0.1:{}{PUBLIC_PATH}", r.local_port)),
        preset_tasks: gateway.preset_tasks.summaries(),
        pending_oauth,
        approved_clients,
        pending: gateway
            .tickets
            .values()
            .filter(|t| t.result.is_none())
            .map(|t| t.preview.clone())
            .collect(),
        recent_changes,
        logs,
    };
    Ok(StatusProjection { bridge: Some(bridge), idle_logs: Vec::new() })
}

#[tauri::command]
pub(crate) fn gemini_web_set_permission(
    app: AppHandle,
    state: State<'_, WebBridgeState>,
    permission_level: PermissionLevel,
) -> Result<String, String> {
    let running = state.0.lock().map_err(|_| "无法读取服务状态")?;
    let r = running
        .as_ref()
        .filter(|r| !r.stop.load(Ordering::Acquire))
        .ok_or("网页桥接未启动")?;
    {
        let mut gateway = r.gateway.lock().map_err(|_| "无法读取网关状态")?;
        let cfg_path = config_file_path(&app)?;
        let mut saved = load_saved_config(&cfg_path);
        saved.permission_level = permission_level;
        write_saved_config(&cfg_path, &saved)?;
        gateway.set_permission(permission_level);
    }
    let label = match permission_level {
        PermissionLevel::Approval => "审批模式（读写均需确认）",
        PermissionLevel::AutoRead => "自动读 · 写审批",
        PermissionLevel::DirectReadWrite => "直接读写（含一键撤销）",
    };
    push_log(&r.logs, &format!("已切换权限模式: {label}"));
    notify_ui(Some(&app), false);
    Ok(format!("已切换为{label}"))
}

#[tauri::command]
pub(crate) fn gemini_web_set_folder(
    app: AppHandle,
    state: State<'_, WebBridgeState>,
    folder: String,
) -> Result<String, String> {
    let trimmed = folder.trim().to_owned();
    if trimmed.is_empty() {
        return Err("请选择一个有效的本地工作目录".into());
    }
    let authority = crate::workspace::WorkspaceResolver::active_workspace(Path::new(&trimmed))
        .map_err(|_| "请选择一个有效的本地工作目录")?;
    let workspace_root = authority
        .canonical_root()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from(&trimmed));
    let fs = FilesystemService::from_authority(authority)
        .map_err(|_| "请选择一个有效的本地工作目录")?;

    let mut running = state.0.lock().map_err(|_| "无法读取服务状态")?;
    let r = running
        .as_mut()
        .filter(|r| !r.stop.load(Ordering::Acquire))
        .ok_or("网页桥接未启动")?;

    let changed = !r.folder.eq_ignore_ascii_case(&trimmed);
    {
        let mut gateway = r.gateway.lock().map_err(|_| "无法读取网关状态")?;
        let cfg_path = config_file_path(&app)?;
        let mut saved = load_saved_config(&cfg_path);
        saved.set_workspace(&trimmed);
        write_saved_config(&cfg_path, &saved)?;
        r.recent_folders = saved.recent_folders;
        if changed {
            gateway.set_workspace(fs);
            gateway.set_workspace_root(workspace_root);
        }
        r.folder = trimmed.clone();
    }

    if changed {
        push_log(
            &r.logs,
            &format!("已切换工作目录（已清空旧目录待审与撤销记录）: {trimmed}"),
        );
    }
    notify_ui(Some(&app), false);
    Ok(if changed {
        format!("已切换工作目录为 {trimmed}")
    } else {
        format!("当前工作目录: {trimmed}")
    })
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

    let mut running = state.0.lock().map_err(|_| "无法读取服务状态")?;
    let cfg_path = config_file_path(&app)?;
    let mut saved = load_saved_config(&cfg_path);
    record_recent_folder(&mut saved, &trimmed);
    write_saved_config(&cfg_path, &saved)?;
    let saved_list = saved.recent_folders;
    if let Some(r) = running
        .as_mut()
        .filter(|r| !r.stop.load(Ordering::Acquire))
    {
        r.recent_folders = saved_list.clone();
        push_log(&r.logs, &format!("已记住工作目录: {trimmed}"));
    }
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
    let mut running = state.0.lock().map_err(|_| "无法读取服务状态")?;
    let cfg_path = config_file_path(&app)?;
    let mut saved = load_saved_config(&cfg_path);
    remove_recent_folder(&mut saved, &trimmed);
    write_saved_config(&cfg_path, &saved)?;
    let saved_list = saved.recent_folders;
    if let Some(r) = running
        .as_mut()
        .filter(|r| !r.stop.load(Ordering::Acquire))
    {
        r.recent_folders = saved_list.clone();
        push_log(&r.logs, &format!("已移除记忆的工作目录: {trimmed}"));
    }
    notify_ui(Some(&app), false);
    Ok(saved_list)
}

#[tauri::command]
pub(crate) fn gemini_web_set_remember_folders(
    app: AppHandle,
    state: State<'_, WebBridgeState>,
    enabled: bool,
) -> Result<String, String> {
    let mut running = state.0.lock().map_err(|_| "无法读取服务状态")?;
    let cfg_path = config_file_path(&app)?;
    let mut saved = load_saved_config(&cfg_path);
    saved.remember_folders = enabled;
    write_saved_config(&cfg_path, &saved)?;
    if let Some(r) = running
        .as_mut()
        .filter(|r| !r.stop.load(Ordering::Acquire))
    {
        r.remember_folders = enabled;
        push_log(
            &r.logs,
            if enabled {
                "已开启：自动记忆选择的工作目录"
            } else {
                "已关闭：自动记忆工作目录（已保存的目录不受影响）"
            },
        );
    }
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
) -> Result<String, String> {
    let mut running = state.0.lock().map_err(|_| "无法读取服务状态")?;
    let cfg_path = config_file_path(&app)?;
    let mut saved = load_saved_config(&cfg_path);
    saved.auto_start = enabled;
    write_saved_config(&cfg_path, &saved)?;
    if let Some(r) = running
        .as_mut()
        .filter(|r| !r.stop.load(Ordering::Acquire))
    {
        r.auto_start = enabled;
        push_log(
            &r.logs,
            if enabled {
                "已开启：启动软件时自动开启网页桥接"
            } else {
                "已关闭：启动软件时自动开启网页桥接"
            },
        );
    }
    notify_ui(Some(&app), false);
    Ok(if enabled {
        "已开启：启动软件时自动开启网页桥接".into()
    } else {
        "已关闭：启动软件时不再自动开启网页桥接".into()
    })
}

#[tauri::command]
pub(crate) fn gemini_web_set_presets(
    app: AppHandle,
    state: State<'_, WebBridgeState>,
    presets: Vec<PresetCommand>,
) -> Result<String, String> {
    let cleaned = validate_presets(presets)?;
    let running = state.0.lock().map_err(|_| "无法读取服务状态")?;
    let cfg_path = config_file_path(&app)?;
    let mut saved = load_saved_config(&cfg_path);
    saved.presets = cleaned.clone();
    write_saved_config(&cfg_path, &saved)?;
    let count = cleaned.len();
    if let Some(r) = running
        .as_ref()
        .filter(|r| !r.stop.load(Ordering::Acquire))
    {
        if let Ok(mut gateway) = r.gateway.lock() {
            gateway.set_presets(cleaned);
        }
        push_log(&r.logs, &format!("已更新白名单预设命令（共 {count} 条）"));
    }
    notify_ui(Some(&app), false);
    Ok(format!("已保存 {count} 条白名单预设命令"))
}

#[tauri::command]
pub(crate) fn gemini_web_review_all(
    app: AppHandle,
    state: State<'_, WebBridgeState>,
    approve: bool,
) -> Result<String, String> {
    let running = state.0.lock().map_err(|_| "无法读取服务状态")?;
    let r = running
        .as_ref()
        .filter(|r| !r.stop.load(Ordering::Acquire))
        .ok_or("网页桥接未启动")?;
    let count = {
        let mut gateway = r.gateway.lock().map_err(|_| "无法读取审批状态")?;
        gateway.review_all(approve)
    };
    let msg = if approve {
        format!("已批量批准并处理 {count} 个文件请求")
    } else {
        format!("已批量拒绝 {count} 个文件请求")
    };
    push_log(&r.logs, &msg);
    notify_ui(Some(&app), false);
    Ok(msg)
}

#[tauri::command]
pub(crate) fn gemini_web_revert_change(
    app: AppHandle,
    state: State<'_, WebBridgeState>,
    id: String,
) -> Result<String, String> {
    let running = state.0.lock().map_err(|_| "无法读取服务状态")?;
    let r = running
        .as_ref()
        .filter(|r| !r.stop.load(Ordering::Acquire))
        .ok_or("网页桥接未启动")?;
    let msg = {
        let mut gateway = r.gateway.lock().map_err(|_| "无法读取变更历史")?;
        gateway.revert_change(&id)?
    };
    push_log(&r.logs, &msg);
    notify_ui(Some(&app), false);
    Ok(msg)
}

#[tauri::command]
pub(crate) fn gemini_web_review(
    app: AppHandle,
    state: State<'_, WebBridgeState>,
    id: String,
    approve: bool,
) -> Result<String, String> {
    let running = state.0.lock().map_err(|_| "无法读取服务状态")?;
    let r = running
        .as_ref()
        .filter(|r| !r.stop.load(Ordering::Acquire))
        .ok_or("网页桥接未启动")?;
    let outcome = {
        let mut gateway = r.gateway.lock().map_err(|_| "无法读取审批状态")?;
        gateway.review(&id, approve)?
    };
    push_log(
        &r.logs,
        &format!("文件请求 {id}: {}", if approve { outcome } else { "已拒绝" }),
    );
    notify_ui(Some(&app), false);
    Ok(outcome.to_owned())
}

#[tauri::command]
pub(crate) fn gemini_web_oauth_decide(
    app: AppHandle,
    state: State<'_, WebBridgeState>,
    req_id: String,
    approve: bool,
) -> Result<String, String> {
    let running = state.0.lock().map_err(|_| "无法读取服务状态")?;
    let r = running
        .as_ref()
        .filter(|r| !r.stop.load(Ordering::Acquire))
        .ok_or("网页桥接未启动")?;
    let msg = r.auth.decide(&req_id, approve)?;
    push_log(&r.logs, &msg);
    notify_ui(Some(&app), false);
    Ok(msg)
}

#[tauri::command]
pub(crate) fn gemini_web_oauth_revoke(
    app: AppHandle,
    state: State<'_, WebBridgeState>,
    client_id: Option<String>,
) -> Result<String, String> {
    let running = state.0.lock().map_err(|_| "无法读取服务状态")?;
    let r = running
        .as_ref()
        .filter(|r| !r.stop.load(Ordering::Acquire))
        .ok_or("网页桥接未启动")?;
    let revoked_ids: Vec<String> = match client_id.as_ref() {
        Some(id) if !id.is_empty() => vec![id.clone()],
        _ => r.auth.snapshot().1.into_iter().map(|client| client.id).collect(),
    };
    let msg = match client_id {
        Some(id) if !id.is_empty() => r.auth.revoke_client(&id)?,
        _ => r.auth.revoke_all()?,
    };
    if let Ok(gateway) = r.gateway.lock() {
        for id in revoked_ids {
            gateway.preset_tasks.cancel_owner(&oauth::sha256_hex(&format!("builtin\n{id}")));
        }
    }
    push_log(&r.logs, &msg);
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
    let running = state.0.lock().map_err(|_| "无法读取服务状态")?;
    let r = running
        .as_ref()
        .filter(|r| !r.stop.load(Ordering::Acquire))
        .ok_or("网页桥接未启动")?;
    let creds = r.auth.create_static_client(&name, &redirect_uri)?;
    push_log(&r.logs, &format!("已生成静态 OAuth 客户端: {}", creds.name));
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
            auth,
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
            5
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
        let tunnel = TunnelHandle::start(TailscaleLaunch::Local, 12345, Arc::new(|_| {}));
        let snapshot = tunnel.snapshot();
        assert_eq!(snapshot.mode, TunnelMode::Local);
        assert_eq!(snapshot.state, "local");
        assert!(snapshot.public_base_url.is_none());
    }

    #[test]
    fn status_json_contract_matches_frontend_camel_case_keys() {
        let status = Status {
            port: 12345,
            folder: r"D:\work\demo".into(),
            recent_folders: vec![r"D:\work\demo".into()],
            remember_folders: false,
            permission_level: PermissionLevel::DirectReadWrite,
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
            "allowListFiles",
            "autoStart",
            "presets",
            "tunnel",
            "tailscaleEngine",
            "mcpUrl",
            "localMcpUrl",
            "presetTasks",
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
    fn dual_endpoints_share_workspace_but_isolate_credentials_sessions_and_tasks() {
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
        let session_store = temp.0.join("app_data").join(SESSION_STORE_FILE_NAME);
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
        let wire = serde_json::to_string(&config.to_saved()).unwrap();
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
        let saved = config.to_saved();
        assert_eq!(saved.tunnel_mode, TunnelMode::Local);
        assert!(!saved.remember_folders);
        assert!(saved.auto_start);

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
    fn workspace_memory_keeps_manual_entries_and_honors_automatic_recording() {
        let (temp, _) = temp_workspace();
        let cfg_path = temp.0.join(CONFIG_FILE_NAME);
        let mut cfg = SavedWebBridgeConfig::default();
        for index in 0..=MAX_RECENT_FOLDERS {
            cfg.set_workspace(&format!(r"D:\work\project-{index}"));
        }
        assert_eq!(cfg.recent_folders.len(), MAX_RECENT_FOLDERS);
        assert!(!cfg.recent_folders.iter().any(|path| path.ends_with("-0")));

        cfg.set_workspace(r" d:\work\PROJECT-2 ");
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
        cfg.set_workspace(r"D:\work\temporary");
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
}
