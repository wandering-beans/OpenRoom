# はじめてOpenRoomを変更するとき

特に指定がないコマンドは、すべてリポジトリ直下で実行します。

## 環境の準備

OpenRoomの依存はフロントエンド用のNode依存と、画像読み込み・現像・実アプリ起動に使うOSネイティブ依存に分かれます。

### 1. Node依存を入れる

UIのビルドとフロント単体テストはNode依存だけで動きます。Node.js 22.12以上（CIは24）を用意し、リポジトリ直下で依存を入れてUIをビルドします。

```sh
npm ci --prefix desktop
npm --prefix desktop run build
```

### 2. RustとOSネイティブ依存を入れる

実アプリの起動や画像読み込み・現像・デスクトップ側のRustテストには、Rust stableと各OSのネイティブ依存が必要です。ネイティブ依存の導入手順とWindowsでのPowerShell設定は[開発ガイド](../DEVELOPMENT.md)に従ってください。

OSの依存まで準備できたら、リポジトリ直下で実アプリを起動できます。

```sh
npm --prefix desktop run tauri -- dev
```

## どこを読むか

写真フォルダーを追加すると、[desktop/ui/](../desktop/ui/)のReact画面が[desktop/ui/backend.ts](../desktop/ui/backend.ts)を介して[desktop/src/](../desktop/src/)のTauriコマンドを呼び出します。

| 役割 | 主なソース |
| --- | --- |
| 画面とバックエンド呼び出しの窓口 | [desktop/ui/](../desktop/ui/)、[desktop/ui/backend.ts](../desktop/ui/backend.ts) |
| ライブラリ・カタログ管理（デスクトップ側） | [desktop/src/library.rs](../desktop/src/library.rs)、[desktop/src/catalogs.rs](../desktop/src/catalogs.rs) |
| 登録・検索・再接続などの共通処理 | [src/](../src/) |
| 起動中のアプリを操作するCLIとMCPサーバー | [desktop/cli/](../desktop/cli/)、[desktop/src/mcp/](../desktop/src/mcp/) |
| 現像の表示と保存 | [desktop/ui/develop.tsx](../desktop/ui/develop.tsx)、[desktop/src/develop.rs](../desktop/src/develop.rs) |
| 画像の読み込み | [crates/media-core/](../crates/media-core/) |
| 現像処理 | [crates/develop-core/](../crates/develop-core/) |
| RAWの読み込み・現像・カメラデータ | [センサーの読み込み](../crates/media-core/src/develop_input.rs)、[現像処理](../crates/develop-core/src/engine/)、[カメラデータの作成](../scripts/camera_data.py) |
| 書き出し処理 | [desktop/src/batch_export.rs](../desktop/src/batch_export.rs) |

写真原本と、カタログに保存する情報やカタログに隣接するプレビューの保存先は分けて扱います。MCPの接続設定と `openroomctl` の使い方は[AI連携の設定](../MCP.md)を参照してください。

## 変更した場所に合わせて確かめる

OpenRoom本体、CLI、カタログ、画像処理の各クレートは、リポジトリ直下の `Cargo.lock` を共有します。変更した範囲に合わせてテストを実行します。

| 変更した場所 | 実行コマンド | 前提と実行場所 |
| --- | --- | --- |
| カタログ（[src/](../src/)） | `cargo test --locked` | リポジトリ直下（Rust stable） |
| `openroomctl`（[desktop/cli/](../desktop/cli/)） | `cargo test --manifest-path desktop/Cargo.toml -p openroomctl --locked` | リポジトリ直下（Rust stable） |
| UIの型・単体テスト（[desktop/ui/](../desktop/ui/)） | `npm --prefix desktop run build` と `npm --prefix desktop run test:unit` | リポジトリ直下（Node依存のみ） |
| 画面操作テスト | `npm --prefix desktop run test:ui` | 先に `desktop/` でChromiumを導入し、リポジトリ直下で実行 |
| 現像処理（[crates/develop-core/](../crates/develop-core/)） | `cargo test --manifest-path crates/develop-core/Cargo.toml --locked` | リポジトリ直下（OSネイティブ依存が必要） |
| デスクトップとCLI（[desktop/src/](../desktop/src/)） | `cargo test -p openroom-desktop -p openroomctl --locked` | リポジトリ直下（先にフロントをビルドし、OSネイティブ依存を用意） |

画面操作テストを初めて実行する場合は、先に `desktop/` ディレクトリでChromiumを導入してから、リポジトリ直下でテストを実行します。

```sh
# desktop/ ディレクトリで実行（初回のみ）
npx playwright install chromium

# リポジトリ直下で実行
npm --prefix desktop run test:ui
```

ビルドに必要なOSネイティブ依存は[開発ガイド](../DEVELOPMENT.md)に従ってください。

## CIと実機での確認

自動検証の中身は[.github/workflows/platforms.yml](../.github/workflows/platforms.yml)で確認できます。

実際のGPUでの画素差、RAW描画の速度、OSごとの見え方を確認するときは、同じ写真と設定を使って比較してください。GPUテスト、配布、署名付き更新、実機確認に必要な手順は[開発ガイド](../DEVELOPMENT.md)にまとめています。
