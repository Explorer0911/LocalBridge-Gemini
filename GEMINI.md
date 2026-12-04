# Gemini Web Bridge · 独立 Windows 便携版

基于 [LocalBridge](https://github.com/zephyr7030/LocalBridge) 的 MIT 源码，保留本机权限解析与 Windows 文件防护。不安装、不依赖原版 LocalBridge，也不使用 OpenAI 隧道。新版与原版和上一版 Gemini 预览程序使用不同进程、缓存、设置、凭据和单实例锁。退出新版不影响其他实例。

## 网页桥接（开箱即用）

1. 首先在 Gemini 网页版确认账号具备「添加自定义应用」或 [Developer Mode](https://gemini.google.com/devmode) 的「Create new」。只有公开应用目录并不够。参阅 [Google 的自定义应用资格说明](https://support.google.com/gemini/answer/17209137?hl=en)。
2. 双击 `GeminiWebBridge.exe`，选择测试工作区并选择公网接入方式：
   - **Tailscale Funnel（双端）**：默认运行内置 Tailscale 节点，通过公开 HTTPS 地址接收 Gemini 网页工具调用，同时启动独立的 AI Studio 回环端口。两端共享工作区、权限与 Gateway，但使用独立监听端口及认证机制；可切换到系统 Tailscale。
   - **仅本机回环**：为可访问 `127.0.0.1` 的 MCP 客户端提供本机地址。
3. 使用 Tailscale Funnel 时，将界面显示的公网 MCP URL 复制到 [Google Developer Mode](https://developers.google.com/connected-apps/mcp/dev-mode/usage) 创建自定义应用。内置 OAuth 2.1 支持动态客户端注册、PKCE 和桌面确认，也可在「OAuth 凭据」中生成静态 Client ID 和 Secret。
4. 支持**三档权限模式**（启动前与运行中均可实时切换）：
   - **审批模式（读写均确认）**：每次读取、创建和修改均需在电脑端确认（支持「全部批准 / 全部拒绝」与跨 MCP 会话追踪）。
   - **自动读 · 写审批（默认推荐）**：允许 Gemini 直接调用 `list_workspace_files`、`search_files`、`read_file` 阅读与搜索工作区代码；创建或修改文件仍需电脑端行级 Diff 确认。
   - **直接读写（含一键撤销）**：允许 Gemini 直接调用 `read_file`、`search_files`、`write_file`、`edit_file`（支持搜索替换与行号范围编辑），并在本地保留最近 30 次修改快照，可随时一键 **撤销此修改**（带 SHA-256 冲突检测）。
5. 所有模式下均严格保留安全边界：单文件上限 **256 KiB** UTF-8 文本、工作区目录沙箱锁定、Secret Guard 自动拦截 `.env`、私钥（`.pem/.key/.p12/.pfx` 等）、`credentials.json` / `secrets.json` 等敏感文件，不开放任意 Shell、整盘浏览或管理员操作。直接读写模式可删除、移动符合条件的文本文件，并保留撤销记录。预设命令以当前 Windows 用户权限运行，不是 OS 级沙箱。
6. 支持**运行中切换授权目录**。新目录启用后，旧目录的待审请求和撤销快照会清空，MCP 会话与连接保持在线。启动前和运行中都可以开启或关闭自动记忆、手动记住当前目录，或移除列表中的单条记录。最多保存 12 条目录记录。桥接启动和切换时还会保存最近一次授权目录，供下次启动恢复。
7. 连接偏好保存在应用数据目录下的 `gemini-web-bridge.json`。OAuth 客户端和令牌摘要保存在 `gemini-web-oauth.json`。停止桥接或退出应用会结束本机监听和待审请求，并请求取消正在运行的预设任务。

## 内置 Tailscale Funnel

默认节点名称是 `gemini-bridge`。首次启动选择「打开浏览器登录 Tailscale」，将这个独立节点加入你的 Tailnet。窗口会显示实际分配的 `.ts.net` 地址。Tailnet 需启用 MagicDNS、HTTPS，以及适用于该节点的 `funnel` 策略属性。内置模式不依赖系统 Tailscale 客户端或后台服务。

可选的 Auth Key 只用于当前启动，通过辅助进程环境变量传递。后续启动从 `%LOCALAPPDATA%\com.geminiwebbridge.desktop\tsnet-state` 恢复节点身份。换号时用「重置 Tailscale 登录」，完成后重新登录。旧节点的 Tailnet 后台记录可在 Tailscale 管理界面移除。保留现有节点或旧域名时，可改选「系统 Tailscale」。

## AI Studio 网页版

1. 启动 Web 桥接（双端）或在 AI Studio 页面启动本机直连，保持默认端口 `38450` 或指定其他端口。固定端口被占用时会提示更换。留空则自动分配。
2. 启动后点「复制扩展连接地址」，在 MCP SuperAssistant 或 SuperAssistant-G 侧边栏选择 Streamable HTTP，粘贴地址并连接。支持自定义认证头的客户端也可使用界面显示的 `/mcp` 地址，并把「复制 Bearer 口令」得到的值填入 `Authorization: Bearer <口令>`。带口令的地址只填到扩展连接设置中。
3. AI Studio 的网页 Origin 和 Chrome 商店版 MCP SuperAssistant 的 Origin 已允许。对于 SuperAssistant-G 或其他安装，如果请求携带扩展自身的 Origin，在启动前的「扩展 Origin」填写浏览器显示的完整值，例如 `chrome-extension://<扩展 ID>`。然后把扩展生成的 MCP Instructions 放入 AI Studio 的 System Instructions，先手动测试 `read_files`。
4. 回环口令保存在 Windows 凭据管理器。公网 Tailscale 模式继续使用 OAuth。回环模式使用浏览器扩展连接，不需要 Google API Key。

## 异步预设工程任务

保留原有短命令 `run_preset`，长时任务仅允许执行本机预先配置的程序及参数，不接受模型提供的任意 Shell 命令。
- `start_preset_task`：立即返回 task_id，默认超时 600 秒，最长 3600 秒。每个执行使用独立 request_key，重试使用相同 key。
- `list_preset_tasks` / `get_preset_task`：查询当前认证身份的任务状态；客户端重连后可继续查询。
- `read_preset_output`：分别按原始字节 offset 增量读取 stdout/stderr，每路保留最近 512 KiB；可选 base64 无损输出。
- `cancel_preset_task`：取消任务，或在桌面工程任务列表中取消；停止桥接及切换工作区也会请求取消。
- 一次最多执行一条预设命令，任务记录最多保留 32 条。当前任务记录与输出仅在桥接进程内保留；关闭或重启程序不自动重新执行任务。不同认证身份不能直接访问彼此任务。

## 打包工作区上下文

「打包上下文」可在启动桥接前或运行时使用。可选整个工作目录、指定相对子目录，或 Git 中已暂存、未暂存及未跟踪的现存文件。选择带行号的完整代码，或目录树与符号大纲。生成后可查看文件数、字符数和估算 Token 数，再复制或另存为 Markdown。「复制工作区速览」提供目录名、识别出的技术栈和预设名称，可附在扩展生成的 System Instructions 后。

打包会跳过隐藏路径、依赖和构建目录、Secret Guard 命中的路径、识别到的私钥内容、非 UTF-8 文本及超过单文件上限的文件。界面会显示达到打包预算的提示。Token 数为估算值，上传前请核对项目代码的数据使用要求。

## 构建和检查

开发机需安装 Node.js 24、Rust MSVC、Visual Studio C++ Build Tools、Python 3、Go 1.27.4 或兼容版本及 .NET Framework 4.x C# 编译器。

```powershell
npm ci
npm run build:exe
```

生成文件为仓库上一级的 `Portable/GeminiWebBridge.exe`。脚本统一构建两项 Rust 可执行程序、校验 ZIP 资源后替换产物。使用普通 Windows 用户执行 `--verify` 可检查实际解包资源，无需启动 GUI。

开发检查：

```powershell
node scripts/verify-schema44/index.mjs
npm test
npm run build
cargo test --manifest-path src-tauri/Cargo.toml --locked --lib web_bridge -- --test-threads=1
```

如果是全新检出且缺少 Rust 构建所需资源，可先执行 `node scripts/prepare-lb018-resources.mjs --portable-resources-only`。

## 常见问题

- Gemini 账号没有自定义应用入口：先检查 Google 账号资格，桥接工具不能为账号开启该功能。AI Studio 扩展方式独立于此。
- Tailscale 登录成功但没有公网地址：检查 Tailnet 的 MagicDNS、HTTPS 与 Funnel 策略，打开软件诊断查看原因。
- AI Studio 无法连接：核对回环端口、扩展 Origin 和认证地址；不要把公网 OAuth 地址填入本机扩展配置。
- 长任务断线：重连后用同一身份查询任务；不要直接重复启动。应用退出后不会自动恢复任务。
- 端口被占用：在设置中更换 AI Studio 回环端口或留空自动分配。
