import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { useEffect, useRef, useState } from "react";
import { collapseDiffContext, computeLineDiff } from "./webBridgeDiff";

type TunnelMode = "cloudflare" | "tailscale" | "external";
type AuthMode = "builtin" | "external";
export type PermissionLevel = "approval" | "autoRead" | "directReadWrite";

const externalFields = [
  ["publicUrl", "公网 MCP URL（https://…/mcp）"],
  ["issuer", "OAuth Issuer"],
  ["introspectionUrl", "HTTPS 令牌校验地址（introspection_endpoint）"],
  ["introspectionClient", "令牌校验客户端 ID"],
  ["introspectionSecret", "令牌校验客户端密钥"],
  ["subject", "允许登录的 OAuth 用户 ID（sub）"],
] as const;

type ExternalField = (typeof externalFields)[number][0];

type PresetCommand = {
  name: string;
  command: string;
  args: string[];
  description: string;
};

type SavedConfig = {
  folder: string;
  recentFolders?: string[];
  tunnelMode: TunnelMode;
  authMode: AuthMode;
  permissionLevel: PermissionLevel;
  allowListFiles: boolean;
  wakeOnApproval: boolean;
  autoStart?: boolean;
  presets?: PresetCommand[];
  publicUrl: string;
  issuer: string;
  introspectionUrl: string;
  introspectionClient: string;
  subject: string;
};

type TunnelSnapshot = {
  mode: TunnelMode;
  state: string;
  publicBaseUrl: string | null;
  detail: string | null;
  severity: "warn" | "error" | null;
};

type PendingOAuth = {
  reqId: string;
  verifyCode: string;
  clientId: string;
  clientName: string;
  clientUri: string;
  redirectHost: string;
  redirectUri: string;
  scope: string;
  isLoopback: boolean;
  createdAtMs: number;
  expiresAtMs: number;
};

type ApprovedClient = {
  id: string;
  name: string;
  clientUri: string;
  redirectHosts: string[];
  scope: string;
  authorizedAtMs: number;
  lastUsedAtMs: number | null;
  accessExpiresAtMs: number | null;
  hasRefreshToken: boolean;
  isStatic: boolean;
};

type StaticClientCreds = {
  clientId: string;
  clientSecret: string;
  redirectUri: string;
  name: string;
};

type Preview = {
  id: string;
  path: string;
  action: "read" | "create" | "replace";
  before: string | null;
  after: string | null;
  createdAtMs: number;
  expiresAtMs: number;
};

type FileChangeRecord = {
  id: string;
  action: "create" | "edit" | "write" | "replace" | "delete";
  path: string;
  before: string | null;
  after: string;
  afterSha256: string;
  createdAtMs: number;
  reverted: boolean;
};

type LogEntry = {
  tsMs: number;
  message: string;
};

type Status = {
  port: number;
  folder: string;
  recentFolders?: string[];
  authMode: AuthMode;
  permissionLevel: PermissionLevel;
  allowListFiles: boolean;
  autoStart?: boolean;
  presets?: PresetCommand[];
  tunnel: TunnelSnapshot;
  mcpUrl: string | null;
  pendingOAuth: PendingOAuth[];
  approvedClients: ApprovedClient[];
  pending: Preview[];
  recentChanges: FileChangeRecord[];
  logs: LogEntry[];
};

export type WebBridgeStatus = Status;
export type WebBridgePresetCommand = PresetCommand;
export type WebBridgeTab = "changes" | "presets" | "oauth" | "logs";

const presetTemplates: PresetCommand[] = [
  {
    name: "cargo-test",
    command: "cargo",
    args: ["test", "--manifest-path", "src-tauri/Cargo.toml", "web_bridge"],
    description: "运行 Rust 网页桥接单元测试",
  },
  {
    name: "npm-test",
    command: "npm",
    args: ["test"],
    description: "运行前端单元测试",
  },
  {
    name: "pytest",
    command: "pytest",
    args: ["-q"],
    description: "运行 Python 测试",
  },
];

function splitPresetArgs(raw: string): string[] {
  const args: string[] = [];
  let current = "";
  let quote: '"' | "'" | null = null;
  for (const ch of raw.trim()) {
    if (quote) {
      if (ch === quote) quote = null;
      else current += ch;
    } else if (ch === '"' || ch === "'") {
      quote = ch;
    } else if (/\s/.test(ch)) {
      if (current) {
        args.push(current);
        current = "";
      }
    } else {
      current += ch;
    }
  }
  if (current) args.push(current);
  return args;
}

function shortFolderLabel(path: string): string {
  const parts = path.split(/[\\/]+/).filter(Boolean);
  if (parts.length <= 2) return path;
  return `…\\${parts.slice(-2).join("\\")}`;
}

function folderDisplayName(path: string): string {
  const parts = path.split(/[\\/]+/).filter(Boolean);
  if (parts.length === 0) return path;
  if (parts.length === 1 && /^[a-zA-Z]:$/.test(parts[0])) return path;
  return parts[parts.length - 1] ?? path;
}

const TOOL_LOG_PREFIXES = [
  "MCP 工具调用:",
  "MCP 只读 Git:",
  "直接",
  "批量",
  "提取文件大纲:",
  "搜索文件:",
  "查找文件:",
  "移动文件:",
  "执行预设命令:",
  "自动允许读取:",
  "待审批文件操作",
];

function isToolCallLog(msg: string): boolean {
  return TOOL_LOG_PREFIXES.some((prefix) => msg.startsWith(prefix));
}

const initialExternal: Record<ExternalField, string> = {
  publicUrl: "",
  issuer: "",
  introspectionUrl: "",
  introspectionClient: "",
  introspectionSecret: "",
  subject: "",
};

const actionLabels: Record<Preview["action"] | FileChangeRecord["action"], string> = {
  read: "分享读取",
  create: "创建文件",
  replace: "替换文件",
  write: "写入文件",
  edit: "编辑文件",
  delete: "删除文件",
};

const tunnelLabels: Record<TunnelMode, string> = {
  cloudflare: "Cloudflare 隧道（免配置）",
  tailscale: "Tailscale Funnel（固定域名）",
  external: "自定义反代（高级）",
};

const shortTunnelLabels: Record<TunnelMode, string> = {
  cloudflare: "Cloudflare",
  tailscale: "Tailscale",
  external: "自定义反代",
};

const permissionLabels: Record<PermissionLevel, string> = {
  approval: "审批模式（读写均确认）",
  autoRead: "自动读 · 写审批（推荐）",
  directReadWrite: "直接读写（含一键撤销）",
};

const shortPermissionLabels: Record<PermissionLevel, string> = {
  approval: "全审批",
  autoRead: "自动读 · 写审批",
  directReadWrite: "直接读写",
};

function formatRemaining(expiresAtMs: number, nowMs: number): string {
  const secs = Math.max(0, Math.floor((expiresAtMs - nowMs) / 1000));
  const m = Math.floor(secs / 60);
  const s = secs % 60;
  return `${m}:${String(s).padStart(2, "0")}`;
}

function formatLogTime(tsMs: number): string {
  try {
    return new Date(tsMs).toLocaleTimeString("zh-CN", { hour12: false });
  } catch {
    return "";
  }
}

export function GeminiWeb({
  onOpenLocal,
  initialStatus = null,
  initialTab = "changes",
  initialToast = null,
}: {
  onOpenLocal: () => void;
  initialStatus?: Status | null;
  initialTab?: WebBridgeTab;
  initialToast?: { text: string; isError?: boolean } | null;
}) {
  const [folder, setFolder] = useState("");
  const [recentFolders, setRecentFolders] = useState<string[]>([]);
  const [tunnelMode, setTunnelMode] = useState<TunnelMode>("cloudflare");
  const [authMode, setAuthMode] = useState<AuthMode>("builtin");
  const [permissionLevel, setPermissionLevel] = useState<PermissionLevel>("autoRead");
  const [allowListFiles, setAllowListFiles] = useState(true);
  const [wakeOnApproval, setWakeOnApproval] = useState(true);
  const [autoStart, setAutoStart] = useState(false);
  const [presets, setPresets] = useState<PresetCommand[]>(initialStatus?.presets ?? []);
  const [presetName, setPresetName] = useState("");
  const [presetCommand, setPresetCommand] = useState("");
  const [presetArgsText, setPresetArgsText] = useState("");
  const [presetDesc, setPresetDesc] = useState("");
  const [form, setForm] = useState<Record<ExternalField, string>>(initialExternal);
  const [status, setStatus] = useState<Status | null>(initialStatus);
  const [toast, setToast] = useState<{ text: string; isError: boolean } | null>(
    initialToast ? { text: initialToast.text, isError: Boolean(initialToast.isError) } : null,
  );
  const setMessage = (text: string, isError = false) =>
    setToast(text ? { text, isError } : null);
  const [busy, setBusy] = useState(false);
  const [expanded, setExpanded] = useState<string | null>(null);
  const [expandedChange, setExpandedChange] = useState<string | null>(null);
  const [fullTextMode, setFullTextMode] = useState<Record<string, boolean>>({});
  const [copiedUrl, setCopiedUrl] = useState(false);
  const [tunnelOpen, setTunnelOpen] = useState<boolean | null>(null);
  const [activeTab, setActiveTab] = useState<WebBridgeTab>(initialTab);
  const [toolsOnlyLogs, setToolsOnlyLogs] = useState(false);
  const [clearedLogsBeforeMs, setClearedLogsBeforeMs] = useState(0);
  const [nowMs, setNowMs] = useState(() => Date.now());
  const [staticName, setStaticName] = useState("Gemini Developer Mode");
  const [staticRedirect, setStaticRedirect] = useState("");
  const [staticCreds, setStaticCreds] = useState<StaticClientCreds | null>(null);
  const mainRef = useRef<HTMLElement>(null);
  const prevPendingCountRef = useRef(0);
  const tunnelTriggerRef = useRef<HTMLButtonElement>(null);
  const tunnelPopoverRef = useRef<HTMLDivElement>(null);
  const copyTimerRef = useRef<number | null>(null);

  const refresh = async () => {
    setStatus(await invoke<Status | null>("gemini_web_status"));
  };

  useEffect(() => {
    let live = true;
    void invoke<SavedConfig>("gemini_web_load_config")
      .then((cfg) => {
        if (!live || !cfg) return;
        if (cfg.folder) setFolder(cfg.folder);
        if (Array.isArray(cfg.recentFolders)) setRecentFolders(cfg.recentFolders);
        if (cfg.tunnelMode) setTunnelMode(cfg.tunnelMode);
        if (cfg.authMode) setAuthMode(cfg.authMode);
        if (cfg.permissionLevel) setPermissionLevel(cfg.permissionLevel);
        setAllowListFiles(cfg.allowListFiles ?? true);
        setWakeOnApproval(cfg.wakeOnApproval ?? true);
        setAutoStart(cfg.autoStart ?? false);
        if (Array.isArray(cfg.presets)) setPresets(cfg.presets);
        setForm((prev) => ({
          ...prev,
          publicUrl: cfg.publicUrl || "",
          issuer: cfg.issuer || "",
          introspectionUrl: cfg.introspectionUrl || "",
          introspectionClient: cfg.introspectionClient || "",
          subject: cfg.subject || "",
        }));
      })
      .catch(() => undefined);
    return () => {
      live = false;
    };
  }, []);

  useEffect(() => {
    let live = true;
    let pending = false;
    let unlisten: (() => void) | undefined;

    async function poll() {
      if (pending) return;
      pending = true;
      try {
        const next = await invoke<Status | null>("gemini_web_status");
        if (live) {
          setStatus(next);
          setNowMs(Date.now());
        }
      } catch {
        // Foreground actions surface explicit errors.
      } finally {
        pending = false;
      }
    }

    void poll();
    void listen("gemini-web-changed", () => void poll())
      .then((fn) => {
        if (live) unlisten = fn;
        else fn();
      })
      .catch(() => undefined);
    const timer = window.setInterval(() => void poll(), 1500);
    return () => {
      live = false;
      window.clearInterval(timer);
      if (unlisten) unlisten();
    };
  }, []);

  const pendingTotal =
    (status?.pendingOAuth?.length ?? 0) + (status?.pending?.length ?? 0);

  useEffect(() => {
    if (pendingTotal > prevPendingCountRef.current) {
      const container = mainRef.current?.closest(".window-content");
      if (container) {
        container.scrollTo({ top: 0, behavior: "smooth" });
      }
    }
    prevPendingCountRef.current = pendingTotal;
  }, [pendingTotal]);

  useEffect(() => {
    if (status?.tunnel.state === "error") {
      setTunnelOpen(true);
    }
  }, [status?.tunnel.state]);

  useEffect(() => {
    if (status && status.authMode !== "builtin" && activeTab === "oauth") {
      setActiveTab("changes");
    }
  }, [status, activeTab]);

  useEffect(() => {
    if (!toast || toast.isError) return;
    const id = window.setTimeout(() => setToast(null), 3000);
    return () => window.clearTimeout(id);
  }, [toast]);

  useEffect(() => {
    return () => {
      if (copyTimerRef.current !== null) {
        window.clearTimeout(copyTimerRef.current);
      }
    };
  }, []);

  async function run(operation: () => Promise<void>) {
    setBusy(true);
    setMessage("");
    try {
      await operation();
      await refresh();
    } catch (error) {
      setMessage(String(error), true);
    } finally {
      setBusy(false);
    }
  }

  async function switchFolderHot(target: string) {
    const res = await invoke<string>("gemini_web_set_folder", { folder: target });
    setFolder(target);
    setRecentFolders((prev) =>
      [target, ...prev.filter((p) => p.toLowerCase() !== target.toLowerCase())].slice(0, 8),
    );
    setMessage(res);
  }

  async function savePresets(next: PresetCommand[]) {
    const res = await invoke<string>("gemini_web_set_presets", { presets: next });
    setPresets(next);
    setMessage(res);
  }

  async function copyText(text: string) {
    try {
      await navigator.clipboard.writeText(text);
      if (copyTimerRef.current !== null) {
        window.clearTimeout(copyTimerRef.current);
      }
      setCopiedUrl(true);
      copyTimerRef.current = window.setTimeout(() => {
        setCopiedUrl(false);
        copyTimerRef.current = null;
      }, 1800);
    } catch {
      setMessage("复制失败，请手动选中地址复制", true);
    }
  }

  const effectiveAuthMode: AuthMode = tunnelMode === "external" ? authMode : "builtin";
  const canStart =
    Boolean(folder) &&
    (tunnelMode !== "external" ||
      (effectiveAuthMode === "builtin"
        ? Boolean(form.publicUrl.trim())
        : externalFields.every(([k]) => Boolean(form[k].trim()))));

  const tunnel = status?.tunnel ?? {
    mode: tunnelMode,
    state: "starting",
    publicBaseUrl: null,
    detail: null,
    severity: null,
  };
  const pendingOAuth = status?.pendingOAuth ?? [];
  const approvedClients = status?.approvedClients ?? [];
  const pendingFiles = status?.pending ?? [];
  const recentChanges = status?.recentChanges ?? [];
  const logs = status?.logs ?? [];
  const visibleLogs = logs.filter(
    (entry) =>
      entry.tsMs > clearedLogsBeforeMs && (!toolsOnlyLogs || isToolCallLog(entry.message)),
  );
  const currentPerm: PermissionLevel = status?.permissionLevel ?? permissionLevel;
  const currentAutoStart = status?.autoStart ?? autoStart;
  const currentPresets = status?.presets ?? presets;
  const displayedRecentFolders = (status?.recentFolders ?? recentFolders).filter(Boolean);
  const quickSwitchFolders = status
    ? displayedRecentFolders.filter((item) => item.toLowerCase() !== status.folder.toLowerCase())
    : [];
  const shouldAutoExpandTunnel =
    tunnel.state === "starting" ||
    tunnel.state === "error" ||
    !status?.mcpUrl ||
    tunnel.mode === "cloudflare";
  const tunnelExpanded = tunnelOpen ?? shouldAutoExpandTunnel;
  const tunnelStatusClass =
    tunnel.state === "ready" || tunnel.state === "external"
      ? "wb-tunnel-ready"
      : tunnel.state === "error"
        ? "wb-tunnel-error"
        : "wb-tunnel-starting";
  const tunnelCapsuleLabel =
    tunnel.state === "ready"
      ? `隧道已连接 · ${shortTunnelLabels[tunnel.mode]}`
      : tunnel.state === "external"
        ? "自定义反代"
        : tunnel.state === "error"
          ? `连接异常 · ${shortTunnelLabels[tunnel.mode]}`
          : `正在启动 · ${shortTunnelLabels[tunnel.mode]}`;

  useEffect(() => {
    if (!status || !tunnelExpanded) return;
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === "Escape") setTunnelOpen(false);
    };
    const onMouseDown = (e: MouseEvent) => {
      const target = e.target as Node | null;
      if (!target) return;
      if (
        tunnelTriggerRef.current?.contains(target) ||
        tunnelPopoverRef.current?.contains(target)
      ) {
        return;
      }
      setTunnelOpen(false);
    };
    document.addEventListener("keydown", onKeyDown);
    document.addEventListener("mousedown", onMouseDown);
    return () => {
      document.removeEventListener("keydown", onKeyDown);
      document.removeEventListener("mousedown", onMouseDown);
    };
  }, [status, tunnelExpanded]);

  return (
    <main className="wb-main" ref={mainRef}>
      {!status && (
        <div className="wb-header">
          <div>
            <h2>Gemini 网页桥接</h2>
            <p className="wb-subtitle">
              仅限选定工作区（禁止系统盘越权、Shell 与敏感密钥文件），可随时在线切换权限等级。
            </p>
          </div>
          <button className="secondary" onClick={onOpenLocal}>
            使用本机 Antigravity
          </button>
        </div>
      )}

      {status ? (
        <>
          <div className="wb-topbar">
            <div className="wb-topbar-left">
              <button
                ref={tunnelTriggerRef}
                type="button"
                className={`wb-tunnel-trigger ${tunnelStatusClass}`}
                aria-expanded={tunnelExpanded}
                onClick={() => setTunnelOpen(!tunnelExpanded)}
              >
                <span className="wb-dot" aria-hidden="true" />
                <span>{tunnelCapsuleLabel}</span>
                <span className="wb-caret" aria-hidden="true">
                  {tunnelExpanded ? "▴" : "▾"}
                </span>
              </button>
              {status.mcpUrl && (
                <button
                  className="secondary wb-icon-btn"
                  type="button"
                  title={status.mcpUrl}
                  aria-label="复制公网 MCP 地址"
                  onClick={() => void copyText(status.mcpUrl!)}
                >
                  <svg
                    width="13"
                    height="13"
                    viewBox="0 0 16 16"
                    fill="none"
                    aria-hidden="true"
                  >
                    {copiedUrl ? (
                      <path
                        d="M3.2 8.4L6.4 11.6L12.8 4.4"
                        stroke="currentColor"
                        strokeWidth="1.8"
                        strokeLinecap="round"
                        strokeLinejoin="round"
                      />
                    ) : (
                      <>
                        <rect
                          x="5.5"
                          y="5.5"
                          width="8"
                          height="8"
                          rx="1.6"
                          stroke="currentColor"
                          strokeWidth="1.4"
                        />
                        <path
                          d="M10.5 5.5V3.9C10.5 3.13 9.87 2.5 9.1 2.5H3.9C3.13 2.5 2.5 3.13 2.5 3.9V9.1C2.5 9.87 3.13 10.5 3.9 10.5H5.5"
                          stroke="currentColor"
                          strokeWidth="1.4"
                        />
                      </>
                    )}
                  </svg>
                  <span>{copiedUrl ? "已复制" : "复制"}</span>
                </button>
              )}
            </div>
            <button
              className="secondary service-stop wb-btn-sm"
              type="button"
              disabled={busy}
              onClick={() =>
                void run(async () => {
                  await invoke("gemini_web_stop");
                  setStaticCreds(null);
                  setTunnelOpen(null);
                  setClearedLogsBeforeMs(0);
                  setMessage("已停止网页桥接，所有待审请求与会话已作废。");
                })
              }
            >
              停止
            </button>
          </div>

          {tunnelExpanded && (
            <div ref={tunnelPopoverRef} className="wb-tunnel-popover">
              {tunnel.detail && (
                <p className="wb-detail" style={{ margin: 0 }}>
                  {tunnel.detail}
                </p>
              )}
              {status.mcpUrl ? (
                <div className="wb-url-row">
                  <code className="wb-url-code">{status.mcpUrl}</code>
                  <button
                    className="primary wb-btn-sm"
                    type="button"
                    onClick={() => void copyText(status.mcpUrl!)}
                  >
                    {copiedUrl ? "已复制" : "复制 MCP 地址"}
                  </button>
                </div>
              ) : (
                <div className="wb-muted wb-small">正在等待公网 HTTPS 地址就绪…</div>
              )}
              <div className="wb-tunnel-meta">
                <span>
                  本机端口：<code>http://127.0.0.1:{status.port}/mcp</code>
                </span>
              </div>
              <label className="wb-check" style={{ marginTop: 0 }}>
                <input
                  type="checkbox"
                  disabled={busy}
                  checked={currentAutoStart}
                  onChange={(e) => {
                    const enabled = e.target.checked;
                    void run(async () => {
                      setAutoStart(enabled);
                      setMessage(
                        await invoke<string>("gemini_web_set_auto_start", {
                          enabled,
                        }),
                      );
                    });
                  }}
                />
                <span>启动软件时自动开启网页桥接（自动恢复上次目录、固定端口与已持久化会话）</span>
              </label>
            </div>
          )}

          <section className="wb-card wb-hero-card">
            <div className="wb-workspace-hero">
              <div className="wb-workspace-info">
                <div className="wb-workspace-label">当前授权目录</div>
                <div className="wb-workspace-name" title={status.folder}>
                  {folderDisplayName(status.folder)}
                </div>
                <div className="wb-workspace-full">{status.folder}</div>
              </div>
              <button
                className="primary wb-btn-sm"
                type="button"
                disabled={busy}
                onClick={() =>
                  void run(async () => {
                    const chosen = await invoke<string | null>("gemini_web_choose_folder");
                    if (chosen) await switchFolderHot(chosen);
                  })
                }
              >
                切换目录
              </button>
            </div>

            {quickSwitchFolders.length > 0 && (
              <div className="wb-recent-row">
                <span className="wb-muted wb-small">最近目录：</span>
                {quickSwitchFolders.map((item) => (
                  <button
                    key={item}
                    type="button"
                    className="wb-recent-chip"
                    disabled={busy}
                    title={item}
                    onClick={() => void run(() => switchFolderHot(item))}
                  >
                    {shortFolderLabel(item)}
                  </button>
                ))}
              </div>
            )}

            <div className="wb-perm-row">
              <div className="wb-segmented" role="radiogroup" aria-label="实时权限模式">
                {(["approval", "autoRead", "directReadWrite"] as const).map((lvl) => (
                  <button
                    key={lvl}
                    type="button"
                    role="radio"
                    aria-checked={currentPerm === lvl}
                    disabled={busy}
                    className={`wb-seg-btn ${currentPerm === lvl ? "selected" : ""}`}
                    onClick={() =>
                      void run(async () => {
                        setPermissionLevel(lvl);
                        setMessage(
                          await invoke<string>("gemini_web_set_permission", {
                            permissionLevel: lvl,
                          }),
                        );
                      })
                    }
                  >
                    {shortPermissionLabels[lvl]}
                  </button>
                ))}
              </div>
              <p
                className={`wb-perm-hint ${
                  currentPerm === "directReadWrite" ? "wb-perm-hint-warn" : ""
                }`}
              >
                {currentPerm === "approval" ? (
                  "每次读取、创建和修改均需电脑端确认（若工具列表未刷新可在 Gemini 中重连一次）。"
                ) : currentPerm === "autoRead" ? (
                  "自动放行读取、搜索与只读 Git；创建和修改文件仍需电脑端确认。"
                ) : (
                  <>
                    直接读写模式已启用：仍屏蔽 <code>.env</code>、私钥与工作区外路径，所有修改均支持下方一键撤销。
                  </>
                )}
              </p>
            </div>
          </section>

          {pendingOAuth.length > 0 && (
            <section className="wb-section">
              <div className="wb-section-head">
                <h3>待你确认的 OAuth 登录（{pendingOAuth.length}）</h3>
              </div>
              {pendingOAuth.map((req) => (
                <div className="wb-oauth-card" key={req.reqId}>
                  <div className="wb-oauth-top">
                    <div>
                      <strong>{req.clientName}</strong>
                      <span className="wb-muted"> · 回调域名 {req.redirectHost}</span>
                    </div>
                    <span className="wb-countdown">
                      剩余 {formatRemaining(req.expiresAtMs, nowMs)}
                    </span>
                  </div>
                  <div className="wb-oauth-code-row">
                    <span className="wb-muted">核对浏览器页面验证码：</span>
                    <code className="wb-verify-code">{req.verifyCode}</code>
                  </div>
                  <div className="wb-muted wb-small">
                    权限范围：<code>{req.scope}</code>
                    {req.isLoopback ? " · 注意：此客户端使用本机回环回调地址" : ""}
                  </div>
                  <div className="inline-actions wb-actions-top">
                    <button
                      className="secondary"
                      disabled={busy}
                      onClick={() =>
                        void run(async () =>
                          setMessage(
                            await invoke<string>("gemini_web_oauth_decide", {
                              reqId: req.reqId,
                              approve: false,
                            }),
                          ),
                        )
                      }
                    >
                      拒绝
                    </button>
                    <button
                      className="primary"
                      disabled={busy}
                      onClick={() =>
                        void run(async () =>
                          setMessage(
                            await invoke<string>("gemini_web_oauth_decide", {
                              reqId: req.reqId,
                              approve: true,
                            }),
                          ),
                        )
                      }
                    >
                      批准登录
                    </button>
                  </div>
                </div>
              ))}
            </section>
          )}

          {pendingFiles.length > 0 && (
            <section className="wb-section">
              <div className="wb-section-head">
                <h3>待你确认的文件操作（{pendingFiles.length}）</h3>
                <div className="inline-actions">
                  <button
                    className="secondary wb-mini-btn"
                    disabled={busy}
                    onClick={() =>
                      void run(async () =>
                        setMessage(
                          await invoke<string>("gemini_web_review_all", {
                            approve: false,
                          }),
                        ),
                      )
                    }
                  >
                    全部拒绝
                  </button>
                  <button
                    className="primary wb-mini-btn"
                    disabled={busy}
                    onClick={() =>
                      void run(async () =>
                        setMessage(
                          await invoke<string>("gemini_web_review_all", {
                            approve: true,
                          }),
                        ),
                      )
                    }
                  >
                    全部批准
                  </button>
                </div>
              </div>
              {pendingFiles.map((p) => {
                const isOpen = expanded === p.id;
                const showFull = Boolean(fullTextMode[p.id]);
                const diffRows =
                  isOpen && p.action === "replace" && p.before !== null && p.after !== null
                    ? collapseDiffContext(computeLineDiff(p.before, p.after))
                    : null;
                return (
                  <div className="wb-ticket-card" key={p.id}>
                    <div className="wb-ticket-head">
                      <button
                        className="wb-ticket-toggle"
                        type="button"
                        onClick={() => setExpanded(isOpen ? null : p.id)}
                      >
                        <span className={`wb-action-tag wb-action-${p.action}`}>
                          {actionLabels[p.action]}
                        </span>
                        <code className="wb-ticket-path">{p.path}</code>
                      </button>
                      <span className="wb-countdown">
                        {formatRemaining(p.expiresAtMs, nowMs)}
                      </span>
                    </div>

                    {isOpen && (
                      <div className="wb-ticket-body">
                        {diffRows && !showFull ? (
                          <>
                            <div className="wb-diff-bar">
                              <span>代码变更对比（仅展示修改上下文）</span>
                              <button
                                className="ghost wb-mini-btn"
                                type="button"
                                onClick={() =>
                                  setFullTextMode((m) => ({ ...m, [p.id]: true }))
                                }
                              >
                                查看完整前后文本
                              </button>
                            </div>
                            <div className="wb-diff-view">
                              {diffRows.map((row, idx) =>
                                row.kind === "hunk" ? (
                                  <div className="wb-diff-hunk" key={`h-${idx}`}>
                                    ⋯ 省略 {row.omitted} 行未变更内容 ⋯
                                  </div>
                                ) : (
                                  <div
                                    className={`wb-diff-line wb-diff-${row.kind}`}
                                    key={`l-${idx}`}
                                  >
                                    <span className="wb-diff-ln">
                                      {row.oldLine ?? ""}
                                    </span>
                                    <span className="wb-diff-ln">
                                      {row.newLine ?? ""}
                                    </span>
                                    <span className="wb-diff-sign">
                                      {row.kind === "add"
                                        ? "+"
                                        : row.kind === "del"
                                          ? "-"
                                          : " "}
                                    </span>
                                    <span className="wb-diff-text">{row.text}</span>
                                  </div>
                                ),
                              )}
                            </div>
                          </>
                        ) : (
                          <>
                            {p.action === "replace" && (
                              <div className="wb-diff-bar">
                                <span>完整文本对比</span>
                                <button
                                  className="ghost wb-mini-btn"
                                  type="button"
                                  onClick={() =>
                                    setFullTextMode((m) => ({ ...m, [p.id]: false }))
                                  }
                                >
                                  返回行级 Diff
                                </button>
                              </div>
                            )}
                            {p.before !== null && (
                              <>
                                <p className="wb-pre-label">
                                  {p.action === "read"
                                    ? "将发送给 Gemini 的完整文本"
                                    : "修改前"}
                                </p>
                                <pre className="wb-pre">{p.before}</pre>
                              </>
                            )}
                            {p.after !== null && (
                              <>
                                <p className="wb-pre-label">将写入的文本</p>
                                <pre className="wb-pre">{p.after}</pre>
                              </>
                            )}
                          </>
                        )}

                        <div className="inline-actions wb-actions-top">
                          <button
                            className="secondary"
                            disabled={busy}
                            onClick={() =>
                              void run(async () =>
                                setMessage(
                                  await invoke<string>("gemini_web_review", {
                                    id: p.id,
                                    approve: false,
                                  }),
                                ),
                              )
                            }
                          >
                            拒绝
                          </button>
                          <button
                            className="primary"
                            disabled={busy}
                            onClick={() =>
                              void run(async () =>
                                setMessage(
                                  await invoke<string>("gemini_web_review", {
                                    id: p.id,
                                    approve: true,
                                  }),
                                ),
                              )
                            }
                          >
                            确认{p.action === "read" ? "分享" : "写入"}
                          </button>
                        </div>
                      </div>
                    )}
                  </div>
                );
              })}
            </section>
          )}

          <section className="wb-tabs-card">
            <div className="wb-tab-bar" role="tablist" aria-label="运行详情与工具面板">
              <button
                type="button"
                role="tab"
                aria-selected={activeTab === "changes"}
                className={`wb-tab-btn ${activeTab === "changes" ? "active" : ""}`}
                onClick={() => setActiveTab("changes")}
              >
                变更与撤销（{recentChanges.length}）
              </button>
              <button
                type="button"
                role="tab"
                aria-selected={activeTab === "presets"}
                className={`wb-tab-btn ${activeTab === "presets" ? "active" : ""}`}
                onClick={() => setActiveTab("presets")}
              >
                预设命令（{currentPresets.length}）
              </button>
              {status.authMode === "builtin" && (
                <button
                  type="button"
                  role="tab"
                  aria-selected={activeTab === "oauth"}
                  className={`wb-tab-btn ${activeTab === "oauth" ? "active" : ""}`}
                  onClick={() => setActiveTab("oauth")}
                >
                  OAuth 凭据（{approvedClients.length}）
                </button>
              )}
              <button
                type="button"
                role="tab"
                aria-selected={activeTab === "logs"}
                className={`wb-tab-btn ${activeTab === "logs" ? "active" : ""}`}
                onClick={() => setActiveTab("logs")}
              >
                诊断日志（{logs.length}）
              </button>
            </div>

            <div className="wb-tab-panel" role="tabpanel">
              {activeTab === "changes" && (
                <>
                  {recentChanges.length === 0 ? (
                    <p className="wb-muted wb-small" style={{ margin: 0 }}>
                      暂无文件修改记录；通过审批或直接读写修改文件后会显示在这里，支持随时对比差异并一键撤销。
                    </p>
                  ) : (
                    recentChanges.map((chg) => {
                      const openDiff = expandedChange === chg.id;
                      const rows = openDiff
                        ? collapseDiffContext(computeLineDiff(chg.before ?? "", chg.after))
                        : null;
                      const tagKind =
                        chg.action === "create"
                          ? "create"
                          : chg.action === "delete"
                            ? "delete"
                            : "replace";
                      return (
                        <div className="wb-ticket-card" key={chg.id}>
                          <div className="wb-ticket-head">
                            <button
                              className="wb-ticket-toggle"
                              type="button"
                              onClick={() => setExpandedChange(openDiff ? null : chg.id)}
                            >
                              <span className={`wb-action-tag wb-action-${tagKind}`}>
                                {actionLabels[chg.action]}
                              </span>
                              <code className="wb-ticket-path">{chg.path}</code>
                            </button>
                            <div className="inline-actions">
                              <span className="wb-log-ts">{formatLogTime(chg.createdAtMs)}</span>
                              {chg.reverted ? (
                                <span className="wb-reverted-tag">已撤销</span>
                              ) : (
                                <button
                                  className="secondary wb-mini-btn"
                                  disabled={busy}
                                  onClick={() =>
                                    void run(async () =>
                                      setMessage(
                                        await invoke<string>("gemini_web_revert_change", {
                                          id: chg.id,
                                        }),
                                      ),
                                    )
                                  }
                                >
                                  撤销此修改
                                </button>
                              )}
                            </div>
                          </div>
                          {rows && (
                            <div className="wb-ticket-body">
                              <div className="wb-diff-view">
                                {rows.map((row, idx) =>
                                  row.kind === "hunk" ? (
                                    <div className="wb-diff-hunk" key={`ch-${idx}`}>
                                      ⋯ 省略 {row.omitted} 行未变更内容 ⋯
                                    </div>
                                  ) : (
                                    <div
                                      className={`wb-diff-line wb-diff-${row.kind}`}
                                      key={`cl-${idx}`}
                                    >
                                      <span className="wb-diff-ln">{row.oldLine ?? ""}</span>
                                      <span className="wb-diff-ln">{row.newLine ?? ""}</span>
                                      <span className="wb-diff-sign">
                                        {row.kind === "add"
                                          ? "+"
                                          : row.kind === "del"
                                            ? "-"
                                            : " "}
                                      </span>
                                      <span className="wb-diff-text">{row.text}</span>
                                    </div>
                                  ),
                                )}
                              </div>
                            </div>
                          )}
                        </div>
                      );
                    })
                  )}
                </>
              )}

              {activeTab === "presets" && (
                <>
                  <p className="wb-muted wb-small" style={{ margin: 0 }}>
                    允许 Gemini 在当前授权目录内执行你显式配置的测试/构建命令（底层无 Shell、60 秒超时、自动剥离 ANSI 颜色码）。新增或删除后如工具列表未刷新，可在 Gemini 中重连一次应用。
                  </p>

                  {currentPresets.length > 0 && (
                    <div className="wb-client-list">
                      {currentPresets.map((preset) => (
                        <div className="wb-client-row" key={preset.name}>
                          <div>
                            <strong>{preset.name}</strong>
                            <div className="wb-muted wb-small">
                              <code>{[preset.command, ...preset.args].join(" ")}</code>
                              {preset.description ? ` · ${preset.description}` : ""}
                            </div>
                          </div>
                          <button
                            className="secondary wb-mini-btn"
                            type="button"
                            disabled={busy}
                            onClick={() =>
                              void run(() =>
                                savePresets(
                                  currentPresets.filter(
                                    (item) =>
                                      item.name.toLowerCase() !== preset.name.toLowerCase(),
                                  ),
                                ),
                              )
                            }
                          >
                            删除
                          </button>
                        </div>
                      ))}
                    </div>
                  )}

                  <div className="wb-recent-row" style={{ marginTop: 0 }}>
                    <span className="wb-muted wb-small">一键添加常用模板：</span>
                    {presetTemplates.map((tpl) => {
                      const exists = currentPresets.some(
                        (item) => item.name.toLowerCase() === tpl.name.toLowerCase(),
                      );
                      return (
                        <button
                          key={tpl.name}
                          type="button"
                          className="wb-recent-chip"
                          disabled={busy || exists}
                          title={[tpl.command, ...tpl.args].join(" ")}
                          onClick={() =>
                            void run(() => savePresets([...currentPresets, tpl]))
                          }
                        >
                          + {tpl.name}
                        </button>
                      );
                    })}
                  </div>

                  <div className="wb-static-box">
                    <div className="wb-preset-grid">
                      <input
                        type="text"
                        value={presetName}
                        placeholder="预设名称（如 unit-test）"
                        onChange={(e) => setPresetName(e.target.value)}
                      />
                      <input
                        type="text"
                        value={presetCommand}
                        placeholder="可执行程序（如 cargo / npm / pytest）"
                        onChange={(e) => setPresetCommand(e.target.value)}
                      />
                      <input
                        type="text"
                        value={presetArgsText}
                        placeholder="参数（空格分隔，如 test -- --nocapture）"
                        onChange={(e) => setPresetArgsText(e.target.value)}
                      />
                      <input
                        type="text"
                        value={presetDesc}
                        placeholder="说明（可选）"
                        onChange={(e) => setPresetDesc(e.target.value)}
                      />
                      <div className="wb-preset-grid-actions">
                        <button
                          className="secondary wb-btn-sm"
                          type="button"
                          disabled={busy || !presetName.trim() || !presetCommand.trim()}
                          onClick={() =>
                            void run(async () => {
                              const nextItem: PresetCommand = {
                                name: presetName.trim(),
                                command: presetCommand.trim(),
                                args: splitPresetArgs(presetArgsText),
                                description: presetDesc.trim(),
                              };
                              await savePresets([...currentPresets, nextItem]);
                              setPresetName("");
                              setPresetCommand("");
                              setPresetArgsText("");
                              setPresetDesc("");
                            })
                          }
                        >
                          添加预设
                        </button>
                      </div>
                    </div>
                  </div>
                </>
              )}

              {activeTab === "oauth" && status.authMode === "builtin" && (
                <>
                  {approvedClients.length > 0 && (
                    <div className="wb-client-list">
                      {approvedClients.map((c) => (
                        <div className="wb-client-row" key={c.id}>
                          <div>
                            <strong>{c.name}</strong>
                            <div className="wb-muted wb-small">
                              {c.redirectHosts.join(", ")} · {c.scope}
                            </div>
                          </div>
                          <button
                            className="secondary wb-mini-btn"
                            disabled={busy}
                            onClick={() =>
                              void run(async () =>
                                setMessage(
                                  await invoke<string>("gemini_web_oauth_revoke", {
                                    clientId: c.id,
                                  }),
                                ),
                              )
                            }
                          >
                            撤销
                          </button>
                        </div>
                      ))}
                      <div className="inline-actions">
                        <button
                          className="secondary service-stop wb-mini-btn"
                          disabled={busy}
                          onClick={() =>
                            void run(async () =>
                              setMessage(
                                await invoke<string>("gemini_web_oauth_revoke", {
                                  clientId: null,
                                }),
                              ),
                            )
                          }
                        >
                          撤销全部客户端
                        </button>
                      </div>
                    </div>
                  )}

                  <div className="wb-static-box" style={approvedClients.length === 0 ? { borderTop: 0, paddingTop: 0 } : undefined}>
                    <p className="wb-muted wb-small" style={{ marginTop: 0 }}>
                      如果 Gemini 页面要求手动填写 OAuth Client ID / Secret（未使用自动动态注册），可在此生成静态凭据：
                    </p>
                    <div className="wb-static-grid">
                      <input
                        type="text"
                        value={staticName}
                        placeholder="客户端名称"
                        onChange={(e) => setStaticName(e.target.value)}
                      />
                      <input
                        type="text"
                        value={staticRedirect}
                        placeholder="回调地址（例如 https://...）"
                        onChange={(e) => setStaticRedirect(e.target.value)}
                      />
                      <button
                        className="secondary"
                        type="button"
                        disabled={busy || !staticRedirect.trim()}
                        onClick={() =>
                          void run(async () => {
                            const creds = await invoke<StaticClientCreds>(
                              "gemini_web_oauth_create_static_client",
                              { name: staticName, redirectUri: staticRedirect },
                            );
                            setStaticCreds(creds);
                          })
                        }
                      >
                        生成静态凭据
                      </button>
                    </div>
                    {staticCreds && (
                      <div className="wb-static-result">
                        <div>
                          Client ID: <code>{staticCreds.clientId}</code>
                        </div>
                        <div>
                          Client Secret: <code>{staticCreds.clientSecret}</code>
                        </div>
                      </div>
                    )}
                  </div>
                </>
              )}

              {activeTab === "logs" && (
                <>
                  <div className="wb-log-toolbar">
                    <span className="wb-muted wb-small">
                      共 {visibleLogs.length} 条{toolsOnlyLogs ? "工具调用" : "日志"}
                    </span>
                    <div className="inline-actions">
                      <button
                        type="button"
                        aria-pressed={toolsOnlyLogs}
                        className={`wb-recent-chip ${toolsOnlyLogs ? "selected" : ""}`}
                        onClick={() => setToolsOnlyLogs((v) => !v)}
                      >
                        仅看工具调用
                      </button>
                      <button
                        type="button"
                        className="secondary wb-mini-btn"
                        disabled={visibleLogs.length === 0}
                        onClick={() => {
                          const maxTs = logs.reduce((m, e) => Math.max(m, e.tsMs), 0);
                          setClearedLogsBeforeMs(Math.max(maxTs, Date.now()));
                        }}
                      >
                        清空
                      </button>
                    </div>
                  </div>
                  <div className="wb-log-list">
                    {visibleLogs.length === 0 ? (
                      <p className="wb-muted" style={{ margin: 0 }}>
                        暂无日志
                      </p>
                    ) : (
                      [...visibleLogs].reverse().map((entry, idx) => (
                        <div className="wb-log-row" key={`${entry.tsMs}-${idx}`}>
                          <span className="wb-log-ts">{formatLogTime(entry.tsMs)}</span>
                          <span>{entry.message}</span>
                        </div>
                      ))
                    )}
                  </div>
                </>
              )}
            </div>
          </section>
        </>
      ) : (
        <section className="wb-card">
          <div className="wb-step">
            <div className="wb-step-title">1. 选择允许 Gemini 访问的本地工作区</div>
            <div className="wb-folder-row">
              <button
                className="secondary"
                disabled={busy}
                onClick={() =>
                  void run(async () => {
                    const chosen = await invoke<string | null>(
                      "gemini_web_choose_folder",
                    );
                    if (chosen) setFolder(chosen);
                  })
                }
              >
                选择工作区目录
              </button>
              <code className="wb-folder-path">{folder || "尚未选择目录"}</code>
            </div>
            {displayedRecentFolders.length > 0 && (
              <div className="wb-recent-row">
                <span className="wb-muted wb-small">最近使用：</span>
                {displayedRecentFolders.map((item) => (
                  <button
                    key={item}
                    type="button"
                    className={`wb-recent-chip ${item.toLowerCase() === folder.toLowerCase() ? "selected" : ""}`}
                    disabled={busy}
                    title={item}
                    onClick={() => setFolder(item)}
                  >
                    {shortFolderLabel(item)}
                  </button>
                ))}
              </div>
            )}
          </div>

          <div className="wb-step">
            <div className="wb-step-title">2. 选择公网接入方式</div>
            <div className="wb-mode-grid">
              {(["cloudflare", "tailscale", "external"] as const).map((mode) => (
                <button
                  key={mode}
                  type="button"
                  className={`choice ${tunnelMode === mode ? "selected" : ""}`}
                  onClick={() => setTunnelMode(mode)}
                >
                  {tunnelLabels[mode]}
                </button>
              ))}
            </div>
            <p className="wb-muted wb-small">
              {tunnelMode === "cloudflare"
                ? "首次启动自动下载并校验官方 cloudflared，生成临时 https://*.trycloudflare.com 地址，无需额外配置。"
                : tunnelMode === "tailscale"
                  ? "使用本机已登录的 Tailscale Funnel，生成固定不变的 https://<节点名>.ts.net 地址。"
                  : "由你自己通过 Caddy / Nginx 等反向代理转发至本机回环端口。"}
            </p>
          </div>

          <div className="wb-step">
            <div className="wb-step-title">3. 选择 Gemini 文件权限级别</div>
            <div className="wb-mode-grid">
              {(["approval", "autoRead", "directReadWrite"] as const).map((lvl) => (
                <button
                  key={lvl}
                  type="button"
                  className={`choice ${permissionLevel === lvl ? "selected" : ""}`}
                  onClick={() => setPermissionLevel(lvl)}
                >
                  {permissionLabels[lvl]}
                </button>
              ))}
            </div>
            <p className="wb-muted wb-small">
              {permissionLevel === "approval"
                ? "最严格模式：每次读取、创建和修改都需要你在电脑端手动点击确认。"
                : permissionLevel === "autoRead"
                  ? "推荐日常模式：允许 Gemini 直接搜索和读取非密钥文件；创建和修改文件仍需你确认。"
                  : "高效开发模式：允许 Gemini 直接读取、创建和编辑工作区文件，同时自动保留每次修改快照供一键撤销。"}
            </p>
            <label className="wb-check">
              <input
                type="checkbox"
                checked={allowListFiles}
                onChange={(e) => setAllowListFiles(e.target.checked)}
              />
              <span>允许列出工作区文件名（仅相对路径与字节数，绝不暴露文件内容与密钥文件）</span>
            </label>
            <label className="wb-check">
              <input
                type="checkbox"
                checked={wakeOnApproval}
                onChange={(e) => setWakeOnApproval(e.target.checked)}
              />
              <span>后台运行时收到登录或文件审批请求自动弹出窗口</span>
            </label>
            <label className="wb-check">
              <input
                type="checkbox"
                checked={autoStart}
                onChange={(e) => setAutoStart(e.target.checked)}
              />
              <span>启动软件时自动开启网页桥接（配合 Tailscale Funnel 实现免重连）</span>
            </label>
          </div>

          {tunnelMode === "external" && (
            <div className="wb-step">
              <div className="wb-step-title">4. 自定义反代与 OAuth 配置</div>
              <div className="wb-auth-toggle">
                <button
                  type="button"
                  className={`choice ${authMode === "builtin" ? "selected" : ""}`}
                  onClick={() => setAuthMode("builtin")}
                >
                  内置 OAuth 2.1（推荐）
                </button>
                <button
                  type="button"
                  className={`choice ${authMode === "external" ? "selected" : ""}`}
                  onClick={() => setAuthMode("external")}
                >
                  外部 OAuth（RFC 7662）
                </button>
              </div>
              {effectiveAuthMode === "builtin" ? (
                <label className="field">
                  <span>{externalFields[0][1]}</span>
                  <input
                    value={form.publicUrl}
                    type="text"
                    autoComplete="off"
                    placeholder="https://your-domain.example/mcp"
                    onChange={(e) =>
                      setForm({ ...form, publicUrl: e.target.value })
                    }
                  />
                </label>
              ) : (
                externalFields.map(([key, label]) => (
                  <label className="field" key={key}>
                    <span>{label}</span>
                    <input
                      value={form[key]}
                      type={key === "introspectionSecret" ? "password" : "text"}
                      autoComplete="off"
                      onChange={(e) =>
                        setForm({ ...form, [key]: e.target.value })
                      }
                    />
                  </label>
                ))
              )}
            </div>
          )}

          <div className="wb-start-row">
            <button
              className="primary"
              disabled={busy || !canStart}
              onClick={() =>
                void run(async () => {
                  await invoke("gemini_web_start", {
                    config: {
                      folder,
                      tunnelMode,
                      authMode: effectiveAuthMode,
                      permissionLevel,
                      allowListFiles,
                      wakeOnApproval,
                      autoStart,
                      ...form,
                    },
                  });
                  setForm((prev) => ({ ...prev, introspectionSecret: "" }));
                })
              }
            >
              启动网页桥接
            </button>
          </div>
        </section>
      )}

      {toast && (
        <div
          className={`wb-toast ${toast.isError ? "wb-toast-error" : ""}`}
          role={toast.isError ? "alert" : "status"}
        >
          <span>{toast.text}</span>
          <button
            type="button"
            className="wb-toast-close"
            aria-label="关闭提示"
            onClick={() => setToast(null)}
          >
            ×
          </button>
        </div>
      )}
    </main>
  );
}
