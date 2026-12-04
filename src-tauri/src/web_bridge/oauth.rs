use base64::Engine;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, VecDeque},
    fs,
    path::PathBuf,
    sync::Mutex,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use tauri::Url;

use crate::mcp::server::HttpRequest;

use super::HttpReply;

pub(crate) const SCOPE_FILES: &str = "gemini.files";
pub(crate) const SCOPE_MCP: &str = "mcp";
const AUTHORIZE_TTL: Duration = Duration::from_secs(300);
const CODE_TTL: Duration = Duration::from_secs(60);
const ACCESS_TOKEN_TTL_SECS: u64 = 86_400;
const MAX_CLIENTS: usize = 100;
const MAX_PENDING_AUTH: usize = 64;
const MAX_CODES: usize = 100;
const MAX_TOKENS: usize = 256;
pub(crate) fn now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

pub(crate) fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
        .min(u64::MAX as u128) as u64
}

pub(crate) fn sha256_hex(value: &str) -> String {
    format!("{:x}", Sha256::digest(value.as_bytes()))
}

pub(crate) fn constant_time_eq(left: &str, right: &str) -> bool {
    let left = left.as_bytes();
    let right = right.as_bytes();
    let mut diff = left.len() ^ right.len();
    let width = left.len().max(right.len());
    for i in 0..width {
        diff |= usize::from(
            left.get(i).copied().unwrap_or_default() ^ right.get(i).copied().unwrap_or_default(),
        );
    }
    diff == 0
}

fn percent_decode(raw: &str, plus_as_space: bool) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' if plus_as_space => {
                out.push(b' ');
                i += 1;
            }
            b'%' if i + 2 < bytes.len() => {
                if let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2])) {
                    out.push((hi << 4) | lo);
                    i += 3;
                } else {
                    out.push(b'%');
                    i += 1;
                }
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_val(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

pub(crate) fn parse_query_string(raw: &str) -> Vec<(String, String)> {
    if raw.is_empty() {
        return Vec::new();
    }
    raw.split('&')
        .filter(|pair| !pair.is_empty())
        .map(|pair| match pair.split_once('=') {
            Some((k, v)) => (percent_decode(k, true), percent_decode(v, true)),
            None => (percent_decode(pair, true), String::new()),
        })
        .collect()
}

fn query_param<'a>(params: &'a [(String, String)], key: &str) -> Option<&'a str> {
    params
        .iter()
        .find(|(k, _)| k == key)
        .map(|(_, v)| v.as_str())
}

fn percent_encode_component(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for &b in input.as_bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            use std::fmt::Write as _;
            let _ = write!(&mut out, "%{b:02X}");
        }
    }
    out
}

fn escape_html(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(ch),
        }
    }
    out
}

pub(crate) struct RateLimiter {
    window: Duration,
    max_per_key: usize,
    max_global: usize,
    buckets: BTreeMap<String, VecDeque<Instant>>,
    global: VecDeque<Instant>,
}

impl RateLimiter {
    pub(crate) fn new(window: Duration, max_per_key: usize, max_global: usize) -> Self {
        Self {
            window,
            max_per_key,
            max_global,
            buckets: BTreeMap::new(),
            global: VecDeque::new(),
        }
    }

    fn prune(&mut self, now: Instant) {
        let cutoff = now.checked_sub(self.window).unwrap_or(now);
        while self.global.front().is_some_and(|t| *t <= cutoff) {
            self.global.pop_front();
        }
        self.buckets.retain(|_, q| {
            while q.front().is_some_and(|t| *t <= cutoff) {
                q.pop_front();
            }
            !q.is_empty()
        });
    }

    pub(crate) fn check(&mut self, key: &str) -> Result<(), u64> {
        let now = Instant::now();
        self.prune(now);
        if self.global.len() >= self.max_global {
            return Err(retry_after_secs(self.window, self.global.front().copied(), now));
        }
        if let Some(q) = self.buckets.get(key)
            && q.len() >= self.max_per_key
        {
            return Err(retry_after_secs(self.window, q.front().copied(), now));
        }
        Ok(())
    }

    pub(crate) fn record(&mut self, key: &str) -> Result<(), u64> {
        let now = Instant::now();
        self.prune(now);
        if self.buckets.len() >= 512 && !self.buckets.contains_key(key) {
            self.buckets.clear();
        }
        if self.global.len() >= self.max_global {
            return Err(retry_after_secs(self.window, self.global.front().copied(), now));
        }
        let window = self.window;
        let max_per_key = self.max_per_key;
        let q = self.buckets.entry(key.to_owned()).or_default();
        if q.len() >= max_per_key {
            return Err(retry_after_secs(window, q.front().copied(), now));
        }
        q.push_back(now);
        self.global.push_back(now);
        Ok(())
    }

    pub(crate) fn consume(&mut self, key: &str) -> Result<(), u64> {
        self.record(key)
    }
}

fn retry_after_secs(window: Duration, oldest: Option<Instant>, now: Instant) -> u64 {
    oldest
        .and_then(|t| (t + window).checked_duration_since(now))
        .map_or(60, |d| d.as_secs().max(1))
}

fn rate_key_for_request(req: &HttpRequest) -> String {
    req.unique_header("CF-Connecting-IP")
        .ok()
        .flatten()
        .or_else(|| {
            req.unique_header("X-Forwarded-For")
                .ok()
                .flatten()
                .and_then(|v| v.split(',').next())
                .map(str::trim)
        })
        .filter(|s| !s.is_empty() && s.len() <= 128)
        .unwrap_or("local")
        .to_owned()
}

fn is_loopback_host(host: &str) -> bool {
    matches!(
        host.to_ascii_lowercase().as_str(),
        "127.0.0.1" | "localhost" | "[::1]"
    )
}

pub(crate) fn valid_redirect_uri(value: &str) -> bool {
    let Ok(url) = Url::parse(value.trim()) else {
        return false;
    };
    if url.fragment().is_some() || !url.username().is_empty() || url.password().is_some() {
        return false;
    }
    match url.scheme() {
        "https" => url.host_str().is_some_and(|h| !h.is_empty()),
        "http" => url.host_str().is_some_and(is_loopback_host),
        _ => false,
    }
}

fn redirect_uri_matches(registered: &str, candidate: &str) -> bool {
    if registered == candidate {
        return true;
    }
    let (Ok(a), Ok(b)) = (Url::parse(registered), Url::parse(candidate)) else {
        return false;
    };
    if a.scheme() != "http" || b.scheme() != "http" {
        return false;
    }
    let (Some(ha), Some(hb)) = (a.host_str(), b.host_str()) else {
        return false;
    };
    is_loopback_host(ha)
        && ha.eq_ignore_ascii_case(hb)
        && a.path() == b.path()
        && a.query() == b.query()
        && b.fragment().is_none()
        && b.username().is_empty()
        && b.password().is_none()
}

fn parse_supported_scopes(raw: Option<&str>) -> Result<String, ()> {
    let trimmed = raw.unwrap_or("").trim();
    if trimmed.is_empty() {
        return Ok(SCOPE_FILES.to_owned());
    }
    let mut has_files = false;
    let mut has_mcp = false;
    for part in trimmed.split_ascii_whitespace() {
        match part {
            SCOPE_FILES => has_files = true,
            SCOPE_MCP => has_mcp = true,
            _ => return Err(()),
        }
    }
    let mut out = Vec::new();
    if has_files {
        out.push(SCOPE_FILES);
    }
    if has_mcp {
        out.push(SCOPE_MCP);
    }
    if out.is_empty() {
        Err(())
    } else {
        Ok(out.join(" "))
    }
}

fn generate_verify_code() -> String {
    const ALPHABET: &[u8] = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789";
    let mut bytes = [0u8; 6];
    let _ = getrandom::fill(&mut bytes);
    let mut chars = [b'A'; 6];
    for i in 0..6 {
        chars[i] = ALPHABET[usize::from(bytes[i]) % ALPHABET.len()];
    }
    let s = std::str::from_utf8(&chars).unwrap_or("AAAAAA");
    format!("{}-{}", &s[..3], &s[3..6])
}

fn pkce_s256(verifier: &str) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()))
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
enum AuthMethod {
    None,
    ClientSecretPost,
    ClientSecretBasic,
}

impl AuthMethod {
    fn from_str(raw: Option<&str>) -> Self {
        match raw {
            Some("none") => Self::None,
            Some("client_secret_basic") => Self::ClientSecretBasic,
            _ => Self::ClientSecretPost,
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::ClientSecretPost => "client_secret_post",
            Self::ClientSecretBasic => "client_secret_basic",
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
struct OAuthClient {
    name: String,
    client_uri: String,
    redirect_uris: Vec<String>,
    redirect_hosts: Vec<String>,
    auth_method: AuthMethod,
    secret_hash: Option<String>,
    scope: String,
    created_at_ms: u64,
    authorized_at_ms: Option<u64>,
    last_used_at_ms: Option<u64>,
    is_static: bool,
}

#[derive(Clone)]
enum PendingStatus {
    Pending,
    Approved(String),
    Denied,
}

struct PendingOAuth {
    verify_code: String,
    client_id: String,
    client_name: String,
    client_uri: String,
    redirect_uri: String,
    redirect_host: String,
    is_loopback: bool,
    state: String,
    challenge: String,
    scope: String,
    status: PendingStatus,
    created_at: Instant,
    created_at_ms: u64,
    expires_at_ms: u64,
    expires_at: Instant,
}

struct AuthCode {
    client_id: String,
    redirect_uri: String,
    challenge: String,
    scope: String,
    expires_at: Instant,
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
enum TokenKind {
    Access,
    Refresh,
}

#[derive(Clone, Serialize, Deserialize)]
struct TokenRecord {
    kind: TokenKind,
    client_id: String,
    scope: String,
    expires_at_secs: Option<u64>,
    created_at_ms: u64,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PersistedOAuthStore {
    version: u32,
    clients: BTreeMap<String, OAuthClient>,
    tokens: BTreeMap<String, TokenRecord>,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PendingOAuthPreview {
    pub(crate) req_id: String,
    pub(crate) verify_code: String,
    pub(crate) client_id: String,
    pub(crate) client_name: String,
    pub(crate) client_uri: String,
    pub(crate) redirect_host: String,
    pub(crate) redirect_uri: String,
    pub(crate) scope: String,
    pub(crate) is_loopback: bool,
    pub(crate) created_at_ms: u64,
    pub(crate) expires_at_ms: u64,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ApprovedClientSummary {
    pub(crate) id: String,
    pub(crate) name: String,
    pub(crate) client_uri: String,
    pub(crate) redirect_hosts: Vec<String>,
    pub(crate) scope: String,
    pub(crate) authorized_at_ms: u64,
    pub(crate) last_used_at_ms: Option<u64>,
    pub(crate) access_expires_at_ms: Option<u64>,
    pub(crate) has_refresh_token: bool,
    pub(crate) is_static: bool,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct StaticClientCredentials {
    pub(crate) client_id: String,
    pub(crate) client_secret: String,
    pub(crate) redirect_uri: String,
    pub(crate) name: String,
}

struct BuiltinState {
    clients: BTreeMap<String, OAuthClient>,
    pending: BTreeMap<String, PendingOAuth>,
    codes: BTreeMap<String, AuthCode>,
    tokens: BTreeMap<String, TokenRecord>,
    register_limiter: RateLimiter,
    token_req_limiter: RateLimiter,
    token_fail_limiter: RateLimiter,
    bearer_fail_limiter: RateLimiter,
}

impl BuiltinState {
    fn new() -> Self {
        Self {
            clients: BTreeMap::new(),
            pending: BTreeMap::new(),
            codes: BTreeMap::new(),
            tokens: BTreeMap::new(),
            register_limiter: RateLimiter::new(Duration::from_secs(60), 20, 20),
            token_req_limiter: RateLimiter::new(Duration::from_secs(60), 30, 60),
            token_fail_limiter: RateLimiter::new(Duration::from_secs(60), 15, 30),
            bearer_fail_limiter: RateLimiter::new(Duration::from_secs(60), 20, 60),
        }
    }

    fn prune(&mut self) {
        let now_inst = Instant::now();
        let now_secs = now_unix_secs();
        self.pending.retain(|_, p| p.expires_at > now_inst);
        self.codes.retain(|_, c| c.expires_at > now_inst);
        self.tokens
            .retain(|_, t| t.expires_at_secs.is_none_or(|exp| exp > now_secs));
    }

    fn prune_clients_if_needed(&mut self) {
        while self.clients.len() >= MAX_CLIENTS {
            let victim = self
                .clients
                .iter()
                .filter(|(_, c)| c.authorized_at_ms.is_none())
                .min_by_key(|(_, c)| c.created_at_ms)
                .map(|(id, _)| id.clone())
                .or_else(|| {
                    self.clients
                        .iter()
                        .min_by_key(|(_, c)| c.created_at_ms)
                        .map(|(id, _)| id.clone())
                });
            match victim {
                Some(id) => {
                    self.clients.remove(&id);
                }
                None => break,
            }
        }
    }

    fn mint_tokens(
        &mut self,
        client_id: &str,
        existing_refresh: Option<&str>,
        scope: &str,
    ) -> Value {
        let now_secs = now_unix_secs();
        let now_ms = now_unix_ms();
        // Keep at most 1 prior access token per client to avoid unbounded growth.
        let mut prior: Vec<(String, u64)> = self
            .tokens
            .iter()
            .filter(|(_, r)| r.kind == TokenKind::Access && r.client_id == client_id)
            .map(|(h, r)| (h.clone(), r.created_at_ms))
            .collect();
        if prior.len() > 1 {
            prior.sort_by_key(|(_, ts)| *ts);
            for (h, _) in &prior[..prior.len() - 1] {
                self.tokens.remove(h);
            }
        }
        if self.tokens.len() >= MAX_TOKENS {
            self.prune();
        }
        let access = crate::security::random_prefixed_id("gwb_at_");
        self.tokens.insert(
            sha256_hex(&access),
            TokenRecord {
                kind: TokenKind::Access,
                client_id: client_id.to_owned(),
                scope: scope.to_owned(),
                expires_at_secs: Some(now_secs.saturating_add(ACCESS_TOKEN_TTL_SECS)),
                created_at_ms: now_ms,
            },
        );
        let refresh = match existing_refresh {
            Some(rt) => rt.to_owned(),
            None => {
                let rt = crate::security::random_prefixed_id("gwb_rt_");
                self.tokens.insert(
                    sha256_hex(&rt),
                    TokenRecord {
                        kind: TokenKind::Refresh,
                        client_id: client_id.to_owned(),
                        scope: scope.to_owned(),
                        expires_at_secs: None,
                        created_at_ms: now_ms,
                    },
                );
                rt
            }
        };
        json!({
            "access_token": access,
            "token_type": "Bearer",
            "expires_in": ACCESS_TOKEN_TTL_SECS,
            "refresh_token": refresh,
            "scope": scope
        })
    }
}

pub(crate) struct BuiltinOAuth {
    state: Mutex<BuiltinState>,
    store_path: Option<PathBuf>,
}

impl BuiltinOAuth {
    #[cfg(test)]
    pub(crate) fn new() -> Self {
        Self {
            state: Mutex::new(BuiltinState::new()),
            store_path: None,
        }
    }

    pub(crate) fn load_or_new(store_path: PathBuf) -> Self {
        let mut state = BuiltinState::new();
        if let Ok(bytes) = fs::read(&store_path)
            && let Ok(loaded) = serde_json::from_slice::<PersistedOAuthStore>(&bytes)
            && loaded.version == 1
        {
            state.clients = loaded.clients;
            state.tokens = loaded.tokens;
            state.prune();
        }
        Self {
            state: Mutex::new(state),
            store_path: Some(store_path),
        }
    }

    fn persist(&self, guard: &mut BuiltinState) {
        let Some(path) = &self.store_path else {
            return;
        };
        guard.prune();
        let Some(parent) = path.parent() else {
            return;
        };
        if fs::create_dir_all(parent).is_err() {
            return;
        }
        let snapshot = PersistedOAuthStore {
            version: 1,
            clients: guard.clients.clone(),
            tokens: guard.tokens.clone(),
        };
        let Ok(bytes) = serde_json::to_vec_pretty(&snapshot) else {
            return;
        };
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("gemini-web-oauth.json");
        let tmp = parent.join(format!("{name}.tmp.{}", std::process::id()));
        if fs::write(&tmp, &bytes).is_ok() {
            let _ = fs::rename(&tmp, path);
        }
        let _ = fs::remove_file(&tmp);
    }

    pub(crate) fn metadata_url(&self, public_base: &str) -> String {
        format!("{public_base}/.well-known/oauth-protected-resource/mcp")
    }

    pub(crate) fn authenticate_bearer(
        &self,
        req: &HttpRequest,
        header: Option<&str>,
    ) -> Result<Option<String>, u64> {
        let rate_key = rate_key_for_request(req);
        let mut guard = self.state.lock().map_err(|_| 60_u64)?;
        guard.prune();
        if let Err(retry) = guard.bearer_fail_limiter.check(&rate_key) {
            return Err(retry);
        }
        let Some((scheme, token)) = header.and_then(|h| h.split_once(' ')) else {
            return Ok(None);
        };
        if !scheme.eq_ignore_ascii_case("bearer")
            || token.is_empty()
            || token.len() > 8192
            || !token.bytes().all(|b| b.is_ascii_graphic())
        {
            let _ = guard.bearer_fail_limiter.record(&rate_key);
            return Ok(None);
        }
        let hash = sha256_hex(token);
        let now_secs = now_unix_secs();
        let client_id = guard
            .tokens
            .get(&hash)
            .filter(|r| {
                r.kind == TokenKind::Access && r.expires_at_secs.is_some_and(|exp| exp > now_secs)
            })
            .map(|r| r.client_id.clone());
        let Some(client_id) = client_id else {
            let _ = guard.bearer_fail_limiter.record(&rate_key);
            return Ok(None);
        };
        let mut should_persist = false;
        let now_ms = now_unix_ms();
        if let Some(client) = guard.clients.get_mut(&client_id) {
            let prev = client.last_used_at_ms.unwrap_or(0);
            if now_ms.saturating_sub(prev) >= 60_000 {
                client.last_used_at_ms = Some(now_ms);
                should_persist = true;
            }
        }
        if should_persist {
            self.persist(&mut guard);
        }
        Ok(Some(sha256_hex(&format!("builtin\n{client_id}"))))
    }

    pub(crate) fn snapshot(
        &self,
    ) -> (Vec<PendingOAuthPreview>, Vec<ApprovedClientSummary>) {
        let Ok(mut guard) = self.state.lock() else {
            return (Vec::new(), Vec::new());
        };
        guard.prune();
        let now_secs = now_unix_secs();
        let mut pending: Vec<PendingOAuthPreview> = guard
            .pending
            .iter()
            .filter(|(_, p)| matches!(p.status, PendingStatus::Pending))
            .map(|(req_id, p)| PendingOAuthPreview {
                req_id: req_id.clone(),
                verify_code: p.verify_code.clone(),
                client_id: p.client_id.clone(),
                client_name: p.client_name.clone(),
                client_uri: p.client_uri.clone(),
                redirect_host: p.redirect_host.clone(),
                redirect_uri: p.redirect_uri.clone(),
                scope: p.scope.clone(),
                is_loopback: p.is_loopback,
                created_at_ms: p.created_at_ms,
                expires_at_ms: p.expires_at_ms,
            })
            .collect();
        pending.sort_by(|a, b| b.created_at_ms.cmp(&a.created_at_ms));

        let mut access_exp: BTreeMap<&str, u64> = BTreeMap::new();
        let mut has_refresh: BTreeMap<&str, bool> = BTreeMap::new();
        for rec in guard.tokens.values() {
            match rec.kind {
                TokenKind::Access => {
                    if let Some(exp) = rec.expires_at_secs
                        && exp > now_secs
                    {
                        let exp_ms = exp.saturating_mul(1000);
                        access_exp
                            .entry(rec.client_id.as_str())
                            .and_modify(|prev| *prev = (*prev).max(exp_ms))
                            .or_insert(exp_ms);
                    }
                }
                TokenKind::Refresh => {
                    has_refresh.insert(rec.client_id.as_str(), true);
                }
            }
        }
        let mut approved: Vec<ApprovedClientSummary> = guard
            .clients
            .iter()
            .filter_map(|(id, c)| {
                let authorized_at_ms = c.authorized_at_ms?;
                Some(ApprovedClientSummary {
                    id: id.clone(),
                    name: c.name.clone(),
                    client_uri: c.client_uri.clone(),
                    redirect_hosts: c.redirect_hosts.clone(),
                    scope: c.scope.clone(),
                    authorized_at_ms,
                    last_used_at_ms: c.last_used_at_ms,
                    access_expires_at_ms: access_exp.get(id.as_str()).copied(),
                    has_refresh_token: has_refresh.get(id.as_str()).copied().unwrap_or(false),
                    is_static: c.is_static,
                })
            })
            .collect();
        approved.sort_by(|a, b| b.authorized_at_ms.cmp(&a.authorized_at_ms));
        (pending, approved)
    }

    pub(crate) fn decide(&self, req_id: &str, approve: bool) -> Result<String, String> {
        let mut guard = self.state.lock().map_err(|_| "无法读取 OAuth 状态")?;
        guard.prune();
        let (client_id, redirect_uri, challenge, scope, name) = {
            let pending = guard
                .pending
                .get_mut(req_id)
                .filter(|p| matches!(p.status, PendingStatus::Pending))
                .ok_or("此授权请求已处理或已过期")?;
            if !approve {
                pending.status = PendingStatus::Denied;
                pending.expires_at = Instant::now() + CODE_TTL;
                return Ok(format!("已拒绝来自 {} 的 OAuth 登录", pending.client_name));
            }
            (
                pending.client_id.clone(),
                pending.redirect_uri.clone(),
                pending.challenge.clone(),
                pending.scope.clone(),
                pending.client_name.clone(),
            )
        };
        let Some(client) = guard.clients.get_mut(&client_id) else {
            guard.pending.remove(req_id);
            return Err("客户端注册信息已失效".into());
        };
        client.authorized_at_ms = Some(now_unix_ms());
        let code = crate::security::random_prefixed_id("gwb_code_");
        if guard.codes.len() >= MAX_CODES {
            guard.codes.clear();
        }
        guard.codes.insert(
            code.clone(),
            AuthCode {
                client_id,
                redirect_uri,
                challenge,
                scope,
                expires_at: Instant::now() + CODE_TTL,
            },
        );
        if let Some(pending) = guard.pending.get_mut(req_id) {
            pending.status = PendingStatus::Approved(code);
            pending.expires_at = Instant::now() + CODE_TTL;
        }
        self.persist(&mut guard);
        Ok(format!("已批准 {name} 登录"))
    }

    pub(crate) fn create_static_client(
        &self,
        name: &str,
        redirect_uri: &str,
    ) -> Result<StaticClientCredentials, String> {
        let clean_uri = redirect_uri.trim();
        if !valid_redirect_uri(clean_uri) {
            return Err("回调地址必须是有效的 HTTPS URL 或本机回环地址".into());
        }
        let parsed = Url::parse(clean_uri).map_err(|_| "回调地址格式无效")?;
        let host = parsed.host_str().unwrap_or_default().to_owned();
        let clean_name = name.trim();
        let display_name = if clean_name.is_empty() {
            host.clone()
        } else {
            clean_name.chars().take(120).collect()
        };
        let client_id = crate::security::random_prefixed_id("gwb_static_");
        let client_secret = crate::security::random_prefixed_id("gwb_sec_");
        let mut guard = self.state.lock().map_err(|_| "无法读取 OAuth 状态")?;
        guard.prune_clients_if_needed();
        guard.clients.insert(
            client_id.clone(),
            OAuthClient {
                name: display_name.clone(),
                client_uri: String::new(),
                redirect_uris: vec![clean_uri.to_owned()],
                redirect_hosts: vec![host],
                auth_method: AuthMethod::ClientSecretPost,
                secret_hash: Some(sha256_hex(&client_secret)),
                scope: SCOPE_FILES.to_owned(),
                created_at_ms: now_unix_ms(),
                authorized_at_ms: None,
                last_used_at_ms: None,
                is_static: true,
            },
        );
        self.persist(&mut guard);
        Ok(StaticClientCredentials {
            client_id,
            client_secret,
            redirect_uri: clean_uri.to_owned(),
            name: display_name,
        })
    }

    pub(crate) fn revoke_client(&self, client_id: &str) -> Result<String, String> {
        let mut guard = self.state.lock().map_err(|_| "无法读取 OAuth 状态")?;
        let Some(client) = guard.clients.remove(client_id) else {
            return Err("未找到指定客户端".into());
        };
        guard.tokens.retain(|_, r| r.client_id != client_id);
        guard.codes.retain(|_, c| c.client_id != client_id);
        guard.pending.retain(|_, p| p.client_id != client_id);
        self.persist(&mut guard);
        Ok(format!("已撤销客户端 {} 的访问权限", client.name))
    }

    pub(crate) fn revoke_all(&self) -> Result<String, String> {
        let mut guard = self.state.lock().map_err(|_| "无法读取 OAuth 状态")?;
        let clients = guard.clients.len();
        let tokens = guard.tokens.len();
        guard.clients.clear();
        guard.tokens.clear();
        guard.codes.clear();
        guard.pending.clear();
        self.persist(&mut guard);
        Ok(format!("已撤销 {clients} 个客户端和 {tokens} 个令牌"))
    }

    pub(crate) fn handle_route(
        &self,
        req: &HttpRequest,
        path: &str,
        query: &str,
        public_base: &str,
        on_new_pending: &dyn Fn(&str),
        on_log: &dyn Fn(&str),
    ) -> Option<HttpReply> {
        if req.method == "GET"
            && (path == "/.well-known/oauth-authorization-server"
                || path == "/.well-known/openid-configuration")
        {
            return Some(HttpReply::json(json!({
                "issuer": public_base,
                "authorization_endpoint": format!("{public_base}/oauth/authorize"),
                "token_endpoint": format!("{public_base}/oauth/token"),
                "registration_endpoint": format!("{public_base}/oauth/register"),
                "scopes_supported": [SCOPE_FILES, SCOPE_MCP],
                "response_types_supported": ["code"],
                "grant_types_supported": ["authorization_code", "refresh_token"],
                "code_challenge_methods_supported": ["S256"],
                "token_endpoint_auth_methods_supported": ["client_secret_post", "client_secret_basic", "none"],
                "authorization_response_iss_parameter_supported": true
            })));
        }

        if req.method == "GET"
            && (path == "/.well-known/oauth-protected-resource"
                || path == "/.well-known/oauth-protected-resource/mcp")
        {
            return Some(HttpReply::json(json!({
                "resource": format!("{public_base}/mcp"),
                "authorization_servers": [public_base],
                "scopes_supported": [SCOPE_FILES, SCOPE_MCP],
                "bearer_methods_supported": ["header"]
            })));
        }

        if path == "/oauth/register" {
            if req.method != "POST" {
                return Some(oauth_error(405, "method_not_allowed", "Method not allowed"));
            }
            return Some(self.handle_register(req, on_log));
        }

        if path == "/oauth/authorize" {
            if req.method != "GET" {
                return Some(oauth_error(405, "method_not_allowed", "Method not allowed"));
            }
            return Some(self.handle_authorize(query, on_new_pending, on_log));
        }

        if path == "/oauth/authorize/status" {
            if req.method != "GET" {
                return Some(oauth_error(405, "method_not_allowed", "Method not allowed"));
            }
            return Some(self.handle_authorize_status(query));
        }

        if path == "/oauth/authorize/complete" {
            if req.method != "GET" {
                return Some(oauth_error(405, "method_not_allowed", "Method not allowed"));
            }
            return Some(self.handle_authorize_complete(query, public_base));
        }

        if path == "/oauth/token" {
            if req.method != "POST" {
                return Some(oauth_error(405, "method_not_allowed", "Method not allowed"));
            }
            return Some(self.handle_token(req, on_log));
        }

        None
    }

    fn handle_register(&self, req: &HttpRequest, on_log: &dyn Fn(&str)) -> HttpReply {
        if req.body.len() > 65_536 {
            return HttpReply::empty("413 Content Too Large");
        }
        let rate_key = rate_key_for_request(req);
        let mut guard = match self.state.lock() {
            Ok(g) => g,
            Err(_) => return HttpReply::empty("503 Service Unavailable"),
        };
        if let Err(retry) = guard.register_limiter.consume(&rate_key) {
            return rate_limited_reply(retry, "Too many client registrations");
        }
        let meta: Value = serde_json::from_slice(&req.body).unwrap_or_else(|_| json!({}));
        let Some(raw_uris) = meta["redirect_uris"].as_array() else {
            return oauth_error(
                400,
                "invalid_redirect_uri",
                "At least one valid https or loopback redirect_uri is required",
            );
        };
        let mut redirect_uris = Vec::new();
        let mut redirect_hosts = Vec::new();
        for item in raw_uris {
            let Some(uri) = item.as_str() else {
                return oauth_error(400, "invalid_redirect_uri", "Invalid redirect_uri");
            };
            if !valid_redirect_uri(uri) {
                return oauth_error(
                    400,
                    "invalid_redirect_uri",
                    "Only https or http loopback redirect URIs are allowed",
                );
            }
            if let Ok(parsed) = Url::parse(uri)
                && let Some(host) = parsed.host_str()
            {
                let h = host.to_owned();
                if !redirect_hosts.contains(&h) {
                    redirect_hosts.push(h);
                }
            }
            redirect_uris.push(uri.to_owned());
        }
        if redirect_uris.is_empty() {
            return oauth_error(
                400,
                "invalid_redirect_uri",
                "At least one valid redirect_uri is required",
            );
        }
        let Ok(scope) = parse_supported_scopes(meta["scope"].as_str()) else {
            return oauth_error(
                400,
                "invalid_scope",
                "Supported scopes: gemini.files, mcp",
            );
        };
        let auth_method = AuthMethod::from_str(meta["token_endpoint_auth_method"].as_str());
        let client_name: String = meta["client_name"]
            .as_str()
            .unwrap_or("")
            .trim()
            .chars()
            .take(120)
            .collect();
        let client_uri: String = meta["client_uri"]
            .as_str()
            .unwrap_or("")
            .trim()
            .chars()
            .take(300)
            .collect();
        let display_name = if !client_name.is_empty() {
            client_name.clone()
        } else {
            redirect_hosts
                .first()
                .cloned()
                .unwrap_or_else(|| "MCP Client".into())
        };
        let client_id = crate::security::random_prefixed_id("gwb_client_");
        let client_secret = if auth_method == AuthMethod::None {
            None
        } else {
            Some(crate::security::random_prefixed_id("gwb_sec_"))
        };
        guard.prune_clients_if_needed();
        guard.clients.insert(
            client_id.clone(),
            OAuthClient {
                name: display_name.clone(),
                client_uri: client_uri.clone(),
                redirect_uris: redirect_uris.clone(),
                redirect_hosts: redirect_hosts.clone(),
                auth_method,
                secret_hash: client_secret.as_deref().map(sha256_hex),
                scope: scope.clone(),
                created_at_ms: now_unix_ms(),
                authorized_at_ms: None,
                last_used_at_ms: None,
                is_static: false,
            },
        );
        self.persist(&mut guard);
        on_log(&format!("OAuth 注册新客户端: {display_name}"));
        let mut out = json!({
            "client_id": client_id,
            "client_id_issued_at": now_unix_secs(),
            "client_secret_expires_at": 0,
            "redirect_uris": redirect_uris,
            "grant_types": ["authorization_code", "refresh_token"],
            "response_types": ["code"],
            "token_endpoint_auth_method": auth_method.as_str(),
            "scope": scope
        });
        if !client_name.is_empty() {
            out["client_name"] = json!(client_name);
        }
        if !client_uri.is_empty() {
            out["client_uri"] = json!(client_uri);
        }
        if let Some(secret) = client_secret {
            out["client_secret"] = json!(secret);
        }
        HttpReply::json_status("201 Created", out)
    }

    fn handle_authorize(
        &self,
        query: &str,
        on_new_pending: &dyn Fn(&str),
        on_log: &dyn Fn(&str),
    ) -> HttpReply {
        let params = parse_query_string(query);
        let client_id = query_param(&params, "client_id").unwrap_or("");
        let response_type = query_param(&params, "response_type").unwrap_or("");
        let redirect_uri = query_param(&params, "redirect_uri").unwrap_or("");
        let state = query_param(&params, "state").unwrap_or("");
        let challenge = query_param(&params, "code_challenge").unwrap_or("");
        let method = query_param(&params, "code_challenge_method").unwrap_or("");

        let mut guard = match self.state.lock() {
            Ok(g) => g,
            Err(_) => return HttpReply::empty("503 Service Unavailable"),
        };
        guard.prune();
        let Some(client) = guard.clients.get(client_id) else {
            return oauth_error(400, "invalid_client", "Unknown client_id; register first");
        };
        if response_type != "code" {
            return oauth_error(400, "unsupported_response_type", "Only code is supported");
        }
        if redirect_uri.is_empty()
            || !client
                .redirect_uris
                .iter()
                .any(|u| redirect_uri_matches(u, redirect_uri))
        {
            return oauth_error(400, "invalid_redirect_uri", "redirect_uri mismatch");
        }
        if challenge.is_empty() || method != "S256" {
            return oauth_error(
                400,
                "invalid_request",
                "PKCE with code_challenge_method=S256 is required",
            );
        }
        let requested_scope = query_param(&params, "scope").filter(|s| !s.trim().is_empty());
        let scope = match parse_supported_scopes(requested_scope.or(Some(&client.scope))) {
            Ok(s) => s,
            Err(()) => {
                return oauth_error(400, "invalid_scope", "Supported scopes: gemini.files, mcp");
            }
        };
        let client_name = client.name.clone();
        let client_uri = client.client_uri.clone();
        while guard.pending.len() >= MAX_PENDING_AUTH {
            let oldest = guard
                .pending
                .iter()
                .min_by_key(|(_, p)| p.created_at)
                .map(|(k, _)| k.clone());
            match oldest {
                Some(k) => {
                    guard.pending.remove(&k);
                }
                None => break,
            }
        }
        let parsed_redirect = match Url::parse(redirect_uri) {
            Ok(u) => u,
            Err(_) => return oauth_error(400, "invalid_redirect_uri", "Invalid redirect_uri"),
        };
        let redirect_host = parsed_redirect.host_str().unwrap_or_default().to_owned();
        let is_loopback = parsed_redirect.scheme() == "http" && is_loopback_host(&redirect_host);
        let req_id = crate::security::random_prefixed_id("oauth-req-");
        let verify_code = generate_verify_code();
        let created_at = Instant::now();
        let created_at_ms = now_unix_ms();
        let expires_at_ms = created_at_ms.saturating_add(AUTHORIZE_TTL.as_secs() * 1000);
        guard.pending.insert(
            req_id.clone(),
            PendingOAuth {
                verify_code: verify_code.clone(),
                client_id: client_id.to_owned(),
                client_name: client_name.clone(),
                client_uri: client_uri.clone(),
                redirect_uri: redirect_uri.to_owned(),
                redirect_host: redirect_host.clone(),
                is_loopback,
                state: state.to_owned(),
                challenge: challenge.to_owned(),
                scope: scope.clone(),
                status: PendingStatus::Pending,
                created_at,
                created_at_ms,
                expires_at_ms,
                expires_at: created_at + AUTHORIZE_TTL,
            },
        );
        drop(guard);
        on_log(&format!(
            "收到 OAuth 登录授权请求: {client_name} (验证码 {verify_code})"
        ));
        on_new_pending(&req_id);
        render_authorize_html(
            &req_id,
            &verify_code,
            client_id,
            &client_name,
            &client_uri,
            &redirect_host,
            redirect_uri,
            &scope,
            is_loopback,
        )
    }

    fn handle_authorize_status(&self, query: &str) -> HttpReply {
        let params = parse_query_string(query);
        let req_id = query_param(&params, "req_id").unwrap_or("");
        let mut guard = match self.state.lock() {
            Ok(g) => g,
            Err(_) => return HttpReply::empty("503 Service Unavailable"),
        };
        guard.prune();
        let status = match guard.pending.get(req_id).map(|p| &p.status) {
            Some(PendingStatus::Pending) => "pending",
            Some(PendingStatus::Approved(_)) => "approved",
            Some(PendingStatus::Denied) => "denied",
            None => "expired",
        };
        HttpReply::json(json!({ "status": status }))
    }

    fn handle_authorize_complete(&self, query: &str, public_base: &str) -> HttpReply {
        let params = parse_query_string(query);
        let req_id = query_param(&params, "req_id").unwrap_or("");
        let mut guard = match self.state.lock() {
            Ok(g) => g,
            Err(_) => return HttpReply::empty("503 Service Unavailable"),
        };
        guard.prune();
        match guard.pending.get(req_id).map(|p| &p.status) {
            None => {
                return oauth_error(
                    400,
                    "invalid_request",
                    "Authorization request expired or already completed",
                );
            }
            Some(PendingStatus::Pending) => {
                return oauth_error(
                    409,
                    "authorization_pending",
                    "Waiting for desktop confirmation in Gemini Web Bridge",
                );
            }
            Some(PendingStatus::Approved(_)) | Some(PendingStatus::Denied) => {}
        }
        let Some(done) = guard.pending.remove(req_id) else {
            return oauth_error(400, "invalid_request", "Missing authorization request");
        };
        let sep = if done.redirect_uri.contains('?') { '&' } else { '?' };
        let mut loc = format!(
            "{}{}iss={}",
            done.redirect_uri,
            sep,
            percent_encode_component(public_base)
        );
        if !done.state.is_empty() {
            loc.push_str("&state=");
            loc.push_str(&percent_encode_component(&done.state));
        }
        match done.status {
            PendingStatus::Approved(code) => {
                loc.push_str("&code=");
                loc.push_str(&percent_encode_component(&code));
            }
            PendingStatus::Denied | PendingStatus::Pending => {
                loc.push_str("&error=access_denied");
            }
        }
        HttpReply::redirect(loc)
    }

    fn handle_token(&self, req: &HttpRequest, on_log: &dyn Fn(&str)) -> HttpReply {
        if req.body.len() > 65_536 {
            return HttpReply::empty("413 Content Too Large");
        }
        let rate_key = rate_key_for_request(req);
        let Ok(body_str) = std::str::from_utf8(&req.body) else {
            return oauth_error(400, "invalid_request", "Invalid UTF-8 body");
        };
        let form = parse_query_string(body_str);
        let mut client_id = query_param(&form, "client_id").unwrap_or("").to_owned();
        let mut client_secret = query_param(&form, "client_secret").unwrap_or("").to_owned();
        if let Ok(Some(auth)) = req.unique_header("Authorization")
            && let Some(b64) = auth.strip_prefix("Basic ")
            && let Ok(decoded) = base64::engine::general_purpose::STANDARD.decode(b64.trim())
            && let Ok(creds) = String::from_utf8(decoded)
            && let Some((id, sec)) = creds.split_once(':')
        {
            if client_id.is_empty() {
                client_id = id.to_owned();
            }
            if client_secret.is_empty() {
                client_secret = sec.to_owned();
            }
        }
        let grant_type = query_param(&form, "grant_type").unwrap_or("authorization_code");

        let mut guard = match self.state.lock() {
            Ok(g) => g,
            Err(_) => return HttpReply::empty("503 Service Unavailable"),
        };
        guard.prune();
        if let Err(retry) = guard.token_fail_limiter.check(&rate_key) {
            return rate_limited_reply(retry, "Too many failed token attempts");
        }
        if let Err(retry) = guard.token_req_limiter.consume(&rate_key) {
            return rate_limited_reply(retry, "Too many token requests");
        }

        let fail_token = |guard: &mut BuiltinState, status: u16, err: &str, desc: &str| {
            on_log(&format!("OAuth 令牌校验/刷新失败 ({status}): {desc}"));
            if let Err(retry) = guard.token_fail_limiter.record(&rate_key) {
                return rate_limited_reply(retry, "Too many failed token attempts");
            }
            oauth_error(status, err, desc)
        };

        if grant_type == "refresh_token" {
            let rt = query_param(&form, "refresh_token").unwrap_or("");
            let rt_hash = if rt.is_empty() {
                String::new()
            } else {
                sha256_hex(rt)
            };
            let Some((rec_client_id, rec_scope)) = guard
                .tokens
                .get(&rt_hash)
                .filter(|r| r.kind == TokenKind::Refresh)
                .map(|r| (r.client_id.clone(), r.scope.clone()))
            else {
                return fail_token(&mut guard, 401, "invalid_grant", "Unknown refresh token");
            };
            if !client_id.is_empty() && client_id != rec_client_id {
                return fail_token(
                    &mut guard,
                    401,
                    "invalid_grant",
                    "Refresh token issued to another client",
                );
            }
            let Some((auth_method, secret_hash)) = guard
                .clients
                .get(&rec_client_id)
                .map(|c| (c.auth_method, c.secret_hash.clone()))
            else {
                return fail_token(&mut guard, 401, "invalid_client", "Unknown client");
            };
            if auth_method != AuthMethod::None {
                let ok = !client_secret.is_empty()
                    && secret_hash
                        .as_deref()
                        .is_some_and(|h| constant_time_eq(&sha256_hex(&client_secret), h));
                if !ok {
                    return fail_token(&mut guard, 401, "invalid_client", "Client secret mismatch");
                }
            }
            let effective_scope = match query_param(&form, "scope").filter(|s| !s.trim().is_empty())
            {
                Some(req_scope) => match parse_supported_scopes(Some(req_scope)) {
                    Ok(parsed)
                        if parsed
                            .split_ascii_whitespace()
                            .all(|s| rec_scope.split_ascii_whitespace().any(|g| g == s)) =>
                    {
                        parsed
                    }
                    _ => {
                        return oauth_error(
                            400,
                            "invalid_scope",
                            "Requested scope exceeds granted scope",
                        );
                    }
                },
                None => rec_scope,
            };
            let payload = if auth_method == AuthMethod::None {
                guard.tokens.remove(&rt_hash);
                guard.mint_tokens(&rec_client_id, None, &effective_scope)
            } else {
                guard.mint_tokens(&rec_client_id, Some(rt), &effective_scope)
            };
            self.persist(&mut guard);
            on_log("已刷新 OAuth 访问令牌");
            return HttpReply::json(payload);
        }

        if grant_type != "authorization_code" {
            return oauth_error(400, "unsupported_grant_type", "Unsupported grant_type");
        }

        let code = query_param(&form, "code").unwrap_or("");
        let rec = if code.is_empty() {
            None
        } else {
            guard.codes.remove(code)
        };
        let Some(rec) = rec.filter(|c| c.expires_at > Instant::now()) else {
            return fail_token(&mut guard, 401, "invalid_grant", "Unknown or expired code");
        };
        if client_id.is_empty() || client_id != rec.client_id {
            return fail_token(
                &mut guard,
                401,
                "invalid_grant",
                "client_id missing or mismatch",
            );
        }
        let redirect_uri = query_param(&form, "redirect_uri").unwrap_or("");
        if redirect_uri.is_empty() || redirect_uri != rec.redirect_uri {
            return fail_token(
                &mut guard,
                401,
                "invalid_grant",
                "redirect_uri missing or mismatch",
            );
        }
        let verifier = query_param(&form, "code_verifier").unwrap_or("");
        let pkce_ok = !verifier.is_empty()
            && verifier.len() <= 256
            && constant_time_eq(&pkce_s256(verifier), &rec.challenge);
        let Some((auth_method, secret_hash, client_name)) = guard
            .clients
            .get(&rec.client_id)
            .map(|c| (c.auth_method, c.secret_hash.clone(), c.name.clone()))
        else {
            return fail_token(&mut guard, 401, "invalid_client", "Unknown client");
        };
        let secret_ok = if auth_method == AuthMethod::None {
            true
        } else {
            !client_secret.is_empty()
                && secret_hash
                    .as_deref()
                    .is_some_and(|h| constant_time_eq(&sha256_hex(&client_secret), h))
        };
        if !pkce_ok || !secret_ok {
            return fail_token(
                &mut guard,
                401,
                "invalid_client",
                "PKCE verifier or client secret mismatch",
            );
        }
        let payload = guard.mint_tokens(&rec.client_id, None, &rec.scope);
        self.persist(&mut guard);
        drop(guard);
        on_log(&format!("已为客户端 {client_name} 签发 OAuth 令牌"));
        HttpReply::json(payload)
    }
}

fn oauth_error(status_code: u16, error: &str, description: &str) -> HttpReply {
    let status = match status_code {
        401 => "401 Unauthorized",
        405 => "405 Method Not Allowed",
        409 => "409 Conflict",
        _ => "400 Bad Request",
    };
    HttpReply::json_status(
        status,
        json!({ "error": error, "error_description": description }),
    )
}

fn rate_limited_reply(retry_after: u64, description: &str) -> HttpReply {
    let mut reply = HttpReply::json_status(
        "429 Too Many Requests",
        json!({ "error": "rate_limited", "error_description": description }),
    );
    reply.retry_after = Some(retry_after);
    reply
}

#[allow(clippy::too_many_arguments)]
fn render_authorize_html(
    req_id: &str,
    verify_code: &str,
    client_id: &str,
    client_name: &str,
    client_uri: &str,
    redirect_host: &str,
    redirect_uri: &str,
    scope: &str,
    is_loopback: bool,
) -> HttpReply {
    let mut nonce_bytes = [0u8; 16];
    let _ = getrandom::fill(&mut nonce_bytes);
    let nonce = base64::engine::general_purpose::STANDARD.encode(nonce_bytes);
    let client_uri_row = if client_uri.is_empty() {
        String::new()
    } else {
        format!(
            "<div><strong>Client URI:</strong> <code>{}</code></div>",
            escape_html(client_uri)
        )
    };
    let loopback_warn = if is_loopback {
        "<div class=\"warn\"><strong>Localhost callback:</strong> This client redirects to a local loopback address. Only approve if you started this authorization yourself.</div>"
    } else {
        ""
    };
    let html = format!(
        r#"<!DOCTYPE html><html lang="zh-CN"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1"><title>授权 Gemini Web Bridge</title>
<style>body{{font-family:system-ui,-apple-system,"Segoe UI",sans-serif;background:#f5f5f7;color:#1d1d1f;display:flex;align-items:center;justify-content:center;min-height:100vh;margin:0;padding:16px}}
.box{{max-width:480px;width:100%;background:#fff;border:1px solid rgba(29,29,31,.12);border-radius:16px;padding:24px;box-sizing:border-box;box-shadow:0 16px 40px rgba(0,0,0,.08)}}
h1{{font-size:18px;margin:0 0 10px}}p{{font-size:13px;color:#6e6e73;line-height:1.5;margin:0 0 12px}}code{{color:#0071e3;word-break:break-all;font-family:ui-monospace,Consolas,monospace}}
.meta{{background:#f5f5f7;border-radius:10px;padding:12px;margin:0 0 14px;font-size:12px;color:#3a3a3c;word-break:break-all}}
.meta div+div{{margin-top:6px}}.warn{{background:#fff5df;border:1px solid rgba(255,149,0,.35);color:#8a5200;border-radius:10px;padding:10px 12px;font-size:12px;margin:0 0 14px;line-height:1.45}}
.wait{{background:rgba(0,113,227,.06);border:1px solid rgba(0,113,227,.22);border-radius:12px;padding:16px;text-align:center}}
.wait-title{{font-size:14px;font-weight:650;margin-bottom:6px}}
.code{{display:inline-block;font-family:ui-monospace,Consolas,monospace;font-size:26px;font-weight:750;letter-spacing:.16em;color:#0071e3;background:#fff;border:1px solid rgba(0,113,227,.3);border-radius:10px;padding:8px 18px;margin:8px 0}}
.status{{font-size:12px;color:#3a3a3c;margin-top:6px}}</style></head>
<body><div class="box">
<h1>授权访问 Gemini Web Bridge</h1>
<p><strong>{name}</strong> 正在请求访问你本地批准的工作区文件，请核对以下信息并在电脑端弹窗确认：</p>
<div class="meta">
<div><strong>客户端：</strong> <code>{name}</code></div>
<div><strong>Client ID：</strong> <code>{cid}</code></div>
{client_uri_row}
<div><strong>申请权限：</strong> <code>{scope}</code></div>
<div><strong>回调域名：</strong> <code>{rhost}</code></div>
<div><strong>回调地址：</strong> <code>{ruri}</code></div>
</div>
{loopback_warn}
<div class="wait">
<div class="wait-title">请在电脑端 Gemini Web Bridge 窗口确认</div>
<p style="margin:0 0 4px">核对下方 6 位验证码一致后点击「批准登录」：</p>
<div class="code">{vcode}</div>
<div class="status" id="authStatus" data-req-id="{req_id}">正在等待桌面端确认…</div>
<noscript><p style="margin-top:10px">确认后请<a href="/oauth/authorize/complete?req_id={req_id_q}">点击此处继续</a>。</p></noscript>
</div>
<script nonce="{nonce}">
(function(){{
  var el = document.getElementById('authStatus');
  if (!el) return;
  var reqId = el.getAttribute('data-req-id') || '';
  var timer = setInterval(function(){{
    fetch('/oauth/authorize/status?req_id=' + encodeURIComponent(reqId), {{ cache: 'no-store' }})
      .then(function(r){{ return r.json(); }})
      .then(function(d){{
        if (!d || d.status === 'pending') return;
        clearInterval(timer);
        if (d.status === 'approved' || d.status === 'denied') {{
          el.textContent = d.status === 'approved' ? '已批准，正在返回客户端…' : '已拒绝，正在返回客户端…';
          window.location.replace('/oauth/authorize/complete?req_id=' + encodeURIComponent(reqId));
        }} else {{
          el.textContent = '授权请求已过期，请从 Gemini 重新发起连接。';
        }}
      }})
      .catch(function(){{}});
  }}, 1200);
}})();
</script>
</div></body></html>"#,
        name = escape_html(client_name),
        cid = escape_html(client_id),
        client_uri_row = client_uri_row,
        scope = escape_html(scope),
        rhost = escape_html(redirect_host),
        ruri = escape_html(redirect_uri),
        loopback_warn = loopback_warn,
        vcode = escape_html(verify_code),
        req_id = escape_html(req_id),
        req_id_q = percent_encode_component(req_id),
        nonce = escape_html(&nonce),
    );
    HttpReply::html(html, nonce)
}
