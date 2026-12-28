[English](../../CONTRIBUTING.md) | **Português** | [Español](./README.es.md) | [Русский](./README.ru.md) | [中文](./README.zh-CN.md) | [日本語](./README.ja.md)

# Contribuindo

Obrigado por querer contribuir com o Morpheus! Este documento explica como
montar o ambiente de desenvolvimento e como sugerir mudanças ou novas funcionalidades.

## Setup do workspace

1. Clone o repositório:

   ```sh
   git clone https://github.com/aidreamy/morpheus
   cd morpheus
   ```

2. Você precisa de um toolchain Rust recente (edition 2024) e, para a GUI, as
   dependências de sistema do GPUI.

3. Build padrão (TUI + ferramentas do agente):

   ```sh
   cargo build
   cargo run --bin morpheus
   ```

As dependências de compilação para Linux estão no [workflow de release](../../.github/workflows/release.yml).

## Builds e features

O projeto usa features do Cargo para manter o binário padrão leve. Ative
somente o que você precisa para a tarefa em questão:

| Feature | O que habilita | Como usar |
| ------- | -------------- | --------- |
| `gui` | Interface gráfica (GPUI), binário `morpheus-gui` | `cargo run --features gui --bin morpheus-gui` |
| `onnx` | Motor de decisão ONNX (`morpheus-decisiond`) | `cargo build --features onnx --bin morpheus-decisiond` |
| `speak` | Saída de voz local (Kokoro), daemon `morpheus-ttsd` | `cargo build --features speak --bin morpheus-ttsd` |
| `listen` | Entrada de voz (STT offline), daemon `morpheus-sttd` | `cargo build --features listen --bin morpheus-sttd` |
| `speak-phonemize` | Fonemização avançada para `speak` (pt-BR, es, fr...) | `cargo run --features speak-phonemize --bin speak` |
| `embed` / `fastembed` | Retrieval local (RAG) | `cargo build --features embed` / `cargo build --features fastembed` |
| `lancedb` / `cloud` | Backends do recall | `cargo build --features lancedb` / `cargo build --features cloud` |

> [!NOTE]
> A feature `embed` foi implementada no início do projeto, mas é pouco usada e
> testada. Ela foi criada para fins didáticos; acredito que RAG não seja tão
> útil atualmente quanto era antigamente, mas, se você ainda vê necessidade,
> fique à vontade para solicitar alguma melhoria ou melhorá-la por conta
> própria.

O WhatsApp pode ser usado com `cargo run --bin morpheus -- whatsapp`.
Execute `cargo run --bin highlight-demo` para ver exemplos de realce de sintaxe.

Rode os testes relevantes para a mudança.

```sh
cargo test -p morpheus-tools --lib fs::
cargo test --bin morpheus
```

## Como propor mudanças

Abra uma issue ou um PR diretamente para correções de bugs, manutenção,
refatorações, ajustes de UI/UX, melhorias de desempenho e documentação.
Ao relatar um bug, informe a versão ou o commit do Morpheus, o sistema
operacional, a interface ou o harness afetado e os passos para reproduzir.
Descreva o comportamento esperado e o observado.

Para propor uma nova funcionalidade, adicione uma descrição breve ao
[roadmap](../../ROADMAP.md), numa temporada adequada ou numa fase própria.
Explique o problema, o escopo proposto e como você validaria a mudança.
Abra um PR com a proposta e comece a implementação após o aceite.

## Convenções

- Siga o [AGENTS.md](../../AGENTS.md) para o formato dos commits. Use
  `tipo(escopo)` com um escopo existente. Omita o escopo apenas quando a
  mudança tiver dois ou mais escopos relevantes, por exemplo código de duas
  áreas não relacionadas. A documentação não conta como segundo escopo
  quando descreve o trabalho do escopo principal: uma ADR, uma página de uso
  ou uma entrada de changelog feita para esse trabalho mantém o escopo, como
  em `feat(server): ...`. Omita o escopo quando a documentação for uma
  mudança separada, por exemplo a correção de uma página de outra área.
  Escreva o corpo em prosa.
- Siga os padrões existentes no módulo que você está alterando.
- Mantenha os PRs focados. Explique por que a mudança é necessária e liste
  as verificações que você executou.
- Remova segredos, tokens e chaves de API dos commits, logs e capturas de tela.
