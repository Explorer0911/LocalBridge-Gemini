use serde::Serialize;
use std::sync::{Mutex, atomic::AtomicBool};

use crate::{
    credentials::{CredentialStore, SecretString, WindowsCredentialStore},
    mcp::server::HttpRequest,
};

use super::{Gateway, HttpReply, LIMIT, dispatch_rpc, oauth::constant_time_eq};

const AI_STUDIO_ORIGIN: &str = "https://aistudio.google.com";
const SUPERASSISTANT_CHROME_ORIGIN: &str = "chrome-extension://kngiafgkdnlkgmefdafaibkibegkcaef";
const CAPABILITY_PATH: &str = "/mcp/";
const TOKEN_ID: &str = "ai-studio-loopback";
pub(super) const HEADERS: &[&str] = &[
    "content-type",
    "authorization",
    "mcp-session-id",
    "mcp-protocol-version",
    "accept",
    "last-event-id",
    "cache-control",
];

pub(super) struct Access {
    secret: SecretString,
    extension_origin: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Connection {
    url: String,
    authenticated_url: String,
    token: String,
}

impl Access {
    #[cfg(test)]
    pub(super) fn for_test(secret: &str, extension_origin: &str) -> Self {
        Self {
            secret: SecretString::new(secret).unwrap(),
            extension_origin: Some(extension_origin.to_owned()),
        }
    }

    pub(super) fn load(extension_origin: Option<String>) -> Result<Self, String> {
        let error = |err| format!("无法读写本机访问口令：{err}");
        let store = WindowsCredentialStore::for_credential_id(TOKEN_ID).map_err(error)?;
        let secret = match store.read_runtime_api_key().map_err(error)? {
            Some(secret) => secret,
            None => {
                let token = crate::security::random_hex(32).map_err(|_| "无法生成本机访问口令")?;
                let secret = SecretString::new(token).map_err(error)?;
                store.save_runtime_api_key(&secret).map_err(error)?;
                secret
            }
        };
        Ok(Self {
            secret,
            extension_origin,
        })
    }

    pub(super) fn connection(&self, port: u16) -> Connection {
        let url = format!("http://127.0.0.1:{port}/mcp");
        let token = self.secret.expose_secret().to_owned();
        Connection {
            authenticated_url: format!("{url}/{token}"),
            token,
            url,
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn handle(
        &self,
        req: &HttpRequest,
        path: &str,
        query: &str,
        gateway: &Mutex<Gateway>,
        on_new_ticket: &dyn Fn(&str),
        on_log: &dyn Fn(&str),
        stopping: &AtomicBool,
    ) -> HttpReply {
        let token = self.secret.expose_secret();
        let authenticated_path = path
            .strip_prefix(CAPABILITY_PATH)
            .is_some_and(|candidate| constant_time_eq(candidate, token));
        if (!authenticated_path && path != "/mcp") || !query.is_empty() {
            return HttpReply::empty("404 Not Found");
        }
        let origin = match req.unique_header("Origin") {
            Ok(None) => None,
            Ok(Some(origin))
                if matches!(origin, AI_STUDIO_ORIGIN | SUPERASSISTANT_CHROME_ORIGIN)
                    || self.extension_origin.as_deref() == Some(origin) =>
            {
                Some(origin)
            }
            Ok(Some(origin)) => {
                let label = origin_log_label(origin);
                on_log(&format!(
                    "本机 CORS 拒绝（403）：Origin {label} 不在允许列表"
                ));
                return HttpReply::empty("403 Forbidden");
            }
            Err(()) => {
                on_log("本机 CORS 拒绝（403）：出现多个 Origin 请求头");
                return HttpReply::empty("403 Forbidden");
            }
        };
        let with_cors = |mut reply: HttpReply| {
            reply.cors_origin = origin.map(str::to_owned);
            reply
        };
        if req.method == "OPTIONS" {
            let method = req.unique_header("Access-Control-Request-Method");
            let headers = req.unique_header("Access-Control-Request-Headers");
            let valid_method = matches!(method, Ok(Some("POST" | "DELETE" | "GET")));
            let valid_headers = match headers {
                Ok(None) => true,
                Ok(Some(list)) => list
                    .split(',')
                    .all(|h| HEADERS.contains(&h.trim().to_ascii_lowercase().as_str())),
                Err(()) => false,
            };
            let private_network = match req.unique_header("Access-Control-Request-Private-Network")
            {
                Ok(Some("true")) => true,
                Ok(None) => false,
                _ => return HttpReply::empty("400 Bad Request"),
            };
            if origin.is_none() || !valid_method || !valid_headers {
                let method = preflight_log_label(method);
                let headers = preflight_log_label(headers);
                let origin = origin.unwrap_or("缺失");
                on_log(&format!(
                    "本机 CORS 预检拒绝（403）：Origin={origin}，Access-Control-Request-Method={method}，Access-Control-Request-Headers={headers}"
                ));
                return HttpReply::empty("403 Forbidden");
            }
            let mut reply = HttpReply::empty("204 No Content");
            reply.private_network = private_network;
            return with_cors(reply);
        }
        let Ok(authorization) = req.unique_header("Authorization") else {
            return with_cors(HttpReply::empty("400 Bad Request"));
        };
        let bearer_valid = authorization
            .and_then(|value| value.strip_prefix("Bearer "))
            .is_some_and(|candidate| constant_time_eq(candidate, token));
        if !authenticated_path && !bearer_valid {
            return with_cors(HttpReply {
                auth: Some("Bearer".to_owned()),
                ..HttpReply::empty("401 Unauthorized")
            });
        }
        if req.body.len() > LIMIT * 8 {
            return with_cors(HttpReply::empty("413 Content Too Large"));
        }
        with_cors(dispatch_rpc(
            req,
            gateway,
            "ai-studio-loopback",
            on_new_ticket,
            on_log,
            stopping,
        ))
    }
}

fn origin_log_label(value: &str) -> &str {
    if value == "null"
        || validate_extension_origin(Some(value))
            .is_ok_and(|origin| origin.as_deref() == Some(value))
        || (value.len() <= 128
            && tauri::Url::parse(value)
                .is_ok_and(|url| url.origin().ascii_serialization() == value))
    {
        value
    } else {
        "无效值"
    }
}

fn preflight_log_label(value: Result<Option<&str>, ()>) -> String {
    match value {
        Ok(Some(value)) => value
            .split(',')
            .take(8)
            .map(|part| {
                let name = part.trim();
                if !name.is_empty()
                    && name.len() <= 40
                    && name
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
                {
                    name
                } else {
                    "无效值"
                }
            })
            .collect::<Vec<_>>()
            .join(", "),
        Ok(None) => "缺失".into(),
        Err(()) => "重复".into(),
    }
}

pub(super) fn validate_extension_origin(value: Option<&str>) -> Result<Option<String>, String> {
    let Some(value) = value.map(str::trim).filter(|value| !value.is_empty()) else {
        return Ok(None);
    };
    let chrome = value
        .strip_prefix("chrome-extension://")
        .is_some_and(|id| id.len() == 32 && id.bytes().all(|ch| (b'a'..=b'p').contains(&ch)));
    let firefox = value.strip_prefix("moz-extension://").is_some_and(|id| {
        id.len() == 36
            && id.bytes().enumerate().all(|(index, ch)| {
                if matches!(index, 8 | 13 | 18 | 23) {
                    ch == b'-'
                } else {
                    ch.is_ascii_hexdigit() && !ch.is_ascii_uppercase()
                }
            })
    });
    if !chrome && !firefox {
        return Err("请输入完整的浏览器扩展 Origin，末尾无需斜杠或路径".into());
    }
    Ok(Some(value.to_owned()))
}
