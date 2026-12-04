import { Component, type ReactNode, useCallback, useEffect, useState } from "react";
import { APP_NAME } from "./appModel";
import { bridge, parseUiError, type AccessCode, type ProjectProjection, type UiError } from "./bridge";
import { initialProjectionTransportState, projectionReadFailed, projectionReadSucceeded } from "./projectionTransport";
import { accessText, currentActivityDetail, currentActivityElapsed, currentActivityText, formatLastToolAge, lastActivityAction, lastActivityOutcome, permissionRestartNotice, projectionStatusText, serviceText, uiText, workspaceDisplayText } from "./presentation";
import { Onboarding } from "./features/onboarding/Onboarding";
import { onboardingApi, type OnboardingState } from "./features/onboarding/api";
import { Diagnostics } from "./features/diagnostics/Diagnostics";
import { WindowChrome } from "./components/WindowChrome";
import { GeminiConnectors } from "./components/GeminiConnectors";
import { GeminiWeb } from "./components/GeminiWeb";
import { ServiceStatusDot } from "./components/ServiceStatusDot";
import { AdminModeWarning } from "./components/AdminModeWarning";
import { UiErrorNotice } from "./components/UiErrorNotice";
import "./styles.css";

type View = "main" | "settings" | "diagnostics";

class ErrorBoundary extends Component<
  { children: ReactNode },
  { error: string | null }
> {
  state: { error: string | null } = { error: null };

  static getDerivedStateFromError(error: unknown) {
    return { error: error instanceof Error ? error.message : String(error) };
  }

  render() {
    if (this.state.error) {
      return (
        <main className="wb-main">
          <section className="wb-card">
            <h2>界面渲染异常</h2>
            <p className="wb-detail">{this.state.error}</p>
            <div className="wb-actions-top">
              <button
                className="primary"
                type="button"
                onClick={() => window.location.reload()}
              >
                重新加载界面
              </button>
            </div>
          </section>
        </main>
      );
    }
    return this.props.children;
  }
}

export function App() {
  const [webMode, setWebMode] = useState(true);
  const [onboarding, setOnboarding] = useState<OnboardingState | null>(null);
  const [onboardingError, setOnboardingError] = useState(false);
  const [onboardingPreview, setOnboardingPreview] = useState(false);
  useEffect(() => {
    let cancelled = false;
    const frame = window.requestAnimationFrame(() => {
      if (!cancelled) void bridge.uiReady().catch(() => undefined);
    });
    return () => {
      cancelled = true;
      window.cancelAnimationFrame(frame);
    };
  }, []);
  useEffect(() => {
    void onboardingApi.read().then(setOnboarding).catch(() => setOnboardingError(true));
  }, []);
  return (
    <WindowChrome>
      <ErrorBoundary>
        {webMode ? <GeminiWeb onOpenLocal={() => setWebMode(false)} /> :
          onboardingError ? <main className="onboarding-loading">无法读取首次设置状态</main>
          : !onboarding ? <main className="onboarding-loading">正在准备 LocalBridge…</main>
            : !onboarding.complete ? <><button className="secondary" style={{ margin: "10px 24px 0" }} onClick={() => setWebMode(true)}>返回网页桥接</button><Onboarding initial={onboarding} onComplete={() => setOnboarding({ ...onboarding, complete: true })} /></>
              : onboardingPreview ? <Onboarding initial={onboarding} previewMode onComplete={() => setOnboardingPreview(false)} />
                : <Dashboard onOpenWelcome={() => { void onboardingApi.read().then((current) => { setOnboarding(current); setOnboardingPreview(true); }).catch(() => setOnboardingError(true)); }} onOpenWeb={() => setWebMode(true)} />}
      </ErrorBoundary>
    </WindowChrome>
  );
}

function Dashboard({ onOpenWelcome, onOpenWeb }: { onOpenWelcome: () => void; onOpenWeb: () => void }) {
  const [projectionTransport, setProjectionTransport] = useState(initialProjectionTransportState);
  const projection = projectionTransport.projection;
  const [view, setView] = useState<View>("main");
  const [error, setError] = useState<UiError | null>(null);
  const [removeTarget, setRemoveTarget] = useState<ProjectProjection | null>(null);
  const [projectPickerOpen, setProjectPickerOpen] = useState(false);
  const [adminWarningOpen, setAdminWarningOpen] = useState(false);
  const [fullAccessInfoOpen, setFullAccessInfoOpen] = useState(false);
  const [handledGeneration, setHandledGeneration] = useState<number | null>(null);
  const clearCommandError = useCallback(() => {
    setError(null);
  }, []);
  const showCommandError = useCallback((value: unknown) => {
    setError(parseUiError(value, "操作未完成"));
  }, []);
  const refresh = useCallback(async () => {
    try {
      setProjectionTransport(projectionReadSucceeded(await bridge.read()));
    } catch (value) {
      const error = parseUiError(value, "无法读取后端状态");
      setProjectionTransport(projectionReadFailed(error));
      throw error;
    }
  }, []);
  useEffect(() => {
    let cancelled = false;
    void (async () => {
      let revision = 0;
      let retryDelayMs = 250;
      while (!cancelled) {
        try {
          const next = await bridge.read();
          if (cancelled) return;
          setProjectionTransport(projectionReadSucceeded(next));
          revision = next.projectionRevision;
          retryDelayMs = 250;
          await bridge.waitForProjectionChange(revision);
        } catch (value) {
          if (cancelled) return;
          setProjectionTransport(projectionReadFailed(parseUiError(value, "无法读取后端状态")));
          await new Promise((resolve) => window.setTimeout(resolve, retryDelayMs));
          retryDelayMs = Math.min(retryDelayMs * 2, 5000);
        }
      }
    })();
    return () => { cancelled = true; };
  }, []);
  const run = useCallback(async (action: () => Promise<void>) => { clearCommandError(); try { await action(); await refresh(); } catch (value) { showCommandError(value); } }, [clearCommandError, refresh, showCommandError]);
  const currentActivity = projection?.currentActivity ?? null;
  const lastActivity = projection?.lastActivity ?? null;
  const taskState = currentActivity?.state ?? (projection?.activityStatus === "ready" ? "idle" : "unavailable");
  const currentDetail = currentActivityDetail(currentActivity);
  const currentElapsed = currentActivityElapsed(currentActivity);
  const activeProject = projection?.projects?.find((item) => item.active) ?? null;
  const reconnectVisible = Boolean(projection?.reconnect && projection.reconnect.generation !== handledGeneration);
  const adminModeFullAccess = projection?.pathAuthority === "administrator";
  const workspaceDisplay = workspaceDisplayText(projection);
  const permissionNotice = permissionRestartNotice(projection);
  const chooseAccess = (mode: AccessCode) => {
    if (mode === "admin" && projection?.privilege !== "active") {
      setAdminWarningOpen(true);
      return;
    }
    void run(() => bridge.setAccess(mode));
  };
  const openProjectPicker = () => {
    if (adminModeFullAccess) {
      setFullAccessInfoOpen(true);
      return;
    }
    setProjectPickerOpen(true);
  };
  const chooseOtherFolder = () => void run(async () => { const path = await bridge.chooseProjectFolder(); if (path) { await bridge.addProject(path); setProjectPickerOpen(false); } });

  return <main className="shell">
    <header className="topbar"><div className="brand">{APP_NAME}</div><div className="top-actions"><button className="ghost" onClick={() => setView("settings")}>{uiText.settings}</button><button className="ghost" onClick={() => setView("diagnostics")}>{uiText.diagnostics}</button></div></header>
    <section className="card">
      <div className="row"><span className="label">当前项目</span><div className="project-actions"><span className={`value ${adminModeFullAccess ? "full-access" : ""}`}>{workspaceDisplay}</span><button className="secondary" disabled={projection?.settingsStatus !== "ready"} onClick={openProjectPicker}>{activeProject ? "切换" : "选择项目"}</button></div></div>
      <div className="row"><span className="label">本地运行环境</span><span className="value service-value"><ServiceStatusDot service={projection?.localEnvironmentService ?? null}/><span>{projection?.localEnvironmentService ? serviceText[projection.localEnvironmentService] : projection ? projectionStatusText(projection.runtimeStatus) : "正在读取"}</span></span></div>
      <div className="row"><span className="label">{projection?.connection?.desiredTunnelId ? "OpenAI 安全隧道" : "本机 Gemini"}</span><span className="value service-value"><ServiceStatusDot service={projection?.tunnelService ?? null}/><span>{projection?.tunnelService ? serviceText[projection.tunnelService] : projection ? projectionStatusText(projection.runtimeStatus) : "正在读取"}</span></span></div>
      <div className="row"><span className="label">编码服务</span><span className="value service-value"><ServiceStatusDot service={projection?.codingService ?? null}/><span>{projection?.codingService ? serviceText[projection.codingService] : projection ? projectionStatusText(projection.runtimeStatus) : "正在读取"}</span></span></div>
      <div className="row"><span className="label">权限模式</span><span className="value permission-mode-value">{projection?.effectivePermission ? accessText[projection.effectivePermission] : projection ? projectionStatusText(projection.authorityStatus) : "正在读取"}</span></div>
    </section>
    {projection?.activeFaults.length ? <section className="fault-banner" role="alert"><div><strong>LocalBridge 需要处理</strong><p>{projection.activeFaults[0].message}{projection.activeFaults.length > 1 ? `（另有 ${projection.activeFaults.length - 1} 项）` : ""}</p></div><button className="secondary" onClick={() => setView("diagnostics")}>查看诊断</button></section> : null}
    <div className="service-actions" aria-label="服务控制"><button className="secondary service-restart" onClick={() => void run(() => bridge.restartServices())}>重启服务</button><button className="secondary service-stop" onClick={() => void run(() => bridge.stopServices())}>关闭服务</button></div>
    <div className="task-row" aria-live="polite"><span className={`activity-dot task-${taskState}`} aria-hidden="true"/><span className="activity-row-main"><span className="activity-action">{currentActivityText(currentActivity, projection?.activityStatus ?? "unavailable")}</span>{currentDetail && <span className="activity-summary">{currentDetail}</span>}</span>{currentElapsed && <span className="activity-elapsed">{currentElapsed}</span>}</div>
    {lastActivity ? <div className="last-tool-row"><span className="activity-dot-spacer" aria-hidden="true"/><span className={`last-activity-left outcome-${lastActivity.outcome}`}><span className="activity-action">上次执行：{lastActivityAction(lastActivity)}</span>{lastActivity.summary && <span className="activity-summary">{lastActivity.summary}</span>}<span className="activity-outcome">{lastActivityOutcome(lastActivity)}</span></span><span className="last-tool-age">{formatLastToolAge(Math.max(0, Date.now() - lastActivity.completedAtMs))}</span></div> : null}
    {projectionTransport.error && <UiErrorNotice error={projectionTransport.error} />}
    {error && <UiErrorNotice error={error} />}
    {view === "settings" && <div className="sheet-backdrop" onMouseDown={() => setView("main")}><section className="sheet" onMouseDown={(event) => event.stopPropagation()}><h2>{uiText.settings}</h2>
      <section className="settings-section"><h3>常规</h3><div className="row"><span>开机启动</span><input type="checkbox" disabled={projection?.autoStart == null} checked={projection?.autoStart ?? false} onChange={(event) => void run(() => bridge.setAutoStart(event.target.checked))}/></div><div className="row"><span>关闭窗口后继续运行</span><input type="checkbox" disabled={projection?.closeWindowContinueRunning == null} checked={projection?.closeWindowContinueRunning ?? false} onChange={(event) => void run(() => bridge.setCloseWindowContinueRunning(event.target.checked))}/></div></section>
      <section className="settings-section"><h3>权限</h3><div className="access-grid">{(["edit", "full", "admin"] as AccessCode[]).map((mode) => { const selected = projection?.effectivePermission === mode; const pending = projection?.permission === mode && projection?.permissionReconciliation !== "converged"; return <button key={mode} disabled={projection?.authorityStatus !== "ready"} aria-pressed={selected} className={`choice ${mode === "admin" ? "admin-choice" : ""} ${selected ? "selected" : ""} ${pending ? "pending" : ""}`} onClick={() => chooseAccess(mode)}>{accessText[mode]}</button>; })}</div>{permissionNotice ? <p className="settings-status">{permissionNotice}</p> : null}</section>
      <section className="settings-section"><h3>Gemini Bridge 便携版</h3><p>仅连接本机授权项目；原版 LocalBridge 独立运行。</p></section>
      <GeminiConnectors />
      <button className="secondary" onClick={onOpenWeb}>打开 Gemini 网页桥接</button>
      <div className="dialog-actions"><button className="secondary" onClick={onOpenWelcome}>打开欢迎页</button><button className="primary" onClick={() => setView("main")}>完成</button></div>
    </section></div>}
    {view === "diagnostics" && <Diagnostics commandError={error} onClose={() => setView("main")} />}
    {adminWarningOpen && <AdminModeWarning onCancel={() => setAdminWarningOpen(false)} onConfirm={() => { setAdminWarningOpen(false); void run(() => bridge.setAccess("admin")); }} />}
    {fullAccessInfoOpen && <div className="dialog-backdrop" onMouseDown={() => setFullAccessInfoOpen(false)}><section className="dialog" role="dialog" aria-modal="true" onMouseDown={(event) => event.stopPropagation()}><h2>全目录访问</h2><p>管理员模式拥有系统管理员令牌范围内的文件访问能力，若要切换，请切换其他模式</p><div className="dialog-actions"><button className="primary" onClick={() => setFullAccessInfoOpen(false)}>完成</button></div></section></div>}
    {projectPickerOpen && <div className="sheet-backdrop" onMouseDown={() => setProjectPickerOpen(false)}><section className="sheet" onMouseDown={(event) => event.stopPropagation()}><h2>切换项目</h2><div className="project-list">{projection?.projects?.map((item) => <div className="project-item" key={item.id}><button className="ghost project-select" disabled={item.active} onClick={() => void run(async () => { await bridge.selectProject(item.id); setProjectPickerOpen(false); })}><span className="project-path">{item.path}</span>{item.active ? <span className="project-current">当前</span> : null}</button><button className="secondary" onClick={() => { if (item.active) { setProjectPickerOpen(false); setRemoveTarget(item); } else { void run(() => bridge.removeProject(item.id)); } }}>移除</button></div>)}</div><div className="dialog-actions"><button className="secondary" onClick={chooseOtherFolder}>选择其他文件夹</button><button className="primary" onClick={() => setProjectPickerOpen(false)}>完成</button></div></section></div>}
    {removeTarget && <div className="dialog-backdrop"><section className="dialog"><h2>移除当前项目</h2><p>从 LocalBridge 移除此项目？<br/>不会删除项目文件。</p><div className="dialog-actions"><button className="secondary" onClick={() => setRemoveTarget(null)}>取消</button><button className="primary" onClick={() => void run(async () => { await bridge.removeProject(removeTarget.id); setRemoveTarget(null); })}>移除</button></div></section></div>}
    {reconnectVisible && projection?.reconnect && <div className="dialog-backdrop"><section className="dialog" role="dialog" aria-modal="true"><h2>连接失败</h2><p>已自动重试 5 次。</p><div className="dialog-actions"><button className="secondary" onClick={() => void run(async () => { await bridge.retry(); setHandledGeneration(projection.reconnect?.generation ?? null); })}>重试</button><button className="primary" onClick={() => { setHandledGeneration(projection.reconnect?.generation ?? null); setView("diagnostics"); }}>查看诊断</button></div></section></div>}
  </main>;
}
