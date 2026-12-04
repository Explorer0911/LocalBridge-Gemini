# LocalBridge-Gemini · Gemini Web Bridge

<p align="center">
  <img src="assets/icons/gemini-web-bridge.png" alt="Gemini Web Bridge" width="96">
</p>

**让 Gemini 网页版与 Google AI Studio 直接访问 Windows 本地工程。**

Gemini Web Bridge 是基于 [LocalBridge](https://github.com/zephyr7030/LocalBridge) 开发的独立 Windows x64 便携式 MCP 桥接工具。它将网页端 AI 的代码分析、文件修改、Git 查询和工程任务执行连接到本地工作目录，无需反复上传源码或复制命令，也无需安装原版 LocalBridge 或配置 OpenAI 隧道。

适合希望使用 Gemini Web、Task 模式和 AI Studio 参与本地软件开发、科学计算及工程项目的用户。桥接工具不提供模型本身，也不改变 Google 账号的模型访问资格、使用额度或计费规则。

## 主要功能

| 功能 | 说明 |
| --- | --- |
| Gemini Web / Task | 通过 Tailscale Funnel 提供公网 HTTPS MCP 端点，使用 OAuth 2.1、PKCE 和本地授权确认 |
| Google AI Studio | 通过支持 Streamable HTTP 的浏览器 MCP 扩展连接独立本机回环端点，不需要 Google API Key |
| 双端在线 | 启动 Web 桥接时同时启动 AI Studio 端点，共用工作目录和权限，独立认证和监听端口 |
| 工程文件操作 | 目录浏览、文件搜索、批量读取、符号大纲、创建、编辑和批量替换 |
| 修改管理 | 文件审批、行级 Diff、直接读写模式下删除和移动文件，以及带 SHA-256 冲突检查的撤销记录 |
| Git | 查询状态、差异和提交历史 |
| 工程任务 | 运行预先授权的构建、测试和仿真命令；支持异步运行、增量输出、状态查询和取消 |
| 上下文打包 | 按整个项目、子目录或 Git 变更导出 Markdown 源码或目录树与符号大纲 |
| 桌面管理 | 工作目录热切换、历史目录、权限切换、连接诊断、任务列表及托盘管理 |

## 连接架构

```text
Gemini Web / Task                     Google AI Studio
        |                                    |
   HTTPS / OAuth 2.1                浏览器扩展 / Bearer
        |                                    |
 Tailscale Funnel                    本机回环 Streamable HTTP
        |                                    |
        +----------- 统一 MCP Gateway --------+
                              |
                 工作区授权 / 文件审批 / 任务管理
                              |
                     Windows 本地工程
```

Web 和 AI Studio 端点共享工程环境，但不共享认证凭据。公网端点不会开放本机回环的 Bearer 认证入口。两端可在一个程序实例内同时连接；不同认证身份的任务仍相互隔离。

## 获取与运行

- 使用 Windows x64，系统需具备 WebView2 Runtime。请以普通用户权限启动。
- 可在 [Releases](../../releases) 查看维护者已发布的便携版；若尚无对应资产，请按下文从源码构建。
- 双击 `GeminiWebBridge.exe`，选择要授权的本地项目目录。
- 便携版无需安装，内置 Tailscale 辅助程序及必要运行资源；首次运行会解包到当前用户的应用数据目录。执行具体工程命令仍需本机具备相应的编译器或工具。

### 方式一：Gemini Web / Task（官方自定义 MCP 应用）

1. 确认 Gemini 账号已开放「添加自定义应用」或 [Developer Mode](https://gemini.google.com/devmode) 的创建入口。账号、地区、语言及功能可用性以 [Google 官方说明](https://support.google.com/gemini/answer/17209137) 为准。
2. 在 Gemini Web Bridge 的 Web 桥接页选择工作目录，点击「启动 Web 桥接」。
3. 默认使用内置 Tailscale 节点。首次运行按提示在浏览器登录 Tailscale；Tailnet 需启用 MagicDNS、HTTPS 和相应 Funnel 权限。也可切换至已经配置好的系统 Tailscale 客户端。
4. 隧道就绪后复制公网 MCP 地址（通常为 `https://<节点域名>/mcp`），在 [Gemini Developer Mode](https://developers.google.com/connected-apps/mcp/dev-mode/usage) 创建自定义应用。
5. 按 Google 和桌面端的 OAuth 提示完成授权；需要静态客户端时，可在软件设置中生成 Client ID 和 Secret。
6. 回到 Gemini，启用该自定义应用，先测试列出项目目录、读取文件，再开展工程操作。Task 模式及写入调用是否可用取决于 Google 客户端的能力和审批要求。

公网 Funnel 是互联网可访问的 HTTPS 入口，不等同于私有 Tailnet 连接；不要关闭 OAuth 或分享认证凭据。

### 方式二：Google AI Studio（浏览器扩展）

1. 打开 [Google AI Studio](https://aistudio.google.com/)，在浏览器安装 MCP SuperAssistant 或兼容的 SuperAssistant-G 扩展。
2. 在软件的 AI Studio 页面点击「启动本机直连」，或直接使用已经启动的 Web 双端桥接。默认回环端口为 `38450`。
3. 点击「复制扩展连接地址」，在扩展中选择 Streamable HTTP 并粘贴地址。支持自定义认证头的客户端也可填写普通 MCP 地址及 `Authorization: Bearer <口令>`。
4. 将扩展生成的 MCP Instructions 放入 AI Studio 的 System Instructions，先测试 `read_files` 等工具。若出现 CORS 拒绝，在软件设置中填写实际扩展 Origin 后重新启动。
5. 可用「打包项目上下文」和「复制工作区速览」辅助模型了解工程结构。

此方式依赖浏览器扩展实现工具调用，并非 Google AI Studio 官方原生本地 MCP 接口。带口令的连接地址只用于扩展设置，不应粘贴到聊天、文档或公开仓库。

## 权限与安全

| 权限模式 | 行为 |
| --- | --- |
| 审批模式 | 文件读取、创建及修改需本地确认，目录列表受独立开关控制 |
| 自动读 · 写审批（默认） | 自动浏览、检索及读取授权文件；写入需在桌面确认 |
| 直接读写 | 直接创建、修改、删除、移动符合条件的文本文件，保留撤销快照 |

结构化文件工具受工作目录、文件类型、256 KiB 单文件限制及敏感路径防护约束。敏感文件过滤不是完整的数据防泄漏系统；上传项目代码或命令输出前应核对保密要求。

预设命令只能由本机用户配置，模型不能提交任意可执行程序、Shell 文本或附加参数。命令以当前 Windows 用户权限运行，并非操作系统级工作区沙箱。请只配置可信程序和脚本。网页桥接不开放管理员操作。详见 [安全策略](SECURITY.md)。

## 长时间工程任务

在软件设置中添加需要执行的预设命令（程序、固定参数、说明）。例如配置 CMake 构建、项目测试或本地仿真程序。

| MCP 工具 | 用途 |
| --- | --- |
| `run_preset` | 同步执行短命令（60 秒上限） |
| `start_preset_task` | 异步启动，返回 task_id；使用 request_key 防止重复执行 |
| `list_preset_tasks` / `get_preset_task` | 查询本认证身份的任务和执行状态 |
| `read_preset_output` | 按字节游标读取 stdout / stderr |
| `cancel_preset_task` | 请求取消任务 |

异步任务默认超时 600 秒，最长 3600 秒；每路输出保留最近 512 KiB，单次读取最多 32 KiB，最多保留 32 条任务记录。同一时间只运行一条预设命令。客户端断线后可用同一认证身份重连继续查询任务；关闭桥接或切换工作区会请求取消。任务记录暂存在进程内，尚不支持应用重启后的持久化恢复及跨身份接管。

## 从源码构建

开发环境：Windows x64、Node.js 24、Rust MSVC 工具链（项目声明 Rust 1.85 起）、Visual Studio C++ Build Tools、Python 3、Go 1.27.4 或满足 go.mod 的兼容版本；系统需要 .NET Framework 4.x C# 编译器。

```powershell
git clone https://github.com/Explorer0911/LocalBridge-Gemini.git
cd LocalBridge-Gemini
npm ci
npm run build:exe
```

一键脚本准备并校验运行资源，构建前端，统一编译主程序和 Broker，打包并检查 ZIP 资源完整性。成品位于仓库上一级：

```text
../Portable/GeminiWebBridge.exe
```

可执行以下命令验证内置资源，不启动 GUI：

```powershell
$p = Start-Process -FilePath ..\Portable\GeminiWebBridge.exe -ArgumentList '--verify' -Wait -PassThru
$p.ExitCode
```

退出码 0 表示校验通过。Release 优化编译可能耗时较长；不要在编译过程中关闭命令窗口。

更多接入、设置、排障与开发验证说明见 [详细使用指南](GEMINI.md)，版本变化见 [CHANGELOG.md](CHANGELOG.md)。

## 项目来源与许可证

本项目是独立的 Gemini 桥接衍生项目，与 Google、OpenAI 或原 LocalBridge 官方发布无隶属关系。感谢 [zephyr7030/LocalBridge](https://github.com/zephyr7030/LocalBridge) 的原始工作。

自有源码按 [MIT License](LICENSE) 分发；第三方组件保留各自许可证，详见 [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md)。
