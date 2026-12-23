# 開発ガイド

[利用ガイドに戻る](README.md)

READMEと操作ガイドには、利用者がインストールや操作、データの保存に必要な情報を載せます。実装の経緯や検証手順は開発ガイドに記載します。

初めて変更する方は[開発を始める](docs/development.md)で変更箇所に対応するソースとテストを確認できます。

## フィルムルックの調整

7銘柄の階調、RGB別の色の強さ、暗部・明部の色味、粒の強さと大きさは [profiles.rs](crates/develop-core/src/film/profiles.rs) にまとめています。`tone` は入力の明るさ0、25、50、75、100%に対応する5点です。`curve_points` には全体とRGB各チャンネルのポイントカーブを定義します。`grain` はスライダーが100%のときの振幅、`DEFAULT_GRAIN_STRENGTH` は写真に適用する初期値です。

調整前後は同じRAW、露出、ホワイトバランスで比較します。色と階調は粒を0%にして、粒は標準の35%に戻して原寸で確認できます。公開済みのルックを改版するときは旧IDの定義を残し、新しい値に別のバージョンIDを割り当てると、保存済みの写真の仕上がりを維持できます。

## バーチャルフィルター

ナイトミストとゴールドフレアは [Rustのバーチャルフィルターライブラリ](crates/virtual-filter/src/lib.rs) の光源検出と散乱処理を共有しています。ゴールドミスト No.1 の実写に合わせたRGB各成分の散乱量は [gold.rs](crates/virtual-filter/src/gold.rs) で調整します。線形sRGB画像から `VirtualFilter::GoldFlare.prepare` などで散乱を一度計算し、適用強度だけを変えるときは同じ結果に `at_strength` を使います。

JPEGまたはPNGに強度50%で適用するには、リポジトリのルートで次のコマンドを実行します。

```sh
cargo run --release --locked --manifest-path crates/virtual-filter/Cargo.toml -- input.jpg output.png --strength 50
```

ゴールドフレアは `--filter gold-flare` で選びます。省略時はナイトミストです。どちらも `--strength` は0〜100%で、0%が元画像です。

## ビルドと起動
Rust stable、Node.js 22.12以上と対象OSのビルド環境が必要です。デスクトップはTauri 2＋React＋TypeScript＋Viteです。ライブラリの未編集プレビューはmacOSでSwiftとImageIO/Core Imageを使用します。macOSとWindows x64の現像はrtengineとRustの組み合わせで、RAWには同じコミットとパッチで固定したrtengineを使います。Linuxと`--no-default-features`では従来のRAW現像を使います。rawlerは埋め込みプレビューやメタデータの読み込みにも必要なため残しています。HEIF/AVIFは全OSでlibheifを使います。

フロントエンドのソースは`desktop/ui/`、Viteの生成物は`desktop/ui-dist/`、Rustのバックエンドは`desktop/src/`に分離しています。フロントからのネイティブ呼び出しは`desktop/ui/backend.ts`を通します。フロント全体をTypeScript／TSXで記述し、厳格な型チェックを行います。写真一覧・現像操作・履歴・マスク・比較・設定・書き出しはReactで描画し、保存や画像の位置計算は型付きコントローラーが扱います。

依存の導入は`npm ci --prefix desktop`、型チェックとフロントのビルドは`npm --prefix desktop run build`で実行します。RustのcargoがPATH上で使える環境では、`npm --prefix desktop run tauri -- dev`でTauriとViteを起動できます。Vite単独のプレビューにはTauriのネイティブ機能はありません。

Cargoの`custom-protocol`機能は配布時だけ有効にします。Tauri CLIのbuildとmacOSのビルドスクリプトがこれを設定し、開発時は`devUrl`のViteへ接続します。Cargoから直接配布用バイナリを作る場合は`--features custom-protocol`が必要です。

macOSのビルドは一時フォルダで署名検証まで済ませてから`dist/OpenRoom.app`を交換します。配置先のアプリや画像処理ワーカーが動いている場合は、上書きせずエラーで終了します。アプリを通常終了してから再実行してください。

macOSのビルドにはCommand Line Toolsと次の依存が必要です。

```sh
brew install libheif pkgconf cmake ninja gtkmm3 fftw libiptcdata lensfun exiv2 little-cms2 libomp librsvg fmt libraw
npm ci --prefix desktop
./scripts/build-desktop.sh
open dist/OpenRoom.app
```

初回ビルドでは`native/rtengine/source.json`で固定したソースを`.tools/rtengine/`へ取得し、パッチを適用してCMakeでビルドします。アプリにはエンジン、カメラデータ、プロファイル、ライセンス本文とパッチを同梱します。

`dist/OpenRoom.app`はローカル開発用のad-hoc署名です。公開配布用の署名・公証は行っていません。最低OSはビルドに使うlibheifなどの依存ライブラリにも依存します。

`./scripts/cargo-local.sh`はPATHのcargoを使用し、なければ一時領域のRustツールチェーンを探します。一時領域が消えた場合はRustを導入し直してください。

Windows/Linuxでも共通の検索・カタログ・描画処理を使用します。Linuxはlibheif-devとHEVC/AV1デコーダー、Windowsはvcpkgのlibheifを使用します。

### Windows x64のコア開発

Windows 11 x64ではRustのMSVCツールチェーン、Visual Studio 2022 Build ToolsのC++開発ツールとWindows SDK、Node.js 24、MSYS2 UCRT64を使用します。Tauriの画面表示にはWebView2も必要です。rtengineだけをUCRT64でDLLにし、Rustとは既存のC ABIで接続します。C++オブジェクトの生成と解放はDLL内で完結します。

MSYS2のUCRT64ターミナルで次のパッケージを導入します。

```sh
pacman -Syu
pacman -S --needed mingw-w64-ucrt-x86_64-{gcc,cmake,ninja,pkgconf,gtkmm3,lcms2,fftw,lensfun,libiptcdata,exiv2,fmt,libraw,python}
```

PowerShellでvcpkgを用意し、HEVCとAV1に対応するlibheifをビルドします。すでにvcpkgがある場合は、その環境を使えます。

```powershell
git clone https://github.com/microsoft/vcpkg.git .tools/vcpkg
& .tools/vcpkg/bootstrap-vcpkg.bat -disableMetrics
& .tools/vcpkg/vcpkg.exe install 'libheif[aom]:x64-windows-static-md'
```

リポジトリ直下で次を実行します。`windows-dev.ps1`の既定のMSYS2配置先は`$env:USERPROFILE\.local\msys64\ucrt64`です。別の場所に導入した場合は`-Msys2Prefix`、vcpkgの配置先には`-VcpkgRoot`を指定します。PythonはUCRT64のものを使い、`-Python`で別の実行ファイルも指定できます。

```powershell
. ./scripts/windows-dev.ps1
cargo test --manifest-path crates/rtengine/Cargo.toml --locked
cargo test --manifest-path crates/develop-core/Cargo.toml --locked
& $env:OPENROOM_PYTHON scripts/test-rtengine-contract.py .tools/rtengine/build-windows-x86_64/openroom_rtengine.dll
npm ci --prefix desktop
npm --prefix desktop run build
cargo test --manifest-path desktop/Cargo.toml --locked
cargo build --manifest-path desktop/Cargo.toml --locked
```

`OPENROOM_MSYS2_PREFIX`と`OPENROOM_PYTHON`はrtengineのビルド専用です。GCCの実行ファイルを含むディレクトリをRustビルド全体のPATHに追加する必要はありません。DLLとその依存DLLはCargoの出力先と`deps/`に配置されます。開発時のカメラデータは`.tools/rtengine/data/`を使います。配布用のデータ探索先は、Windowsでは実行ファイルに隣接する`rtengine/`、macOSでは`Contents/Resources/rtengine/`です。Windowsインストーラーは、以下の手順で作成できます。

現像画面では、画面に合わせた表示と等倍表示で同じRAWワーカーを使います。ドラッグ中は長辺384画素以下の画像を先に表示し、操作が止まると高画質の画像に切り替えます。直前の現像が終わっていなくても、読み込み済みのRAWを再利用できます。写真の切り替えやタイムアウトで処理を中断した場合は、次の要求でワーカーを再作成します。Windowsでは専用のスレッドでパイプに書き込みます。

macOSでは、不透明な現像プレビューをメモリから画面に渡すときに24ビットBMPを使えます。画面側が対応を明示した場合に限り、圧縮と展開の負担を減らせます。透明な画素がある場合や、旧版の画面、Windows、LinuxではPNGを使います。保存するプレビューや書き出しの形式は変わりません。

CIにはmacOSとWindowsのコア検証を含めています。実機間の画素比較や速度比較には同じ写真・設定を使い、LibRawなどの依存バージョンも記録してください。同じrtengineでも、CPUやコンパイラによる浮動小数点演算の差があるため、OS間の完全な画素一致は保証していません。Windows ARM64とLinuxのrtengine対応は今回の対象外です。

### Windowsインストーラー

`scripts/windows-dev.ps1`を読み込んだPowerShellで、`& $env:OPENROOM_PYTHON scripts/build-windows.py`を実行します。Node.jsもPATHに必要です。出力は`dist/OpenRoom-VERSION-windows-x64-setup.exe`とSHA-256ファイルです。rtengineのDLL、依存DLL、カメラデータとライセンスを同梱します。現在のユーザーの`%LOCALAPPDATA%/OpenRoom`にインストールし、スタートメニューに登録します。管理者権限は不要です。

### WindowsのGPU処理

WindowsではDirect3D 11を使い、複数のGPUがある場合は対応する高性能GPUを優先します。macOSではMetalを使います。トーン、カーブ、彩度、カラーミキサー、モノクロ、カラーグレーディング、周辺減光、粒子などの処理に加え、対応する単一図形のマスクにもGPUを使います。RAWの露光量とホワイトバランスはrtengineで適用します。

通常は512×512画素未満の画像と旧RAW色変換をCPUで処理します。等倍表示では、小さな領域を切り出したときも全体表示と同じ計算方法を選びます。Direct3Dは表示用の画像を最大32 MiBずつ転送し、同じ範囲の色を繰り返し調整するときは最大192 MiBの入力を再利用します。浮動小数点画像が128 MiBを超える場合も32 MiBずつ処理し、全領域の読み戻しが成功してから元のバッファを更新します。

GPUの初期化、メモリの確保、処理のいずれかに失敗した場合は、元の入力を使ってCPUで処理します。Direct3Dの完了待ちは1回につき5秒までです。応答停止やデバイス喪失の後は、ワーカーを再起動するまでCPUを使います。RAWのデコード、rtengineのノイズ除去とシャープ処理、幾何変換、ファイルへの書き出しはCPUが担当します。

一覧の読み込みでは、800万画素以上の8ビットRGB・RGBAのJPEG・PNGを長辺1600画素に縮小するときもGPUを使います。転送量が128 MiBを超える画像、縮小率が縦または横で64倍を超える画像、別の処理が同じGPUコンテキストを使用中の場合はCPUで縮小します。384画素のサムネイルは1600画素のプレビューから作ります。

GPUを無効にして比較する場合は、PowerShellで`$env:OPENROOM_DISABLE_GPU = '1'`を設定してからアプリを起動します。設定を外すには`Remove-Item Env:OPENROOM_DISABLE_GPU`を実行し、アプリを再起動してください。

実GPUがある環境では、次のテストでCPUとの画素差、透過度、原寸画像の処理、GPU無効時の動作を確認できます。速度は最適化ビルドで測り、GPUへの転送と読み戻しを含めます。CIではGPU実機テストを自動実行せず、HLSLのコンパイルとCPUへの切り替えを検証します。

```powershell
. ./scripts/windows-dev.ps1
cargo test --manifest-path crates/develop-core/Cargo.toml --locked --release --lib color::gpu::tests -- --include-ignored --nocapture --test-threads=1
cargo test --manifest-path crates/develop-core/Cargo.toml --locked --release --lib thumbnail::tests -- --ignored --nocapture
```

## データと検証

新規インストール時のmacOSの標準カタログは`~/Library/Application Support/local.openroom.desktop/catalog.db`、プレビューはカタログに隣接する`catalog.db.previews/`、現像用作業キャッシュはその中の`working/`です。旧版のカタログや設定がある場合は元の保存先を引き続き使います。テスト用カタログは`AE_DATA_DIR`で分離できます。

隠しファイル、シンボリックリンク、アプリや写真ライブラリの内部は走査しません。アクセスできないルートを空として扱わず、タグやメモを保護します。バックアップと整合性検査はOpenRoom本体から利用できます。

```sh
npm ci --prefix desktop
npm --prefix desktop run build
npm --prefix desktop run test:unit
./scripts/cargo-local.sh test --locked
./scripts/cargo-local.sh test --manifest-path crates/media-core/Cargo.toml --locked
./scripts/cargo-local.sh test --manifest-path crates/develop-core/Cargo.toml --locked
./scripts/cargo-local.sh test --manifest-path desktop/Cargo.toml --locked
./scripts/cargo-local.sh clippy --locked --all-targets -- -D warnings
./scripts/cargo-local.sh clippy --manifest-path crates/media-core/Cargo.toml --locked --all-targets -- -D warnings
./scripts/cargo-local.sh clippy --manifest-path crates/develop-core/Cargo.toml --locked --all-targets -- -D warnings
./scripts/cargo-local.sh clippy --manifest-path desktop/Cargo.toml --locked --all-targets -- -D warnings
node scripts/test-desktop-ui.cjs
```

画面テストはTauriが同梱する`desktop/ui-dist/`を使います。Playwrightはnpm依存に含まれ、Chromiumは`desktop/`で`npx playwright install chromium`を実行して導入します。独自のChromium実行ファイルは`AE_CHROMIUM_EXECUTABLE`で指定できます。`npm --prefix desktop run test:ui`は単体テストとフロントのビルドを済ませてから画面テストを実行します。画面テストはTauri呼び出しを模擬するため、デコーダーやネイティブアプリの動作確認とは別です。実RAW/HEIFサンプルを使うテストは`AE_RAW_ASSETS`を指定して実行します。

拡大表示では、見えている領域と補正に必要な周囲の画素を優先して現像します。1回に画面へ渡す領域の上限は3,200万画素です。回転、反転、切り抜き、歪曲補正、スポット修復、マスクにも対応します。自動切り抜きで画像全体の透明部分を調べる場合や、ノイズ軽減やシャープ処理で画面外の画素が必要な場合は、元の画像全体を使います。現像後の局所補正とぼかしの作業用キャッシュは、表示範囲ごとに合計64 MiBまでです。RAWの展開結果やシャープ処理など、rtengineの作業領域は別に必要です。

レンズ補正を使う場合は、拡大中も補正済みの全体画像を最大48 MiBまで保持し、全体表示に戻った直後の露光量の変更に再利用します。拡大中にホワイトバランスを動かすときは、表示範囲を先に補正します。全体ヒストグラム用の画像は、必要になった時点で縮小済みの画像から作ります。

実写RAWの等倍表示を検証するには、環境変数 `AE_PREVIEW_PHOTO` にテスト写真の絶対パスを指定して、`cargo test --manifest-path crates/develop-core/Cargo.toml --release --lib viewport_matches_full_pixels_after_switching_preview_scales -- --ignored --test-threads=1` を実行します。

1億画素を超えるRAWの現像は、rtengineを組み込んだデスクトップ版で検証できます。`python3 scripts/test-large-raw.py <実行ファイル>` は一時フォルダーに約1億160万画素のDNGを作成します。露光量やホワイトバランスの調整、回転や切り抜き、修復、マスク、シャープ処理を試し、等倍表示と全体現像の画素を照合します。16ビットTIFFを書き出して再度開き、元のDNGに変更がないことも確認します。

依存ライブラリの出典と配布時の注意は[THIRD_PARTY.md](THIRD_PARTY.md)を参照してください。

## ノイズ除去

現像画面の「ディテール」で「ノイズ除去…」を開き、処理方式と強さを選んで「実行」を押します。「AI」（初期設定）はBayer配列のRAWに対応します。「数理モデル（試験版）」はBayerとX-TransのRAWに対応し、写真ごとにノイズの量を推定してCPUで処理します。どちらも端末内で動作します。

強さを0%にするとデモザイクだけを行います。100%（初期値）では選んだ方式の結果をそのまま使います。中間の強さでは、数理モデルは元の明暗の変化を優先して戻し、色の斑点が再び目立つのを抑えます。AIは元画像と処理後の画像を現像前のリニアRGBで混ぜます。

方式や強さを変えたら、もう一度「実行」を押します。同じ写真で強さだけを変えた場合は、前回のノイズ除去結果を再利用できます。「ノイズ除去前」には現在の現像設定が反映されます。処理前後で同じ場所を等倍で比較できます。

「採用して保存」を押すと、元のRAWと同じフォルダーに16ビットのリニアDNGを保存します。ファイル名の末尾はAIが `-AI-Denoise.dng`、数理モデルが `-Analytic-Denoise.dng` です。元の写真と編集履歴は保持します。新しい写真には現在の現像設定を引き継ぎ、輝度・カラーノイズ低減を0にします。

開発ビルドでAIを使うときは、先に `python3 scripts/prepare-ai-denoise.py` を実行してください。パッケージ作成時にはこのスクリプトが自動で動きます。数理モデルの実行に学習済みの重みやONNX Runtimeは不要です。[数理モデルの設計と検証手順](docs/noise-reduction-plan.md)を参照してください。

Apple Silicon版は起動後に、`~/Library/Caches/local.openroom.desktop/coreml/` をバックグラウンドで整理します。ローカルの保存先からモデルがなくなった場合は、そのモデルのキャッシュを削除します。同じ場所でモデルを更新した場合は、新しいモデルのキャッシュを確認できてから旧版を削除します。AI処理で使用中のキャッシュ、`/Volumes/` 以下のモデルのキャッシュ、macOSが管理する推論用キャッシュは残します。

RawNIND UtNet2のBayer版は、RGGB順にまとめた512×512画素の4チャンネル入力から、1024×1024画素のカメラRGBを生成します。各辺で128画素を重ね代として取り、中央の768×768画素を使います。外周はセンサーの配色を保つように折り返し、露出の倍率は画像全体で一度だけ求めます。対応する入力は1億2,000万画素までの2×2 Bayer RAWです。Core MLではML ProgramにCPUとGPUの使用を許可し、GPUの低精度積算を無効にしています。Apple SiliconではCore ML、Windows x64ではDirectML（DirectX 12）、Ubuntu x86_64ではWebGPU（Vulkan）を優先します。対応するGPUがない場合はCPUを使います。セッションの作成や推論に失敗した場合、または出力に無効な画素値が含まれる場合は、CPUで画像全体を自動的に再処理します。モデルの配布元も、低精度演算でのオーバーフローについて説明しています。[モデル仕様](https://github.com/darktable-org/darktable-ai/tree/release-5.6.0/models/rawdenoise-nind)

切り出しで動作を確かめるには、空の作業フォルダーを用意し、次のコマンドを実行します。`--crop` は中央の最大766×766画素を処理します。原寸で実行するときは作業フォルダーに現像レシピ `settings.json`（例 `{"version":1,"noise_luma":25,"noise_color":25}`）を置き、`--crop` を外します。実行ごとに空の作業フォルダーを使ってください。

```sh
mkdir trial-auto trial-cpu trial-analytic
target/release/openroom-desktop --ai-denoise sample.nef trial-analytic analytic --crop
target/release/openroom-desktop --ai-denoise sample.nef trial-auto auto --crop
target/release/openroom-desktop --ai-denoise sample.nef trial-cpu cpu --crop
```

ワーカーが返すJSONの `provider` で実際に使った処理系を確認できます。数理モデルだけをテストするには `python3 scripts/test-ai-denoise-worker.py <実行ファイル> --analytic-only` を使います。GPU搭載機では `python3 scripts/test-ai-denoise-worker.py <実行ファイル> --require-gpu` で、自動選択の結果とCPU出力との差を検証できます。

### M1 Mac miniでの試作結果

メモリ16 GiBのM1 Mac mini（macOS 27.0）で、Nikon D750の本棚の作例を使いました。同じ構図のISO 6400とISO 100のNEFです。ISO 6400の有効領域6032×4032画素を48タイルに分けて処理しました。写真はビルドにもGitにも含めていません。[公開作例](https://www.photographyblog.com/previews/nikon_d750_photos) · [ISO 6400のNEF](https://img.photographyblog.com/reviews/nikon_d750/photos/nikon_d750_07.nef) · [ISO 100のNEF](https://img.photographyblog.com/reviews/nikon_d750/photos/nikon_d750_01.nef)

最適化ビルドのOpenRoomで、実行ボタンを押してから、等倍の処理前後の画像を両方とも復号し、画面に描画できるまでを測りました。Core MLを2回、CPUを2回の順に同じRAWで実行しています。各方式の1回目と2回目は同じアプリ起動中の測定で、OSのファイルキャッシュは消去していません。メモリはワーカープロセスの最大RSS、スワップはワーカー開始時と終了時のシステム全体の使用量の差です。

| 推論に使った処理系 | 等倍表示まで（1回目／2回目） | ピークRSS（1回目／2回目） | スワップ増減（1回目／2回目） |
| --- | --- | --- | --- |
| Core ML | 17.3秒／15.5秒 | 3537／3144 MiB | 0／0 MiB |
| CPU | 29.5秒／31.8秒 | 3092／2942 MiB | 0／0 MiB |

766×766画素の切り出しでも原寸でも、CPUとCore MLの出力差は16ビットの各色で最大1階調でした。本棚の暗部128×128画素で、8×8画素ごとの平均を引いた色差（R−G、B−G）のRMSを8ビット値で測ると、ISO 6400の無処理は14.85、輝度・カラーノイズ低減を各25にすると6.19、AI処理後は0.50でした。ISO 100の基準は1.55です。等倍では背表紙の文字は読めますが、細い輪郭は低ISOの写真よりやや柔らかく見えます。今回の被写体で確認できた細部は印刷文字です。

中央付近のタイル境界を横切る切り出しを、境界の位置を変えて再処理しました。露出をそろえた16ビットRGBの平均絶対差は、境界を含む幅8画素で9.9階調、左右の比較帯の平均で18.4階調でした。この境界では目立つ筋は見えませんでした。採用後はカタログにDNGが1枚増え、元のNEFのハッシュ値と編集リビジョンは採用前と一致しました。

## 配布前の確認

Apple Silicon版に同梱するONNX Runtimeには、配布元のCIがビルド時に記録したパスが857か所あります。検査では、公開wheelのライブラリとSHA-256が一致する場合に限り、そのCIアカウントのパスを別に集計します。認証情報はこのライブラリ内も含めて検査します。

RAW検証用の写真はリポジトリに同梱せず、`reports/raw-heif-samples.json`に固定した公開サンプルを必要時に取得します。同梱テスト画像の出典は[fixtureの説明](crates/media-core/tests/fixtures/README.md)に記載しています。

共有前に`python3 scripts/test-privacy-check.py`と`python3 scripts/privacy-check.py --tracked`を実行してください。配布アプリは`python3 scripts/privacy-check.py dist/OpenRoom.app`でも確認できます。この検査はローカルパスや既知の秘密情報の形式を検出しますが、画像内の個人情報などを自動判定するものではありません。新しい画像やアーカイブを追加する場合は内容とメタデータも確認してください。

開発フォルダ全体をZIPにすると、Gitの除外設定に関係なくローカルデータが入ります。ソースの配布には監査済みコミットの`git archive`、アプリの配布には`dist/OpenRoom.app`だけを使用してください。アプリを起動すると作成される利用者のカタログとキャッシュは、配布ファイルとは別に保存されます。


## 署名付きアプリ更新

環境設定の「起動時に自動更新」は初期設定でオンです。インストール済みアプリの起動時に一度だけバックグラウンドで確認し、更新があれば署名を検証して自動適用・再起動します。読み込み・書き出しや未保存の編集、開いている別のダイアログがある間は適用を待ちます。確認中に設定をオフにした場合も自動適用を止めます。確認・署名検証に失敗した場合は更新せず、環境設定にエラーを表示します。

設定はアプリのデータフォルダ内の`auto-update.json`へ保存し、カタログを切り替えても維持します。ファイルがない場合はオン、読み取りや形式のエラーがある場合は自動更新を実行しません。開発用アプリでは起動時確認を行わず、言語変更などによる画面の再読み込みでも確認を繰り返しません。設定をオフにしても「更新を確認」からの手動更新は利用できます。

ダウンロードの前に、現在のバージョンと更新先のバージョンをアプリのデータフォルダに記録します。同じ組み合わせが残っている場合は、手動での再試行を案内し、自動更新は行いません。更新先が変われば、自動更新の設定が再び適用されます。複数のアプリが同じデータフォルダを使う場合は、ファイルロックで同時更新を防ぎます。

更新処理はRustの`desktop/src/updates.rs`で行い、画面は`UpdateSettings.tsx`で管理します。配布先はOpenRoomの固定GitHub URLに限定し、TLS、更新用署名、署名に含まれる版番号とファイル名を検証します。OS・CPUごとの対象を明示し、WindowsではPE実行ファイル、macOSではgzipアーカイブであることも確認します。対象の配布がなければエラーを表示し、別のOS用ファイルは選びません。更新ファイルはカタログや写真を含みません。取得・署名検証が失敗した場合はインストールせず、取得したデータは破棄します。

公開リポジトリの更新情報と添付ファイルを認証なしで取得します。更新情報を取得できない場合はエラーを表示し、「最新」とは表示しません。GitHubのトークンをアプリへ埋め込まないでください。

macOSの更新は、次の順で準備します。

1. `desktop/Cargo.toml`、`desktop/tauri.conf.json`、`desktop/package.json`と各lockファイルのバージョンをそろえ、`bundle.macOS.bundleVersion`を前回より増やす。依存・版の変更後はライセンス目録も更新する。
2. GitHub Actionsの「macOS release build」で配布元のコミットをビルドする。`macos-update` アーティファクトには、Macで検査した `.app.tar.gz` と `SHA256SUMS.txt` が入る。両方を署名するPCの同じフォルダに置く。
3. そのPCで `TAURI_SIGNING_PRIVATE_KEY_PATH` にMac用秘密鍵の場所、`TAURI_SIGNING_PRIVATE_KEY_PASSWORD` にパスワードを設定する。公開鍵は秘密鍵と同じ場所の `.pub` に置く。秘密鍵とパスワードはGitやCIに送らず、両方を復元できるバックアップを安全な場所に保管する。
4. `python scripts/package-update.py OpenRoom-VERSION-macos-arm64.app.tar.gz --notes release-notes.txt --output dist/releases/vVERSION-macos-update` を実行する。VERSIONはリリース番号に置き換える。配布元のコミットを使い、アーカイブのハッシュ、アプリの識別子と版番号、署名鍵に対応する公開鍵を照合する。
5. 同じバージョンのリリースドラフトに更新アーカイブ、`.sig`、`macos-aarch64.json`、チェックサムと対応ソースを添付する。「Platform checks」で `verify_mac_update` を有効にし、`mac_build_run_id` にMacリリースビルドの実行ID、`mac_source_commit` に配布元のコミット番号（40文字）、`mac_update_manifest` に公開用の `macos-aarch64.json` の内容を渡す。Macランナーがこのアーカイブを使って、一時アプリの置き換えを検証する。公開後、生成した更新情報を `updates/macos-aarch64.json` にコピーしてコミットする。`updates/latest.json` は旧鍵のMac版に手動移行を案内するためのファイル。

Windowsでは`build-windows.py`が出力した`.exe`と`.exe.sha256`を同じフォルダに置き、`python scripts/package-update.py dist/OpenRoom-VERSION-windows-x64-setup.exe --notes release-notes.txt --output dist/releases/vVERSION-windows-update`を実行します。版番号はmacOSと共通ですが、署名鍵はOSごとに分けます。Windowsの公開鍵は`desktop/tauri.windows.conf.json`、macOSの公開鍵は`desktop/tauri.conf.json`で管理し、署名時に対象OSの公開鍵と照合します。生成した`.exe`、`.sig`、チェックサムと対応するソースをGitHubの同じバージョンのリリースへ添付してから、`windows-x86_64.json`を`updates/windows-x86_64.json`へコピーします。Windowsの配信でMac用の更新情報は置き換えません。鍵を変更する場合、旧鍵のアプリは新鍵の更新を受け付けません。新しい公開鍵を含むインストーラーを一度手動で導入し、その後は同じ鍵で署名した新しいバージョンへアプリ内から更新できます。公開鍵と署名は公開できますが、秘密鍵とそのパスワードは公開しないでください。

macOSではインストール先と同じボリュームに新版を展開し、アプリの識別子、版番号、実行ファイル、コード署名、対応OSを確認してから旧版と入れ替えます。UbuntuではAppImageを同じフォルダの一時ファイルに書き込み、実行権限を引き継いでから置き換えます。

Windowsのアプリ内更新はNSISでインストールしたアプリから実行します。署名と形式の検証後にプレビュー用のプロセスを終了し、起動中のアプリと同じフォルダを更新先に指定します。インストーラーが起動するとアプリを終了し、更新後に自動で開きます。開発用の実行ファイルからは更新できません。

Windowsのリリースビルドでは、0.7.35を既定と異なる場所にインストールし、AI用フォルダにDLLがあることを確認してから更新します。既存のショートカットのリンク先、旧実行ファイルと移動済みのDLLの削除、新版のウインドウの表示を確認します。さらに、レジストリに古いインストール先が残った状態でも同じフォルダを更新できるか検証します。

Tauriの更新用署名と、WindowsのAuthenticode署名、macOSのDeveloper ID署名・公証は別です。WindowsインストーラーにAuthenticode署名は付けていません。現在のmacOSアプリはアドホック署名で、Developer ID署名・公証は行っていません。最初のインストール時のmacOSの確認は、更新用署名では省略されません。

更新画面のテストはフロントのビルド後に`node scripts/test-desktop-ui.cjs --updates`で実行します。Rust側は`cargo test --manifest-path desktop/Cargo.toml --locked updates::`で、同時更新の防止、失敗後の再試行、OSの選択、改ざんの拒否、版番号とファイル名の照合を確認します。署名の作成と配布先の分離は`python scripts/test-package-update.py`で検証できます。

実際の配布ファイルで検証するときは、署名済みのファイルと対応する更新情報のJSONを同じフォルダに置き、`OPENROOM_UPDATE_PACKAGE`にそのパスを指定します。macOSとUbuntuでは`cargo test -p openroom-desktop --locked packaged_release_verifies_and_installs_with_the_production_public_key -- --ignored`で一時フォルダ内のアプリを置き換えます。macOSで`OPENROOM_PREVIOUS_MACOS_APP`に旧版のアプリを指定すると、そのコピーを更新します。Windows用のファイルは`cargo test -p openroom-desktop --locked packaged_windows_installer_verifies_without_executing_it -- --ignored`でインストーラーを実行せずに検証できます。

配布ファイル自体を検証する場合は、`OPENROOM_UPDATE_PACKAGE`にパッケージ作成先を指定し、`cargo test --manifest-path desktop/Cargo.toml updates::tests::packaged_release --locked -- --ignored`を実行します。本番公開鍵で署名を確認して一時フォルダへインストールし、アプリのmacOS署名・バージョン・カタログ保持を確認します。

## MCPクライアントの実装

接続手順は[AI連携の設定](MCP.md)を参照してください。

| 用途 | ツール |
| --- | --- |
| 状態・画面 | `get_app_state`、`select_photos`、`select_all_photos`、`set_view`、`set_library_filter`、`workspace_display`、`compare_action` |
| 検索・詳細 | `list_roots`、`list_folders`、`search_photos`、`count_photos`、`get_photo`、`get_metadata`、`get_metadata_facets` |
| 取り込み・索引 | `add_root`、`import_photos`、`relink_folder`、`start_scan`、`start_metadata_index`、`index_photo_colors` |
| 整理 | `update_photo_attributes`、`update_annotations` |
| 現像・同期 | `get_develop_settings`、`preview_photo`、`update_develop_settings`、`measure_photo`、`develop_action`、`sync_develop_settings` |
| ノイズ除去 | `start_denoise`、`denoise_comparison`、`finish_denoise` |
| プリセット・スナップショット | `list_presets`、`save_preset`、`apply_preset`、`preset_file`、`save_snapshot`、`list_snapshots`、`restore_snapshot`、`rename_recipe`、`delete_recipe` |
| 履歴 | `list_develop_history`、`restore_develop_history`、`rename_history` |
| カタログ・設定 | `backup_catalog`、`request_photo_removal`、`request_catalog_switch`、`request_update`、`preferences_action` |
| 書き出し・進捗 | `start_export`、`get_job`、`cancel_job` |

入力スキーマと説明は`tools/list`で取得できます。検索は1ページ最大200枚で、続きは同じ`query`と返された`next`を`cursor`として渡します。`select_photos`は最大10,000個のIDを受け取り、読み込み済みページの外にある写真も「AI選択」として表示します。先頭のIDが主選択です。画面の「絞り込みを解除」で通常の一覧へ戻せます。`set_view`は`grid`・`loupe`・`compare`・`survey`・`develop`に対応します。

たとえば、`search_photos`で探し、`preview_photo`の画像を確認してから、`select_photos`、`update_annotations`、`update_develop_settings`、`start_export`の順に操作できます。現像更新では、直前の`get_develop_settings`から得た`revision`を`expected_revision`に指定し、`patch`へ変更する項目だけを渡します。競合時は保存しません。プリセット適用と履歴復元にも現在のrevisionが必要で、どちらも新しい履歴を残します。

読み取りは保存済みデータが対象です。現像の`patch`と評価・タグ・メモの更新では、省略した項目を保持します。配列はフィールド全体の置換です。`preview_photo`に渡す一時的な`patch`は保存せず、JPEGをMCPの画像コンテンツとして返します。`get_app_state`では選択・表示・検索条件と未保存状態も取得できます。

変更と画面操作は直列に処理し、実行前に現像の自動保存を完了させます。未保存のタグ・メモ、保存失敗、モーダル表示中は内容を保持してエラーを返します。画面操作の開始期限は通常30秒です。削除、カタログ切り替え、更新、環境設定の依頼では、確認やファイル選択を含めて120秒です。クライアントが依頼を取り消すか、期限内に承認されなければ実行しません。変更の保存後に画面更新だけが失敗した場合は、結果に`ui_updated: false`と`ui_error`を返します。応答を失った場合は保存済み状態を確認し、同じ変更を無条件に再送しないでください。

走査・メタデータ索引・一括書き出し・ノイズ除去はジョブIDを返します。`get_job`で完了まで確認し、結果の写真ごとのエラーも確認してください。索引作成は`query`のルート・フォルダ範囲が対象で、他の絞り込み条件は使いません。書き出しは開始時に対象と現像設定を固定し、指定した既存の絶対パスのディレクトリへ`<元の名前>-<ID>-edited.<拡張子>`で保存します。既定の出力名がすでにある場合は、その写真の失敗を返します。命名規則を指定した場合とRAWコピーでは、同名ファイルがあれば連番を付けます。中止までに保存した編集や出力は残ります。ジョブの記録は起動中に最大100件保持します。

`measure_photo` はグレーポイント、フィルム下地、自動水平補正、修復ブラシの参照元を測定し、写真ID、版番号、補正値の `patch` を返します。採用する場合は、返った版番号と補正値を `update_develop_settings` に渡します。座標は左上が `[0,0]`、右下が `[1,1]` です。グレーポイントは現在の切り抜きを含む画像、フィルム下地は切り抜く前のスキャン画像で指定します。

`start_denoise` の `method` に `"analytic"` を指定すると、BayerまたはX-TransのRAWに数理モデルを使います。`"ai"` を指定するか省略すると、Bayer用のAIを使います。`start_denoise` のジョブが完了すると、結果に試行を識別する `token` が入ります。同じ `token` で `denoise_comparison` に `before` と `after` を指定すると、比較用のPNGを取得できます。`finish_denoise` の `accept` は別のDNGを作成してカタログに登録し、`discard` は試行を破棄します。

カタログ切り替えと更新の応答は、OpenRoomで承認した依頼の受付を示します。再起動後は再接続してカタログやバージョンを確認してください。接続の停止、ポート変更、トークン再発行、自動更新の有効化もOpenRoomで確認します。
