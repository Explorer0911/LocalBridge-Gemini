use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, VecDeque},
    fs,
    io::Read,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{Arc, Mutex, atomic::{AtomicBool, Ordering}},
    thread,
    time::{Duration, Instant},
};

use crate::{
    filesystem::service::{FilesystemError, FilesystemService},
    mcp::server::HttpRequest,
};

use super::{
    HttpReply,
    oauth::{now_unix_ms, sha256_hex},
    tasks::PresetTasks,
};

pub(crate) const LIMIT: usize = 256 * 1024;
pub(crate) const TTL: Duration = Duration::from_secs(600);
pub(crate) const SESSION_TTL_MS: u64 = 7 * 24 * 60 * 60 * 1000;
const SESSION_TOUCH_PERSIST_MS: u64 = 60_000;
const MAX_SESSION_ID_LEN: usize = 256;
pub(crate) const PUBLIC_PATH: &str = "/mcp";
const MAX_SESSIONS: usize = 128;
const MAX_LIST_RESULTS: usize = 150;
const MAX_READ_LINES: usize = 400;
const MAX_BATCH_READ_FILES: usize = 20;
const MAX_BATCH_READ_BYTES: usize = 64 * 1024;
const MAX_OUTLINE_ENTRIES: usize = 200;
const MAX_BATCH_EDITS: usize = 50;
const MAX_PRESETS: usize = 32;
const PRESET_TIMEOUT: Duration = Duration::from_secs(60);
const MAX_PRESET_OUTPUT_BYTES: usize = 16 * 1024;
const GIT_TIMEOUT: Duration = Duration::from_secs(15);
const MAX_GIT_OUTPUT_BYTES: usize = 24 * 1024;
const MAX_FIND_RESULTS: usize = 200;
const MAX_SEARCH_BYTES: usize = 32 * 1024;
const MAX_UNDO_RECORDS: usize = 30;
const MAX_UNDO_BYTES: usize = 16 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub(crate) enum PermissionLevel {
    Approval,
    #[default]
    AutoRead,
    DirectReadWrite,
}

const ALLOWED_EXTENSIONS: &[&str] = &[
    "txt", "md", "csv", "json", "toml", "yaml", "yml", "xml", "html", "htm", "css", "scss", "js",
    "jsx", "mjs", "cjs", "ts", "tsx", "py", "rs", "go", "java", "kt", "c", "cc", "cpp", "h",
    "hpp", "cs", "sql", "sh", "ps1", "bat", "cmd", "ini", "cfg", "f", "f90", "vue", "svelte",
];

pub(super) const IGNORED_TREE_DIRS: &[&str] = &[
    ".git",
    "node_modules",
    "target",
    "dist",
    "build",
    "__pycache__",
    ".venv",
    "venv",
    ".next",
    ".nuxt",
];

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Preview {
    pub(crate) id: String,
    pub(crate) action: &'static str,
    pub(crate) path: String,
    pub(crate) before: Option<String>,
    pub(crate) after: Option<String>,
    pub(crate) created_at_ms: u64,
    pub(crate) expires_at_ms: u64,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct FileChangeRecord {
    pub(crate) id: String,
    pub(crate) action: &'static str,
    pub(crate) path: String,
    pub(crate) before: Option<String>,
    pub(crate) after: String,
    pub(crate) after_sha256: String,
    pub(crate) created_at_ms: u64,
    pub(crate) reverted: bool,
}

pub(crate) struct Ticket {
    owner: String,
    issued: Instant,
    pub(crate) preview: Preview,
    sha: Option<String>,
    pub(crate) result: Option<Value>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Session {
    owner: String,
    last_used_ms: u64,
    version: String,
}

#[derive(Default, Serialize, Deserialize)]
struct PersistedSessions {
    sessions: BTreeMap<String, Session>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PresetCommand {
    pub(crate) name: String,
    pub(crate) command: String,
    #[serde(default)]
    pub(crate) args: Vec<String>,
    #[serde(default)]
    pub(crate) description: String,
}

pub(crate) fn validate_presets(raw: Vec<PresetCommand>) -> Result<Vec<PresetCommand>, String> {
    if raw.len() > MAX_PRESETS {
        return Err(format!("最多配置 {MAX_PRESETS} 条预设命令"));
    }
    let mut cleaned = Vec::with_capacity(raw.len());
    let mut seen = Vec::with_capacity(raw.len());
    for item in raw {
        let name = item.name.trim().to_owned();
        if name.is_empty()
            || name.len() > 64
            || !name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | ':'))
        {
            return Err("预设名称仅支持 1-64 位字母、数字及 - _ . :".into());
        }
        let lower = name.to_ascii_lowercase();
        if seen.contains(&lower) {
            return Err(format!("预设名称重复: {name}"));
        }
        seen.push(lower);

        let command = item.command.trim().to_owned();
        if command.is_empty()
            || command.len() > 260
            || command.chars().any(|c| c.is_control())
            || command.contains('&')
            || command.contains('|')
            || command.contains(';')
            || command.contains('>')
            || command.contains('<')
        {
            return Err(format!("预设 {name} 的可执行程序名不合法"));
        }

        if item.args.len() > 32 {
            return Err(format!("预设 {name} 的参数数量超过上限（32）"));
        }
        let mut args = Vec::with_capacity(item.args.len());
        for arg in item.args {
            if arg.len() > 512 || arg.chars().any(|c| c == '\0' || c == '\r' || c == '\n') {
                return Err(format!("预设 {name} 包含非法参数"));
            }
            args.push(arg);
        }

        let description: String = item
            .description
            .trim()
            .chars()
            .filter(|c| !c.is_control())
            .take(200)
            .collect();
        cleaned.push(PresetCommand {
            name,
            command,
            args,
            description,
        });
    }
    Ok(cleaned)
}

pub(crate) struct Gateway {
    pub(crate) fs: FilesystemService,
    pub(crate) permission: PermissionLevel,
    pub(crate) allow_list_files: bool,
    workspace_root: Option<PathBuf>,
    workspace_cancelled: Arc<AtomicBool>,
    preset_slot: Arc<Mutex<()>>,
    pub(super) preset_tasks: PresetTasks,
    pub(crate) presets: Vec<PresetCommand>,
    sessions: BTreeMap<String, Session>,
    session_store: Option<PathBuf>,
    pub(crate) tickets: BTreeMap<String, Ticket>,
    pub(crate) changes: VecDeque<FileChangeRecord>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FileArgs {
    path: String,
    #[serde(default)]
    content: Option<String>,
    #[serde(default)]
    expected_sha256: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ListArgs {
    #[serde(default)]
    path: Option<String>,
    #[serde(default)]
    max_depth: Option<u32>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReadArgs {
    path: String,
    #[serde(default)]
    start_line: Option<usize>,
    #[serde(default)]
    end_line: Option<usize>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReadFilesArgs {
    #[serde(default)]
    paths: Option<Vec<String>>,
    #[serde(default)]
    ranges: Option<Vec<ReadArgs>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OutlineArgs {
    path: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RunPresetArgs {
    name: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SearchArgs {
    query: String,
    #[serde(default)]
    path: Option<String>,
    #[serde(default)]
    file_pattern: Option<String>,
    #[serde(default)]
    case_insensitive: Option<bool>,
    #[serde(default)]
    context_lines: Option<usize>,
    #[serde(default)]
    files_only: Option<bool>,
    #[serde(default)]
    max_results: Option<usize>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FindArgs {
    pattern: String,
    #[serde(default)]
    path: Option<String>,
    #[serde(default)]
    max_results: Option<usize>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DeleteArgs {
    path: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MoveArgs {
    from: String,
    to: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct GitDiffArgs {
    #[serde(default)]
    path: Option<String>,
    #[serde(default)]
    staged: Option<bool>,
    #[serde(default)]
    stat_only: Option<bool>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct GitLogArgs {
    #[serde(default)]
    limit: Option<usize>,
    #[serde(default)]
    path: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WriteArgs {
    path: String,
    content: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EditOp {
    new_text: String,
    #[serde(default)]
    old_text: Option<String>,
    #[serde(default)]
    start_line: Option<usize>,
    #[serde(default)]
    end_line: Option<usize>,
    #[serde(default)]
    insert_after_line: Option<usize>,
    #[serde(default)]
    replace_all: Option<bool>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EditArgs {
    path: String,
    #[serde(default)]
    new_text: Option<String>,
    #[serde(default)]
    old_text: Option<String>,
    #[serde(default)]
    start_line: Option<usize>,
    #[serde(default)]
    end_line: Option<usize>,
    #[serde(default)]
    insert_after_line: Option<usize>,
    #[serde(default)]
    replace_all: Option<bool>,
    #[serde(default)]
    edits: Option<Vec<EditOp>>,
}

pub(crate) fn is_secret_path(rel_path: &str) -> bool {
    let lower = rel_path.trim().replace('\\', "/").to_ascii_lowercase();
    let segments: Vec<&str> = lower.split('/').filter(|s| !s.is_empty()).collect();
    for seg in &segments {
        if matches!(
            *seg,
            ".git" | ".ssh" | ".aws" | ".gnupg" | ".kube" | ".docker" | ".npmrc" | ".netrc" | ".pypirc"
        ) {
            return true;
        }
    }
    let Some(file) = segments.last().copied() else {
        return false;
    };
    if (file == ".env" || file.starts_with(".env."))
        && !matches!(file, ".env.example" | ".env.sample" | ".env.template")
    {
        return true;
    }
    if matches!(
        file,
        "id_rsa"
            | "id_ed25519"
            | "id_ecdsa"
            | "id_dsa"
            | "credentials.json"
            | "secrets.json"
            | "secret.json"
            | ".htpasswd"
            | "npmrc"
            | ".npmrc"
            | ".netrc"
    ) {
        return true;
    }
    if (file.starts_with("service-account") || file.contains("service_account"))
        && file.ends_with(".json")
    {
        return true;
    }
    if let Some(ext) = Path::new(file).extension().and_then(|s| s.to_str())
        && matches!(
            ext,
            "pem" | "key" | "p12" | "pfx" | "jks" | "keystore" | "kdbx" | "ppk"
        )
    {
        return true;
    }
    false
}

pub(super) fn has_valid_segments(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 400
        && name.split('/').all(|part| {
            !part.starts_with(['.', ' '])
                && !part.ends_with(['.', ' '])
                && !part.is_empty()
                && part
                    .chars()
                    .all(|c| c.is_alphanumeric() || " ._+-".contains(c))
        })
}

pub(crate) fn valid_path(name: &str) -> bool {
    has_valid_segments(name)
        && !is_secret_path(name)
        && Path::new(name)
            .extension()
            .and_then(|s| s.to_str())
            .is_some_and(|s| {
                let lower = s.to_ascii_lowercase();
                ALLOWED_EXTENSIONS.contains(&lower.as_str())
            })
}

pub(super) fn valid_dir_arg(raw: Option<&str>) -> Option<&str> {
    let trimmed = raw.unwrap_or("").trim();
    if trimmed.is_empty() || trimmed == "." {
        return Some(".");
    }
    if has_valid_segments(trimmed) && !is_secret_path(trimmed) {
        Some(trimmed)
    } else {
        None
    }
}

pub(crate) fn valid_text(value: &str) -> bool {
    value.len() <= LIMIT
        && !value
            .chars()
            .any(|c| c.is_control() && !matches!(c, '\r' | '\n' | '\t'))
}

fn tool_result(value: Value, error: bool) -> Value {
    json!({"content":[{"type":"text","text":value.to_string()}],"isError":error})
}

fn tool_error(message: &str) -> Value {
    tool_result(json!({"error":message}), true)
}

fn ensure_parent_dirs(fs: &FilesystemService, rel_path: &str) -> Result<(), FilesystemError> {
    let segments: Vec<&str> = rel_path.split('/').collect();
    if segments.len() <= 1 {
        return Ok(());
    }
    let mut prefix = String::new();
    for seg in &segments[..segments.len() - 1] {
        if !prefix.is_empty() {
            prefix.push('/');
        }
        prefix.push_str(seg);
        match fs.create_directory(&prefix) {
            Ok(_) | Err(FilesystemError::AlreadyExists) => {}
            Err(err) => return Err(err),
        }
    }
    Ok(())
}

fn tools(permission: PermissionLevel, allow_list_files: bool, presets: &[PresetCommand], has_tasks: bool) -> Value {
    let path = json!({"type":"string","description":"Relative path under the approved workspace, using /."});
    let mut list = Vec::new();
    if allow_list_files {
        list.push(json!({
            "name": "list_workspace_files",
            "description": "List relative file and directory names in the approved workspace (names and sizes only; never file contents, secret files, or ignored build folders).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "Optional relative directory path under workspace root (omit for root)." },
                    "max_depth": { "type": "integer", "minimum": 1, "maximum": 4, "description": "Directory traversal depth from 1 to 4 (default 2)." }
                },
                "additionalProperties": false
            },
            "annotations": { "readOnlyHint": true, "openWorldHint": false }
        }));
    }

    let read_files_tool = json!({
        "name": "read_files",
        "description": "Batch-read multiple non-secret UTF-8 workspace files or line ranges in one call (up to 20 items, 64 KiB cumulative output). Provide paths or ranges.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "paths": { "type": "array", "items": { "type": "string" }, "maxItems": MAX_BATCH_READ_FILES },
                "ranges": {
                    "type": "array",
                    "maxItems": MAX_BATCH_READ_FILES,
                    "items": {
                        "type": "object",
                        "properties": {
                            "path": path,
                            "start_line": { "type": "integer", "minimum": 1 },
                            "end_line": { "type": "integer", "minimum": 1 }
                        },
                        "required": ["path"],
                        "additionalProperties": false
                    }
                }
            },
            "additionalProperties": false
        },
        "annotations": { "readOnlyHint": true, "openWorldHint": false }
    });
    let file_outline_tool = json!({
        "name": "file_outline",
        "description": "Extract structural symbols (functions, classes, structs, traits, impls, Markdown headings, top-level JSON/TOML keys) with 1-based line numbers.",
        "inputSchema": {
            "type": "object",
            "properties": { "path": path },
            "required": ["path"],
            "additionalProperties": false
        },
        "annotations": { "readOnlyHint": true, "openWorldHint": false }
    });
    let search_files_tool = json!({
        "name": "search_files",
        "description": "Search text across non-secret UTF-8 workspace files. Supports glob file_pattern (e.g. '*.rs'), context_lines (0..5), and files_only.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "query": { "type": "string" },
                "path": { "type": "string" },
                "file_pattern": { "type": "string" },
                "case_insensitive": { "type": "boolean" },
                "context_lines": { "type": "integer", "minimum": 0, "maximum": 5 },
                "files_only": { "type": "boolean" },
                "max_results": { "type": "integer", "minimum": 1, "maximum": 100 }
            },
            "required": ["query"],
            "additionalProperties": false
        },
        "annotations": { "readOnlyHint": true, "openWorldHint": false }
    });
    let find_files_tool = json!({
        "name": "find_files",
        "description": "Find non-secret workspace files matching a glob pattern (e.g. '*.tsx', '*test*').",
        "inputSchema": {
            "type": "object",
            "properties": {
                "pattern": { "type": "string" },
                "path": { "type": "string" },
                "max_results": { "type": "integer", "minimum": 1, "maximum": MAX_FIND_RESULTS }
            },
            "required": ["pattern"],
            "additionalProperties": false
        },
        "annotations": { "readOnlyHint": true, "openWorldHint": false }
    });
    let git_status_tool = json!({
        "name": "git_status",
        "description": "Read-only git status (--short --branch) in the approved workspace root.",
        "inputSchema": { "type": "object", "properties": {}, "additionalProperties": false },
        "annotations": { "readOnlyHint": true, "openWorldHint": false }
    });
    let git_diff_tool = json!({
        "name": "git_diff",
        "description": "Read-only git diff in the approved workspace root (excludes lockfiles unless path is specified; output capped at 24 KiB).",
        "inputSchema": {
            "type": "object",
            "properties": {
                "path": { "type": "string" },
                "staged": { "type": "boolean" },
                "stat_only": { "type": "boolean" }
            },
            "additionalProperties": false
        },
        "annotations": { "readOnlyHint": true, "openWorldHint": false }
    });
    let git_log_tool = json!({
        "name": "git_log",
        "description": "Read-only compact git commit history (up to 50 commits) in the approved workspace root.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "limit": { "type": "integer", "minimum": 1, "maximum": 50 },
                "path": { "type": "string" }
            },
            "additionalProperties": false
        },
        "annotations": { "readOnlyHint": true, "openWorldHint": false }
    });

    match permission {
        PermissionLevel::Approval => {
            list.push(json!({"name":"request_file_read","description":"Request local approval to share a UTF-8 text file (up to 256 KiB). Receive a request_id; check it later with check_file_request. Use the returned SHA-256 when requesting replacement.","inputSchema":{"type":"object","properties":{"path":path},"required":["path"],"additionalProperties":false},"annotations":{"readOnlyHint":true,"openWorldHint":false}}));
            list.push(json!({"name":"request_file_create","description":"Propose a NEW UTF-8 file (up to 256 KiB), shown for local approval. Does not overwrite files. Receive a request_id and check it later with check_file_request.","inputSchema":{"type":"object","properties":{"path":path,"content":{"type":"string"}},"required":["path","content"],"additionalProperties":false},"annotations":{"readOnlyHint":false,"destructiveHint":false,"openWorldHint":false}}));
            list.push(json!({"name":"request_file_replace","description":"Propose replacement content for a previously read UTF-8 file (up to 256 KiB). Send the expected SHA-256 from that read. Wait for local approval and use check_file_request.","inputSchema":{"type":"object","properties":{"path":path,"content":{"type":"string"},"expected_sha256":{"type":"string","minLength":64,"maxLength":64}},"required":["path","content","expected_sha256"],"additionalProperties":false},"annotations":{"readOnlyHint":false,"destructiveHint":true,"openWorldHint":false}}));
            list.push(json!({"name":"check_file_request","description":"Check the status of a previous request. If pending, ask the user to approve in GeminiWebBridge; do not repeatedly poll.","inputSchema":{"type":"object","properties":{"request_id":{"type":"string"}},"required":["request_id"],"additionalProperties":false},"annotations":{"readOnlyHint":true,"openWorldHint":false}}));
        }
        PermissionLevel::AutoRead => {
            list.push(json!({"name":"read_file","description":"Directly read a non-secret UTF-8 text file in the workspace (up to 256 KiB, optional start_line/end_line 1-based slice). Returns numbered lines and file SHA-256.","inputSchema":{"type":"object","properties":{"path":path,"start_line":{"type":"integer","minimum":1},"end_line":{"type":"integer","minimum":1}},"required":["path"],"additionalProperties":false},"annotations":{"readOnlyHint":true,"openWorldHint":false}}));
            list.push(read_files_tool);
            list.push(file_outline_tool);
            list.push(search_files_tool);
            list.push(find_files_tool);
            list.push(git_status_tool);
            list.push(git_diff_tool);
            list.push(git_log_tool);
            list.push(json!({"name":"request_file_create","description":"Propose a NEW UTF-8 file (up to 256 KiB), shown for local approval. Does not overwrite files. Receive a request_id and check it later with check_file_request.","inputSchema":{"type":"object","properties":{"path":path,"content":{"type":"string"}},"required":["path","content"],"additionalProperties":false},"annotations":{"readOnlyHint":false,"destructiveHint":false,"openWorldHint":false}}));
            list.push(json!({"name":"request_file_replace","description":"Propose replacement content for a previously read UTF-8 file (up to 256 KiB). Send the expected SHA-256 from that read. Wait for local approval and use check_file_request.","inputSchema":{"type":"object","properties":{"path":path,"content":{"type":"string"},"expected_sha256":{"type":"string","minLength":64,"maxLength":64}},"required":["path","content","expected_sha256"],"additionalProperties":false},"annotations":{"readOnlyHint":false,"destructiveHint":true,"openWorldHint":false}}));
            list.push(json!({"name":"check_file_request","description":"Check the status of a previous write/create request. If pending, ask the user to approve in GeminiWebBridge; do not repeatedly poll.","inputSchema":{"type":"object","properties":{"request_id":{"type":"string"}},"required":["request_id"],"additionalProperties":false},"annotations":{"readOnlyHint":true,"openWorldHint":false}}));
        }
        PermissionLevel::DirectReadWrite => {
            list.push(json!({"name":"read_file","description":"Directly read a non-secret UTF-8 text file in the workspace (up to 256 KiB, optional start_line/end_line 1-based slice). Returns numbered lines and file SHA-256.","inputSchema":{"type":"object","properties":{"path":path,"start_line":{"type":"integer","minimum":1},"end_line":{"type":"integer","minimum":1}},"required":["path"],"additionalProperties":false},"annotations":{"readOnlyHint":true,"openWorldHint":false}}));
            list.push(read_files_tool);
            list.push(file_outline_tool);
            list.push(search_files_tool);
            list.push(find_files_tool);
            list.push(git_status_tool);
            list.push(git_diff_tool);
            list.push(git_log_tool);
            list.push(json!({"name":"write_file","description":"Create or overwrite a non-secret UTF-8 text file (up to 256 KiB) inside the workspace. Automatically creates missing subdirectories and records an Undo snapshot locally.","inputSchema":{"type":"object","properties":{"path":path,"content":{"type":"string"}},"required":["path","content"],"additionalProperties":false},"annotations":{"readOnlyHint":false,"destructiveHint":true,"openWorldHint":false}}));
            list.push(json!({
                "name": "edit_file",
                "description": "Edit an existing non-secret UTF-8 text file inside the workspace. Supports single edits (old_text->new_text, 1-based start_line..end_line, or insert_after_line) or atomic batch edits via edits: [...] (pure line-range batches apply bottom-up and reject overlaps). Records one local Undo snapshot.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "path": path,
                        "old_text": { "type": "string" },
                        "new_text": { "type": "string" },
                        "start_line": { "type": "integer", "minimum": 1 },
                        "end_line": { "type": "integer", "minimum": 1 },
                        "insert_after_line": { "type": "integer", "minimum": 0 },
                        "replace_all": { "type": "boolean" },
                        "edits": {
                            "type": "array",
                            "maxItems": MAX_BATCH_EDITS,
                            "items": {
                                "type": "object",
                                "properties": {
                                    "old_text": { "type": "string" },
                                    "new_text": { "type": "string" },
                                    "start_line": { "type": "integer", "minimum": 1 },
                                    "end_line": { "type": "integer", "minimum": 1 },
                                    "insert_after_line": { "type": "integer", "minimum": 0 },
                                    "replace_all": { "type": "boolean" }
                                },
                                "required": ["new_text"],
                                "additionalProperties": false
                            }
                        }
                    },
                    "required": ["path"],
                    "additionalProperties": false
                },
                "annotations": { "readOnlyHint": false, "destructiveHint": true, "openWorldHint": false }
            }));
            list.push(json!({
                "name": "delete_file",
                "description": "Delete a non-secret UTF-8 text file (up to 256 KiB) inside the workspace and record a local Undo snapshot so it can be restored in 1 click.",
                "inputSchema": {
                    "type": "object",
                    "properties": { "path": path },
                    "required": ["path"],
                    "additionalProperties": false
                },
                "annotations": { "readOnlyHint": false, "destructiveHint": true, "openWorldHint": false }
            }));
            list.push(json!({
                "name": "move_file",
                "description": "Move or rename a non-secret UTF-8 text file (up to 256 KiB) inside the workspace without overwriting existing files. Records local Undo snapshots.",
                "inputSchema": {
                    "type": "object",
                    "properties": { "from": path, "to": path },
                    "required": ["from", "to"],
                    "additionalProperties": false
                },
                "annotations": { "readOnlyHint": false, "destructiveHint": true, "openWorldHint": false }
            }));
        }
    }

    if !presets.is_empty() {
        let names: Vec<&str> = presets.iter().map(|p| p.name.as_str()).collect();
        let summary: Vec<String> = presets
            .iter()
            .map(|p| {
                if p.description.is_empty() {
                    p.name.clone()
                } else {
                    format!("{} ({})", p.name, p.description)
                }
            })
            .collect();
        list.push(json!({
            "name": "run_preset",
            "description": format!(
                "Run a human-allowlisted preset command in the workspace root (no shell, 60s timeout, ANSI-stripped output). Available: {}",
                summary.join(", ")
            ),
            "inputSchema": {
                "type": "object",
                "properties": {
                    "name": { "type": "string", "enum": names }
                },
                "required": ["name"],
                "additionalProperties": false
            },
            "annotations": { "readOnlyHint": false, "openWorldHint": false }
        }));
    }

    super::tasks::add_tools(&mut list, presets, has_tasks);
    json!({ "tools": list })
}

fn rpc_error(id: &Value, code: i64, message: &str) -> HttpReply {
    HttpReply::json(json!({"jsonrpc":"2.0","id":id,"error":{"code":code,"message":message}}))
}

fn rpc_ok(id: &Value, result: Value) -> HttpReply {
    HttpReply::json(json!({"jsonrpc":"2.0","id":id,"result":result}))
}

fn normalize_protocol_version(raw: Option<&str>) -> &'static str {
    match raw {
        Some("2024-11-05") => "2024-11-05",
        Some("2025-03-26") => "2025-03-26",
        Some("2025-06-18") => "2025-06-18",
        _ => "2025-11-25",
    }
}

fn load_persisted_sessions(path: &Path) -> BTreeMap<String, Session> {
    let Ok(bytes) = fs::read(path) else {
        return BTreeMap::new();
    };
    let Ok(parsed) = serde_json::from_slice::<PersistedSessions>(&bytes) else {
        return BTreeMap::new();
    };
    let now = now_unix_ms();
    let mut sessions: BTreeMap<String, Session> = parsed
        .sessions
        .into_iter()
        .filter(|(hash, s)| {
            hash.len() == 64
                && hash.bytes().all(|b| b.is_ascii_hexdigit())
                && !s.owner.is_empty()
                && now.saturating_sub(s.last_used_ms) < SESSION_TTL_MS
        })
        .collect();
    while sessions.len() > MAX_SESSIONS {
        let oldest = sessions
            .iter()
            .min_by_key(|(_, s)| s.last_used_ms)
            .map(|(k, _)| k.clone());
        match oldest {
            Some(k) => {
                sessions.remove(&k);
            }
            None => break,
        }
    }
    sessions
}

fn glob_match(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.to_ascii_lowercase().chars().collect();
    let t: Vec<char> = text.to_ascii_lowercase().chars().collect();
    let (mut pi, mut ti) = (0usize, 0usize);
    let (mut star_p, mut star_t) = (None, 0usize);
    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star_p = Some(pi);
            pi += 1;
            star_t = ti;
        } else if let Some(sp) = star_p {
            pi = sp + 1;
            star_t += 1;
            ti = star_t;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

fn matches_file_pattern(pattern: &str, rel_path: &str) -> bool {
    let pat = pattern.trim().replace('\\', "/");
    if pat.is_empty() {
        return true;
    }
    let file_name = rel_path.rsplit('/').next().unwrap_or(rel_path);
    if pat.contains('/') {
        glob_match(&pat, rel_path)
    } else {
        glob_match(&pat, file_name) || glob_match(&pat, rel_path)
    }
}

fn strip_ansi(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\x1b' && chars.peek() == Some(&'[') {
            chars.next();
            for nc in chars.by_ref() {
                if ('@'..='~').contains(&nc) {
                    break;
                }
            }
            continue;
        }
        out.push(c);
    }
    out
}

fn clip_output(raw: String, max_bytes: usize) -> (String, bool) {
    if raw.len() <= max_bytes {
        return (raw, false);
    }
    let head_budget = max_bytes / 2;
    let tail_budget = max_bytes - head_budget;
    let mut head_end = 0;
    for (idx, ch) in raw.char_indices() {
        if idx + ch.len_utf8() > head_budget {
            break;
        }
        head_end = idx + ch.len_utf8();
    }
    let tail_target = raw.len().saturating_sub(tail_budget);
    let mut tail_start = raw.len();
    for (idx, _) in raw.char_indices() {
        if idx >= tail_target {
            tail_start = idx;
            break;
        }
    }
    let omitted = tail_start.saturating_sub(head_end);
    (
        format!(
            "{}\n... [truncated {omitted} bytes] ...\n{}",
            &raw[..head_end],
            &raw[tail_start..]
        ),
        true,
    )
}

pub(super) fn outline_entries(path: &str, text: &str) -> (Vec<Value>, bool) {
    fn symbol_kind(ext: &str, raw: &str, trimmed: &str) -> Option<&'static str> {
        match ext {
            "md" => {
                let hashes = trimmed.bytes().take_while(|&b| b == b'#').count();
                (1..=6).contains(&hashes)
                    .then_some("heading")
                    .filter(|_| trimmed.as_bytes().get(hashes) == Some(&b' '))
            }
            "toml" => {
                if trimmed.starts_with('[') && trimmed.ends_with(']') {
                    Some("section")
                } else if !raw.starts_with([' ', '\t']) && !trimmed.starts_with('#') && trimmed.contains('=') {
                    Some("key")
                } else {
                    None
                }
            }
            "rs" => {
                let s = trimmed
                    .strip_prefix("pub(crate) ")
                    .or_else(|| trimmed.strip_prefix("pub(super) "))
                    .or_else(|| trimmed.strip_prefix("pub "))
                    .unwrap_or(trimmed);
                let s = s.strip_prefix("async ").unwrap_or(s);
                let s = s.strip_prefix("unsafe ").unwrap_or(s);
                if s.starts_with("fn ") {
                    Some("fn")
                } else if s.starts_with("struct ") {
                    Some("struct")
                } else if s.starts_with("enum ") {
                    Some("enum")
                } else if s.starts_with("trait ") {
                    Some("trait")
                } else if s.starts_with("impl") && s[4..].starts_with([' ', '<']) {
                    Some("impl")
                } else if s.starts_with("mod ") {
                    Some("mod")
                } else if s.starts_with("type ") {
                    Some("type")
                } else if s.starts_with("const ") {
                    Some("const")
                } else {
                    None
                }
            }
            "py" => {
                if trimmed.starts_with("def ") || trimmed.starts_with("async def ") {
                    Some("def")
                } else if trimmed.starts_with("class ") {
                    Some("class")
                } else {
                    None
                }
            }
            "go" => {
                if trimmed.starts_with("func ") {
                    Some("func")
                } else if trimmed.starts_with("type ") {
                    Some("type")
                } else {
                    None
                }
            }
            "js" | "jsx" | "mjs" | "cjs" | "ts" | "tsx" | "vue" | "svelte" => {
                let s = trimmed.strip_prefix("export default ")
                    .or_else(|| trimmed.strip_prefix("export "))
                    .unwrap_or(trimmed);
                let s = s.strip_prefix("async ").unwrap_or(s);
                if s.starts_with("function ") {
                    Some("function")
                } else if s.starts_with("class ") {
                    Some("class")
                } else if s.starts_with("interface ") {
                    Some("interface")
                } else if s.starts_with("type ") {
                    Some("type")
                } else if s.starts_with("enum ") {
                    Some("enum")
                } else if trimmed.starts_with("export const ") || trimmed.starts_with("export let ") {
                    Some("export")
                } else {
                    None
                }
            }
            "java" | "kt" | "cs" | "c" | "cc" | "cpp" | "h" | "hpp" => {
                for (kw, kind) in [
                    ("class ", "class"),
                    ("struct ", "struct"),
                    ("interface ", "interface"),
                    ("enum ", "enum"),
                    ("namespace ", "namespace"),
                    ("fun ", "fn"),
                ] {
                    if trimmed.starts_with(kw) || trimmed.contains(&format!(" {kw}")) {
                        return Some(kind);
                    }
                }
                None
            }
            _ => None,
        }
    }

    let ext = Path::new(path)
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let mut entries = Vec::new();
    let mut truncated = false;

    if ext == "json" {
        let mut depth = 0i32;
        for (idx, line) in text.lines().enumerate() {
            let trimmed = line.trim();
            if depth == 1 && trimmed.starts_with('"') && trimmed.contains("\":") {
                if let Some(key) = trimmed.strip_prefix('"').and_then(|s| s.split('"').next()) {
                    entries.push(json!({ "line": idx + 1, "kind": "key", "text": key }));
                    if entries.len() >= MAX_OUTLINE_ENTRIES {
                        truncated = true;
                        break;
                    }
                }
            }
            for ch in trimmed.chars() {
                if ch == '{' {
                    depth += 1;
                } else if ch == '}' {
                    depth -= 1;
                }
            }
        }
    } else {
        for (idx, line) in text.lines().enumerate() {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            if let Some(kind) = symbol_kind(&ext, line, trimmed) {
                let preview: String = trimmed.chars().take(160).collect();
                entries.push(json!({ "line": idx + 1, "kind": kind, "text": preview }));
                if entries.len() >= MAX_OUTLINE_ENTRIES {
                    truncated = true;
                    break;
                }
            }
        }
    }
    (entries, truncated)
}

pub(super) type OutputObserver = Arc<dyn Fn(bool, &[u8]) + Send + Sync>;

fn read_bounded<R: Read>(mut reader: R, limit: usize, observer: Option<OutputObserver>, stderr: bool) -> (Vec<u8>, bool) {
    let mut truncated = false;
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    while let Ok(n) = reader.read(&mut chunk) {
        if n == 0 {
            break;
        }
        if let Some(observer) = &observer { observer(stderr, &chunk[..n]); }
        let take = (limit - buf.len()).min(n);
        buf.extend_from_slice(&chunk[..take]);
        truncated |= take < n;
    }
    (buf, truncated)
}

impl Gateway {
    #[cfg(test)]
    pub(crate) fn new(
        fs: FilesystemService,
        permission: PermissionLevel,
        allow_list_files: bool,
    ) -> Self {
        Self::with_session_store(fs, permission, allow_list_files, None)
    }

    pub(crate) fn with_session_store(
        fs: FilesystemService,
        permission: PermissionLevel,
        allow_list_files: bool,
        session_store: Option<PathBuf>,
    ) -> Self {
        let sessions = session_store
            .as_deref()
            .map(load_persisted_sessions)
            .unwrap_or_default();
        Self {
            fs,
            permission,
            allow_list_files,
            workspace_root: None,
            workspace_cancelled: Arc::new(AtomicBool::new(false)),
            preset_slot: Arc::new(Mutex::new(())),
            preset_tasks: PresetTasks::default(),
            presets: Vec::new(),
            sessions,
            session_store,
            tickets: BTreeMap::new(),
            changes: VecDeque::new(),
        }
    }

    pub(super) fn context_workspace(&self) -> Option<super::context::Workspace> {
        Some(super::context::Workspace {
            fs: self.fs.clone(),
            root: self.workspace_root.clone()?,
            preset_names: self.presets.iter().map(|preset| preset.name.clone()).collect(),
            cancelled: Arc::clone(&self.workspace_cancelled),
            bridge_stopped: None,
        })
    }

    pub(crate) fn set_workspace_root(&mut self, root: PathBuf) {
        self.workspace_root = Some(root);
    }

    pub(crate) fn set_presets(&mut self, presets: Vec<PresetCommand>) {
        self.presets = presets;
    }

    fn persist_sessions(&self) {
        let Some(path) = self.session_store.as_deref() else {
            return;
        };
        let Some(parent) = path.parent() else {
            return;
        };
        if fs::create_dir_all(parent).is_err() {
            return;
        }
        let payload = PersistedSessions {
            sessions: self.sessions.clone(),
        };
        let Ok(bytes) = serde_json::to_vec_pretty(&payload) else {
            return;
        };
        let file_name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("gemini-web-sessions.json");
        let tmp = parent.join(format!("{file_name}.tmp.{}", std::process::id()));
        if fs::write(&tmp, &bytes).is_ok() {
            let _ = fs::rename(&tmp, path);
        }
        let _ = fs::remove_file(&tmp);
    }

    fn evict_oldest_session_if_full(&mut self) {
        while self.sessions.len() >= MAX_SESSIONS {
            let oldest = self
                .sessions
                .iter()
                .min_by_key(|(_, s)| s.last_used_ms)
                .map(|(k, _)| k.clone());
            match oldest {
                Some(k) => {
                    self.sessions.remove(&k);
                }
                None => break,
            }
        }
    }

    pub(crate) fn set_permission(&mut self, permission: PermissionLevel) {
        self.permission = permission;
    }

    pub(super) fn stop_tasks(&self) {
        self.workspace_cancelled.store(true, Ordering::Release);
        self.preset_tasks.cancel_active_workspace();
    }

    pub(crate) fn set_workspace(&mut self, fs: FilesystemService) {
        self.workspace_cancelled.store(true, Ordering::Release);
        self.preset_tasks.cancel_and_clear();
        self.workspace_cancelled = Arc::new(AtomicBool::new(false));
        self.fs = fs;
        self.tickets.clear();
        self.changes.clear();
    }

    pub(crate) fn expire(&mut self) {
        let now = now_unix_ms();
        let before = self.sessions.len();
        self.sessions
            .retain(|_, s| now.saturating_sub(s.last_used_ms) < SESSION_TTL_MS);
        if self.sessions.len() != before {
            self.persist_sessions();
        }
        self.tickets.retain(|_, t| t.issued.elapsed() < TTL);
    }

    fn record_change(
        &mut self,
        action: &'static str,
        path: &str,
        before: Option<String>,
        after: String,
    ) {
        let after_sha256 = sha256_hex(&after);
        self.changes.push_front(FileChangeRecord {
            id: crate::security::random_prefixed_id("gb-chg-"),
            action,
            path: path.to_owned(),
            before,
            after,
            after_sha256,
            created_at_ms: now_unix_ms(),
            reverted: false,
        });
        while self.changes.len() > MAX_UNDO_RECORDS {
            self.changes.pop_back();
        }
        loop {
            let total: usize = self
                .changes
                .iter()
                .map(|c| c.before.as_ref().map_or(0, String::len) + c.after.len())
                .sum();
            if total <= MAX_UNDO_BYTES || self.changes.len() <= 1 {
                break;
            }
            self.changes.pop_back();
        }
    }

    pub(crate) fn revert_change(&mut self, id: &str) -> Result<String, String> {
        let idx = self
            .changes
            .iter()
            .position(|c| c.id == id)
            .ok_or("未找到该变更记录")?;
        if self.changes[idx].reverted {
            return Err("该变更已撤销".into());
        }
        let action = self.changes[idx].action;
        let path = self.changes[idx].path.clone();
        let after_sha256 = self.changes[idx].after_sha256.clone();
        let before = self.changes[idx].before.clone();

        let res = match (action, before) {
            ("delete", Some(prev)) => {
                if ensure_parent_dirs(&self.fs, &path).is_err() {
                    Err(FilesystemError::Io)
                } else {
                    self.fs.create_file_for_edit(&path, prev.as_bytes())
                }
            }
            (_, Some(prev)) => self
                .fs
                .replace_file_if_sha256(&path, &after_sha256, prev.as_bytes()),
            (_, None) => self.fs.delete_file_if_sha256(&path, &after_sha256),
        };
        match res {
            Ok(()) => {
                self.changes[idx].reverted = true;
                Ok(format!("已撤销对 {path} 的修改"))
            }
            Err(FilesystemError::FileChanged) => {
                Err(format!("{path} 在修改后又被其他操作改动，无法安全撤销"))
            }
            Err(_) => Err(format!("无法撤销 {path} 的修改")),
        }
    }

    fn read_utf8_text(&self, path: &str) -> Option<String> {
        self.fs
            .read_bytes_bounded(path, LIMIT)
            .ok()
            .and_then(|bytes| String::from_utf8(bytes).ok())
            .filter(|s| valid_text(s))
    }

    fn list_files(&self, args: &Value) -> Value {
        if !self.allow_list_files {
            return tool_error("Workspace file listing is disabled");
        }
        let Ok(parsed) = serde_json::from_value::<ListArgs>(if args.is_null() {
            json!({})
        } else {
            args.clone()
        }) else {
            return tool_error("Invalid list_workspace_files arguments");
        };
        let Some(dir) = valid_dir_arg(parsed.path.as_deref()) else {
            return tool_error("Invalid or restricted relative directory path");
        };
        let max_depth = parsed.max_depth.unwrap_or(2).clamp(1, 4);
        let Ok(listed) = self.fs.list(dir, true, max_depth, 4000) else {
            return tool_error("Directory is unavailable");
        };
        let mut items = Vec::new();
        let mut truncated = listed.truncated;
        for entry in listed.entries {
            let rel = entry.path.trim_start_matches("./");
            if rel.is_empty() {
                continue;
            }
            let skip = rel.split('/').any(|seg| {
                seg.starts_with('.')
                    || IGNORED_TREE_DIRS
                        .iter()
                        .any(|ignored| seg.eq_ignore_ascii_case(ignored))
            });
            if skip || is_secret_path(rel) {
                continue;
            }
            if entry.kind == "directory" {
                if !has_valid_segments(rel) {
                    continue;
                }
                items.push(json!({ "path": format!("{rel}/"), "kind": "dir" }));
            } else if entry.kind == "file" {
                if !valid_path(rel) {
                    continue;
                }
                items.push(json!({ "path": rel, "kind": "file", "bytes": entry.size }));
            }
            if items.len() >= MAX_LIST_RESULTS {
                truncated = true;
                break;
            }
        }
        tool_result(
            json!({
                "root": if dir == "." { "" } else { dir },
                "entries": items,
                "truncated": truncated
            }),
            false,
        )
    }

    fn read_file_direct(&self, args: &Value, on_log: &dyn Fn(&str)) -> Value {
        let Ok(parsed) = serde_json::from_value::<ReadArgs>(args.clone()) else {
            return tool_error("Invalid read_file arguments");
        };
        if !valid_path(&parsed.path) {
            return tool_error("Path is restricted or unsupported");
        }
        let Some(text) = self.read_utf8_text(&parsed.path) else {
            return tool_error("File is unavailable, binary, or exceeds 256 KiB");
        };
        let sha256 = sha256_hex(&text);
        let lines: Vec<&str> = text.lines().collect();
        let total_lines = lines.len();
        let start = parsed.start_line.unwrap_or(1).max(1);
        let end = parsed
            .end_line
            .unwrap_or_else(|| start.saturating_add(MAX_READ_LINES - 1))
            .min(start.saturating_add(MAX_READ_LINES - 1));
        let mut numbered = String::new();
        let mut last_line = start.saturating_sub(1);
        if start <= total_lines {
            let slice_end = end.min(total_lines);
            for (offset, line) in lines[start - 1..slice_end].iter().enumerate() {
                let ln = start + offset;
                if !numbered.is_empty() {
                    numbered.push('\n');
                }
                use std::fmt::Write as _;
                let _ = write!(&mut numbered, "{ln}|{line}");
                last_line = ln;
            }
        }
        let truncated = last_line < total_lines;
        let next_start_line = truncated.then_some(last_line + 1);
        on_log(&format!("直接读取文件: {}", parsed.path));
        tool_result(
            json!({
                "path": parsed.path,
                "sha256": sha256,
                "total_lines": total_lines,
                "start_line": start,
                "end_line": last_line,
                "truncated": truncated,
                "next_start_line": next_start_line,
                "content": numbered
            }),
            false,
        )
    }

    fn read_files_direct(&self, args: &Value, on_log: &dyn Fn(&str)) -> Value {
        let Ok(parsed) = serde_json::from_value::<ReadFilesArgs>(args.clone()) else {
            return tool_error("Invalid read_files arguments");
        };
        let specs: Vec<ReadArgs> = match (parsed.paths, parsed.ranges) {
            (Some(paths), None) => paths
                .into_iter()
                .map(|path| ReadArgs { path, start_line: None, end_line: None })
                .collect(),
            (None, Some(ranges)) => ranges,
            _ => return tool_error("Provide either paths or ranges"),
        };
        if specs.is_empty() || specs.len() > MAX_BATCH_READ_FILES {
            return tool_error("read_files accepts 1..=20 items");
        }
        let mut results = Vec::with_capacity(specs.len());
        let mut total_bytes = 0usize;
        let mut batch_truncated = false;
        for spec in specs {
            if !valid_path(&spec.path) {
                results.push(json!({ "path": spec.path, "error": "Path is restricted or unsupported" }));
                continue;
            }
            let Some(text) = self.read_utf8_text(&spec.path) else {
                results.push(json!({ "path": spec.path, "error": "File is unavailable, binary, or exceeds 256 KiB" }));
                continue;
            };
            let sha256 = sha256_hex(&text);
            let lines: Vec<&str> = text.lines().collect();
            let total_lines = lines.len();
            let start = spec.start_line.unwrap_or(1).max(1);
            let end = spec
                .end_line
                .unwrap_or_else(|| start.saturating_add(MAX_READ_LINES - 1))
                .min(start.saturating_add(MAX_READ_LINES - 1));
            let mut numbered = String::new();
            let mut last_line = start.saturating_sub(1);
            let mut hit_budget = false;
            if start <= total_lines {
                let slice_end = end.min(total_lines);
                for (offset, line) in lines[start - 1..slice_end].iter().enumerate() {
                    let ln = start + offset;
                    let add_len = line.len() + 12;
                    if total_bytes + add_len > MAX_BATCH_READ_BYTES && !numbered.is_empty() {
                        hit_budget = true;
                        batch_truncated = true;
                        break;
                    }
                    if !numbered.is_empty() {
                        numbered.push('\n');
                    }
                    use std::fmt::Write as _;
                    let _ = write!(&mut numbered, "{ln}|{line}");
                    total_bytes += add_len;
                    last_line = ln;
                }
            }
            let truncated = last_line < total_lines;
            results.push(json!({
                "path": spec.path,
                "sha256": sha256,
                "total_lines": total_lines,
                "start_line": start,
                "end_line": last_line,
                "truncated": truncated,
                "next_start_line": truncated.then_some(last_line + 1),
                "content": numbered
            }));
            if hit_budget {
                break;
            }
        }
        on_log(&format!("批量读取 {} 个文件", results.len()));
        tool_result(json!({ "files": results, "truncated": batch_truncated }), false)
    }

    fn file_outline_direct(&self, args: &Value, on_log: &dyn Fn(&str)) -> Value {
        let Ok(parsed) = serde_json::from_value::<OutlineArgs>(args.clone()) else {
            return tool_error("Invalid file_outline arguments");
        };
        if !valid_path(&parsed.path) {
            return tool_error("Path is restricted or unsupported");
        }
        let Some(text) = self.read_utf8_text(&parsed.path) else {
            return tool_error("File is unavailable, binary, or exceeds 256 KiB");
        };
        let total_lines = text.lines().count();
        let (entries, truncated) = outline_entries(&parsed.path, &text);
        on_log(&format!("提取文件大纲: {} ({} 项)", parsed.path, entries.len()));
        tool_result(
            json!({
                "path": parsed.path,
                "total_lines": total_lines,
                "entries": entries,
                "truncated": truncated
            }),
            false,
        )
    }

    fn search_files_direct(&self, args: &Value, on_log: &dyn Fn(&str)) -> Value {
        let Ok(parsed) = serde_json::from_value::<SearchArgs>(args.clone()) else {
            return tool_error("Invalid search_files arguments");
        };
        if parsed.query.is_empty() || parsed.query.len() > 256 {
            return tool_error("Query must be 1..=256 characters");
        }
        let Some(dir) = valid_dir_arg(parsed.path.as_deref()) else {
            return tool_error("Invalid or restricted directory path");
        };
        let Ok(listed) = self.fs.list(dir, true, 6, 4000) else {
            return tool_error("Directory is unavailable");
        };
        let ci = parsed.case_insensitive.unwrap_or(false);
        let needle = if ci {
            parsed.query.to_ascii_lowercase()
        } else {
            parsed.query.clone()
        };
        let file_pattern = parsed.file_pattern.as_deref().unwrap_or("").trim();
        let context_lines = parsed.context_lines.unwrap_or(0).min(5);
        let files_only = parsed.files_only.unwrap_or(false);
        let max_results = parsed.max_results.unwrap_or(50).clamp(1, 100);
        let mut matches = Vec::new();
        let mut total_bytes = 0usize;
        let mut truncated = false;

        'outer: for entry in listed.entries {
            if entry.kind != "file" || entry.size > LIMIT as u64 {
                continue;
            }
            let rel = entry.path.trim_start_matches("./");
            let skip = rel.split('/').any(|seg| {
                seg.starts_with('.')
                    || IGNORED_TREE_DIRS
                        .iter()
                        .any(|ignored| seg.eq_ignore_ascii_case(ignored))
            });
            if skip || !valid_path(rel) || !matches_file_pattern(file_pattern, rel) {
                continue;
            }
            let Some(text) = self.read_utf8_text(rel) else {
                continue;
            };
            let lines: Vec<&str> = text.lines().collect();
            for (idx, line) in lines.iter().enumerate() {
                let hit = if ci {
                    line.to_ascii_lowercase().contains(&needle)
                } else {
                    line.contains(&needle)
                };
                if hit {
                    if files_only {
                        total_bytes += rel.len() + 16;
                        if total_bytes > MAX_SEARCH_BYTES || matches.len() >= max_results {
                            truncated = true;
                            break 'outer;
                        }
                        matches.push(json!({ "path": rel, "first_line": idx + 1 }));
                        break;
                    }
                    let preview: String = line.chars().take(240).collect();
                    total_bytes += rel.len() + preview.len() + 32;
                    let mut item = json!({
                        "path": rel,
                        "line": idx + 1,
                        "text": preview
                    });
                    if context_lines > 0 {
                        let before_start = idx.saturating_sub(context_lines);
                        let before: Vec<String> = lines[before_start..idx]
                            .iter()
                            .map(|l| l.chars().take(240).collect())
                            .collect();
                        let after_end = (idx + 1 + context_lines).min(lines.len());
                        let after: Vec<String> = lines[idx + 1..after_end]
                            .iter()
                            .map(|l| l.chars().take(240).collect())
                            .collect();
                        total_bytes += before.iter().map(String::len).sum::<usize>()
                            + after.iter().map(String::len).sum::<usize>();
                        item["before"] = json!(before);
                        item["after"] = json!(after);
                    }
                    if total_bytes > MAX_SEARCH_BYTES || matches.len() >= max_results {
                        truncated = true;
                        break 'outer;
                    }
                    matches.push(item);
                }
            }
        }
        on_log(&format!("搜索文件: {} ({} 条匹配)", parsed.query, matches.len()));
        tool_result(
            json!({
                "query": parsed.query,
                "files_only": files_only,
                "matches": matches,
                "truncated": truncated
            }),
            false,
        )
    }

    fn find_files_direct(&self, args: &Value, on_log: &dyn Fn(&str)) -> Value {
        let Ok(parsed) = serde_json::from_value::<FindArgs>(args.clone()) else {
            return tool_error("Invalid find_files arguments");
        };
        let pattern = parsed.pattern.trim();
        if pattern.is_empty() || pattern.len() > 256 {
            return tool_error("Pattern must be 1..=256 characters");
        }
        let Some(dir) = valid_dir_arg(parsed.path.as_deref()) else {
            return tool_error("Invalid or restricted directory path");
        };
        let Ok(listed) = self.fs.list(dir, true, 8, 4000) else {
            return tool_error("Directory is unavailable");
        };
        let max_results = parsed.max_results.unwrap_or(100).clamp(1, MAX_FIND_RESULTS);
        let mut files = Vec::new();
        let mut truncated = listed.truncated;
        for entry in listed.entries {
            if entry.kind != "file" {
                continue;
            }
            let rel = entry.path.trim_start_matches("./");
            let skip = rel.split('/').any(|seg| {
                seg.starts_with('.')
                    || IGNORED_TREE_DIRS
                        .iter()
                        .any(|ignored| seg.eq_ignore_ascii_case(ignored))
            });
            if skip || !valid_path(rel) || !matches_file_pattern(pattern, rel) {
                continue;
            }
            files.push(json!({ "path": rel, "bytes": entry.size }));
            if files.len() >= max_results {
                truncated = true;
                break;
            }
        }
        on_log(&format!("查找文件: {pattern} ({} 个)", files.len()));
        tool_result(
            json!({ "pattern": pattern, "files": files, "truncated": truncated }),
            false,
        )
    }

    fn write_file_direct(&mut self, args: &Value, on_log: &dyn Fn(&str)) -> Value {
        let Ok(parsed) = serde_json::from_value::<WriteArgs>(args.clone()) else {
            return tool_error("Invalid write_file arguments");
        };
        if !valid_path(&parsed.path) || !valid_text(&parsed.content) {
            return tool_error(
                "Only approved relative UTF-8 text files up to 256 KiB are supported",
            );
        }
        if ensure_parent_dirs(&self.fs, &parsed.path).is_err() {
            return tool_error("Cannot create parent directories for this path");
        }
        let before = self.read_utf8_text(&parsed.path);
        let created = before.is_none();
        let write_res = if created {
            self.fs
                .create_file_for_edit(&parsed.path, parsed.content.as_bytes())
        } else {
            self.fs
                .write(&parsed.path, parsed.content.as_bytes(), true)
                .map(|_| ())
        };
        if write_res.is_err() {
            return tool_error("Failed to write file");
        }
        let sha256 = sha256_hex(&parsed.content);
        let bytes = parsed.content.len();
        self.record_change(
            if created { "create" } else { "write" },
            &parsed.path,
            before,
            parsed.content,
        );
        on_log(&format!(
            "直接{}文件: {} ({bytes} B)",
            if created { "创建" } else { "写入" },
            parsed.path
        ));
        tool_result(
            json!({
                "state": "applied",
                "path": parsed.path,
                "created": created,
                "bytes": bytes,
                "sha256": sha256
            }),
            false,
        )
    }

    fn apply_single_edit(current: &str, op: &EditOp) -> Result<String, &'static str> {
        if !valid_text(&op.new_text) {
            return Err("Edited text contains unsupported control chars or exceeds 256 KiB");
        }
        match (
            op.old_text.as_deref(),
            op.start_line,
            op.end_line,
            op.insert_after_line,
        ) {
            (Some(old_text), None, None, None) => {
                if old_text.is_empty() {
                    return Err("old_text cannot be empty");
                }
                let replace_all = op.replace_all.unwrap_or(false);
                let exact_count = current.matches(old_text).count();
                if exact_count > 0 {
                    if exact_count > 1 && !replace_all {
                        return Err("old_text matched multiple locations; pass replace_all: true or include more context");
                    }
                    Ok(if replace_all {
                        current.replace(old_text, &op.new_text)
                    } else {
                        current.replacen(old_text, &op.new_text, 1)
                    })
                } else {
                    let norm_before = current.replace("\r\n", "\n");
                    let norm_old = old_text.replace("\r\n", "\n");
                    let norm_new = op.new_text.replace("\r\n", "\n");
                    let norm_count = norm_before.matches(&norm_old).count();
                    if norm_count > 0 {
                        if norm_count > 1 && !replace_all {
                            return Err("old_text matched multiple locations; pass replace_all: true or include more context");
                        }
                        let replaced = if replace_all {
                            norm_before.replace(&norm_old, &norm_new)
                        } else {
                            norm_before.replacen(&norm_old, &norm_new, 1)
                        };
                        return Ok(if current.contains("\r\n") {
                            replaced.replace('\n', "\r\n")
                        } else {
                            replaced
                        });
                    }
                    // Pass 3: trailing-whitespace-insensitive line-block match
                    let old_lines: Vec<&str> = norm_old
                        .split('\n')
                        .map(|l| l.trim_end_matches([' ', '\t']))
                        .collect();
                    let cur_lines: Vec<&str> = norm_before.split('\n').collect();
                    if old_lines.is_empty() || old_lines.len() > cur_lines.len() {
                        return Err("old_text not found in file");
                    }
                    let mut hit_starts = Vec::new();
                    let mut i = 0;
                    while i + old_lines.len() <= cur_lines.len() {
                        let matched = cur_lines[i..i + old_lines.len()]
                            .iter()
                            .zip(old_lines.iter())
                            .all(|(cl, ol)| cl.trim_end_matches([' ', '\t']) == *ol);
                        if matched {
                            hit_starts.push(i);
                            i += old_lines.len();
                        } else {
                            i += 1;
                        }
                    }
                    if hit_starts.is_empty() {
                        return Err("old_text not found in file");
                    }
                    if hit_starts.len() > 1 && !replace_all {
                        return Err("old_text matched multiple locations; pass replace_all: true or include more context");
                    }
                    let new_lines: Vec<&str> = norm_new.split('\n').collect();
                    let mut out_lines: Vec<&str> = Vec::with_capacity(cur_lines.len());
                    let mut cursor = 0;
                    for start in hit_starts {
                        out_lines.extend_from_slice(&cur_lines[cursor..start]);
                        out_lines.extend_from_slice(&new_lines);
                        cursor = start + old_lines.len();
                    }
                    out_lines.extend_from_slice(&cur_lines[cursor..]);
                    let eol = if current.contains("\r\n") { "\r\n" } else { "\n" };
                    Ok(out_lines.join(eol))
                }
            }
            (None, Some(start_line), Some(end_line), None) => {
                if start_line == 0 || end_line < start_line {
                    return Err("Invalid start_line / end_line range");
                }
                let eol = if current.contains("\r\n") { "\r\n" } else { "\n" };
                let trailing_eol = current.ends_with('\n');
                let mut lines: Vec<String> = current
                    .replace("\r\n", "\n")
                    .split('\n')
                    .map(str::to_owned)
                    .collect();
                if trailing_eol && lines.last().is_some_and(String::is_empty) {
                    lines.pop();
                }
                if end_line > lines.len() {
                    return Err("end_line exceeds file line count");
                }
                let replacement_lines: Vec<String> = if op.new_text.is_empty() {
                    Vec::new()
                } else {
                    op.new_text
                        .replace("\r\n", "\n")
                        .split('\n')
                        .map(str::to_owned)
                        .collect()
                };
                lines.splice(start_line - 1..end_line, replacement_lines);
                let mut out = lines.join(eol);
                if trailing_eol && !out.is_empty() {
                    out.push_str(eol);
                }
                Ok(out)
            }
            (None, None, None, Some(after_line)) => {
                let eol = if current.contains("\r\n") { "\r\n" } else { "\n" };
                let trailing_eol = current.ends_with('\n');
                let mut lines: Vec<String> = if current.is_empty() {
                    Vec::new()
                } else {
                    let mut v: Vec<String> = current
                        .replace("\r\n", "\n")
                        .split('\n')
                        .map(str::to_owned)
                        .collect();
                    if trailing_eol && v.last().is_some_and(String::is_empty) {
                        v.pop();
                    }
                    v
                };
                if after_line > lines.len() {
                    return Err("insert_after_line exceeds file line count");
                }
                let insert_lines: Vec<String> = if op.new_text.is_empty() {
                    Vec::new()
                } else {
                    op.new_text
                        .replace("\r\n", "\n")
                        .split('\n')
                        .map(str::to_owned)
                        .collect()
                };
                lines.splice(after_line..after_line, insert_lines);
                let mut out = lines.join(eol);
                if trailing_eol && !out.is_empty() {
                    out.push_str(eol);
                }
                Ok(out)
            }
            _ => Err("Provide old_text, both start_line and end_line, or insert_after_line"),
        }
    }

    fn edit_file_direct(&mut self, args: &Value, on_log: &dyn Fn(&str)) -> Value {
        let Ok(parsed) = serde_json::from_value::<EditArgs>(args.clone()) else {
            return tool_error("Invalid edit_file arguments");
        };
        if !valid_path(&parsed.path) {
            return tool_error(
                "Only approved relative UTF-8 text files up to 256 KiB are supported",
            );
        }
        let ops: Vec<EditOp> = match (parsed.edits, parsed.new_text) {
            (Some(edits), None) => {
                if parsed.old_text.is_some()
                    || parsed.start_line.is_some()
                    || parsed.end_line.is_some()
                    || parsed.insert_after_line.is_some()
                    || parsed.replace_all.is_some()
                {
                    return tool_error("Do not combine edits array with top-level edit fields");
                }
                if edits.is_empty() || edits.len() > MAX_BATCH_EDITS {
                    return tool_error("edits array must contain 1..=50 operations");
                }
                edits
            }
            (None, Some(new_text)) => vec![EditOp {
                new_text,
                old_text: parsed.old_text,
                start_line: parsed.start_line,
                end_line: parsed.end_line,
                insert_after_line: parsed.insert_after_line,
                replace_all: parsed.replace_all,
            }],
            _ => return tool_error("Provide either edits array or new_text with target selector"),
        };

        let Some(before) = self.read_utf8_text(&parsed.path) else {
            return tool_error("File is unavailable or unsupported");
        };
        let before_sha = sha256_hex(&before);
        let lines_before = before.lines().count();

        let all_line_based = ops.iter().all(|op| {
            op.old_text.is_none()
                && ((op.start_line.is_some() && op.end_line.is_some() && op.insert_after_line.is_none())
                    || (op.start_line.is_none() && op.end_line.is_none() && op.insert_after_line.is_some()))
        });
        let ordered_indices: Vec<usize> = if all_line_based && ops.len() > 1 {
            let mut spans: Vec<(usize, usize, usize, bool)> = Vec::with_capacity(ops.len());
            for (idx, op) in ops.iter().enumerate() {
                if let (Some(s), Some(e)) = (op.start_line, op.end_line) {
                    if s == 0 || e < s {
                        return tool_error("Invalid start_line / end_line range");
                    }
                    spans.push((idx, s, e, false));
                } else if let Some(after) = op.insert_after_line {
                    spans.push((idx, after, after, true));
                }
            }
            spans.sort_by_key(|&(_, s, e, is_ins)| (s, is_ins, e));
            for pair in spans.windows(2) {
                let (_, s1, e1, ins1) = pair[0];
                let (_, s2, _e2, ins2) = pair[1];
                let overlap = match (ins1, ins2) {
                    (false, false) => s2 <= e1,
                    (false, true) => s2 >= s1 && s2 < e1,
                    (true, false) => s1 >= s2,
                    (true, true) => s1 == s2,
                };
                if overlap {
                    return tool_error("Overlapping line ranges in batch edits are not allowed");
                }
            }
            spans.into_iter().rev().map(|(idx, _, _, _)| idx).collect()
        } else {
            (0..ops.len()).collect()
        };

        let mut updated = before.clone();
        for idx in ordered_indices {
            match Self::apply_single_edit(&updated, &ops[idx]) {
                Ok(next) => updated = next,
                Err(msg) => return tool_error(msg),
            }
        }

        if !valid_text(&updated) {
            return tool_error("Edited file exceeds 256 KiB limit");
        }
        if self
            .fs
            .replace_file_if_sha256(&parsed.path, &before_sha, updated.as_bytes())
            .is_err()
        {
            return tool_error("File changed concurrently or could not be written");
        }
        let sha256 = sha256_hex(&updated);
        let lines_after = updated.lines().count();
        let edits_applied = ops.len();
        self.record_change("edit", &parsed.path, Some(before), updated);
        on_log(&format!("直接编辑文件: {} ({edits_applied} 处)", parsed.path));
        tool_result(
            json!({
                "state": "applied",
                "path": parsed.path,
                "sha256": sha256,
                "edits_applied": edits_applied,
                "lines_before": lines_before,
                "lines_after": lines_after
            }),
            false,
        )
    }

    fn delete_file_direct(&mut self, args: &Value, on_log: &dyn Fn(&str)) -> Value {
        let Ok(parsed) = serde_json::from_value::<DeleteArgs>(args.clone()) else {
            return tool_error("Invalid delete_file arguments");
        };
        if !valid_path(&parsed.path) {
            return tool_error("Path is restricted or unsupported");
        }
        let Some(before) = self.read_utf8_text(&parsed.path) else {
            return tool_error("File is unavailable, binary, or exceeds 256 KiB");
        };
        let before_sha = sha256_hex(&before);
        if self.fs.delete_file_if_sha256(&parsed.path, &before_sha).is_err() {
            return tool_error("File changed concurrently or could not be deleted");
        }
        self.record_change("delete", &parsed.path, Some(before), String::new());
        on_log(&format!("直接删除文件: {}", parsed.path));
        tool_result(
            json!({ "state": "deleted", "path": parsed.path, "before_sha256": before_sha }),
            false,
        )
    }

    fn move_file_direct(&mut self, args: &Value, on_log: &dyn Fn(&str)) -> Value {
        let Ok(parsed) = serde_json::from_value::<MoveArgs>(args.clone()) else {
            return tool_error("Invalid move_file arguments");
        };
        if !valid_path(&parsed.from) || !valid_path(&parsed.to) {
            return tool_error("Source or destination path is restricted or unsupported");
        }
        if parsed.from.eq_ignore_ascii_case(&parsed.to) {
            return tool_error("Source and destination paths are identical");
        }
        let Some(content) = self.read_utf8_text(&parsed.from) else {
            return tool_error("Source file is unavailable, binary, or exceeds 256 KiB");
        };
        let sha = sha256_hex(&content);
        if ensure_parent_dirs(&self.fs, &parsed.to).is_err() {
            return tool_error("Cannot create parent directories for destination");
        }
        if self.fs.validate_new_file_path(&parsed.to).is_err() {
            return tool_error("Destination file already exists or cannot be created");
        }
        if self
            .fs
            .create_file_for_edit(&parsed.to, content.as_bytes())
            .is_err()
        {
            return tool_error("Failed to create destination file");
        }
        if self.fs.delete_file_if_sha256(&parsed.from, &sha).is_err() {
            let _ = self.fs.delete_file_if_sha256(&parsed.to, &sha);
            return tool_error("Source file changed concurrently; move aborted");
        }
        self.record_change("create", &parsed.to, None, content.clone());
        self.record_change("delete", &parsed.from, Some(content), String::new());
        on_log(&format!("移动文件: {} -> {}", parsed.from, parsed.to));
        tool_result(
            json!({ "state": "moved", "from": parsed.from, "to": parsed.to, "sha256": sha }),
            false,
        )
    }

    fn call(
        &mut self,
        owner: &str,
        params: &Value,
        on_new_ticket: &dyn Fn(&str),
        on_log: &dyn Fn(&str),
    ) -> Value {
        let args = &params["arguments"];
        let kind = params["name"].as_str().unwrap_or("");
        if kind == "check_file_request" {
            let Some(id) = args["request_id"].as_str() else {
                return tool_error("Missing request_id");
            };
            return match self.tickets.get(id).filter(|t| t.owner == owner) {
                Some(t) => tool_result(
                    t.result
                        .clone()
                        .unwrap_or_else(|| json!({"state":"pending","request_id":id})),
                    false,
                ),
                None => tool_error("Unknown or expired request"),
            };
        }
        if kind == "list_workspace_files" {
            on_log("MCP 工具调用: list_workspace_files");
            return self.list_files(args);
        }
        if kind == "read_file" {
            if self.permission == PermissionLevel::Approval {
                return tool_error("Direct read_file is disabled in Approval mode");
            }
            return self.read_file_direct(args, on_log);
        }
        if kind == "read_files" {
            if self.permission == PermissionLevel::Approval {
                return tool_error("Direct read_files is disabled in Approval mode");
            }
            return self.read_files_direct(args, on_log);
        }
        if kind == "file_outline" {
            if self.permission == PermissionLevel::Approval {
                return tool_error("Direct file_outline is disabled in Approval mode");
            }
            return self.file_outline_direct(args, on_log);
        }
        if kind == "search_files" {
            if self.permission == PermissionLevel::Approval {
                return tool_error("Direct search_files is disabled in Approval mode");
            }
            return self.search_files_direct(args, on_log);
        }
        if kind == "find_files" {
            if self.permission == PermissionLevel::Approval {
                return tool_error("Direct find_files is disabled in Approval mode");
            }
            return self.find_files_direct(args, on_log);
        }
        if kind == "write_file" {
            if self.permission != PermissionLevel::DirectReadWrite {
                return tool_error("Direct write_file requires DirectReadWrite mode");
            }
            return self.write_file_direct(args, on_log);
        }
        if kind == "edit_file" {
            if self.permission != PermissionLevel::DirectReadWrite {
                return tool_error("Direct edit_file requires DirectReadWrite mode");
            }
            return self.edit_file_direct(args, on_log);
        }
        if kind == "delete_file" {
            if self.permission != PermissionLevel::DirectReadWrite {
                return tool_error("Direct delete_file requires DirectReadWrite mode");
            }
            return self.delete_file_direct(args, on_log);
        }
        if kind == "move_file" {
            if self.permission != PermissionLevel::DirectReadWrite {
                return tool_error("Direct move_file requires DirectReadWrite mode");
            }
            return self.move_file_direct(args, on_log);
        }
        let Ok(args) = serde_json::from_value::<FileArgs>(args.clone()) else {
            return tool_error("Invalid file arguments");
        };
        if !valid_path(&args.path) || args.content.as_deref().is_some_and(|s| !valid_text(s)) {
            return tool_error(
                "Only approved relative UTF-8 text files up to 256 KiB are supported",
            );
        }
        let action = match (kind, args.content.is_some(), args.expected_sha256.is_some()) {
            ("request_file_read", false, false) => "read",
            ("request_file_create", true, false) => "create",
            ("request_file_replace", true, true) => "replace",
            _ => return tool_error("Unknown tool or unexpected arguments"),
        };

        let (before, sha) = if action == "create" {
            if self.fs.validate_new_file_path(&args.path).is_err() {
                return tool_error("Cannot create this file");
            }
            (None, None)
        } else {
            let Some(text) = self.read_utf8_text(&args.path) else {
                return tool_error("File is unavailable or unsupported");
            };
            let sha = sha256_hex(&text);
            if action == "replace" && args.expected_sha256.as_deref() != Some(sha.as_str()) {
                return tool_error("File changed; request a new read before replacing");
            }
            (Some(text), Some(sha))
        };

        // Honor live permission mode even when Gemini calls legacy request_file_* tools.
        if action == "read" && self.permission != PermissionLevel::Approval {
            on_log(&format!("自动允许读取: {}", args.path));
            return tool_result(
                json!({"state":"approved","path":args.path,"content":before,"sha256":sha}),
                false,
            );
        }
        if action == "create" && self.permission == PermissionLevel::DirectReadWrite {
            let content = args.content.unwrap_or_default();
            if self
                .fs
                .create_file_for_edit(&args.path, content.as_bytes())
                .is_err()
            {
                return tool_error("Cannot create this file");
            }
            self.record_change("create", &args.path, None, content);
            on_log(&format!("直接创建文件: {}", args.path));
            return tool_result(json!({"state":"applied","path":args.path}), false);
        }
        if action == "replace" && self.permission == PermissionLevel::DirectReadWrite {
            let content = args.content.unwrap_or_default();
            if self
                .fs
                .replace_file_if_sha256(&args.path, sha.as_deref().unwrap_or(""), content.as_bytes())
                .is_err()
            {
                return tool_error("File changed or could not be written");
            }
            self.record_change("replace", &args.path, before, content);
            on_log(&format!("直接替换文件: {}", args.path));
            return tool_result(json!({"state":"applied","path":args.path}), false);
        }

        if self.tickets.len() >= 32
            || self.tickets.values().filter(|t| t.result.is_none()).count() >= 16
        {
            return tool_error("Approval queue busy; finish current requests before retrying");
        }
        let id = crate::security::random_prefixed_id("gb-file-");
        let created_at_ms = now_unix_ms();
        let expires_at_ms = created_at_ms.saturating_add(TTL.as_secs() * 1000);
        let preview = Preview {
            id: id.clone(),
            action,
            path: args.path.clone(),
            before,
            after: args.content,
            created_at_ms,
            expires_at_ms,
        };
        self.tickets.insert(
            id.clone(),
            Ticket {
                owner: owner.into(),
                issued: Instant::now(),
                preview,
                sha,
                result: None,
            },
        );
        on_log(&format!("待审批文件操作 ({action}): {}", args.path));
        on_new_ticket(&id);
        tool_result(
            json!({"state":"pending","request_id":id,"instruction":"Approve in GeminiWebBridge, then check this request."}),
            false,
        )
    }

    pub(crate) fn review(&mut self, id: &str, approve: bool) -> Result<&'static str, String> {
        self.expire();
        let (action, path, before, after, sha) = {
            let t = self
                .tickets
                .get_mut(id)
                .filter(|t| t.result.is_none())
                .ok_or("此请求已处理或过期")?;
            if !approve {
                t.result = Some(json!({"state":"rejected"}));
                t.preview.before = None;
                t.preview.after = None;
                return Ok("已拒绝");
            }
            (
                t.preview.action,
                t.preview.path.clone(),
                t.preview.before.clone(),
                t.preview.after.clone(),
                t.sha.clone(),
            )
        };

        let result = match action {
            "read" => Some(json!({"state":"approved","path":path,"content":before,"sha256":sha})),
            "create" => {
                let content = after.clone().unwrap_or_default();
                self.fs
                    .create_file_for_edit(&path, content.as_bytes())
                    .ok()
                    .map(|_| {
                        self.record_change("create", &path, None, content);
                        json!({"state":"applied","path":path})
                    })
            }
            "replace" => {
                let content = after.clone().unwrap_or_default();
                self.fs
                    .replace_file_if_sha256(&path, sha.as_deref().unwrap_or(""), content.as_bytes())
                    .ok()
                    .map(|_| {
                        self.record_change("replace", &path, before, content);
                        json!({"state":"applied","path":path})
                    })
            }
            _ => None,
        };
        let success = result.is_some();
        if let Some(t) = self.tickets.get_mut(id) {
            t.result = Some(result.unwrap_or_else(
                || json!({"state":"failed","message":"File changed or could not be written"}),
            ));
            t.preview.before = None;
            t.preview.after = None;
        }
        if success {
            Ok("已执行")
        } else {
            Ok("目标可能已变化；未应用请求")
        }
    }

    pub(crate) fn review_all(&mut self, approve: bool) -> usize {
        self.expire();
        let ids: Vec<String> = self
            .tickets
            .iter()
            .filter(|(_, t)| t.result.is_none())
            .map(|(id, _)| id.clone())
            .collect();
        let mut count = 0;
        for id in ids {
            if self.review(&id, approve).is_ok() {
                count += 1;
            }
        }
        count
    }

    pub(crate) fn rpc(
        &mut self,
        req: &HttpRequest,
        owner: &str,
        on_new_ticket: &dyn Fn(&str),
        on_log: &dyn Fn(&str),
    ) -> RpcDispatch {
        self.expire();
        if req.method == "GET" {
            return RpcDispatch::Reply(HttpReply::method_not_allowed("POST, DELETE"));
        }
        let Ok(session) = req.unique_header("Mcp-Session-Id") else {
            return RpcDispatch::Reply(HttpReply::empty("400 Bad Request"));
        };
        let Ok(protocol) = req.unique_header("MCP-Protocol-Version") else {
            return RpcDispatch::Reply(HttpReply::empty("400 Bad Request"));
        };
        if req.method == "POST"
            && req
                .unique_header("Content-Type")
                .ok()
                .flatten()
                .and_then(|s| s.split(';').next())
                .is_none_or(|s| !s.trim().eq_ignore_ascii_case("application/json"))
        {
            return RpcDispatch::Reply(HttpReply::empty("415 Unsupported Media Type"));
        }
        let request: Value = if req.method == "POST" {
            match serde_json::from_slice(&req.body) {
                Ok(msg) => msg,
                Err(_) => return RpcDispatch::Reply(rpc_error(&Value::Null, -32700, "Parse error")),
            }
        } else {
            Value::Null
        };
        let id = &request["id"];
        let method = request["method"].as_str().unwrap_or("");
        if req.method == "POST"
            && (request["jsonrpc"] != "2.0"
                || method.is_empty()
                || (!id.is_null() && !id.is_string() && !id.is_i64() && !id.is_u64()))
        {
            return RpcDispatch::Reply(rpc_error(&Value::Null, -32600, "Invalid request"));
        }
        if req.method == "POST" && method == "initialize" {
            if id.is_null()
                || session.is_some()
                || request["params"]["protocolVersion"].as_str().is_none()
            {
                return RpcDispatch::Reply(rpc_error(id, -32602, "Invalid initialization"));
            }
            self.evict_oldest_session_if_full();
            let session_id = crate::security::random_prefixed_id("gb-session-");
            let session_hash = sha256_hex(&session_id);
            let version = normalize_protocol_version(request["params"]["protocolVersion"].as_str());
            self.sessions.insert(
                session_hash,
                Session {
                    owner: owner.into(),
                    last_used_ms: now_unix_ms(),
                    version: version.to_owned(),
                },
            );
            self.persist_sessions();
            on_log("建立新的 MCP 会话");
            let instructions = match self.permission {
                PermissionLevel::Approval => {
                    "Request a text file operation, ask the user to approve locally, and check its request_id. Only report a change after state applied."
                }
                PermissionLevel::AutoRead => {
                    "You can directly list, search, and read non-secret workspace files. For file creation or edits, propose changes and ask the user to approve locally."
                }
                PermissionLevel::DirectReadWrite => {
                    "You can directly list, search, read, write, and edit non-secret UTF-8 workspace files (up to 256 KiB). Every mutation is recorded locally with 1-click Undo."
                }
            };
            let mut reply = rpc_ok(
                id,
                json!({
                    "protocolVersion":version,
                    "capabilities":{"tools":{}},
                    "serverInfo":{"name":"gemini-web-bridge","version":"0.3.0"},
                    "instructions": instructions
                }),
            );
            reply.session = Some(session_id);
            return RpcDispatch::Reply(reply);
        }
        let Some(key) = session else {
            return RpcDispatch::Reply(HttpReply::empty("400 Bad Request"));
        };
        let key = key.trim();
        if key.is_empty() || key.len() > MAX_SESSION_ID_LEN {
            return RpcDispatch::Reply(HttpReply::empty("400 Bad Request"));
        }
        let session_hash = sha256_hex(key);
        let now = now_unix_ms();
        let mut should_persist = false;
        if let Some(s) = self.sessions.get_mut(&session_hash) {
            if s.owner != owner {
                return RpcDispatch::Reply(HttpReply::empty("404 Not Found"));
            }
            if protocol.is_some_and(|v| v != s.version) {
                return RpcDispatch::Reply(HttpReply::empty("400 Bad Request"));
            }
            if now.saturating_sub(s.last_used_ms) >= SESSION_TOUCH_PERSIST_MS {
                should_persist = true;
            }
            s.last_used_ms = now;
        } else {
            // A missing record cannot prove that this session belonged to the caller.
            // Clients receiving 404 must initialize a fresh session.
            return RpcDispatch::Reply(HttpReply::empty("404 Not Found"));
        }
        if req.method == "DELETE" {
            self.sessions.remove(&session_hash);
            self.persist_sessions();
            self.expire();
            on_log("MCP 会话已关闭");
            return RpcDispatch::Reply(HttpReply::empty("204 No Content"));
        }
        if should_persist {
            self.persist_sessions();
        }
        if req.method != "POST" {
            return RpcDispatch::Reply(HttpReply::method_not_allowed("POST, DELETE"));
        }
        if id.is_null() {
            return RpcDispatch::Reply(HttpReply::empty("202 Accepted"));
        }
        let reply = match method {
            "ping" => rpc_ok(id, json!({})),
            "tools/list" => rpc_ok(id, tools(self.permission, self.allow_list_files, &self.presets, self.preset_tasks.has_tasks())),
            "tools/call" => {
                let params = &request["params"];
                let name = params["name"].as_str().unwrap_or("");
                if super::tasks::is_task_tool(name) {
                    let result = self.preset_tasks.call(
                        owner, name, &params["arguments"], &self.presets,
                        self.workspace_root.as_deref(), &self.workspace_cancelled, &self.preset_slot,
                    );
                    on_log(&format!("MCP 工具调用: {name}"));
                    return RpcDispatch::Reply(rpc_ok(id, match result {
                        Ok(value) => tool_result(value, false),
                        Err(error) => tool_error(&error),
                    }));
                }
                if matches!(name, "run_preset" | "git_status" | "git_diff" | "git_log") {
                    return match self.prepare_command(id, name, &params["arguments"]) {
                        Ok(command) => RpcDispatch::Command(command),
                        Err(message) => RpcDispatch::Reply(rpc_ok(id, tool_error(message))),
                    };
                }
                rpc_ok(id, self.call(owner, params, on_new_ticket, on_log))
            }
            _ => rpc_error(id, -32601, "Method not found"),
        };
        RpcDispatch::Reply(reply)
    }

    fn prepare_command(
        &self,
        id: &Value,
        name: &str,
        args: &Value,
    ) -> Result<DeferredCommand, &'static str> {
        let kind = match name {
            "run_preset" => {
                if self.presets.is_empty() {
                    return Err("No allowlisted presets are configured");
                }
                let parsed = serde_json::from_value::<RunPresetArgs>(args.clone())
                    .map_err(|_| "Invalid run_preset arguments")?;
                let preset = self.presets.iter()
                    .find(|p| p.name.eq_ignore_ascii_case(parsed.name.trim()))
                    .ok_or("Preset not found in allowlist")?;
                CommandKind::Preset(preset.clone(), Arc::clone(&self.preset_slot))
            }
            _ => {
                if self.permission == PermissionLevel::Approval {
                    return Err(match name {
                        "git_status" => "Direct git_status is disabled in Approval mode",
                        "git_diff" => "Direct git_diff is disabled in Approval mode",
                        _ => "Direct git_log is disabled in Approval mode",
                    });
                }
                CommandKind::Git(git_command(name, args)?)
            }
        };
        Ok(DeferredCommand {
            id: id.clone(),
            root: self.workspace_root.clone().ok_or("Workspace root is unavailable")?,
            cancelled: Arc::clone(&self.workspace_cancelled),
            kind,
        })
    }
}

impl Drop for Gateway {
    fn drop(&mut self) {
        self.workspace_cancelled.store(true, Ordering::Release);
        self.preset_tasks.cancel_and_clear();
    }
}

struct GitCommand {
    name: &'static str,
    output_key: &'static str,
    args: Vec<String>,
}

enum CommandKind {
    Git(GitCommand),
    Preset(PresetCommand, Arc<Mutex<()>>),
}

pub(crate) enum RpcDispatch {
    Reply(HttpReply),
    Command(DeferredCommand),
}

pub(crate) struct DeferredCommand {
    id: Value,
    root: PathBuf,
    cancelled: Arc<AtomicBool>,
    kind: CommandKind,
}

impl DeferredCommand {
    pub(crate) fn execute(self, stopping: &AtomicBool, on_log: &dyn Fn(&str)) -> HttpReply {
        let cancelled =
            || stopping.load(Ordering::Acquire) || self.cancelled.load(Ordering::Acquire);
        let result = match self.kind {
            CommandKind::Git(command) => execute_git(&self.root, command, &cancelled, on_log),
            CommandKind::Preset(preset, slot) => match slot.try_lock() {
                Ok(_guard) => execute_preset(&self.root, &preset, &cancelled, on_log),
                Err(_) => tool_error("Another preset command is running"),
            },
        };
        rpc_ok(&self.id, result)
    }
}

fn git_command(name: &str, args: &Value) -> Result<GitCommand, &'static str> {
    let args = if args.is_null() {
        json!({})
    } else {
        args.clone()
    };
    let (name, output_key, mut git_args, path) = match name {
        "git_status" => (
            "git_status",
            "output",
            vec!["status".into(), "--short".into(), "--branch".into()],
            None,
        ),
        "git_diff" => {
            let parsed = serde_json::from_value::<GitDiffArgs>(args)
                .map_err(|_| "Invalid git_diff arguments")?;
            let mut git_args = vec!["diff".into(), "--no-color".into()];
            if parsed.staged.unwrap_or(false) {
                git_args.push("--cached".into());
            }
            if parsed.stat_only.unwrap_or(false) {
                git_args.push("--stat".into());
            }
            ("git_diff", "diff", git_args, parsed.path)
        }
        "git_log" => {
            let parsed = serde_json::from_value::<GitLogArgs>(args)
                .map_err(|_| "Invalid git_log arguments")?;
            let limit = parsed.limit.unwrap_or(15).clamp(1, 50);
            let git_args = vec![
                "log".into(),
                "-n".into(),
                limit.to_string(),
                "--date=short".into(),
                "--pretty=format:%h %ad %an | %s".into(),
            ];
            ("git_log", "log", git_args, parsed.path)
        }
        _ => return Err("Unknown Git tool"),
    };
    if let Some(path) = path
        .as_deref()
        .map(str::trim)
        .filter(|path| !path.is_empty())
    {
        if !has_valid_segments(path) || is_secret_path(path) {
            return Err("Path is restricted or unsupported");
        }
        git_args.extend(["--".into(), path.into()]);
    } else if name == "git_diff" {
        git_args.extend(
            [
                "--",
                ".",
                ":(exclude)package-lock.json",
                ":(exclude)yarn.lock",
                ":(exclude)pnpm-lock.yaml",
                ":(exclude)Cargo.lock",
                ":(exclude)poetry.lock",
            ]
            .map(String::from),
        );
    }
    Ok(GitCommand {
        name,
        output_key,
        args: git_args,
    })
}

pub(super) struct CommandOutput {
    pub(super) exit_code: Option<i32>,
    pub(super) timed_out: bool,
    pub(super) cancelled: bool,
    pub(super) stdout: String,
    pub(super) stderr: String,
    pub(super) truncated: bool,
}

impl CommandOutput {
    pub(super) fn success(&self) -> bool {
        !self.timed_out && !self.cancelled && self.exit_code == Some(0)
    }
}

fn execute_git(
    root: &Path,
    git: GitCommand,
    cancelled: &dyn Fn() -> bool,
    on_log: &dyn Fn(&str),
) -> Value {
    let mut command = Command::new("git");
    command.args(&git.args);
    match run_command(
        command,
        root,
        GIT_TIMEOUT,
        MAX_GIT_OUTPUT_BYTES,
        MAX_GIT_OUTPUT_BYTES / 2,
        cancelled,
    ) {
        Ok(output) => {
            on_log(&format!("MCP 只读 Git: {}", git.name));
            let payload = json!({
                "success": output.success(),
                "exit_code": output.exit_code,
                "timed_out": output.timed_out,
                "cancelled": output.cancelled,
                "truncated": output.truncated,
                (git.output_key): output.stdout,
                "stderr": output.stderr
            });
            tool_result(payload, false)
        }
        Err(error) => tool_error(&format!("Git command failed: {error}")),
    }
}

pub(super) fn preset_command(preset: &PresetCommand) -> Command {
    let mut program = preset.command.clone();
    if cfg!(windows)
        && matches!(
            program.to_ascii_lowercase().as_str(),
            "npm" | "npx" | "pnpm" | "yarn" | "corepack",
        )
    {
        program.push_str(".cmd");
    }
    let mut command = Command::new(program);
    command.args(&preset.args);
    command
}

fn execute_preset(
    root: &Path,
    preset: &PresetCommand,
    cancelled: &dyn Fn() -> bool,
    on_log: &dyn Fn(&str),
) -> Value {
    let command = preset_command(preset);
    on_log(&format!("执行预设命令: {}", preset.name));
    let started = Instant::now();
    let output = match run_command(
        command,
        root,
        PRESET_TIMEOUT,
        MAX_PRESET_OUTPUT_BYTES,
        MAX_PRESET_OUTPUT_BYTES,
        cancelled,
    ) {
        Ok(output) => output,
        Err(error) => {
            on_log(&format!("预设命令失败: {}", preset.name));
            return tool_error(&format!("Preset '{}' failed: {error}", preset.name));
        }
    };
    let duration_ms = started.elapsed().as_millis() as u64;
    let outcome = if output.cancelled {
        ", 已取消"
    } else if output.timed_out {
        ", 超时"
    } else {
        ""
    };
    on_log(&format!(
        "预设命令完成: {} (code={:?}, {duration_ms}ms{outcome})",
        preset.name, output.exit_code,
    ));
    tool_result(
        json!({
            "preset": preset.name,
            "exit_code": output.exit_code,
            "success": output.success(),
            "timed_out": output.timed_out,
            "cancelled": output.cancelled,
            "duration_ms": duration_ms,
            "truncated": output.truncated,
            "stdout": output.stdout,
            "stderr": output.stderr,
        }),
        false,
    )
}

pub(super) fn run_command(
    command: Command,
    root: &Path,
    timeout: Duration,
    stdout_limit: usize,
    stderr_limit: usize,
    cancelled: &dyn Fn() -> bool,
) -> Result<CommandOutput, String> {
    run_command_observed(command, root, timeout, stdout_limit, stderr_limit, cancelled, None)
}

pub(super) fn run_command_observed(
    mut command: Command,
    root: &Path,
    timeout: Duration,
    stdout_limit: usize,
    stderr_limit: usize,
    cancelled: &dyn Fn() -> bool,
    observer: Option<OutputObserver>,
) -> Result<CommandOutput, String> {
    if cancelled() {
        return Err("Command was cancelled before execution".into());
    }
    command
        .current_dir(root)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    let (mut child, job) = crate::runtime::spawn_in_kill_on_close_job(&mut command)
        .map_err(|error| error.to_string())?;
    #[cfg(not(windows))]
    let mut child = command.spawn().map_err(|error| error.to_string())?;

    let started = Instant::now();
    let stdout = child.stdout.take().expect("piped stdout");
    let stderr = child.stderr.take().expect("piped stderr");
    let out_observer = observer.clone();
    let out_reader = thread::spawn(move || read_bounded(stdout, stdout_limit * 4, out_observer, false));
    let err_reader = thread::spawn(move || read_bounded(stderr, stderr_limit * 4, observer, true));
    let (status, timed_out, was_cancelled) = loop {
        match child.try_wait() {
            Ok(Some(status)) => break (Ok(status.code()), false, false),
            Err(error) => break (Err(error), false, false),
            Ok(None) => {}
        }
        let was_cancelled = cancelled();
        let timed_out = !was_cancelled && started.elapsed() >= timeout;
        if was_cancelled || timed_out {
            break (Ok(None), timed_out, was_cancelled);
        }
        thread::sleep(Duration::from_millis(20));
    };

    // Closing the job before joining the readers also releases pipes inherited
    // by descendants whose root process exited normally.
    #[cfg(windows)]
    drop(job);
    #[cfg(not(windows))]
    if !matches!(status, Ok(Some(_))) {
        let _ = child.kill();
    }
    let _ = child.wait();
    let (stdout, out_trunc) = out_reader.join().unwrap_or_default();
    let (stderr, err_trunc) = err_reader.join().unwrap_or_default();
    let (stdout, out_clipped) =
        clip_output(strip_ansi(&String::from_utf8_lossy(&stdout)), stdout_limit);
    let (stderr, err_clipped) =
        clip_output(strip_ansi(&String::from_utf8_lossy(&stderr)), stderr_limit);
    Ok(CommandOutput {
        exit_code: status.map_err(|error| error.to_string())?,
        timed_out,
        cancelled: was_cancelled,
        stdout,
        stderr,
        truncated: out_trunc || err_trunc || out_clipped || err_clipped,
    })
}

#[cfg(all(test, windows))]
mod command_tests {
    use super::*;
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use windows_sys::Win32::{
        Foundation::{ERROR_INVALID_PARAMETER, WAIT_OBJECT_0},
        System::Threading::{OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject},
    };

    #[test]
    fn command_reaps_descendants_after_root_exit_and_timeout() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
        let python = root.join("runtime/python/python.exe");
        for (tail, timeout, timed_out) in [
            ("", Duration::from_secs(5), false),
            ("; time.sleep(30)", Duration::from_secs(2), true),
        ] {
            let mut command = Command::new(&python);
            command.args(["-B", "-c", &format!(
                "import subprocess, sys, time; child = subprocess.Popen([sys.executable, '-c', 'import time; time.sleep(30)']); print(child.pid, flush=True){tail}"
            )]);
            let output = run_command(command, root, timeout, 4096, 4096, &|| false).unwrap();
            assert_eq!(output.timed_out, timed_out, "{}", output.stderr);
            let pid: u32 = output.stdout.trim().parse().unwrap();
            let process = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, 0, pid) };
            if process.is_null() {
                assert_eq!(
                    std::io::Error::last_os_error().raw_os_error(),
                    Some(ERROR_INVALID_PARAMETER as i32)
                );
            } else {
                let process = unsafe { OwnedHandle::from_raw_handle(process) };
                assert_eq!(
                    unsafe { WaitForSingleObject(process.as_raw_handle(), 1000) },
                    WAIT_OBJECT_0
                );
            }
        }
    }
}
