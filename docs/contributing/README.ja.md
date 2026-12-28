[English](../../CONTRIBUTING.md) | [Português](./README.pt-BR.md) | [Español](./README.es.md) | [Русский](./README.ru.md) | [中文](./README.zh-CN.md) | **日本語**

# コントリビューション

Morpheus へのコントリビュートをありがとうございます！このドキュメントでは、
開発環境のセットアップ方法と変更や新機能の提案方法を説明します。

## ワークスペースのセットアップ

1. リポジトリをクローンします：

   ```sh
   git clone https://github.com/aidreamy/morpheus
   cd morpheus
   ```

2. 新しい Rust ツールチェーン（edition 2024）と、GUI を使う場合は GPUI の
   システム依存関係が必要です。

3. デフォルトビルド（TUI + エージェントツール）：

   ```sh
   cargo build
   cargo run --bin morpheus
   ```

Linux のビルド依存関係は[リリースワークフロー](../../.github/workflows/release.yml)を参照してください。

## ビルドとフィーチャー

プロジェクトは Cargo のフィーチャーを使い、デフォルトのバイナリを軽量に保って
います。タスクに必要なものだけを有効にしてください：

| Feature | 有効になるもの | 使い方 |
| ------- | -------------- | ------ |
| `gui` | グラフィカルインターフェース（GPUI）、`morpheus-gui` バイナリ | `cargo run --features gui --bin morpheus-gui` |
| `onnx` | ONNX 意思決定エンジン（`morpheus-decisiond`） | `cargo build --features onnx --bin morpheus-decisiond` |
| `speak` | ローカル音声出力（Kokoro）、`morpheus-ttsd` デーモン | `cargo build --features speak --bin morpheus-ttsd` |
| `listen` | 音声入力（オフライン STT）、`morpheus-sttd` デーモン | `cargo build --features listen --bin morpheus-sttd` |
| `speak-phonemize` | `speak` の高度な音素化（pt-BR、es、fr など） | `cargo run --features speak-phonemize --bin speak` |
| `embed` / `fastembed` | ローカル検索（RAG） | `cargo build --features embed` / `cargo build --features fastembed` |
| `lancedb` / `cloud` | recall のバックエンド | `cargo build --features lancedb` / `cargo build --features cloud` |

> [!NOTE]
> `embed` フィーチャーはプロジェクト初期に実装されましたが、ほとんど使われず
> テストもされていません。教育目的で作られたもので、RAG はかつてほど有用では
> ないと考えていますが、まだ必要性を感じる場合は、改善を提案するか自分で改善
> してください。

WhatsApp は `cargo run --bin morpheus -- whatsapp` で利用できます。
構文ハイライトの例は `cargo run --bin highlight-demo` で確認できます。

変更に関連するテストを実行してください。

```sh
cargo test -p morpheus-tools --lib fs::
cargo test --bin morpheus
```

## 変更の提案方法

バグ修正、保守、リファクタリング、UI/UX の調整、性能改善、ドキュメントの
変更は、直接 issue または PR を作成できます。バグを報告する際は、Morpheus の
バージョンまたはコミット、OS、対象のインターフェースやハーネス、再現手順を
記載してください。期待される動作と実際の動作も説明してください。

新機能を提案する場合は、[ロードマップ](../../ROADMAP.md)の適切なシーズンか
独自のフェーズに概要を追加してください。解決したい問題、変更の範囲、検証方法を
説明し、提案の PR を作成します。承認後に実装を始めてください。

## 規約

- コミットの形式は [AGENTS.md](../../AGENTS.md) に従ってください。
  `type(scope)` には既存のスコープを使ってください。スコープを省略する
  のは、重要なスコープが二つ以上ある場合だけです。たとえば、無関係な
  二つの領域のコードを変更する場合です。主なスコープの作業を説明する
  ドキュメントは、二つ目のスコープにはなりません。その作業のために
  書いた ADR、使い方のページ、変更履歴の項目は、`feat(server): ...` の
  ようにスコープを残します。ドキュメントが独立した変更である場合は、
  スコープを省略してください。たとえば、別の領域のページの修正です。
  コミット本文は文章で記述します。
- 変更するモジュールの既存のパターンに従ってください。
- PR は一つの目的に絞り、変更が必要な理由と実施した確認を記載してください。
- コミット、ログ、スクリーンショットからシークレット、トークン、API キーを
  除いてください。
