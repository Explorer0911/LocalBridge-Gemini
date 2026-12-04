# Contributing to Gemini Web Bridge

欢迎通过 GitHub Issue 或 Pull Request 参与 LocalBridge-Gemini 开发。

## 开发环境

Windows x64、Node.js 24、Rust MSVC（项目声明 Rust 1.85 起）、Visual Studio C++ Build Tools、Python 3、Go 1.27.4 或兼容版本。使用 `npm ci` 安装锁定依赖，不手工更改 lockfile 掩盖依赖问题。

## 验证

```powershell
npm ci
node scripts/prepare-lb018-resources.mjs --portable-resources-only
node scripts/verify-schema44/index.mjs
npm test
npm run build
cargo test --manifest-path src-tauri/Cargo.toml --locked --lib web_bridge -- --test-threads=1
npm run build:exe
```

更完整的公共 CI 流程见 `scripts/test/ci-gate.mjs`。Rust 改动应保持自身格式正确，避免无关的大规模格式化。

## 提交规范

- 说明行为变化、权限影响和可复现的验证方法。
- 双端连接、OAuth、回环认证及进程生命周期应优先增加行为测试。
- 不为通过测试而放宽工作区、认证或凭据保护。
- 不提交构建缓存、生成 EXE、日志、密钥、Token 或本机配置。
- 安全漏洞按 [SECURITY.md](SECURITY.md) 私下报告。

提交即表示你有权按本项目 MIT License 分发贡献。
