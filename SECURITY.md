# Security Policy · Gemini Web Bridge

## 报告漏洞

请通过本仓库的 GitHub Security Advisory / Private vulnerability reporting 私下报告漏洞。如果入口不可用，可创建不含漏洞细节的 Issue 请求私下联系渠道。不要公开真实凭据、可利用的 PoC、敏感日志或用户数据。

## 安全边界

- Gemini Web：独立公网 HTTPS MCP 监听入口，经 Tailscale Funnel 转发；OAuth 2.1、PKCE、客户端授权、令牌校验与会话身份绑定。
- AI Studio：独立本机回环监听，Bearer 凭据存储于 Windows Credential Manager，浏览器请求执行精确 Origin/CORS 检查。不要分享含凭据的扩展地址。
- 结构化文件操作仅限当前授权工作目录，使用路径及敏感文件防护；读写权限按桌面端设置执行。过滤无法识别所有敏感信息。
- 文件修改审批、直接读写及撤销记录属于同一工作区；切换目录会清理旧的审批与撤销状态。
- 预设工程命令仅由本机用户定义固定程序与参数。它们使用当前 Windows 用户 Token 执行，**不提供 OS 级工作区沙箱**。不要授权可被不可信代码改写的脚本或执行不可信程序。
- 异步任务以认证身份隔离；重连同一身份可继续查询。切换目录、停止桥接、撤销对应 OAuth 授权会请求取消有关任务。当前任务记录不跨应用重启持久化。
- 网页桥接不暴露任意 Shell、系统管理或管理员执行接口。保留的上游 LocalBridge 模块不等同于 Gemini Gateway 的对外工具。
- 公网访问须始终保留认证，不应将回环 Bearer 端点经额外代理暴露到互联网。

## 测试与披露

使用合成凭据测试；不提交真实 API Key、OAuth Secret、Token、Cookie、私钥、Tailscale 状态目录或本机敏感信息。安全检查不能通过放宽默认拒绝策略来修复。请注明受影响版本、复现条件、预期与实际行为。
