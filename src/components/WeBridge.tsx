import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { useCallback, useEffect, useRef, useState } from "react";
import { ProjectSwitcherModal } from "./ProjectSwitcherModal";
import { WebBridgeDiagnosticsModal } from "./WebBridgeDiagnosticsModal";
import { WebBridgeSettingsModal } from "./WebBridgeSettingsModal";
import { WorkspaceContext } from "./WorkspaceContext";
import { collapseDiffContext, computeLineDiff } from "./webBridgeDiff";
import {
  type BridgeChannel,
  type LogEntry,
  type PermissionLevel,
  type PresetCommand,
  type SavedConfig,
  type StaticClientCreds,
  type TailscaleEngine,
  type WebBridgeModal,
  type WebBridgePage,
  type WebBridgeStatus,
  actionLabels,
  formatLogTime,
  formatRemaining,
  isToolCallLog,
  parseActivityLog,
  channelSlot,
  shortPermissionLabels,
} from "./webBridgeTypes";

export {
  isToolCallLog,
  parseActivityLog,
  type PermissionLevel,
  type PresetCommand as WebBridgePresetCommand,
  type WebBridgeModal,
  type WebBridgePage,
  type WebBridgeStatus,
};

export function GeminiWeb({
  initialStatus = null,
  initialPage,
  initialModal = null,
  initialToast = null,
}: {
  initialStatus?: WebBridgeStatus | null;
  initialPage?: WebBridgePage;
  initialModal?: WebBridgeModal;
  initialToast?: { text: string; isError?: boolean } | null;
}) {
  const [page, setPage] = useState<WebBridgePage>(
    initialPage ?? "web",
  );
  const [activeModal, setActiveModal] = useState<WebBridgeModal>(initialModal);

  const [webFolder, setWebFolder] = useState(initialStatus?.folder ?? "");
  const [localFolder, setLocalFolder] = useState(initialStatus?.localFolder ?? initialStatus?.folder ?? "");
  const [deepseekFolder, setDeepseekFolder] = useState(initialStatus?.deepseekFolder ?? initialStatus?.folder ?? "");
  const [recentFolders, setRecentFolders] = useState<string[]>(
    initialStatus?.recentFolders ?? [],
  );
  const [rememberFolders, setRememberFolders] = useState(
    initialStatus?.rememberFolders ?? true,
  );
  const [tailscaleEngine, setTailscaleEngine] = useState<TailscaleEngine>(
    initialStatus?.tailscaleEngine ?? "embedded",
  );
  const [tailscaleHostname, setTailscaleHostname] = useState("webridge");
  const [tailscaleAuthKey, setTailscaleAuthKey] = useState("");
  const [localPort, setLocalPort] = useState("38450");
  const [deepseekPort, setDeepseekPort] = useState("38451");
  const [extensionOrigin, setExtensionOrigin] = useState("");
  const [deepseekExtensionOrigin, setDeepseekExtensionOrigin] = useState("");
  const [permissionLevel, setPermissionLevel] = useState<PermissionLevel>(
    initialStatus?.permissionLevel ?? "autoRead",
  );
  const [localPermissionLevel, setLocalPermissionLevel] = useState<PermissionLevel>(
    initialStatus?.localPermissionLevel ?? initialStatus?.permissionLevel ?? "autoRead",
  );
  const [deepseekPermissionLevel, setDeepseekPermissionLevel] = useState<PermissionLevel>(
    initialStatus?.deepseekPermissionLevel ?? initialStatus?.permissionLevel ?? "autoRead",
  );
  const [shellAutoApprove, setShellAutoApprove] = useState(
    initialStatus?.shellAutoApprove ?? false,
  );
  const [localShellAutoApprove, setLocalShellAutoApprove] = useState(
    initialStatus?.localShellAutoApprove ?? initialStatus?.shellAutoApprove ?? false,
  );
  const [deepseekShellAutoApprove, setDeepseekShellAutoApprove] = useState(
    initialStatus?.deepseekShellAutoApprove ?? initialStatus?.shellAutoApprove ?? false,
  );
  const [allowListFiles, setAllowListFiles] = useState(
    initialStatus?.allowListFiles ?? true,
  );
  const [wakeOnApproval, setWakeOnApproval] = useState(true);
  const [autoStart, setAutoStart] = useState(initialStatus?.autoStart ?? false);
  const [localAutoStart, setLocalAutoStart] = useState(initialStatus?.localAutoStart ?? false);
  const [deepseekAutoStart, setDeepseekAutoStart] = useState(initialStatus?.deepseekAutoStart ?? false);
  const [presets, setPresets] = useState<PresetCommand[]>(initialStatus?.presets ?? []);

  const [status, setStatus] = useState<WebBridgeStatus | null>(initialStatus);
  const [idleLogs, setIdleLogs] = useState<LogEntry[]>([]);
  const [localIdleLogs, setLocalIdleLogs] = useState<LogEntry[]>([]);
  const [deepseekIdleLogs, setDeepseekIdleLogs] = useState<LogEntry[]>([]);
  const [statusUnavailable, setStatusUnavailable] = useState(false);
  const [toast, setToast] = useState<{ text: string; isError: boolean } | null>(
    initialToast
      ? { text: initialToast.text, isError: Boolean(initialToast.isError) }
      : null,
  );
  const setMessage = (text: string, isError = false) =>
    setToast(text ? { text, isError } : null);

  const [busy, setBusy] = useState(false);
  const [expandedApproval, setExpandedApproval] = useState<string | null>(null);
  const [expandedChange, setExpandedChange] = useState<string | null>(null);
  const [fullTextMode, setFullTextMode] = useState<Record<string, boolean>>({});
  const [copiedUrl, setCopiedUrl] = useState(false);
  const [nowMs, setNowMs] = useState(() => Date.now());
  const [staticCreds, setStaticCreds] = useState<StaticClientCreds | null>(null);

  const mainRef = useRef<HTMLElement>(null);
  const prevPendingCountRef = useRef(0);
  const copyTimerRef = useRef<number | null>(null);
  const statusRequest = useRef(0);
  const userSwitchedPage = useRef(initialPage !== undefined);

  const refresh = useCallback(async (isLive: () => boolean = () => true) => {
    const request = ++statusRequest.current;
    try {
      const next = await invoke<{ bridge: WebBridgeStatus | null; idleLogs: LogEntry[]; localIdleLogs?: LogEntry[] }>("gemini_web_status");
      if (request === statusRequest.current && isLive()) {
        setStatus(next.bridge);
        setIdleLogs(next.idleLogs);
        setLocalIdleLogs(next.localIdleLogs ?? []);
        setStatusUnavailable(false);
        setNowMs(Date.now());
      }
    } catch (error) {
      if (request === statusRequest.current && isLive()) setStatusUnavailable(true);
      throw error;
    }
  }, []);

  useEffect(() => {
    let live = true;
    void invoke<SavedConfig>("gemini_web_load_config")
      .then((cfg) => {
        if (!live || !cfg) return;
        setWebFolder(cfg.folder);
        setLocalFolder(cfg.localFolder ?? cfg.folder);
        if (Array.isArray(cfg.recentFolders)) setRecentFolders(cfg.recentFolders);
        setTailscaleEngine(cfg.tailscaleEngine ?? "embedded");
        setTailscaleHostname(cfg.tailscaleHostname ?? "webridge");
        setLocalPort(cfg.localPort === 0 ? "" : String(cfg.localPort ?? 38450));
        setExtensionOrigin(cfg.extensionOrigin ?? "");
        setRememberFolders(cfg.rememberFolders ?? true);
        setPermissionLevel(cfg.permissionLevel ?? "autoRead");
        setLocalPermissionLevel(cfg.localPermissionLevel ?? cfg.permissionLevel ?? "autoRead");
        setShellAutoApprove(cfg.shellAutoApprove ?? false);
        setLocalShellAutoApprove(cfg.localShellAutoApprove ?? cfg.shellAutoApprove ?? false);
        setAllowListFiles(cfg.allowListFiles ?? true);
        setWakeOnApproval(cfg.wakeOnApproval ?? true);
        setAutoStart(cfg.autoStart ?? false);
        setLocalAutoStart(cfg.localAutoStart ?? false);
        setDeepseekAutoStart(cfg.deepseekAutoStart ?? false);
        if (Array.isArray(cfg.presets)) setPresets(cfg.presets);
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
        await refresh(() => live);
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
    const getPollIntervalMs = () => {
      if (document.hidden) return 8000;
      return Boolean(status?.mcpUrl || status?.localRunning || status?.deepseekRunning) ? 2000 : 5000;
    };
    let currentMs = getPollIntervalMs();
    const onVisibilityChange = () => {
      if (!document.hidden && live) {
        void poll();
      }
    };
    document.addEventListener("visibilitychange", onVisibilityChange);
    let timer = window.setInterval(() => void poll(), getPollIntervalMs());
    const syncTimer = window.setInterval(() => {
      const nextMs = getPollIntervalMs();
      if (nextMs !== currentMs) {
        currentMs = nextMs;
        window.clearInterval(timer);
        timer = window.setInterval(() => void poll(), currentMs);
      }
    }, 3000);
    return () => {
      live = false;
      window.clearInterval(timer);
      window.clearInterval(syncTimer);
      document.removeEventListener("visibilitychange", onVisibilityChange);
      if (unlisten) unlisten();
    };
  }, [refresh, status?.mcpUrl, status?.localRunning, status?.deepseekRunning]);

  const channel: BridgeChannel = page === "web" ? "web" : page === "aistudio" ? "local" : "deepseek";
  const webPendingCount = (status?.pendingOAuth?.length ?? 0) + (status?.pending?.length ?? 0);
  const localPendingCount = status?.localPending?.length ?? 0;
  const deepseekPendingCount = status?.deepseekPending?.length ?? 0;
  const pendingTotal = channel === "web" ? webPendingCount : channel === "local" ? localPendingCount : deepseekPendingCount;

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
      await refresh().catch(() => undefined);
    } finally {
      setBusy(false);
    }
  }

  const localSlot = channelSlot(status, "local");
  const deepseekSlot = channelSlot(status, "deepseek");
  const currentWebFolder = status?.folder ?? webFolder;
  const currentLocalFolder = status?.localFolder ?? (status?.folder || localFolder);
  const currentDeepseekFolder = deepseekSlot.folder ?? (status?.folder || deepseekFolder);
  const deepseekPermission = deepseekSlot.permissionLevel ?? deepseekPermissionLevel;
  const deepseekShellAuto = deepseekSlot.shellAutoApprove ?? deepseekShellAutoApprove;
  const deepseekAutoStartFlag = deepseekSlot.autoStart ?? deepseekAutoStart;
  const fixedDeepseekPort = deepseekPort.trim() === "" ? 0 : Number(deepseekPort);
  const invalidDeepseekPort = deepseekPort.trim() !== "" && (!/^\d+$/.test(deepseekPort.trim()) || !Number.isInteger(fixedDeepseekPort) || fixedDeepseekPort < 1 || fixedDeepseekPort > 65535);
  const deepseekUrl = deepseekSlot.mcpUrl ?? null;
  const deepseekRunning = Boolean(deepseekSlot.running ?? deepseekUrl);
  const selectedFolder = channel === "web" ? currentWebFolder : currentLocalFolder;
  const channelLabel = channel === "web" ? "Web" : "AI Studio";
  const savedFolders = status?.recentFolders ?? recentFolders;
  const rememberSelectedFolders = status?.rememberFolders ?? rememberFolders;
  const webPermission = status?.permissionLevel ?? permissionLevel;
  const localPermission = localSlot.permissionLevel ?? localPermissionLevel;
  const currentPerm: PermissionLevel = channel === "web" ? webPermission : channel === "local" ? localPermission : deepseekPermission;
  const webShellAuto = status?.shellAutoApprove ?? shellAutoApprove;
  const localShellAuto = localSlot.shellAutoApprove ?? localShellAutoApprove;
  const currentShellAuto = channel === "web" ? webShellAuto : localShellAuto;
  const webAutoStart = status?.autoStart ?? autoStart;
  const studioAutoStart = localSlot.autoStart ?? localAutoStart;
  const currentAutoStart = channel === "web" ? webAutoStart : studioAutoStart;
  const currentPresets = status?.presets ?? presets;
  const nodeHostname = tailscaleHostname.trim().toLowerCase();
  const invalidHostname = !/^[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?$/.test(nodeHostname);
  const fixedPort = localPort.trim() === "" ? 0 : Number(localPort);
  const invalidLocalPort =
    localPort.trim() !== "" &&
    (!/^\d+$/.test(localPort.trim()) ||
      !Number.isInteger(fixedPort) ||
      fixedPort < 1 ||
      fixedPort > 65535);

  const webRunning = Boolean(status && (status.webRunning ?? status.tunnel.mode === "tailscale"));
  const webTunnel = webRunning ? status?.tunnel : null;
  const webUrl = webRunning ? status?.mcpUrl : null;
  const localUrl = status?.localMcpUrl ?? (status?.tunnel.mode === "local" ? status.mcpUrl : null);
  const localRunning = status?.localRunning ?? Boolean(localUrl);
  const pendingOAuth = status?.pendingOAuth ?? [];
  const approvedClients = status?.approvedClients ?? [];
  const pendingFiles = (channel === "web" ? status?.pending : status?.localPending) ?? [];
  const presetTasks = (channel === "web" ? status?.presetTasks : status?.localPresetTasks) ?? [];
  const recentChanges = (channel === "web" ? status?.recentChanges : status?.localRecentChanges) ?? [];
  const logs = (channel === "web" ? status?.logs : status?.localLogs) ?? [];
  const activity = [
    ...logs.flatMap((log, index) => isToolCallLog(log.message)
      ? [{ kind: "tool" as const, at: log.tsMs, log, index }]
      : []),
    ...recentChanges.map((change) => ({ kind: "change" as const, at: change.createdAtMs, change })),
  ].sort((a, b) => b.at - a.at);

  function changePage(next: WebBridgePage) {
    userSwitchedPage.current = true;
    setExpandedApproval(null);
    setExpandedChange(null);
    setFullTextMode({});
    setPage(next);
  }

  async function startBridge(target: BridgeChannel) {
    const targetFolder = target === "web" ? currentWebFolder : target === "local" ? currentLocalFolder : currentDeepseekFolder;
    if (!targetFolder.trim()) {
      setActiveModal("projects");
      setMessage("请先选择一个工作目录", true);
      return;
    }
    if (target === "web" && tailscaleEngine === "embedded" && invalidHostname) {
      setActiveModal("settings");
      setMessage("节点名称格式无效，请在设置中修改", true);
      return;
    }
    if (target === "local" && invalidLocalPort) {
      setActiveModal("settings");
      setMessage("本机端口格式无效，请在设置中修改", true);
      return;
    }
    if (target === "deepseek" && invalidDeepseekPort) {
      setActiveModal("settings");
      setMessage("本机端口格式无效，请在设置中修改", true);
      return;
    }
    if (target === "web" && webRunning) {
      await invoke("gemini_web_stop", { channel: "web" });
      setStaticCreds(null);
    }

    const authKey = target === "web" && tailscaleEngine === "embedded"
      ? tailscaleAuthKey.trim()
      : "";
    if (target === "web") setTailscaleAuthKey("");
    await invoke("gemini_web_start", {
      channel: target,
      config: {
        folder: currentWebFolder,
        localFolder: currentLocalFolder,
        deepseekFolder: currentDeepseekFolder,
        tunnelMode: target === "web" ? "tailscale" : "local",
        tailscaleEngine,
        tailscaleHostname: nodeHostname,
        tailscaleAuthKey: authKey || null,
        permissionLevel: webPermission,
        localPermissionLevel: localPermission,
        deepseekPermissionLevel: deepseekPermission,
        shellAutoApprove: webShellAuto,
        localShellAutoApprove: localShellAuto,
        deepseekShellAutoApprove: deepseekShellAuto,
        allowListFiles,
        wakeOnApproval,
        autoStart: webAutoStart,
        localAutoStart: studioAutoStart,
        deepseekAutoStart: deepseekAutoStartFlag,
        rememberFolders: rememberSelectedFolders,
        localPort: target === "local" ? fixedPort : undefined,
        extensionOrigin: extensionOrigin.trim() || null,
      },
    });
  }

  async function stopBridge(target: BridgeChannel) {
    await invoke("gemini_web_stop", { channel: target });
    if (target === "web") setStaticCreds(null);
    setMessage(target === "web" ? "已停止 Web 桥接。" : target === "local" ? "已停止 AI Studio 本机直连。" : "已停止 DeepSeek Web 本机直连。");
  }

  async function selectFolder(target: string) {
    const message = await invoke<string>("gemini_web_set_folder", { folder: target, channel });
    (channel === "web" ? setWebFolder : channel === "local" ? setLocalFolder : setDeepseekFolder)(target);
    const saved = await invoke<SavedConfig>("gemini_web_load_config");
    setRecentFolders(saved.recentFolders ?? []);
    setMessage(message);
  }

  async function chooseOtherFolder() {
    const chosen = await invoke<string | null>("gemini_web_choose_folder");
    if (!chosen) return;
    await selectFolder(chosen);
  }

  async function saveFolder(path: string) {
    setRecentFolders(
      await invoke<string[]>("gemini_web_save_folder", { folder: path }),
    );
    setMessage("已记住当前目录");
  }

  async function removeFolder(path: string) {
    setRecentFolders(
      await invoke<string[]>("gemini_web_remove_saved_folder", { folder: path }),
    );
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

  async function copyConnection(url: string, tokenOnly = false) {
    const isLoopbackUrl = url === localUrl || url === deepseekUrl;
    if (!isLoopbackUrl) {
      await copyText(url);
      return;
    }
    try {
      const connection = await invoke<{
        authenticatedUrl: string;
        token: string;
      }>("gemini_web_loopback_connection", { channel: url === deepseekUrl ? "deepseek" : "local" });
      if (tokenOnly) {
        await navigator.clipboard.writeText(connection.token);
        setMessage("已复制本机 Bearer 口令");
      } else {
        await copyText(connection.authenticatedUrl);
      }
    } catch (error) {
      setMessage(String(error), true);
    }
  }

  const webDotClass = !webRunning
    ? "status-unknown"
    : webTunnel?.state === "ready"
      ? "status-ready"
      : webTunnel?.state === "error"
        ? "status-fault"
        : "status-starting";

  const webStatusTitle = !webRunning
    ? "Web 桥接未启动"
    : webTunnel?.state === "ready"
      ? "Web 桥接已就绪"
      : webTunnel?.state === "needs_login"
        ? "需要登录 Tailscale"
        : webTunnel?.state === "error"
          ? "Web 桥接连接异常"
          : webTunnel?.state === "reconnecting"
            ? "正在重连隧道…"
            : "正在启动 Web 桥接…";

  const localDotClass = localRunning ? "status-ready" : "status-unknown";
  const deepseekDotClass = deepseekRunning ? "status-ready" : "status-unknown";

  const approvalsAndTasks = (
    <>
      {presetTasks.length > 0 && (
        <section className="wb-card" aria-label="工程任务">
          <div className="wb-card-top">
            <h3 className="wb-card-title">工程任务（{presetTasks.length}）</h3>
          </div>
          {presetTasks.map((task) => (
            <div className="wb-folder-row" key={task.task_id}>
              <div>
                <strong>{task.preset}</strong>
                <span className="wb-muted wb-small">
                  {" · "}{task.cancellation_requested && !task.terminal ? "正在取消" : ({
                    starting: "启动中", running: "运行中", succeeded: "成功", failed: "失败",
                    cancelled: "已取消", timed_out: "超时"
                  })[task.state]}
                  {task.exit_code !== null ? " · exit " + task.exit_code : ""}
                  {" · 输出 "}{Math.round((task.stdout_bytes + task.stderr_bytes) / 1024)} KiB
                </span>
              </div>
              {!task.terminal && (
                <button type="button" className="secondary wb-btn-sm" disabled={busy || task.cancellation_requested}
                  onClick={() => void run(async () => {
                    await invoke("gemini_web_cancel_preset_task", { taskId: task.task_id, channel });
                    setMessage("已请求取消任务");
                  })}>取消任务</button>
              )}
            </div>
          ))}
        </section>
      )}

      {channel === "web" && pendingOAuth.length > 0 && (
        <section className="wb-urgent-section" aria-label="待确认的 OAuth 登录">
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
                  className="secondary wb-btn-sm"
                  type="button"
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
                  className="primary wb-btn-sm"
                  type="button"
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
        <section className="wb-urgent-section" aria-label="待确认的操作">
          <div className="wb-section-head">
            <h3>
              {pendingFiles.some((p) => p.action === "shell")
                ? `待你确认的操作（${pendingFiles.length}）`
                : `待你确认的文件操作（${pendingFiles.length}）`}
            </h3>
            <div className="inline-actions">
              <button
                className="secondary wb-mini-btn"
                type="button"
                disabled={busy}
                onClick={() =>
                  void run(async () =>
                    setMessage(
                      await invoke<string>("gemini_web_review_all", {
                        approve: false,
                        channel,
                      }),
                    ),
                  )
                }
              >
                全部拒绝
              </button>
              {pendingFiles.some((p) => p.action !== "shell") && (
                <button
                  className="primary wb-mini-btn"
                  type="button"
                  disabled={busy}
                  onClick={() =>
                    void run(async () =>
                      setMessage(
                        await invoke<string>("gemini_web_review_all", {
                          approve: true,
                          channel,
                        }),
                      ),
                    )
                  }
                >
                  全部批准
                </button>
              )}
            </div>
          </div>
          {pendingFiles.map((p) => {
            const isOpen =
              expandedApproval === p.id || (expandedApproval === null && p.action === "shell");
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
                    onClick={() => setExpandedApproval(isOpen ? null : p.id)}
                  >
                    <span className={`wb-action-tag wb-action-${p.action}`}>
                      {actionLabels[p.action]}
                    </span>
                    <code className="wb-ticket-path">
                      {p.action === "shell" ? `目录: ${p.path}` : p.path}
                    </code>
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
                              {p.action === "read" ? "将发送给 Gemini 的完整文本" : "修改前"}
                            </p>
                            <pre className="wb-pre">{p.before}</pre>
                          </>
                        )}
                        {p.after !== null && (
                          <>
                            <p className="wb-pre-label">
                              {p.action === "shell"
                                ? `将在工作区子目录 ${p.path} 执行的 PowerShell 命令`
                                : "将写入的文本"}
                            </p>
                            <pre className="wb-pre">{p.after}</pre>
                          </>
                        )}
                      </>
                    )}

                    <div className="inline-actions wb-actions-top">
                      <button
                        className="secondary wb-btn-sm"
                        type="button"
                        disabled={busy}
                        onClick={() =>
                          void run(async () =>
                            setMessage(
                              await invoke<string>("gemini_web_review", {
                                id: p.id,
                                approve: false,
                                channel,
                              }),
                            ),
                          )
                        }
                      >
                        拒绝
                      </button>
                      <button
                        className="primary wb-btn-sm"
                        type="button"
                        disabled={busy}
                        onClick={() =>
                          void run(async () =>
                            setMessage(
                              await invoke<string>("gemini_web_review", {
                                id: p.id,
                                approve: true,
                                channel,
                              }),
                            ),
                          )
                        }
                      >
                        {p.action === "shell"
                          ? "批准执行"
                          : `确认${p.action === "read" ? "分享" : "写入"}`}
                      </button>
                    </div>
                  </div>
                )}
              </div>
            );
          })}
        </section>
      )}

    </>
  );

  const activityFeed = (
    <section className="wb-feed-section" aria-label="运行活动与文件变更">
      <div className="wb-feed-toolbar">
        <h2>实时流水</h2>
      </div>
      <div className="wb-activity-list" role="log" aria-label="工具调用与文件变更">
        {activity.length === 0 ? (
          <p className="wb-empty-note">暂无工具调用或文件变更。</p>
        ) : activity.map((entry) => {
          if (entry.kind === "tool") {
            const parsed = parseActivityLog(entry.log.message);
            return (
              <div className="wb-activity-row" key={`tool-${entry.at}-${entry.index}`}>
                <time className="wb-act-time">{formatLogTime(entry.at)}</time>
                <span className="wb-act-kind">{parsed.action}</span>
                <span className="wb-act-detail" title={entry.log.message}>{parsed.detail}</span>
                <span className={`wb-act-outcome wb-act-${parsed.outcome}`}>{parsed.statusLabel}</span>
              </div>
            );
          }
          const chg = entry.change;
          const openDiff = expandedChange === chg.id;
          const rows = openDiff
            ? collapseDiffContext(
                computeLineDiff(chg.before ?? "", chg.after),
              )
            : null;
          const tagKind =
            chg.action === "create"
              ? "create"
              : chg.action === "delete"
                ? "delete"
                : "replace";
          return (
            <div className="wb-change-item" key={chg.id}>
              <div className="wb-change-row">
                <span className="wb-act-time">
                  {formatLogTime(chg.createdAtMs, false)}
                </span>
                <button
                  type="button"
                  className="wb-ticket-toggle"
                  aria-expanded={openDiff}
                  onClick={() =>
                    setExpandedChange(openDiff ? null : chg.id)
                  }
                >
                  <span
                    className={`wb-action-tag wb-action-${tagKind}`}
                  >
                    {actionLabels[chg.action]}
                  </span>
                  <code className="wb-ticket-path">{chg.path}</code>
                </button>
                {chg.reverted ? (
                  <span className="wb-reverted-tag">已撤销</span>
                ) : (
                  <button
                    type="button"
                    className="secondary wb-mini-btn"
                    disabled={busy}
                    onClick={() =>
                      void run(async () =>
                        setMessage(
                          await invoke<string>(
                            "gemini_web_revert_change",
                            { id: chg.id, channel },
                          ),
                        ),
                      )
                    }
                  >
                    撤销
                  </button>
                )}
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
                </div>
              )}
            </div>
          );
        })}
      </div>
    </section>
  );

  return (
    <main className="wb-shell" ref={mainRef}>
      <header className="wb-nav-bar">
        <nav className="wb-page-switch" aria-label="功能页面切换">
          <button
            type="button"
            className={`wb-page-btn ${page === "web" ? "active" : ""}`}
            aria-current={page === "web" ? "page" : undefined}
            onClick={() => changePage("web")}
          >
            <span
              className={`wb-page-dot ${webRunning ? webDotClass : ""}`}
              aria-hidden="true"
            />
            <span>Gemini Web</span>
            {page === "aistudio" && webPendingCount > 0 && (
              <span className="wb-page-badge" aria-label={`${webPendingCount} 项待审批`}>{webPendingCount}</span>
            )}
          </button>
          <button
            type="button"
            className={`wb-page-btn ${page === "aistudio" ? "active" : ""}`}
            aria-current={page === "aistudio" ? "page" : undefined}
            onClick={() => changePage("aistudio")}
          >
            <span
              className={`wb-page-dot ${localRunning ? "status-ready" : ""}`}
              aria-hidden="true"
            />
            <span>AI Studio</span>
            {page === "web" && localPendingCount > 0 && (
              <span className="wb-page-badge" aria-label={`${localPendingCount} 项待审批`}>{localPendingCount}</span>
            )}
          </button>
        </nav>

        <div className="top-actions">
          <button
            type="button"
            className="ghost wb-nav-action"
            onClick={() => setActiveModal("settings")}
          >
            设置
          </button>
          <button
            type="button"
            className="ghost wb-nav-action"
            onClick={() => setActiveModal("diagnostics")}
          >
            诊断
          </button>
        </div>
      </header>

      <section className="wb-workspace-bar" aria-label={`${channelLabel} 工作目录`}>
        <div className="wb-workspace-line">
          <span className="wb-muted wb-small">{channelLabel} 工作目录</span>
          <span
            className={`wb-workspace-path ${selectedFolder ? "" : "wb-muted"}`}
            title={selectedFolder || undefined}
          >
            {selectedFolder || "尚未选择工作目录"}
          </span>
          <span className="wb-workspace-sep" aria-hidden="true">
            ·
          </span>
          <span className="wb-workspace-perm">
            {shortPermissionLabels[currentPerm]}
          </span>
          <span className="wb-workspace-sep" aria-hidden="true">
            ·
          </span>
          <span className="wb-workspace-perm">
            自启:{currentAutoStart ? "开" : "关"}
          </span>
          <span className="wb-workspace-sep" aria-hidden="true">
            ·
          </span>
          <span className="wb-workspace-perm">
            免审批:{currentShellAuto ? "开" : "关"}
          </span>
        </div>
        <button
          type="button"
          className="ghost wb-nav-action"
          disabled={busy}
          onClick={() => setActiveModal("projects")}
        >
          切换
        </button>
      </section>

      {statusUnavailable && !activeModal && (
        <p className="wb-detail" role="status">暂时无法确认本地桥接状态，正在重试查询。</p>
      )}

      {page === "web" ? (
        <div className="wb-page-body">
          {approvalsAndTasks}
          <div className="wb-status-hero">
            <div className="wb-status-hero-left">
              <span
                className={`service-status-dot ${webDotClass}`}
                aria-hidden="true"
              />
              <span className="wb-status-title">{webStatusTitle}</span>
            </div>
            <div className="inline-actions wb-service-controls">
              {webUrl && (
                <button type="button" className="secondary wb-btn-sm" title={webUrl}
                  onClick={() => void copyConnection(webUrl)}>
                  {copiedUrl ? "已复制地址" : "复制 MCP 地址"}
                </button>
              )}
              {webRunning ? (
                <button type="button" className="secondary service-stop wb-btn-sm" disabled={busy}
                  onClick={() => void run(() => stopBridge("web"))}>停止 Web 桥接</button>
              ) : (
                <button type="button" className="primary wb-btn-sm"
                  disabled={busy || (tailscaleEngine === "embedded" && invalidHostname)}
                  onClick={() => void run(() => startBridge("web"))}>
                  启动 Web 桥接
                </button>
              )}
            </div>
          </div>

          {webRunning &&
            webTunnel?.state === "needs_login" &&
            webTunnel.authUrl && (
              <div className="wb-notice-banner">
                <span>
                  {webTunnel.detail || "需要在浏览器完成 Tailscale 节点登录"}
                </span>
                <div className="inline-actions">
                  <button
                    type="button"
                    className="primary wb-btn-sm"
                    disabled={busy}
                    onClick={() =>
                      void run(() =>
                        invoke<void>("gemini_web_open_url", {
                          url: webTunnel.authUrl,
                        }),
                      )
                    }
                  >
                    打开浏览器登录 Tailscale
                  </button>
                  <button
                    type="button"
                    className="secondary wb-btn-sm"
                    onClick={() => void copyText(webTunnel.authUrl!)}
                  >
                    {copiedUrl ? "已复制" : "复制登录链接"}
                  </button>
                </div>
              </div>
            )}

          {webRunning && webTunnel?.state === "reconnecting" && (
            <p className="wb-detail" role="status">{webTunnel.detail || "正在重连 Tailscale 隧道"}</p>
          )}

          {webRunning && webTunnel?.state === "error" && (
            <div className="fault-banner" role="alert">
              <div>
                <strong>连接异常</strong>
                <p>{webTunnel.detail || "Tailscale Funnel 启动失败"}</p>
              </div>
              <button
                type="button"
                className="secondary wb-btn-sm"
                onClick={() => setActiveModal("settings")}
              >
                检查设置
              </button>
            </div>
          )}

          {activityFeed}
        </div>
      ) : (
        <div className="wb-page-body">
          {approvalsAndTasks}
          <div className="wb-status-hero">
            <div className="wb-status-hero-left">
              <span
                className={`service-status-dot ${localDotClass}`}
                aria-hidden="true"
              />
              <span className="wb-status-title">
                {localRunning ? "AI Studio 本机直连已就绪" : "AI Studio 本机直连未启动"}
              </span>
              <code
                className="wb-status-sub"
                title={localRunning && localUrl ? localUrl : undefined}
              >
                {localRunning && localUrl
                  ? localUrl
                  : `127.0.0.1:${localPort.trim() || "自动分配"}`}
              </code>
            </div>
            <div className="inline-actions wb-service-controls">
              {localRunning ? (
                <>
                  {localUrl && (
                    <>
                      <button
                        type="button"
                        className="secondary wb-btn-sm"
                        title={localUrl}
                        onClick={() => void copyConnection(localUrl!)}
                      >
                        {copiedUrl ? "已复制地址" : "复制扩展连接地址"}
                      </button>
                      <button
                        type="button"
                        className="secondary wb-btn-sm"
                        onClick={() => void copyConnection(localUrl!, true)}
                      >
                        复制 Bearer 口令
                      </button>
                    </>
                  )}
                  <button
                    type="button"
                    className="secondary service-stop wb-btn-sm"
                    disabled={busy}
                    onClick={() => void run(() => stopBridge("local"))}
                  >
                    停止直连
                  </button>
                </>
              ) : (
                <button
                  type="button"
                  className="primary wb-btn-sm"
                  disabled={busy || !selectedFolder || invalidLocalPort}
                  onClick={() => void run(() => startBridge("local"))}
                >
                  启动本机直连
                </button>
              )}
            </div>
          </div>

          <div className="wb-context-strip" aria-label="打包项目上下文">
            <div className="wb-context-strip-left">
              <span className="wb-context-strip-title">打包项目上下文</span>
              <span className="wb-muted wb-small">导出 Markdown / 工作区速览</span>
            </div>
            <button
              type="button"
              className="secondary wb-btn-sm"
              disabled={busy}
              onClick={() => setActiveModal("context")}
            >
              打包上下文
            </button>
          </div>

          {activityFeed}
        </div>
      )}

      {activeModal === "projects" && (
        <ProjectSwitcherModal
          channel={channel}
          currentFolder={selectedFolder}
          savedFolders={savedFolders}
          rememberFolders={rememberSelectedFolders}
          busy={busy}
          onSelectFolder={(target) => void run(() => selectFolder(target))}
          onRemoveFolder={(target) => void run(() => removeFolder(target))}
          onSaveFolder={(target) => void run(() => saveFolder(target))}
          onToggleRemember={(enabled) =>
            void run(async () => {
              const msg = await invoke<string>("gemini_web_set_remember_folders", {
                enabled,
              });
              setRememberFolders(enabled);
              setMessage(msg);
            })
          }
          onChooseOtherFolder={() => void run(chooseOtherFolder)}
          notice={toast}
          onClose={() => setActiveModal(null)}
        />
      )}

      {activeModal === "settings" && (
        <WebBridgeSettingsModal
          isRunning={channel === "web" ? webRunning : localRunning}
          page={page}
          webRunning={webRunning}
          onRestartWeb={() => void run(() => startBridge("web"))}
          localRunning={localRunning}
          busy={busy}
          permissionLevel={currentPerm}
          shellAutoApprove={currentShellAuto}
          allowListFiles={allowListFiles}
          wakeOnApproval={wakeOnApproval}
          autoStart={currentAutoStart}
          tailscaleEngine={tailscaleEngine}
          tailscaleHostname={tailscaleHostname}
          invalidHostname={invalidHostname}
          tailscaleAuthKey={tailscaleAuthKey}
          localPort={localPort}
          invalidLocalPort={invalidLocalPort}
          extensionOrigin={extensionOrigin}
          presets={currentPresets}
          approvedClients={approvedClients}
          staticCreds={staticCreds}
          onChangePermission={(lvl) => {
            void run(async () => {
              const message = await invoke<string>("gemini_web_set_permission", { permissionLevel: lvl, channel });
              (channel === "web" ? setPermissionLevel : channel === "local" ? setLocalPermissionLevel : setDeepseekPermissionLevel)(lvl);
              setMessage(message);
            });
          }}
          onChangeShellAutoApprove={(enabled) => {
            void run(async () => {
              const message = await invoke<string>("gemini_web_set_shell_auto_approve", { enabled, channel });
              (channel === "web" ? setShellAutoApprove : channel === "local" ? setLocalShellAutoApprove : setDeepseekShellAutoApprove)(enabled);
              setMessage(message);
            });
          }}
          onChangeAllowListFiles={setAllowListFiles}
          onChangeWakeOnApproval={setWakeOnApproval}
          onChangeAutoStart={(enabled) => {
            void run(async () => {
              const message = await invoke<string>("gemini_web_set_auto_start", { enabled, channel });
              (channel === "web" ? setAutoStart : setLocalAutoStart)(enabled);
              setMessage(message);
            });
          }}
          onChangeTailscaleEngine={(engine) => {
            setTailscaleEngine(engine);
            setTailscaleAuthKey("");
          }}
          onChangeTailscaleHostname={setTailscaleHostname}
          onChangeTailscaleAuthKey={setTailscaleAuthKey}
          onResetTailscale={() =>
            void run(async () => {
              if (webRunning) {
                await stopBridge("web");
              }
              const removed = await invoke<boolean>("gemini_web_tailscale_reset");
              setMessage(
                removed
                  ? "已重置内置 Tailscale 登录"
                  : "本机没有已保存的内置 Tailscale 登录",
              );
            })
          }
          onChangeLocalPort={setLocalPort}
          onChangeExtensionOrigin={setExtensionOrigin}
          onSavePresets={(next) => void run(() => savePresets(next))}
          onRevokeOAuth={(clientId) =>
            void run(async () =>
              setMessage(
                await invoke<string>("gemini_web_oauth_revoke", { clientId }),
              ),
            )
          }
          onCreateStaticClient={(name, redirectUri) =>
            void run(async () => {
              const creds = await invoke<StaticClientCreds>(
                "gemini_web_oauth_create_static_client",
                { name, redirectUri },
              );
              setStaticCreds(creds);
            })
          }
          notice={toast}
          onClose={() => setActiveModal(null)}
        />
      )}

      {activeModal === "diagnostics" && (
        <WebBridgeDiagnosticsModal
          status={status}
          idleLogs={idleLogs}
          localIdleLogs={localIdleLogs}
          statusUnavailable={statusUnavailable}
          busy={busy}
          copiedUrl={copiedUrl}
          onCopyEndpoint={(url, tokenOnly) => void copyConnection(url, tokenOnly)}
          onClearLogs={(target) =>
            void run(async () => {
              for (const channel of target === "all" ? ["web", "local"] : [target]) {
                await invoke("gemini_web_clear_logs", { channel });
              }
            })
          }
          notice={toast}
          onClose={() => setActiveModal(null)}
        />
      )}

      {activeModal === "context" && (
        <WorkspaceContext
          key={currentLocalFolder || "__empty__"}
          folder={currentLocalFolder}
          onChooseFolder={() => setActiveModal("projects")}
          onClose={() => setActiveModal(null)}
        />
      )}

      {!activeModal && toast && (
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

export { GeminiWeb as WeBridge };
