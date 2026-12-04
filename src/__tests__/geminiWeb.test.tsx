import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it } from "vitest";
import { GeminiWeb, type WebBridgeStatus } from "../components/GeminiWeb";
import { collapseDiffContext, computeLineDiff } from "../components/webBridgeDiff";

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

describe("GeminiWeb component", () => {
  it("renders out-of-the-box tunnel modes, permission levels, and safety options", () => {
    const html = renderToStaticMarkup(<GeminiWeb onOpenLocal={() => undefined} />);
    expect(html).toContain("Gemini 网页桥接");
    expect(html).toContain("Cloudflare 隧道（免配置）");
    expect(html).toContain("Tailscale Funnel（固定域名）");
    expect(html).toContain("自定义反代（高级）");
    expect(html).toContain("审批模式（读写均确认）");
    expect(html).toContain("自动读 · 写审批（推荐）");
    expect(html).toContain("直接读写（含一键撤销）");
    expect(html).toContain("启动软件时自动开启网页桥接");
    expect(html).toContain("启动网页桥接");
    expect(html).toContain("使用本机 Antigravity");
  });

  it("renders running status with live permission switcher, batch approve, Undo, and logs", () => {
    const runningStatus: WebBridgeStatus = {
      port: 54321,
      folder: "D:\\work\\demo",
      recentFolders: ["D:\\work\\demo", "D:\\work\\other-project"],
      authMode: "builtin",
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
      logs: [{ tsMs: 1000, message: "Tailscale Funnel 就绪" }],
    };

    const html = renderToStaticMarkup(
      <GeminiWeb onOpenLocal={() => undefined} initialStatus={runningStatus} />,
    );
    expect(html).not.toContain("<h2>Gemini 网页桥接</h2>");
    expect(html).toContain("隧道已连接 · Tailscale");
    expect(html).toContain("复制");
    expect(html).toContain("停止");
    expect(html).not.toContain("http://127.0.0.1:54321/mcp");
    expect(html).not.toContain("Tailscale Funnel 已就绪");

    expect(html).toContain(">demo<");
    expect(html).toContain("D:\\work\\demo");
    expect(html).toContain("切换目录");
    expect(html).toContain("other-project");

    expect(html).toContain("全审批");
    expect(html).toContain("自动读 · 写审批");
    expect(html).toContain("直接读写");
    expect(html).toContain("直接读写模式已启用");
    expect(html).toContain("<code>.env</code>");
    expect(html).not.toContain("`.env`");

    expect(html).toContain("全部批准");
    expect(html).toContain("ABC-234");
    expect(html).toContain("notes.txt");

    expect(html).toContain("变更与撤销（1）");
    expect(html).toContain("预设命令（1）");
    expect(html).toContain("OAuth 凭据（1）");
    expect(html).toContain("诊断日志（1）");
    expect(html).toContain("README.md");
    expect(html).toContain("撤销此修改");
  });

  it("auto-expands tunnel popover for cloudflare temporary links or error state", () => {
    const cloudflareStatus: WebBridgeStatus = {
      port: 54321,
      folder: "D:\\work\\demo",
      recentFolders: [],
      authMode: "builtin",
      permissionLevel: "autoRead",
      allowListFiles: true,
      autoStart: false,
      presets: [],
      tunnel: {
        mode: "cloudflare",
        state: "ready",
        publicBaseUrl: "https://demo-temp.trycloudflare.com",
        detail: "Cloudflare Quick Tunnel 已就绪",
        severity: null,
      },
      mcpUrl: "https://demo-temp.trycloudflare.com/mcp",
      pendingOAuth: [],
      approvedClients: [],
      pending: [],
      recentChanges: [],
      logs: [],
    };

    const cfHtml = renderToStaticMarkup(
      <GeminiWeb onOpenLocal={() => undefined} initialStatus={cloudflareStatus} />,
    );
    expect(cfHtml).toContain("隧道已连接 · Cloudflare");
    expect(cfHtml).toContain("https://demo-temp.trycloudflare.com/mcp");
    expect(cfHtml).toContain("http://127.0.0.1:54321/mcp");
    expect(cfHtml).toContain("启动软件时自动开启网页桥接");
    expect(cfHtml).toContain("自动放行读取、搜索与只读 Git；创建和修改文件仍需电脑端确认。");

    const errorHtml = renderToStaticMarkup(
      <GeminiWeb
        onOpenLocal={() => undefined}
        initialStatus={{
          ...cloudflareStatus,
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
    expect(errorHtml).toContain("连接异常 · Tailscale");
    expect(errorHtml).toContain("Tailscale 未登录");
    expect(errorHtml).toContain("http://127.0.0.1:54321/mcp");
  });

  it("renders presets, oauth, and logs tabs via initialTab", () => {
    const baseStatus: WebBridgeStatus = {
      port: 54321,
      folder: "D:\\work\\demo",
      recentFolders: [],
      authMode: "builtin",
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
      <GeminiWeb onOpenLocal={() => undefined} initialStatus={baseStatus} initialTab="presets" />,
    );
    expect(presetsHtml).toContain("cargo-test");

    const oauthHtml = renderToStaticMarkup(
      <GeminiWeb onOpenLocal={() => undefined} initialStatus={baseStatus} initialTab="oauth" />,
    );
    expect(oauthHtml).toContain("Gemini Approved");

    const logsHtml = renderToStaticMarkup(
      <GeminiWeb onOpenLocal={() => undefined} initialStatus={baseStatus} initialTab="logs" />,
    );
    expect(logsHtml).toContain("Tailscale Funnel 就绪");
    expect(logsHtml).toContain("仅看工具调用");
    expect(logsHtml).toContain("清空");
  });

  it("renders floating normal and error toasts instead of inline wb-status-msg", () => {
    const okHtml = renderToStaticMarkup(
      <GeminiWeb
        onOpenLocal={() => undefined}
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
        onOpenLocal={() => undefined}
        initialToast={{ text: "端口占用", isError: true }}
      />,
    );
    expect(errHtml).toContain("wb-toast-error");
    expect(errHtml).toContain("role=\"alert\"");
    expect(errHtml).toContain("端口占用");
  });
});
