import { WebBridgeDialog, type WebBridgeNotice } from "./WebBridgeDialog";
import { useState } from "react";
import {
  type LogEntry,
  type WebBridgeStatus,
  formatLogTime,
  isToolCallLog,
} from "./webBridgeTypes";

type Props = {
  status: WebBridgeStatus | null;
  idleLogs: LogEntry[];
  statusUnavailable: boolean;
  busy: boolean;
  copiedUrl: boolean;
  onCopyEndpoint: (url: string, tokenOnly?: boolean) => void;
  onClearLogs: () => void;
  notice: WebBridgeNotice;
  onClose: () => void;
};

export function WebBridgeDiagnosticsModal({
  status,
  idleLogs,
  statusUnavailable,
  busy,
  copiedUrl,
  onCopyEndpoint,
  onClearLogs,
  notice,
  onClose,
}: Props) {
  const [toolsOnly, setToolsOnly] = useState(false);

  const logs = status?.logs ?? idleLogs;
  const visibleLogs = toolsOnly ? logs.filter((entry) => isToolCallLog(entry.message)) : logs;
  const isLocal = status?.tunnel.mode === "local";
  const localUrl = status?.localMcpUrl ?? (isLocal ? status?.mcpUrl : null);

  return (
    <WebBridgeDialog title="诊断" titleId="wb-diag-title" closeLabel="关闭" notice={notice} onClose={onClose}>
        <section className="wb-setting-group">
          <div className="wb-setting-title">连接状态</div>
          {statusUnavailable && (
            <p className="wb-detail" role="status">暂时无法确认本地桥接状态，正在重试查询。</p>
          )}
          {status ? (
            <div className="wb-diag-grid">
              <div className="wb-diag-row">
                <span className="label">运行模式</span>
                <span className="value">
                  {isLocal
                    ? "AI Studio 本机回环"
                    : status.tailscaleEngine === "system"
                      ? "Web 桥接 · 系统 Tailscale"
                      : "Web 桥接 · 内置 Tailscale"}
                  {!isLocal && localUrl ? " + AI Studio" : ""}
                </span>
              </div>
              <div className="wb-diag-row">
                <span className="label">隧道状态</span>
                <span className="value">{status.tunnel.detail || status.tunnel.state}</span>
              </div>
              <div className="wb-diag-row">
                <span className="label">本机监听</span>
                <span className="value">
                  <code>http://127.0.0.1:{status.port}/mcp</code>
                </span>
              </div>
              {!isLocal && localUrl && (
                <div className="wb-diag-row">
                  <span className="label">AI Studio 回环</span>
                  <div className="wb-diag-actions">
                    <code className="wb-url-code">{localUrl}</code>
                    <button type="button" className="secondary wb-mini-btn" onClick={() => onCopyEndpoint(localUrl)}>复制扩展连接地址</button>
                    <button type="button" className="secondary wb-mini-btn" onClick={() => onCopyEndpoint(localUrl, true)}>复制 Bearer 口令</button>
                  </div>
                </div>
              )}
              {status.mcpUrl && (
                <div className="wb-diag-row">
                  <span className="label">{isLocal ? "扩展地址" : "公网 MCP"}</span>
                  <div className="wb-diag-actions">
                    <code className="wb-url-code">{status.mcpUrl}</code>
                    <button
                      type="button"
                      className="secondary wb-mini-btn"
                      onClick={() => onCopyEndpoint(status.mcpUrl!, false)}
                    >
                      {copiedUrl ? "已复制" : isLocal ? "复制扩展连接地址" : "复制"}
                    </button>
                    {isLocal && (
                      <button
                        type="button"
                        className="secondary wb-mini-btn"
                        onClick={() => onCopyEndpoint(status.mcpUrl!, true)}
                      >
                        复制 Bearer 口令
                      </button>
                    )}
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
                onClick={onClearLogs}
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
              [...visibleLogs].reverse().map((entry, idx) => (
                <div className="wb-log-row" key={`${entry.tsMs}-${idx}`}>
                  <span className="wb-log-ts">{formatLogTime(entry.tsMs)}</span>
                  <span>{entry.message}</span>
                </div>
              ))
            )}
          </div>
        </section>
    </WebBridgeDialog>
  );
}
