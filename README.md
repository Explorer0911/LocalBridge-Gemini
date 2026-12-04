# LocalBridge-Gemini · Gemini Web Bridge

<p align="center">
  <img src="assets/icons/gemini-web-bridge.png" alt="Gemini Web Bridge" width="96">
</p>

**让 Gemini 网页版与 Google AI Studio 直接访问 Windows 本地工程。**

Gemini Web Bridge 是基于 [LocalBridge](https://github.com/zephyr7030/LocalBridge) 开发的独立 Windows x64 便携式 MCP 桥接工具。它将网页端 AI 的代码分析、文件修改、Git 查询和工程任务执行连接到本地工作目录，无需反复上传源码或复制命令。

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

## 快速选择接入方式

| 使用方式 | 适用客户端 | 是否需要 Tailscale | 是否需要浏览器扩展 | 支持能力 |
| --- | --- | --- | --- | --- |
| 方式一：Web 桥接（双端） | Gemini 网页版 / Task（同时开启 AI Studio 回环） | 需要（内置节点开箱即用） | 否（Gemini 端原生） | 实时 MCP 读写、Git、预设任务；需账号具备自定义应用资格 |
| 方式二 A：AI Studio 扩展直连 | Google AI Studio | **不需要**（纯本机 `127.0.0.1`） | 需要（MCP SuperAssistant / SuperAssistant-G） | 实时 MCP 读写、Git、预设任务；不需要 Google API Key |
| 方式二 B：离线打包上下文 | Google AI Studio / 任意网页 AI | **不需要** | **不需要** | 一键导出 Markdown 源码、符号大纲或 Git 改动与工作区速览 |

## 获取与首次启动

1. 环境要求：Windows x64，系统需具备 WebView2 Runtime。请以**普通用户权限**运行（不要以管理员身份启动）。
2. 获取程序：可在 [Releases](../../releases) 下载维护者发布的便携版 `GeminiWebBridge.exe`，或按下文从源码构建。
3. 便携运行：双击 `GeminiWebBridge.exe` 即可使用，无需安装。首次运行会自动将内置 Tailscale 辅助程序及运行资源解包到当前用户的应用数据目录。执行具体编译/测试命令仍需本机已安装对应工具链。
4. 选择工作目录与了解界面：
   - **顶部导航与首屏焦点**：默认停留在 **「Web 桥接」** 标签页，可在 **「Web 桥接」** 与 **「AI Studio」** 之间切换；右上角提供 **「设置」** 与 **「诊断」**，顶部并展示当前服务与通道状态指示。
   - **当前工作目录栏**：位于导航下方，显示当前授权目录、权限模式及 `自启` / `免审批` 等紧凑状态摘要。首次使用点击右侧 **「切换」** 选择本地工程目录（支持运行中热切换与历史目录记忆）。
   - **通道自启隔离与页面相关设置**：Web 桥接自启开关与 **AI Studio 本机直连** 自启开关已独立隔离，默认不自动拉起 AI Studio 本机直连，仅在明确开启时按需启动。点击右上角 **「设置」** 时，公共项（权限模式、通用与安全、预设命令白名单）始终可见；**Tailscale 与 OAuth 设置**在「Web 桥接」页打开设置时显示，**AI Studio 端口与扩展 Origin 设置**在「AI Studio」页打开设置时显示。

### 方式一：Gemini Web / Task（官方自定义 MCP 应用）

1. **确认账号资格**：在 Gemini 网页版 [关联应用](https://gemini.google.com/customize/connectors) 确认账号已开放 **自定义应用** 入口（账号、地区、语言及功能可用性以 [Google 官方说明](https://support.google.com/gemini/answer/17209137) 为准）。
2. **选择目录并启动**：在顶部工作目录栏点 **「切换」** 选定工程目录，切到 **「Web 桥接」** 页，点击 **「启动 Web 桥接（双端）」**。
3. **登录 Tailscale**：默认使用内置 Tailscale 节点（默认节点名 `gemini-bridge`，可在「Web 桥接」页的 **「设置」** 中修改或切换为系统 Tailscale）。首次运行按页面提示点击 **「打开浏览器登录 Tailscale」** 完成登录；你的 Tailnet 需启用 MagicDNS、HTTPS 和适用于该节点的 Funnel 策略。
4. **创建自定义应用**：状态变为「Web 桥接已就绪」后，点击 **「复制 MCP 地址」**（通常为 `https://<节点域名>/mcp`），在 [关联应用](https://gemini.google.com/customize/connectors) 创建自定义 MCP 应用。
5. **完成 OAuth 授权**：按浏览器提示发起授权后，桌面端顶部会弹出「待你确认的 OAuth 登录」卡片。核对浏览器与桌面端显示的验证码一致后点击 **「批准登录」**。若页面要求静态凭据，可在「Web 桥接」页的 **「设置」→「OAuth 已授权客户端与静态凭据」** 中生成 Client ID 和 Secret。
6. **开始使用**：回到 Gemini 启用该自定义应用，先让模型列出目录、读取文件确认连通，再执行修改或预设任务。Task 模式及写入调用是否可用取决于 Google 客户端的能力与审批策略。

> 公网 Funnel 是互联网可访问的 HTTPS 入口，不等同于私有 Tailnet 连接；请勿关闭 OAuth 或分享认证凭据。

### 方式二：Google AI Studio（详细使用指南）

点击顶部导航切换到 **「AI Studio」** 页面。该页面提供两种互补的使用方式：**浏览器扩展本机直连**（推荐，支持模型主动读/改代码与运行预设任务）和 **离线打包项目上下文**（无需扩展，适合快速粘贴或上传工程代码）。

#### A. 浏览器扩展本机直连（实时 MCP 工具调用）

此方式仅监听本机回环地址（`127.0.0.1`），**不经过公网，也不需要注册或登录 Tailscale，且不需要 Google API Key**。

1. **准备浏览器扩展**
   - 在 Chrome / Edge / Firefox 浏览器中打开 [Google AI Studio](https://aistudio.google.com/)，安装 **MCP SuperAssistant**（Chrome 网上应用店版）或兼容的 **SuperAssistant-G** 扩展。
2. **启动本机直连（或复用已运行的双端桥接）**
   - **仅用 AI Studio**：先在顶部工作目录栏点 **「切换」** 选定项目目录。在 **「AI Studio」** 页面下方找到 **「浏览器扩展本机直连」** 卡片——**未启动时该卡片默认折叠，请先点击展开**，然后点击 **「启动本机直连」**（默认固定监听 `127.0.0.1:38450`）。
   - **已启动 Web 桥接（双端）**：AI Studio 本机回环端点会随 Web 桥接自动一并启动，无需重复启动；切到 **「AI Studio」** 页面（或点右上角 **「诊断」**）即可直接看到已运行的本机地址。
3. **在浏览器扩展中填写连接地址**
   - **方式 1（推荐，适用于 MCP SuperAssistant / SuperAssistant-G）**：点击桌面端的 **「复制扩展连接地址」**，复制到剪贴板的是携带本机口令的直连地址（格式为 `http://127.0.0.1:<端口>/mcp/<本机口令>`）。在扩展侧边栏的服务器设置中选择 **Streamable HTTP**，将完整地址粘贴进去并连接。
   - **方式 2（适用于支持自定义 HTTP 头的客户端）**：复制界面显示的普通地址 `http://127.0.0.1:<端口>/mcp`，再点击 **「复制 Bearer 口令」**，在客户端请求头中填写 `Authorization: Bearer <口令>`。
   - **口令持久性**：本机口令首次生成后保存在 Windows 凭据管理器中，重启软件不会变化。保持默认固定端口 `38450` 时，扩展只需配置一次，下次启动直连即可直接重连。
4. **配置 AI Studio 的 System Instructions**
   - 在扩展成功连上本机 MCP 服务后，按扩展引导将扩展生成的 **MCP Instructions** 复制到 Google AI Studio 右侧/顶部的 **System Instructions** 中（扩展通常支持自动注入或一键复制）。
   - **推荐补充项目速览**：在桌面端「AI Studio」页点击 **「复制工作区速览」**，将其粘贴到 System Instructions 末尾，可让模型一开始就了解工作目录名称、自动识别的技术栈及已配置的预设任务名称。
5. **验证连接与开展开发**
   - 在 AI Studio 对话框中先发送一条只读测试指令，例如：「请列出当前工作区目录并读取 `README.md`」，确认扩展能自动触发 `list_workspace_files` / `read_file` / `read_files` 并返回本地文件内容。
   - 默认处于 **「自动读 · 写审批」** 模式：模型读取、搜索文件与查询 Git 会自动放行；发起文件创建或编辑时，桌面端顶部会出现 **「待你确认的文件操作」** 卡片，展开可查看行级 Diff 或完整前后文本，点击 **「确认写入」** 或 **「拒绝」** 即可。也可随时在右上角 **「设置」** 中切换权限模式（即时生效）。
6. **遇到 CORS 403 拒绝时的扩展 Origin 配置（SuperAssistant-G / 非官方商店版必看）**
   - 出于本机安全防护，回环服务端默认仅放行 `https://aistudio.google.com` 与 Chrome 网上应用店版 MCP SuperAssistant（`chrome-extension://kngiafgkdnlkgmefdafaibkibegkcaef`）。
   - 如果你使用的是 **SuperAssistant-G**、Edge / Firefox 扩展，或通过开发者模式本地加载的扩展，首次连接可能因扩展 ID 不同而被拦截。
   - **解决方法**：
     1. 点击软件右上角 **「诊断」**，在「诊断日志」中查找类似 `本机 CORS 拒绝（403）：Origin chrome-extension://xxxx... 不在允许列表` 的记录，复制其中的完整 Origin。
     2. 回到 **「AI Studio」** 页面，点击 **「端口与扩展设置」**（或右上角 **「设置」**），在 **「AI Studio 本机回环设置」→「扩展 Origin（可选）」** 中粘贴该值（格式为 `chrome-extension://<32位扩展ID>` 或 `moz-extension://<UUID>`，**末尾不要加 `/` 或路径**）。
     3. 若端口 `38450` 被本机其他程序占用，也可在同一处修改 **「固定本机端口」**（或留空自动分配）。
     4. 点击 **「停止直连」**（双端模式下点击 **「停止全部」**）后再重新启动，新的端口与 Origin 即生效。

> 安全提示：此方式依赖浏览器扩展转发工具调用，并非 Google AI Studio 官方原生本地 MCP 接口。请勿将公网 Tailscale OAuth 地址填入本机扩展；也切勿把 **「复制扩展连接地址」** 得到的带口令地址或 Bearer 口令粘贴到聊天内容、文档或公开仓库。

#### B. 离线打包项目上下文（免扩展、无需启动服务）

如果暂时不想安装浏览器扩展，或希望一次性把关键源码喂给 AI Studio 的长上下文窗口，可直接在 **「AI Studio」** 页面顶部的 **「打包项目上下文」** 卡片操作（启动桥接前后均可使用）：

1. 选择 **「打包范围」**：可选「整个工作目录」、「指定子目录」（填写工作区相对路径，如 `src/components`）或「Git 未提交改动」（自动收集已暂存、未暂存及未跟踪的现存文本文件）。
2. 选择 **「输出密度」**：可选 **「完整代码（带行号）」** 或 **「目录树和符号大纲」**（适合大型仓库先让模型看全局结构）。
3. 点击 **「生成上下文」**，界面会统计导出文件数、字符数、估算 Token 数，并列出跳过的敏感文件、忽略目录、二进制文件或超限提示。
4. 点击 **「复制 Markdown」** 直接粘贴到 AI Studio，或点击 **「另存为 .md」** 作为文件上传；配合 **「复制工作区速览」** 贴入 System Instructions 效果更佳。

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

## 日常使用要点与常见问题

- **热切换工作目录**：点击顶部工作目录栏的 **「切换」**，可在运行中直接切换本地工程，无需重启桥接或重新登录 Tailscale；切换后旧目录的待审请求与撤销快照会清空，正在运行的预设任务会请求取消。
- **添加预设工程任务**：在右上角 **「设置」→「预设命令白名单」** 中可一键添加常用模板，或填写预设名称、可执行程序、空格分隔的固定参数与说明；保存后模型即可按预设名称调用同步/异步任务工具。
- **AI Studio 扩展显示连接失败 / 403**：优先点击右上角 **「诊断」** 查看「诊断日志」。若日志提示 `Origin ... 不在允许列表`，请按上文「扩展 Origin 配置」在 **「AI Studio」** 页的设置中填入该 Origin 并重启服务；同时确认没有误填公网 `https://...ts.net/mcp` 地址，且地址末尾没有多余的 `?` 查询参数。
- **AI Studio 界面找不到启动按钮**：「AI Studio」页中「浏览器扩展本机直连」在未启动时默认折叠，点击该卡片标题栏展开即可看到「启动本机直连」与「端口与扩展设置」。
- **设置里找不到「扩展 Origin」或「固定本机端口」**：设置弹窗按当前标签页展示对应网络项，请先切换到 **「AI Studio」** 标签页再点击右上角 **「设置」**。
- **端口 `38450` 被占用**：在「AI Studio」页的 **「设置」→「AI Studio 本机回环设置」** 中更换其他端口，或留空自动分配后重启直连。
- **Gemini 网页版没有自定义应用入口**：需先核对 Google 账号资格，桥接工具无法代为开通；此时可直接使用不依赖该资格的 **AI Studio 方式**。
- **Tailscale 已登录但没有公网地址**：检查 Tailnet 是否开启 MagicDNS、HTTPS 及对应节点的 Funnel 权限，并通过右上角 **「诊断」** 查看具体错误信息。

## 从源码构建

开发环境：Windows x64、Node.js 24、Rust MSVC 工具链（项目声明 Rust 1.85 起）、Visual Studio C++ Build Tools、Python 3；若需自行重新编译内置 Tailscale 侧车，则需准备 Go 1.27.4 或满足 `go.mod` 的兼容版本（未安装 Go 时构建脚本会自动复用仓库内预构建的 `runtime/tailscale-funnel/tsnet-funnel.exe`）；系统需要 .NET Framework 4.x C# 编译器。

可直接双击仓库根目录的 `一键构建.bat` 运行完整流水线（支持 `--skip-tests` 与 `--no-exe` 参数），或在终端执行以下命令：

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

退出码 0 表示校验通过。Release 优化编译可能耗时较长；不要在编译过程中关闭命令窗口。最新便携版发布与校验信息见 [Releases](../../releases)（当前便携版 `v0.1.5-portable` 的 `GeminiWebBridge-v0.1.5-portable-x64.exe` SHA-256 为 `DED3E7E0F65E9982F21C6D9AD9898AEEB6C3D12E4A1B9611B94C86B74995C8B1`）。

更多接入、设置、排障与开发验证说明见 [详细使用指南](GEMINI.md)，版本变化见 [CHANGELOG.md](CHANGELOG.md)。

## 项目来源与许可证

本项目是独立的 Gemini 桥接衍生项目。感谢 [zephyr7030/LocalBridge](https://github.com/zephyr7030/LocalBridge) 的原始工作。

自有源码按 [MIT License](LICENSE) 分发；第三方组件保留各自许可证，详见 [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md)。
