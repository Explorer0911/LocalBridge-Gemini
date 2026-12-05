import { WorkspaceContext } from "../components/WorkspaceContext";
import { WebBridgeDiagnosticsModal } from "../components/WebBridgeDiagnosticsModal";
import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it } from "vitest";
import { GeminiWeb, isToolCallLog, type WebBridgeStatus } from "../components/GeminiWeb";
import { collapseDiffContext, computeLineDiff } from "../components/webBridgeDiff";
import { parseActivityLog } from "../components/webBridgeTypes";

describe("webBridgeDiff", () => {
  it("computes line-level additions, deletions, and Chinese UTF-8 edits", () => {
    const before = "第一行\n第二行\n第三行\n第四行";
    const after = "第一行\n第二行（已修改）\n新增行\n第四行";
    const diff = computeLineDiff(before, after);

    expect(diff.some((l) => l.kind === "del" && l.text === "第二行")).toBe(true);
    expect(diff.some((l) => l.kind === "del" && l.text === "第三行")).toBe(true);
    expect(diff.some((l) => l.kind === "add" && l.text === "第二行（已修改）")).toBe(true);
    expect(diff.some((l) => l.kind === "add" && l.text === "新增行")).toBe(true);
    expect(diff.some((l) => l.kind === "same" && l.text === "第一行")).toBe(true);
    expect(diff.some((l) => l.kind === "same" && l.text === "第四行")).toBe(true);
  });

  it("collapses long unchanged context runs into hunk rows", () => {
    const lines = Array.from({ length: 20 }, (_, i) => `line ${i + 1}`);
    const modified = [...lines];
    modified[10] = "line 11 changed";

    const rows = collapseDiffContext(computeLineDiff(lines.join("\n"), modified.join("\n")), 2);
    expect(rows.some((r) => r.kind === "hunk")).toBe(true);
    expect(rows.some((r) => r.kind === "add" && r.text === "line 11 changed")).toBe(true);
  });
});

it("includes preset starts, completions and failures in the tool log filter", () => {
  expect(isToolCallLog("执行预设命令: test")).toBe(true);
  expect(isToolCallLog("预设命令完成: test (code=None, 60000ms, 超时)")).toBe(true);
  expect(isToolCallLog("预设命令失败: test")).toBe(true);
  expect(isToolCallLog("执行 PowerShell: Write-Output 1")).toBe(true);
  expect(isToolCallLog("PowerShell 完成: Write-Output 1 (code=Some(0), 32ms)")).toBe(true);
  expect(isToolCallLog("PowerShell 失败: bad")).toBe(true);
  expect(isToolCallLog("待审批 PowerShell 命令: Write-Output 1")).toBe(true);
  expect(isToolCallLog("建立新的 MCP 会话")).toBe(false);
  expect(parseActivityLog("预设命令完成: test (code=Some(1), 50ms)"))
    .toMatchObject({ outcome: "error", statusLabel: "失败" });
  expect(parseActivityLog("预设命令完成: test (code=None, 60000ms, 超时)"))
    .toMatchObject({ outcome: "error", statusLabel: "超时" });
  expect(parseActivityLog("PowerShell 完成: npm test (code=Some(0), 40ms)"))
    .toMatchObject({ action: "执行命令", outcome: "ok", statusLabel: "完成" });
  expect(parseActivityLog("PowerShell 完成: npm test (code=Some(2), 40ms)"))
    .toMatchObject({ action: "执行命令", outcome: "error", statusLabel: "失败" });
});

it("renders the three context scopes, both output forms and the workspace summary action", () => {
  const html = renderToStaticMarkup(<WorkspaceContext folder="D:/work/demo" onClose={() => undefined} />);
  for (const label of ["整个工作目录", "指定子目录", "Git 未提交改动", "完整代码（带行号）",
    "目录树和符号大纲", "复制工作区速览"]) {
    expect(html).toContain(label);
  }
});

describe("GeminiWeb component", () => {
  it("keeps setup on the Web page in the settings and project dialogs", () => {
    const html = renderToStaticMarkup(<GeminiWeb />);
    expect(html).toContain("Gemini Web");
    expect(html).toContain("AI Studio");
    expect(html).toContain("启动 Web 桥接");
    expect(html).not.toContain("打包范围");
    expect(html).not.toContain("节点名称");
    expect(html).not.toContain("自动记忆工作目录");

    const settings = renderToStaticMarkup(<GeminiWeb initialModal="settings" />);
    expect(settings).toContain("内置 Tailscale（推荐）");
    expect(settings).toContain("gemini-bridge");
    expect(settings).toContain("预设命令白名单");
    expect(settings).toContain("PowerShell 命令工具");
    expect(settings).toContain("允许直接执行命令（免审批）");
    expect(settings).not.toContain("AI Studio 本机回环设置");

    const projects = renderToStaticMarkup(<GeminiWeb initialModal="projects" />);
    expect(projects).toContain("切换 Web 工作目录");
    expect(projects).toContain("选择其他文件夹");
    expect(projects).toContain("自动记忆工作目录");
  });

  it("shows approvals and a mixed activity feed without exposing settings on the main screen", () => {
    const runningStatus: WebBridgeStatus = {
      port: 54321,
      folder: "D:\\work\\demo",
      recentFolders: ["D:\\work\\demo", "D:\\work\\other-project"],
      rememberFolders: true,
      permissionLevel: "directReadWrite",
      allowListFiles: true,
      autoStart: true,
      presets: [
        {
          name: "cargo-test",
          command: "cargo",
          args: ["test", "--manifest-path", "src-tauri/Cargo.toml", "web_bridge"],
          description: "运行 Rust 网页桥接单元测试",
        },
      ],
      tunnel: {
        mode: "tailscale",
        state: "ready",
        publicBaseUrl: "https://desktop-demo.tail.ts.net",
        detail: "Tailscale Funnel 已就绪",
        severity: null,
      },
      mcpUrl: "https://desktop-demo.tail.ts.net/mcp",
      pendingOAuth: [
        {
          reqId: "oauth-req-1",
          verifyCode: "ABC-234",
          clientId: "gwb_client_1",
          clientName: "Gemini Web",
          clientUri: "",
          redirectHost: "gemini.google.com",
          redirectUri: "https://gemini.google.com/cb",
          scope: "gemini.files",
          isLoopback: false,
          createdAtMs: 1000,
          expiresAtMs: Date.now() + 120_000,
        },
      ],
      approvedClients: [
        {
          id: "gwb_client_approved",
          name: "Gemini Approved",
          clientUri: "",
          redirectHosts: ["gemini.google.com"],
          scope: "gemini.files",
          authorizedAtMs: 1000,
          lastUsedAtMs: 2000,
          accessExpiresAtMs: Date.now() + 60_000,
          hasRefreshToken: true,
          isStatic: false,
        },
      ],
      pending: [
        {
          id: "gb-file-1",
          action: "replace",
          path: "notes.txt",
          before: "old",
          after: "new",
          createdAtMs: 1000,
          expiresAtMs: Date.now() + 120_000,
        },
      ],
      recentChanges: [
        {
          id: "gb-chg-1",
          action: "edit",
          path: "README.md",
          before: "before text",
          after: "after text",
          afterSha256: "0".repeat(64),
          createdAtMs: 1000,
          reverted: false,
        },
      ],
      logs: [
        { tsMs: 1200, message: "MCP 工具调用: read_files" },
        { tsMs: 1100, message: "Tailscale Funnel 就绪" },
      ],
    };

    const html = renderToStaticMarkup(<GeminiWeb initialStatus={runningStatus} />);
    expect(html).toContain("Web 桥接已就绪");
    expect(html).toContain("复制 MCP 地址");
    expect(html).toContain("停止");
    expect(html).toContain("D:\\work\\demo");
    expect(html).toContain("直接读写");
    expect(html).toContain("全部批准");
    expect(html).toContain("ABC-234");
    expect(html).toContain("notes.txt");
    expect(html).toContain("实时流水");
    expect(html).toContain("README.md");
    expect(html).toContain("撤销");
    expect(html.indexOf("read_files")).toBeLessThan(html.indexOf("README.md"));
    expect(html).not.toContain("Tailscale Funnel 就绪");
    expect(html).not.toContain("OAuth 凭据");
    expect(html).not.toContain("other-project");

    const dual: WebBridgeStatus = {
      ...runningStatus,
      webRunning: true,
      localRunning: true,
      localFolder: "D:\\work\\studio",
      localPermissionLevel: "approval",
      localAutoStart: false,
      localMcpUrl: "http://127.0.0.1:38450/mcp",
      recentFolders: [...runningStatus.recentFolders, "D:\\work\\studio"],
      localPending: [{ ...runningStatus.pending[0], id: "studio-approval", path: "studio-review.txt" }],
      localRecentChanges: [{ ...runningStatus.recentChanges[0], id: "studio-change", path: "studio-change.txt" }],
      localLogs: [{ tsMs: 1300, message: "MCP 工具调用: studio_command" }],
      presetTasks: [{ task_id: "gb-task-test", preset: "web-preset", state: "running",
        terminal: false, exit_code: null, created_at_ms: 1000, finished_at_ms: null,
        cancellation_requested: false, stdout_bytes: 2048, stderr_bytes: 0 }],
    };
    dual.localPresetTasks = [{ ...dual.presetTasks![0], task_id: "studio-task", preset: "studio-preset" }];
    const dualWeb = renderToStaticMarkup(<GeminiWeb initialStatus={dual} />);
    expect(dualWeb).toContain('aria-label="Web 工作目录"');
    expect(dualWeb).toContain("D:\\work\\demo");
    expect(dualWeb).toContain("web-preset");
    expect(dualWeb).toContain("停止 Web 桥接");
    expect(dualWeb).toContain("取消任务");
    expect(dualWeb).toContain("ABC-234");
    expect(dualWeb).toContain("notes.txt");
    expect(dualWeb).toContain("README.md");
    expect(dualWeb).toContain('AI Studio</span><span class="wb-page-badge" aria-label="1 项待审批">1');
    for (const localText of ["D:\\work\\studio", "studio-review.txt", "studio-change.txt", "studio_command", "studio-preset", "停止直连"]) {
      expect(dualWeb).not.toContain(localText);
    }

    const dualStudio = renderToStaticMarkup(<GeminiWeb initialStatus={dual} initialPage="aistudio" />);
    expect(dualStudio).toContain('aria-label="AI Studio 工作目录"');
    expect(dualStudio).toContain("AI Studio 本机直连已就绪");
    expect(dualStudio).toContain("D:\\work\\studio");
    expect(dualStudio).toContain("http://127.0.0.1:38450/mcp");
    expect(dualStudio).toContain("复制扩展连接地址");
    expect(dualStudio).toContain("复制 Bearer 口令");
    expect(dualStudio).toContain("停止直连");
    expect(dualStudio).toContain("打包项目上下文");
    expect(dualStudio).toContain("打包上下文");
    expect(dualStudio).not.toContain("打包范围");
    expect(dualStudio).not.toContain("wb-local-details");
    expect(dualStudio).toContain("全审批");
    expect(dualStudio).toContain("studio-review.txt");
    expect(dualStudio).toContain("studio-change.txt");
    expect(dualStudio).toContain("studio_command");
    expect(dualStudio).toContain("studio-preset");
    expect(dualStudio).toContain("撤销");
    expect(dualStudio).toContain('Gemini Web</span><span class="wb-page-badge" aria-label="2 项待审批">2');
    expect(dualStudio.indexOf("AI Studio 本机直连已就绪")).toBeLessThan(dualStudio.indexOf("实时流水"));
    for (const webText of ["D:\\work\\demo", "ABC-234", "notes.txt", "README.md", "read_files", "web-preset", "停止 Web 桥接"]) {
      expect(dualStudio).not.toContain(webText);
    }

    const studioProjects = renderToStaticMarkup(
      <GeminiWeb initialStatus={dual} initialPage="aistudio" initialModal="projects" />,
    );
    expect(studioProjects).toContain("切换 AI Studio 工作目录");
    expect(studioProjects).toContain("移除记忆目录 D:\\work\\demo");
    expect(studioProjects).toMatch(/D:\\work\\studio<\/span>.*?aria-current="true"/);

    const studioSettings = renderToStaticMarkup(
      <GeminiWeb initialStatus={dual} initialPage="aistudio" initialModal="settings" />,
    );
    expect(studioSettings).toContain("AI Studio 本机直连权限模式");
    expect(studioSettings).toContain("启动软件时自动开启 AI Studio 本机直连");
    expect(studioSettings).toMatch(/aria-checked="true"[^>]*>全审批/);

    const diagnostics = renderToStaticMarkup(<GeminiWeb initialStatus={dual} initialModal="diagnostics" />);
    expect(diagnostics).toContain("[Web] MCP 工具调用: read_files");
    expect(diagnostics).toContain("[AI Studio] MCP 工具调用: studio_command");
    expect(diagnostics).toContain('aria-label="日志通道"');
    expect(diagnostics.indexOf("[AI Studio] MCP")).toBeLessThan(diagnostics.indexOf("[Web] MCP"));

    const reconnecting = renderToStaticMarkup(<GeminiWeb initialStatus={{
      ...runningStatus,
      mcpUrl: null,
      tunnel: { ...runningStatus.tunnel, state: "reconnecting", detail: "等待本机回环监听恢复" },
    }} />);
    expect(reconnecting).toContain("正在重连隧道");
    expect(reconnecting).toContain("等待本机回环监听恢复");
    expect(reconnecting).not.toContain("复制 MCP 地址");

    const projects = renderToStaticMarkup(<GeminiWeb initialStatus={runningStatus} initialModal="projects" />);
    expect(projects).toContain("移除记忆目录 D:\\work\\other-project");
    expect(projects).toContain('aria-current="true"');
  });

  it("shows the loopback address and exposes Tailscale errors", () => {
    const localStatus: WebBridgeStatus = {
      port: 54321,
      folder: "D:\\work\\demo",
      recentFolders: [],
      rememberFolders: false,
      permissionLevel: "autoRead",
      allowListFiles: true,
      autoStart: false,
      presets: [],
      tunnel: {
        mode: "local",
        state: "local",
        publicBaseUrl: null,
        detail: "仅本机回环监听，不暴露公网地址",
        severity: null,
      },
      mcpUrl: "http://127.0.0.1:54321/mcp",
      pendingOAuth: [],
      approvedClients: [],
      pending: [],
      recentChanges: [],
      logs: [],
    };

    const localHtml = renderToStaticMarkup(
      <GeminiWeb initialStatus={localStatus} initialPage="aistudio" />,
    );
    expect(localHtml).toContain("AI Studio 本机直连已就绪");
    expect(localHtml).toContain("打包项目上下文");
    expect(localHtml).toContain("打包上下文");
    expect(localHtml).toContain("复制扩展连接地址");
    expect(localHtml).toContain("复制 Bearer 口令");
    expect(localHtml).toContain("http://127.0.0.1:54321/mcp");
    expect(localHtml).not.toContain("打包范围");
    expect(localHtml).not.toContain("浏览器扩展本机直连");
    expect(localHtml).not.toContain("OAuth 凭据");
    expect(localHtml).toContain("实时流水");

    const contextModal = renderToStaticMarkup(
      <GeminiWeb initialStatus={localStatus} initialPage="aistudio" initialModal="context" />,
    );
    expect(contextModal).toContain("打包项目上下文");
    expect(contextModal).toContain("整个工作目录");
    expect(contextModal).toContain("指定子目录");
    expect(contextModal).toContain("Git 未提交改动");
    expect(contextModal).toContain("完整代码（带行号）");
    expect(contextModal).toContain("目录树和符号大纲");
    expect(contextModal).toContain("生成上下文");
    expect(contextModal).toContain("复制工作区速览");

    const emptyContextModal = renderToStaticMarkup(
      <GeminiWeb initialPage="aistudio" initialModal="context" />,
    );
    expect(emptyContextModal).toContain("请先选择工作目录后再打包上下文");
    expect(emptyContextModal).toContain("选择工作目录");

    const localSettings = renderToStaticMarkup(
      <GeminiWeb initialStatus={localStatus} initialPage="aistudio" initialModal="settings" />,
    );
    expect(localSettings).toContain("AI Studio 本机直连");
    expect(localSettings).not.toContain("OAuth 凭据");
    expect(localSettings).not.toContain("Tailscale 引擎");
    const alternatePage = renderToStaticMarkup(<GeminiWeb initialStatus={localStatus} initialPage="web" />);
    expect(alternatePage).toContain("D:\\work\\demo");
    expect(alternatePage).toContain("启动 Web 桥接");
    expect(alternatePage).not.toContain("打包范围");

    const loginHtml = renderToStaticMarkup(<GeminiWeb initialStatus={{
      ...localStatus,
      mcpUrl: null,
      tunnel: {
        mode: "tailscale", state: "needs_login", publicBaseUrl: null,
        detail: "需要登录 Tailscale", authUrl: "https://login.tailscale.com/a/fixture", severity: null,
      },
    }} />);
    expect(loginHtml).toContain("需要登录 Tailscale");
    expect(loginHtml).toContain("打开浏览器登录 Tailscale");
    expect(loginHtml).toContain("复制登录链接");
    expect(loginHtml).not.toContain("重置 Tailscale 登录");
    expect(loginHtml).not.toContain("https://login.tailscale.com/a/fixture");

    const errorHtml = renderToStaticMarkup(
      <GeminiWeb

        initialStatus={{
          ...localStatus,
          tunnel: {
            mode: "tailscale",
            state: "error",
            publicBaseUrl: null,
            detail: "Tailscale 未登录",
            severity: "error",
          },
          mcpUrl: null,
        }}
      />,
    );
    expect(errorHtml).toContain("Web 桥接连接异常");
    expect(errorHtml).toContain("Tailscale 未登录");
    expect(errorHtml).toContain("检查设置");
  });

  it("keeps presets and OAuth in settings and raw logs in diagnostics", () => {
    const baseStatus: WebBridgeStatus = {
      port: 54321,
      folder: "D:\\work\\demo",
      recentFolders: [],
      rememberFolders: true,
      permissionLevel: "autoRead",
      allowListFiles: true,
      autoStart: true,
      presets: [
        {
          name: "cargo-test",
          command: "cargo",
          args: ["test", "--manifest-path", "src-tauri/Cargo.toml", "web_bridge"],
          description: "运行 Rust 网页桥接单元测试",
        },
      ],
      tunnel: {
        mode: "tailscale",
        state: "ready",
        publicBaseUrl: "https://desktop-demo.tail.ts.net",
        detail: "Tailscale Funnel 已就绪",
        severity: null,
      },
      mcpUrl: "https://desktop-demo.tail.ts.net/mcp",
      pendingOAuth: [],
      approvedClients: [
        {
          id: "gwb_client_approved",
          name: "Gemini Approved",
          clientUri: "",
          redirectHosts: ["gemini.google.com"],
          scope: "gemini.files",
          authorizedAtMs: 1000,
          lastUsedAtMs: 2000,
          accessExpiresAtMs: Date.now() + 60_000,
          hasRefreshToken: true,
          isStatic: false,
        },
      ],
      pending: [],
      recentChanges: [],
      logs: [{ tsMs: 1000, message: "Tailscale Funnel 就绪" }],
    };

    const presetsHtml = renderToStaticMarkup(
      <GeminiWeb initialStatus={baseStatus} initialModal="settings" />,
    );
    expect(presetsHtml).toContain("cargo-test");

    const oauthHtml = renderToStaticMarkup(
      <GeminiWeb initialStatus={baseStatus} initialModal="settings" />,
    );
    expect(oauthHtml).toContain("Gemini Approved");

    const logsHtml = renderToStaticMarkup(
      <GeminiWeb initialStatus={baseStatus} initialModal="diagnostics" />,
    );
    expect(logsHtml).toContain("Tailscale Funnel 就绪");
    expect(logsHtml).toContain("仅看工具调用");
    expect(logsHtml).toContain("清空");
  });

  it("renders floating normal and error toasts instead of inline wb-status-msg", () => {
    const okHtml = renderToStaticMarkup(
      <GeminiWeb

        initialToast={{ text: "已切换为直接读写", isError: false }}
      />,
    );
    expect(okHtml).toContain("wb-toast");
    expect(okHtml).not.toContain("wb-toast-error");
    expect(okHtml).not.toContain("wb-status-msg");
    expect(okHtml).toContain("已切换为直接读写");
    expect(okHtml).toContain("关闭提示");

    const errHtml = renderToStaticMarkup(
      <GeminiWeb

        initialToast={{ text: "端口占用", isError: true }}
      />,
    );
    expect(errHtml).toContain("wb-toast-error");
    expect(errHtml).toContain("role=\"alert\"");
    expect(errHtml).toContain("端口占用");
  });
});

it("keeps automatic startup failures visible when no bridge is listening", () => {
  const html = renderToStaticMarkup(
    <WebBridgeDiagnosticsModal
      status={null}
      idleLogs={[]}
      localIdleLogs={[{ tsMs: 1000, message: "自动启动失败：本机端口无法绑定" }]}
      statusUnavailable={false}
      busy={false}
      copiedUrl={false}
      onCopyEndpoint={() => undefined}
      onClearLogs={() => undefined}
      notice={null}
      onClose={() => undefined}
    />,
  );
  expect(html).toContain("本地桥接服务已停止");
  expect(html).toContain("[AI Studio] 自动启动失败：本机端口无法绑定");
});

it("renders shell approval cards expanded without batch-approve", () => {
  const shellPendingStatus: WebBridgeStatus = {
    webRunning: true,
    localRunning: false,
    port: 54321,
    folder: "D:\\work\\demo",
    recentFolders: [],
    rememberFolders: true,
    permissionLevel: "directReadWrite",
    shellAutoApprove: false,
    allowListFiles: true,
    autoStart: false,
    presets: [],
    tunnel: {
      mode: "tailscale",
      state: "ready",
      publicBaseUrl: "https://demo.ts.net",
      detail: null,
      severity: null,
    },
    mcpUrl: "https://demo.ts.net/mcp",
    pendingOAuth: [],
    approvedClients: [],
    pending: [
      {
        id: "gb-cmd-1",
        action: "shell",
        path: "src",
        before: null,
        after: "cargo test --lib",
        createdAtMs: 1000,
        expiresAtMs: Date.now() + 120_000,
      },
    ],
    recentChanges: [],
    logs: [],
  };

  const html = renderToStaticMarkup(<GeminiWeb initialStatus={shellPendingStatus} />);
  expect(html).toContain("执行命令");
  expect(html).toContain("cargo test --lib");
  expect(html).toContain("批准执行");
  expect(html).toContain("全部拒绝");
  expect(html).not.toContain("全部批准");
});
