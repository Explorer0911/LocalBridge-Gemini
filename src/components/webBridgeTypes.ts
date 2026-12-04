export type BridgeChannel = "web" | "local";
export type TunnelMode = "tailscale" | "local";
export type TailscaleEngine = "embedded" | "system";
export type PermissionLevel = "approval" | "autoRead" | "directReadWrite";
export type WebBridgePage = "web" | "aistudio";
export type WebBridgeModal = "projects" | "settings" | "diagnostics" | "context" | null;

export type PresetCommand = {
  name: string;
  command: string;
  args: string[];
  description: string;
};

export type SavedConfig = {
  tailscaleEngine?: TailscaleEngine;
  tailscaleHostname?: string;
  localPort?: number;
  extensionOrigin?: string | null;
  folder: string;
  localFolder?: string;
  localPermissionLevel?: PermissionLevel;
  localAutoStart?: boolean;
  recentFolders?: string[];
  tunnelMode: TunnelMode;
  rememberFolders: boolean;
  permissionLevel: PermissionLevel;
  shellAutoApprove?: boolean;
  localShellAutoApprove?: boolean;
  allowListFiles: boolean;
  wakeOnApproval: boolean;
  autoStart?: boolean;
  presets?: PresetCommand[];
};

export type TunnelSnapshot = {
  authUrl?: string | null;
  mode: TunnelMode;
  state: string;
  publicBaseUrl: string | null;
  detail: string | null;
  severity: "warn" | "error" | null;
};

export type PendingOAuth = {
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

export type ApprovedClient = {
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

export type StaticClientCreds = {
  clientId: string;
  clientSecret: string;
  redirectUri: string;
  name: string;
};

export type Preview = {
  id: string;
  path: string;
  action: "read" | "create" | "replace" | "shell";
  before: string | null;
  after: string | null;
  createdAtMs: number;
  expiresAtMs: number;
};

export type FileChangeRecord = {
  id: string;
  action: "create" | "edit" | "write" | "replace" | "delete";
  path: string;
  before: string | null;
  after: string;
  afterSha256: string;
  createdAtMs: number;
  reverted: boolean;
};

export type LogEntry = {
  tsMs: number;
  message: string;
};

export type WebBridgeStatus = {
  webRunning?: boolean;
  localRunning?: boolean;
  localLogs?: LogEntry[];
  localRecentChanges?: FileChangeRecord[];
  localPending?: Preview[];
  localPresetTasks?: WebBridgeStatus["presetTasks"];
  tailscaleEngine?: TailscaleEngine;
  port: number;
  folder: string;
  localFolder?: string;
  localPermissionLevel?: PermissionLevel;
  localAutoStart?: boolean;
  recentFolders: string[];
  rememberFolders: boolean;
  permissionLevel: PermissionLevel;
  shellAutoApprove?: boolean;
  localShellAutoApprove?: boolean;
  allowListFiles: boolean;
  autoStart?: boolean;
  presets?: PresetCommand[];
  tunnel: TunnelSnapshot;
  mcpUrl: string | null;
  localMcpUrl?: string | null;
  presetTasks?: {
    task_id: string;
    preset: string;
    state: "starting" | "running" | "succeeded" | "failed" | "cancelled" | "timed_out";
    terminal: boolean;
    exit_code: number | null;
    created_at_ms: number;
    finished_at_ms: number | null;
    cancellation_requested: boolean;
    stdout_bytes: number;
    stderr_bytes: number;
  }[];
  pendingOAuth: PendingOAuth[];
  approvedClients: ApprovedClient[];
  pending: Preview[];
  recentChanges: FileChangeRecord[];
  logs: LogEntry[];
};

export const presetTemplates: PresetCommand[] = [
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

export const actionLabels: Record<Preview["action"] | FileChangeRecord["action"], string> = {
  read: "分享读取",
  create: "创建文件",
  replace: "替换文件",
  write: "写入文件",
  edit: "编辑文件",
  delete: "删除文件",
  shell: "执行命令",
};

export const shortPermissionLabels: Record<PermissionLevel, string> = {
  approval: "全审批",
  autoRead: "自动读 · 写审批",
  directReadWrite: "直接读写",
};

export const TOOL_LOG_PREFIXES = [
  "MCP 工具调用:",
  "MCP 只读 Git:",
  "直接",
  "批量",
  "提取文件大纲:",
  "搜索文件:",
  "查找文件:",
  "移动文件:",
  "执行预设命令:",
  "预设命令完成:",
  "预设命令失败:",
  "执行 PowerShell:",
  "PowerShell 完成:",
  "PowerShell 失败:",
  "待审批 PowerShell 命令:",
  "自动允许读取:",
  "待审批文件操作",
];

export function isToolCallLog(msg: string): boolean {
  return TOOL_LOG_PREFIXES.some((prefix) => msg.startsWith(prefix));
}

export type ActivityOutcome = "ok" | "pending" | "error" | "info";

export type ParsedActivity = {
  action: string;
  detail: string;
  outcome: ActivityOutcome;
  statusLabel: string;
};

const ACTIVITY_PATTERNS: Array<{
  prefix: string;
  action: string;
  outcome: ActivityOutcome;
  statusLabel: string;
}> = [
  { prefix: "MCP 工具调用:", action: "工具调用", outcome: "ok", statusLabel: "完成" },
  { prefix: "MCP 只读 Git:", action: "Git 只读", outcome: "ok", statusLabel: "完成" },
  { prefix: "直接读取文件:", action: "文件读取", outcome: "ok", statusLabel: "完成" },
  { prefix: "批量读取文件:", action: "批量读取", outcome: "ok", statusLabel: "完成" },
  { prefix: "自动允许读取:", action: "文件读取", outcome: "ok", statusLabel: "完成" },
  { prefix: "提取文件大纲:", action: "文件大纲", outcome: "ok", statusLabel: "完成" },
  { prefix: "搜索文件:", action: "搜索文本", outcome: "ok", statusLabel: "完成" },
  { prefix: "查找文件:", action: "查找文件", outcome: "ok", statusLabel: "完成" },
  { prefix: "直接编辑文件:", action: "文件编辑", outcome: "ok", statusLabel: "完成" },
  { prefix: "直接写入文件:", action: "文件写入", outcome: "ok", statusLabel: "完成" },
  { prefix: "直接创建文件:", action: "创建文件", outcome: "ok", statusLabel: "完成" },
  { prefix: "直接替换文件:", action: "文件替换", outcome: "ok", statusLabel: "完成" },
  { prefix: "直接删除文件:", action: "删除文件", outcome: "ok", statusLabel: "完成" },
  { prefix: "移动文件:", action: "移动文件", outcome: "ok", statusLabel: "完成" },
  { prefix: "执行预设命令:", action: "运行命令", outcome: "pending", statusLabel: "运行中" },
  { prefix: "预设命令完成:", action: "运行命令", outcome: "ok", statusLabel: "完成" },
  { prefix: "预设命令失败:", action: "运行命令", outcome: "error", statusLabel: "失败" },
  { prefix: "执行 PowerShell:", action: "执行命令", outcome: "pending", statusLabel: "运行中" },
  { prefix: "PowerShell 完成:", action: "执行命令", outcome: "ok", statusLabel: "完成" },
  { prefix: "PowerShell 失败:", action: "执行命令", outcome: "error", statusLabel: "失败" },
  { prefix: "待审批 PowerShell 命令:", action: "待确认命令", outcome: "pending", statusLabel: "待确认" },
  { prefix: "待审批文件操作", action: "待确认", outcome: "pending", statusLabel: "待确认" },
];

export function parseActivityLog(message: string): ParsedActivity {
  for (const rule of ACTIVITY_PATTERNS) {
    if (message.startsWith(rule.prefix)) {
      const rest = message.slice(rule.prefix.length).replace(/^[:：\s]+/, "").trim();
      const presetResult =
        rule.prefix === "预设命令完成:" || rule.prefix === "PowerShell 完成:"
          ? rest.match(/\(code=(?:Some\((-?\d+)\)|None), \d+ms(?:, (超时|已取消))?\)$/)
          : null;
      const statusLabel = presetResult?.[2]
        ?? (presetResult && presetResult[1] !== "0" ? "失败" : rule.statusLabel);
      return {
        action: rule.action,
        detail: rest || message,
        outcome: statusLabel === rule.statusLabel ? rule.outcome : "error",
        statusLabel,
      };
    }
  }
  const isError =
    message.includes("拒绝") ||
    message.includes("失败") ||
    message.includes("异常") ||
    message.includes("错误");
  return {
    action: "系统状态",
    detail: message,
    outcome: isError ? "error" : "info",
    statusLabel: isError ? "异常" : "记录",
  };
}

export function splitPresetArgs(raw: string): string[] {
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

export function formatRemaining(expiresAtMs: number, nowMs: number): string {
  const secs = Math.max(0, Math.floor((expiresAtMs - nowMs) / 1000));
  const m = Math.floor(secs / 60);
  const s = secs % 60;
  return `${m}:${String(s).padStart(2, "0")}`;
}

export function formatLogTime(tsMs: number, includeSeconds = true): string {
  try {
    return new Date(tsMs).toLocaleTimeString(
      "zh-CN",
      includeSeconds
        ? { hour12: false }
        : { hour12: false, hour: "2-digit", minute: "2-digit" },
    );
  } catch {
    return "";
  }
}
