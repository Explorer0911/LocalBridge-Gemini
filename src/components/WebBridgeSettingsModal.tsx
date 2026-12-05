import { WebBridgeDialog, type WebBridgeNotice } from "./WebBridgeDialog";
import { useState } from "react";
import {
  type ApprovedClient,
  type PermissionLevel,
  type PresetCommand,
  type StaticClientCreds,
  type TailscaleEngine,
  type WebBridgePage,
  presetTemplates,
  shortPermissionLabels,
  splitPresetArgs,
} from "./webBridgeTypes";

type Props = {
  isRunning: boolean;
  page: WebBridgePage;
  webRunning: boolean;
  localRunning: boolean;
  onRestartWeb: () => void;
  busy: boolean;
  permissionLevel: PermissionLevel;
  shellAutoApprove: boolean;
  allowListFiles: boolean;
  wakeOnApproval: boolean;
  autoStart: boolean;
  tailscaleEngine: TailscaleEngine;
  tailscaleHostname: string;
  invalidHostname: boolean;
  tailscaleAuthKey: string;
  localPort: string;
  invalidLocalPort: boolean;
  extensionOrigin: string;
  presets: PresetCommand[];
  approvedClients: ApprovedClient[];
  staticCreds: StaticClientCreds | null;
  onChangePermission: (level: PermissionLevel) => void;
  onChangeShellAutoApprove: (enabled: boolean) => void;
  onChangeAllowListFiles: (enabled: boolean) => void;
  onChangeWakeOnApproval: (enabled: boolean) => void;
  onChangeAutoStart: (enabled: boolean) => void;
  onChangeTailscaleEngine: (engine: TailscaleEngine) => void;
  onChangeTailscaleHostname: (value: string) => void;
  onChangeTailscaleAuthKey: (value: string) => void;
  onResetTailscale: () => void;
  onChangeLocalPort: (value: string) => void;
  onChangeExtensionOrigin: (value: string) => void;
  onSavePresets: (next: PresetCommand[]) => void;
  onRevokeOAuth: (clientId: string | null) => void;
  onCreateStaticClient: (name: string, redirectUri: string) => void;
  notice: WebBridgeNotice;
  onClose: () => void;
};

export function WebBridgeSettingsModal({
  isRunning,
  page,
  webRunning,
  localRunning,
  onRestartWeb,
  busy,
  permissionLevel,
  shellAutoApprove,
  allowListFiles,
  wakeOnApproval,
  autoStart,
  tailscaleEngine,
  tailscaleHostname,
  invalidHostname,
  tailscaleAuthKey,
  localPort,
  invalidLocalPort,
  extensionOrigin,
  presets,
  approvedClients,
  staticCreds,
  onChangePermission,
  onChangeShellAutoApprove,
  onChangeAllowListFiles,
  onChangeWakeOnApproval,
  onChangeAutoStart,
  onChangeTailscaleEngine,
  onChangeTailscaleHostname,
  onChangeTailscaleAuthKey,
  onResetTailscale,
  onChangeLocalPort,
  onChangeExtensionOrigin,
  onSavePresets,
  onRevokeOAuth,
  onCreateStaticClient,
  notice,
  onClose,
}: Props) {
  const [confirmReset, setConfirmReset] = useState(false);
  const [presetName, setPresetName] = useState("");
  const [presetCommand, setPresetCommand] = useState("");
  const [presetArgsText, setPresetArgsText] = useState("");
  const [presetDesc, setPresetDesc] = useState("");
  const [staticName, setStaticName] = useState("Gemini Developer Mode");
  const [staticRedirect, setStaticRedirect] = useState("");

  const channelLabel = page === "web" ? "Web 桥接" : page === "aistudio" ? "AI Studio 本机直连" : "DeepSeek Web 本机直连";
  const nodeHostname = tailscaleHostname.trim().toLowerCase();

  return (
    <WebBridgeDialog
      title={`设置 · ${channelLabel}`}
      titleId="wb-settings-title"
      notice={notice}
      onClose={onClose}
    >
        <section className="wb-setting-group">
          <div className="wb-setting-title">{channelLabel}权限模式</div>
          <div className="wb-segmented" role="radiogroup" aria-label={channelLabel + "权限模式"}>
            {(["approval", "autoRead", "directReadWrite"] as const).map((lvl) => (
              <button
                key={lvl}
                type="button"
                role="radio"
                aria-checked={permissionLevel === lvl}
                disabled={busy}
                className={`wb-seg-btn ${permissionLevel === lvl ? "selected" : ""}`}
                onClick={() => onChangePermission(lvl)}
              >
                {shortPermissionLabels[lvl]}
              </button>
            ))}
          </div>
          <p
            className={`wb-perm-hint ${
              permissionLevel === "directReadWrite" ? "wb-perm-hint-warn" : ""
            }`}
          >
            {permissionLevel === "approval" ? (
              "每次读取、创建和修改均需电脑端确认（若工具列表未刷新可在 Gemini 中重连一次）。"
            ) : permissionLevel === "autoRead" ? (
              "自动放行读取、搜索与只读 Git；创建和修改文件仍需电脑端确认。"
            ) : (
              <>
                直接读写模式已启用：仍屏蔽 <code>.env</code>、私钥与工作区外路径，所有修改均支持一键撤销。
              </>
            )}
          </p>
        </section>

        <section className="wb-setting-group">
          <div className="wb-setting-title">{channelLabel} PowerShell 命令工具</div>
          <label className="wb-check" style={{ marginTop: 0 }}>
            <input
              type="checkbox"
              checked={shellAutoApprove}
              disabled={busy}
              onChange={(event) => onChangeShellAutoApprove(event.target.checked)}
            />
            <span>允许直接执行命令（免审批）</span>
          </label>
          <p className={`wb-perm-hint ${shellAutoApprove ? "wb-perm-hint-warn" : ""}`}>
            {shellAutoApprove
              ? "已开启直接执行：可直接运行 PowerShell，并自动精简 8 个重叠只读探测工具以降低 Token 消耗（保留文件读写与撤销；重连后刷新工具列表，仍锁定普通用户权限、60 秒默认超时与 12 KiB 截断）。"
              : "默认每条命令都需在桌面端看到完整命令行并点击「批准执行」（与上方文件权限模式独立）。"}
          </p>
        </section>

        <section className="wb-setting-group">
          <div className="wb-setting-title">通用与安全</div>
          <label className="wb-check">
            <input
              type="checkbox"
              checked={autoStart}
              disabled={busy}
              onChange={(event) => onChangeAutoStart(event.target.checked)}
            />
            <span>启动软件时自动开启 {channelLabel}</span>
          </label>
          <label className="wb-check">
            <input
              type="checkbox"
              checked={allowListFiles}
              disabled={busy}
              onChange={(event) => onChangeAllowListFiles(event.target.checked)}
            />
            <span>允许列出工作区文件名（仅相对路径与字节数，绝不暴露文件内容与密钥文件）</span>
          </label>
          <label className="wb-check">
            <input
              type="checkbox"
              checked={wakeOnApproval}
              disabled={busy}
              onChange={(event) => onChangeWakeOnApproval(event.target.checked)}
            />
            <span>后台运行时收到登录或文件审批请求自动弹出窗口</span>
          </label>
          {isRunning && (
            <p className="settings-status">
              「允许列出文件名」与「自动弹窗」修改将在下次重启服务后生效。
            </p>
          )}
        </section>

        {page === "web" ? (
        <section className="wb-setting-group">
          <div className="wb-setting-title">Web 桥接连接（Tailscale Funnel）</div>
          <div className="wb-tailscale-config">
            <div className="wb-folder-row">
              <label className="field" style={{ margin: 0, flex: 1 }}>
                <span>Tailscale 引擎</span>
                <select
                  value={tailscaleEngine}
                  disabled={busy}
                  onChange={(event) => {
                    onChangeTailscaleEngine(event.target.value as TailscaleEngine);
                    setConfirmReset(false);
                  }}
                >
                  <option value="embedded">内置 Tailscale（推荐）</option>
                  <option value="system">系统 Tailscale</option>
                </select>
              </label>
              {tailscaleEngine === "embedded" && (
                <label className="field" style={{ margin: 0, flex: 1 }}>
                  <span>节点名称</span>
                  <input
                    type="text"
                    value={tailscaleHostname}
                    maxLength={63}
                    disabled={busy}
                    aria-invalid={invalidHostname}
                    onChange={(event) => onChangeTailscaleHostname(event.target.value)}
                  />
                </label>
              )}
            </div>

            {tailscaleEngine === "embedded" ? (
              <>
                <p className="wb-muted wb-small" style={{ margin: 0 }}>
                  {invalidHostname ? (
                    "节点名称使用字母、数字或连字符，首尾不能是连字符。"
                  ) : (
                    <>
                      域名格式 <code>https://{nodeHostname}.&lt;tailnet&gt;.ts.net/mcp</code>
                    </>
                  )}
                </p>
                <details>
                  <summary className="wb-small wb-muted">使用 Auth Key 登录（可选）</summary>
                  <label className="field" style={{ margin: "8px 0 0" }}>
                    <span>Tailscale Auth Key</span>
                    <input
                      value={tailscaleAuthKey}
                      type="password"
                      autoComplete="off"
                      maxLength={512}
                      disabled={busy}
                      onChange={(event) => onChangeTailscaleAuthKey(event.target.value)}
                    />
                  </label>
                </details>
                {confirmReset ? (
                  <div className="wb-folder-row wb-tailscale-reset">
                    <span>
                      重置会移除本机节点身份，下次启动需重新登录。{isRunning && "当前桥接将先停止。"}
                    </span>
                    <button
                      type="button"
                      className="secondary service-stop wb-btn-sm"
                      disabled={busy}
                      onClick={() => {
                        setConfirmReset(false);
                        onResetTailscale();
                      }}
                    >
                      确认重置
                    </button>
                    <button
                      type="button"
                      className="secondary wb-btn-sm"
                      disabled={busy}
                      onClick={() => setConfirmReset(false)}
                    >
                      取消
                    </button>
                  </div>
                ) : (
                  <button
                    type="button"
                    className="secondary wb-btn-sm"
                    disabled={busy}
                    onClick={() => setConfirmReset(true)}
                  >
                    重置 Tailscale 登录
                  </button>
                )}
              </>
            ) : (
              <p className="wb-muted wb-small" style={{ margin: 0 }}>
                使用已安装并登录的系统 Tailscale 客户端。
              </p>
            )}
            {webRunning && (
              <button type="button" className="secondary wb-btn-sm" disabled={busy} onClick={onRestartWeb}>
                重启 Web 桥接
              </button>
            )}
          </div>
        </section>
        ) : (
        <section className="wb-setting-group">
          <div className="wb-setting-title">AI Studio 本机回环设置</div>
          <div className="wb-folder-row">
            <label className="field" style={{ margin: 0, flex: 1 }}>
              <span>固定本机端口</span>
              <input
                type="text"
                inputMode="numeric"
                value={localPort}
                placeholder="留空自动分配（默认 38450）"
                aria-invalid={invalidLocalPort}
                disabled={busy}
                onChange={(event) => onChangeLocalPort(event.target.value)}
              />
            </label>
            <label className="field" style={{ margin: 0, flex: 1 }}>
              <span>扩展 Origin（可选）</span>
              <input
                type="text"
                value={extensionOrigin}
                placeholder="chrome-extension://扩展 ID"
                disabled={busy}
                onChange={(event) => onChangeExtensionOrigin(event.target.value)}
              />
            </label>
          </div>
          {invalidLocalPort && (
            <p className="error" style={{ margin: "6px 0 0", fontSize: 12 }}>
              请输入 1 到 65535 之间的端口号，或留空自动分配。
            </p>
          )}
          {localRunning && <p className="settings-status">端口和 Origin 将在下次启动直连时生效。</p>}
        </section>
        )}

        <section className="wb-setting-group">
          <div className="wb-setting-title">预设命令白名单（{presets.length}）</div>
          <p className="wb-muted wb-small" style={{ margin: "0 0 8px" }}>
            允许 Gemini 在当前工作目录内执行你显式配置的测试/构建命令（无 Shell、60 秒超时）。
          </p>
          {presets.length > 0 && (
            <div className="wb-client-list" style={{ marginBottom: 8 }}>
              {presets.map((preset) => (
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
                      onSavePresets(
                        presets.filter(
                          (item) => item.name.toLowerCase() !== preset.name.toLowerCase(),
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

          <div className="wb-recent-row" style={{ marginTop: 0, marginBottom: 8 }}>
            <span className="wb-muted wb-small">一键添加模板：</span>
            {presetTemplates.map((tpl) => {
              const exists = presets.some(
                (item) => item.name.toLowerCase() === tpl.name.toLowerCase(),
              );
              return (
                <button
                  key={tpl.name}
                  type="button"
                  className="wb-recent-chip"
                  disabled={busy || exists}
                  title={[tpl.command, ...tpl.args].join(" ")}
                  onClick={() => onSavePresets([...presets, tpl])}
                >
                  + {tpl.name}
                </button>
              );
            })}
          </div>

          <div className="wb-preset-grid">
            <input
              type="text"
              value={presetName}
              placeholder="预设名称（如 unit-test）"
              onChange={(event) => setPresetName(event.target.value)}
            />
            <input
              type="text"
              value={presetCommand}
              placeholder="可执行程序（如 cargo / npm）"
              onChange={(event) => setPresetCommand(event.target.value)}
            />
            <input
              type="text"
              value={presetArgsText}
              placeholder="参数（空格分隔）"
              onChange={(event) => setPresetArgsText(event.target.value)}
            />
            <input
              type="text"
              value={presetDesc}
              placeholder="说明（可选）"
              onChange={(event) => setPresetDesc(event.target.value)}
            />
            <div className="wb-preset-grid-actions">
              <button
                className="secondary wb-btn-sm"
                type="button"
                disabled={busy || !presetName.trim() || !presetCommand.trim()}
                onClick={() => {
                  const nextItem: PresetCommand = {
                    name: presetName.trim(),
                    command: presetCommand.trim(),
                    args: splitPresetArgs(presetArgsText),
                    description: presetDesc.trim(),
                  };
                  onSavePresets([...presets, nextItem]);
                  setPresetName("");
                  setPresetCommand("");
                  setPresetArgsText("");
                  setPresetDesc("");
                }}
              >
                添加预设
              </button>
            </div>
          </div>
        </section>

        {page === "web" && (
          <section className="wb-setting-group">
            <div className="wb-setting-title">
              OAuth 已授权客户端与静态凭据（{approvedClients.length}）
            </div>
            {!webRunning ? (
              <p className="wb-muted wb-small" style={{ margin: 0 }}>
                启动 Web 桥接后可查看已授权客户端、撤销授权或生成静态 OAuth 凭据。
              </p>
            ) : (
              <>
                {approvedClients.length > 0 && (
                  <div className="wb-client-list" style={{ marginBottom: 10 }}>
                    {approvedClients.map((client) => (
                      <div className="wb-client-row" key={client.id}>
                        <div>
                          <strong>{client.name}</strong>
                          <div className="wb-muted wb-small">
                            {client.redirectHosts.join(", ")} · {client.scope}
                          </div>
                        </div>
                        <button
                          className="secondary wb-mini-btn"
                          type="button"
                          disabled={busy}
                          onClick={() => onRevokeOAuth(client.id)}
                        >
                          撤销
                        </button>
                      </div>
                    ))}
                    <div className="inline-actions">
                      <button
                        className="secondary service-stop wb-mini-btn"
                        type="button"
                        disabled={busy}
                        onClick={() => onRevokeOAuth(null)}
                      >
                        撤销全部客户端
                      </button>
                    </div>
                  </div>
                )}

                <div
                  className="wb-static-box"
                  style={approvedClients.length === 0 ? { borderTop: 0, paddingTop: 0 } : undefined}
                >
                  <p className="wb-muted wb-small" style={{ marginTop: 0 }}>
                    如果 Gemini 页面要求手动填写 OAuth Client ID / Secret，可在此生成静态凭据：
                  </p>
                  <div className="wb-static-grid">
                    <input
                      type="text"
                      value={staticName}
                      placeholder="客户端名称"
                      onChange={(event) => setStaticName(event.target.value)}
                    />
                    <input
                      type="text"
                      value={staticRedirect}
                      placeholder="回调地址（例如 https://...）"
                      onChange={(event) => setStaticRedirect(event.target.value)}
                    />
                    <button
                      className="secondary wb-btn-sm"
                      type="button"
                      disabled={busy || !staticRedirect.trim()}
                      onClick={() => onCreateStaticClient(staticName, staticRedirect)}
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
          </section>
        )}
    </WebBridgeDialog>
  );
}
