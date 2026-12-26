[English](../../CONTRIBUTING.md) | [Português](./README.pt-BR.md) | [Español](./README.es.md) | [Русский](./README.ru.md) | **中文** | [日本語](./README.ja.md)

# 贡献指南

感谢你想为 Morpheus 做贡献！本文档说明如何搭建开发环境以及如何提出改动或新功能。

## 工作区搭建

1. 克隆仓库：

   ```sh
   git clone https://github.com/aidreamy/morpheus
   cd morpheus
   ```

2. 你需要较新的 Rust 工具链（edition 2024）；如需 GUI，还需要 GPUI 的系统
   依赖。

3. 默认构建（TUI + 智能体工具）：

   ```sh
   cargo build
   cargo run --bin morpheus
   ```

Linux 构建依赖见[发布工作流](../../.github/workflows/release.yml)。

## 构建与功能特性

项目使用 Cargo features 来保持默认二进制轻量。只启用当前任务所需的特性：

| Feature | 启用内容 | 使用方式 |
| ------- | -------- | -------- |
| `gui` | 图形界面（GPUI），`morpheus-gui` 二进制 | `cargo run --features gui --bin morpheus-gui` |
| `onnx` | ONNX 决策引擎（`morpheus-decisiond`） | `cargo build --features onnx --bin morpheus-decisiond` |
| `speak` | 本地语音输出（Kokoro），`morpheus-ttsd` 守护进程 | `cargo build --features speak --bin morpheus-ttsd` |
| `listen` | 语音输入（离线 STT），`morpheus-sttd` 守护进程 | `cargo build --features listen --bin morpheus-sttd` |
| `speak-phonemize` | `speak` 的高级音素化（pt-BR、es、fr 等） | `cargo run --features speak-phonemize --bin speak` |
| `embed` / `fastembed` | 本地检索（RAG） | `cargo build --features embed` / `cargo build --features fastembed` |
| `lancedb` / `cloud` | recall 后端 | `cargo build --features lancedb` / `cargo build --features cloud` |

> [!NOTE]
> `embed` 功能在项目早期实现，但很少被使用和测试。它是为教学目的创建的；
> 我认为 RAG 如今不如从前有用，但如果你仍看到需要，欢迎提出改进建议或自己
> 改进它。

运行 `cargo run --bin morpheus -- whatsapp` 可使用 WhatsApp。
运行 `cargo run --bin highlight-demo` 可查看语法高亮示例。

请运行与改动相关的测试。

```sh
cargo test -p morpheus-tools --lib fs::
cargo test --bin morpheus
```

## 如何提出改动

修复缺陷、维护、重构、调整 UI/UX、改善性能或更新文档时，可以直接创建 issue
或 PR。报告缺陷时，请提供 Morpheus 的版本或提交、操作系统、受影响的界面或
harness，以及复现步骤。请说明预期行为和实际行为。

如需提出新功能，请在[路线图](../../ROADMAP.md)的合适赛季或自定阶段加入简要提案，
说明要解决的问题、拟议的改动范围和验证方法。提交提案 PR，获准后即可开始实现。

## 规范

- 提交格式遵循 [AGENTS.md](../../AGENTS.md)。使用 `type(scope)`
  格式和项目已有的 scope。只有当改动涉及两个或更多重要 scope 时才省略
  scope，例如涉及两个不相关领域的代码。当文档描述主要 scope 的工作时，
  它不算第二个 scope：为该工作编写的 ADR、使用说明页或更新日志条目保留
  scope，例如 `feat(server): ...`。当文档是独立的改动时才省略 scope，
  例如修正属于其他领域的页面。提交正文请用连贯的文字说明。
- 遵循所改模块已有的实现方式。
- 每个 PR 聚焦一个目标，并说明改动的原因和已完成的验证。
- 从提交、日志和截图中移除密钥、令牌和 API 密钥。
