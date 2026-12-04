# Gemini Web Bridge · 独立 Windows 便携版

基于 [LocalBridge](https://github.com/zephyr7030/LocalBridge) 的 MIT 源码，保留本机权限解析与 Windows 文件防护。不安装、不依赖原版 LocalBridge，也不使用 OpenAI 隧道。新版与原版和上一版 Gemini 预览程序使用不同进程、缓存、设置、凭据和单实例锁。退出新版不影响其他实例。

## 网页桥接（开箱即用）

1. 首先在 Gemini 网页版确认账号具备「添加自定义应用」或 [Developer Mode](https://gemini.google.com/devmode) 的「Create new」。只有公开应用目录并不够。参阅 [Google 的自定义应用资格说明](https://support.google.com/gemini/answer/17209137?hl=en)。
2. 双击 `GeminiWebBridge-Portable.exe`，选择测试工作区并选择公网接入方式：
   - **Cloudflare 隧道（默认，免配置）**：首次启动自动下载官方 `cloudflared`（从 GitHub Release 拉取并校验 SHA-256），生成临时 `https://*.trycloudflare.com/mcp` 公网地址。
   - **Tailscale Funnel（固定域名）**：调用本机已登录的 Tailscale Funnel，生成稳定不变的 `https://<节点名>.ts.net/mcp` 地址。
   - **自定义反代（高级）**：自行配置 TLS 反代转发到界面显示的回环端口，可搭配内置 OAuth 2.1 或外部 RFC 7662 OAuth 校验器。
3. 将界面显示的公网 MCP URL 复制到 [Google Developer Mode](https://developers.google.com/connected-apps/mcp/dev-mode/usage) 创建自定义应用。内置 OAuth 2.1 支持动态客户端注册、PKCE (`S256`) 与桌面端 6 位验证码确认弹窗（也支持在「已授权客户端与静态 OAuth 凭据」折叠区生成静态 Client ID / Secret）。
4. 支持**三档权限模式**（启动前与运行中均可实时切换）：
   - **审批模式（读写均确认）**：每次读取、创建和修改均需在电脑端确认（支持「全部批准 / 全部拒绝」与跨 MCP 会话追踪）。
   - **自动读 · 写审批（默认推荐）**：允许 Gemini 直接调用 `list_workspace_files`、`search_files`、`read_file` 阅读与搜索工作区代码；创建或修改文件仍需电脑端行级 Diff 确认。
   - **直接读写（含一键撤销）**：允许 Gemini 直接调用 `read_file`、`search_files`、`write_file`、`edit_file`（支持搜索替换与行号范围编辑），并在本地保留最近 30 次修改快照，可随时一键 **撤销此修改**（带 SHA-256 冲突检测）。
5. 所有模式下均严格保留安全边界：单文件上限 **256 KiB** UTF-8 文本、工作区目录沙箱锁定、Secret Guard 自动拦截 `.env`、私钥（`.pem/.key/.p12/.pfx` 等）、`credentials.json` / `secrets.json` 等敏感文件，不开放 shell、删除、重命名、整盘浏览或管理员操作。
6. 支持**运行中热切换授权目录**：在已启动状态下点击「切换目录」或最近项目快捷标签即可无缝切换工作区（自动清空旧目录待审与撤销快照，保持公网 MCP URL、隧道与 OAuth/MCP 会话不断开），最近最多 8 个目录持久化保存在 `%LOCALAPPDATA%\...\gemini-web-bridge.json`。
7. 非敏感连接与权限偏好保存在 `%LOCALAPPDATA%\...\gemini-web-bridge.json`，内置 OAuth 客户端与仅经 SHA-256 哈希后的令牌保存在 `%LOCALAPPDATA%\...\gemini-web-oauth.json`（绝不落盘明文令牌或密钥，重启后免重新授权，可随时在界面撤销）；外部 OAuth 校验密钥仅存内存、不落盘；点击「停止网页桥接」或退出程序可作废全部待审文件请求与会话，并自动终止内置隧道子进程。

## 本机 Antigravity

从首页右上角选「使用本机 Antigravity」，授权项目后进入「设置 → Gemini 本地工具」，点 Antigravity 的「配对」。重开 Antigravity，再点「检查工具」。本版本不会读取或写入 Gemini CLI 的配置，也不会卸载这台电脑上的其他软件。

## 构建和检查

Windows 开发机使用 MSVC、Rust、Node.js，按上游流程预备运行时和工具箱资源：

```powershell
npm.cmd test
npm.cmd run build
cargo test --manifest-path src-tauri/Cargo.toml --lib web_bridge
cargo test --manifest-path src-tauri/Cargo.toml --lib tray::tests
cargo build --manifest-path src-tauri/Cargo.toml --release --bin localbridge --features tauri/custom-protocol
.\runtime\python\python.exe -B .\scripts\portable\build.py
```

产物位于同级 Portable 目录。验证参数 `--verify` 检查内置资源完整性，不启动 GUI。
