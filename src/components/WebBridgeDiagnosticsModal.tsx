import { WebBridgeDialog, type WebBridgeNotice } from "./WebBridgeDialog";
import { useState } from "react";
import {
  type BridgeChannel,
  type LogEntry,
  type WebBridgeStatus,
  formatLogTime,
  isToolCallLog,
} from "./webBridgeTypes";

type LogFilter = BridgeChannel | "all";

const channelLabels = { web: "Web", local: "AI Studio" } as const;

type Props = {
  status: WebBridgeStatus | null;
  idleLogs: LogEntry[];
  localIdleLogs?: LogEntry[];
  statusUnavailable: boolean;
  busy: boolean;
  copiedUrl: boolean;
  onCopyEndpoint: (url: string, tokenOnly?: boolean) => void;
  onClearLogs: (channel: LogFilter) => void;
  notice: WebBridgeNotice;
  onClose: () => void;
};

export function WebBridgeDiagnosticsModal({
  status,
  idleLogs,
  localIdleLogs = [],
  statusUnavailable,
  busy,
  copiedUrl,
  onCopyEndpoint,
  onClearLogs,
  notice,
  onClose,
}: Props) {
  const [toolsOnly, setToolsOnly] = useState(false);

  const [filter, setFilter] = useState<LogFilter>("all");
  const webRunning = status?.webRunning ?? status?.tunnel.mode === "tailscale";
  const localUrl = status?.localMcpUrl ?? (status?.tunnel.mode === "local" ? status.mcpUrl : null);
  const logs = [
    ...(status?.logs ?? idleLogs).map((entry) => ({ ...entry, channel: "web" as const })),
    ...(status?.localLogs ?? localIdleLogs).map((entry) => ({ ...entry, channel: "local" as const })),
  ].filter((entry) => filter === "all" || entry.channel === filter);
  const visibleLogs = logs.filter((entry) => !toolsOnly || isToolCallLog(entry.message))
    .sort((a, b) => b.tsMs - a.tsMs);

  return (
    <WebBridgeDialog title="诊断" titleId="wb-diag-title" closeLabel="关闭" notice={notice} onClose={onClose}>
        <section className="wb-setting-group">
          <div className="wb-setting-title">连接状态</div>
          {statusUnavailable && (
            <p className="wb-detail" role="status">暂时无法确认本地桥接状态，正在重试查询。</p>
          )}
          {status ? (
            <div className="wb-diag-grid">
              {webRunning && (
                <>
                  <div className="wb-diag-row">
                    <span className="label">Web 隧道</span>
                    <span className="value">
                      {status.tailscaleEngine === "system" ? "系统 Tailscale" : "内置 Tailscale"} · {status.tunnel.detail || status.tunnel.state}
                    </span>
                  </div>
                  <div className="wb-diag-row">
                    <span className="label">Web 本机监听</span>
                    <span className="value"><code>http://127.0.0.1:{status.port}/mcp</code></span>
                  </div>
                  {status.mcpUrl && (
                    <div className="wb-diag-row">
                      <span className="label">公网 MCP</span>
                      <div className="wb-diag-actions">
                        <code className="wb-url-code">{status.mcpUrl}</code>
                        <button type="button" className="secondary wb-mini-btn"
                          onClick={() => onCopyEndpoint(status.mcpUrl!)}>
                          {copiedUrl ? "已复制" : "复制"}
                        </button>
                      </div>
                    </div>
                  )}
                </>
              )}
              {localUrl && (
                <div className="wb-diag-row">
                  <span className="label">AI Studio 回环</span>
                  <div className="wb-diag-actions">
                    <code className="wb-url-code">{localUrl}</code>
                    <button type="button" className="secondary wb-mini-btn" onClick={() => onCopyEndpoint(localUrl)}>复制扩展连接地址</button>
                    <button type="button" className="secondary wb-mini-btn" onClick={() => onCopyEndpoint(localUrl, true)}>复制 Bearer 口令</button>
                  </div>
                </div>
              )}
            </div>
          ) : !statusUnavailable && (
            <p className="wb-muted wb-small" style={{ margin: 0 }}>
              本地桥接服务已停止。
            </p>
          )}
        </section>

        <section className="wb-setting-group">
          <div className="wb-log-toolbar" style={{ marginBottom: 8 }}>
            <div className="wb-setting-title" style={{ margin: 0 }}>
              诊断日志（{visibleLogs.length}）
            </div>
            <div className="inline-actions">
              <select aria-label="日志通道" value={filter}
                onChange={(event) => setFilter(event.target.value as LogFilter)}>
                <option value="all">全部通道</option>
                <option value="web">Web</option>
                <option value="local">AI Studio</option>
              </select>
              <button
                type="button"
                aria-pressed={toolsOnly}
                className={`wb-recent-chip ${toolsOnly ? "selected" : ""}`}
                onClick={() => setToolsOnly((v) => !v)}
              >
                仅看工具调用
              </button>
              <button
                type="button"
                className="secondary wb-mini-btn"
                disabled={busy || logs.length === 0}
                onClick={() => onClearLogs(filter)}
              >
                清空
              </button>
            </div>
          </div>
          <div className="wb-log-list wb-diag-log-list">
            {visibleLogs.length === 0 ? (
              <p className="wb-muted wb-small" style={{ margin: 0 }}>
                暂无日志
              </p>
            ) : (
              visibleLogs.map((entry, idx) => (
                <div className="wb-log-row" key={`${entry.tsMs}-${idx}`}>
                  <span className="wb-log-ts">{formatLogTime(entry.tsMs)}</span>
                  <span>[{channelLabels[entry.channel]}] {entry.message}</span>
                </div>
              ))
            )}
          </div>
        </section>
    </WebBridgeDialog>
  );
}
