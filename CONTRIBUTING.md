**English** | [Português](./docs/contributing/README.pt-BR.md) | [Español](./docs/contributing/README.es.md) | [Русский](./docs/contributing/README.ru.md) | [中文](./docs/contributing/README.zh-CN.md) | [日本語](./docs/contributing/README.ja.md)

# Contributing

Thanks for wanting to contribute to Morpheus! This document explains how to set
up the development environment and how to propose changes or new features.

## Workspace setup

1. Clone the repository:

   ```sh
   git clone https://github.com/aidreamy/morpheus
   cd morpheus
   ```

2. You need a recent Rust toolchain (edition 2024) and, for the GUI, the GPUI
   system dependencies.

3. Default build (TUI + agent tools):

   ```sh
   cargo build
   cargo run --bin morpheus
   ```

Linux build dependencies are listed in the [release workflow](./.github/workflows/release.yml).

## Builds and features

The project uses Cargo features to keep the default binary light. Enable only
what you need for the task at hand:

| Feature | What it enables | How to use |
| ------- | --------------- | ---------- |
| `gui` | Graphical interface (GPUI), `morpheus-gui` binary | `cargo run --features gui --bin morpheus-gui` |
| `onnx` | ONNX decision engine (`morpheus-decisiond`) | `cargo build --features onnx --bin morpheus-decisiond` |
| `speak` | Local voice output (Kokoro), `morpheus-ttsd` daemon | `cargo build --features speak --bin morpheus-ttsd` |
| `listen` | Voice input (offline STT), `morpheus-sttd` daemon | `cargo build --features listen --bin morpheus-sttd` |
| `speak-phonemize` | Advanced phonemization for `speak` (pt-BR, es, fr...) | `cargo run --features speak-phonemize --bin speak` |
| `embed` / `fastembed` | Local retrieval (RAG) | `cargo build --features embed` / `cargo build --features fastembed` |
| `lancedb` / `cloud` | Recall backends | `cargo build --features lancedb` / `cargo build --features cloud` |

> [!NOTE]
> The `embed` feature was implemented at the beginning of the project, but is
> rarely used and tested. It was created for educational purposes; I believe
> RAG is not as useful today as it used to be, but if you still see a need for
> it, feel free to request an improvement or improve it yourself.

WhatsApp is available through `cargo run --bin morpheus -- whatsapp`.
Run `cargo run --bin highlight-demo` for syntax highlighting examples.

Run the tests relevant to your change.

```sh
cargo test -p morpheus-tools --lib fs::
cargo test --bin morpheus
```

## Proposing changes

Open an issue or PR directly for bug fixes, maintenance, refactors, UI/UX
adjustments, performance improvements, and documentation. For a bug, include
the Morpheus version or commit, OS, affected interface or harness, and steps
to reproduce. Describe the expected and observed behavior.

For a new capability, add a brief proposal to [the roadmap](./ROADMAP.md)
in a suitable season or your own phase. Explain the problem, the proposed
scope, and how you would validate it. Open a proposal PR and start
implementation after it is accepted.

## Conventions

- Follow [AGENTS.md](./AGENTS.md) for commit formatting.
  Use `type(scope)` with an existing scope. Leave the scope out only when
  the change has two or more significant scopes, for example code from two
  unrelated areas. Documentation is not a second scope when it describes
  the work of the main scope: an ADR, a usage page or a changelog entry
  written for that work keeps the scope, as in `feat(server): ...`. Leave
  the scope out when the documentation is a separate change, for example a
  correction of a page that belongs to another area. Write the commit body
  in prose.
- Follow existing patterns in the module you are changing.
- Keep PRs focused. Explain why the change is needed and list the checks you ran.
- Remove secrets, tokens, and API keys from commits, logs, and screenshots.

If you find a translation error, open an issue with the language and passage.
