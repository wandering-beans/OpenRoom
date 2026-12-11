# AI連携とコマンド操作

同じPCのAIアプリから、OpenRoomで開いているカタログを検索・編集できます。接続したAIは確認なしで編集や書き出しを実行できるため、信頼するアプリだけを接続してください。

AIアプリの接続設定にはMCPを使います。ターミナルやスクリプトから `openroomctl` を使う場合は、手順2を済ませて「ターミナルから操作する」に進んでください。

1. OpenRoomの「環境設定」を開きます。Windowsでは `Ctrl+,`、macOSでは「OpenRoom」→「環境設定…」です。
2. 「AI連携」で「MCPサーバー」の右にあるスイッチをオンにします。「接続受付中」と表示されたら、AIアプリから接続できます。
3. AIアプリのMCP接続設定で方式を `Streamable HTTP` にし、OpenRoomに表示された「接続URL」を入力します。標準は `http://127.0.0.1:39127/mcp` です。
4. OpenRoomの「トークンをコピー」を押します。AIアプリの `Authorization` ヘッダーに `Bearer`、半角スペース、コピーしたトークンの順に入力します。

接続中はOpenRoomを起動しておいてください。接続を止めるには、同じスイッチをオフにします。ポートの変更とトークンの再発行は「詳細設定」で行います。再発行すると以前のトークンは使えなくなるので、AIアプリの設定も更新してください。

### OpenRoomでその都度確認する操作

| AIアプリからの依頼 | OpenRoomに表示される内容 |
| --- | --- |
| 原本をゴミ箱に移す、または写真をカタログから削除する | 対象の枚数と先頭5枚までのパスを表示します。削除方法を確認して承認します。 |
| カタログを切り替える | 承認してから、開くカタログか新しいカタログの保存先を選びます。OpenRoomが再起動します。 |
| 更新をインストールして再起動する | 更新先のバージョンを表示します。更新の有無を調べるだけなら確認は不要です。 |

承認はその依頼にだけ有効です。初回のMCP有効化はOpenRoomの「環境設定」で行います。再起動後はAIアプリから接続し直してください。

## ターミナルから操作する

`openroomctl` は、起動中のOpenRoomで開いているカタログを操作します。画面で「AI連携」を有効にすると、コマンドが接続ポートを読み取り、OSの資格情報ストアからトークンを取得します。

| OS | コマンドの場所 |
| --- | --- |
| macOS | `OpenRoom.app/Contents/MacOS/openroomctl` |
| Windows | インストール先の `openroomctl.exe` |
| Linux | ビルドの出力先 `dist/ubuntu/openroomctl`。配布用AppImageを `--appimage-extract` で展開した場合は `squashfs-root/usr/bin/openroomctl` |

以下の例ではコマンドのあるフォルダをPATHに追加して使います。たとえばmacOSでOpenRoomを「アプリケーション」に置いた場合は、ターミナルで `export PATH="/Applications/OpenRoom.app/Contents/MacOS:$PATH"` を実行してください。

```sh
openroomctl tools
openroomctl describe preview_photo
openroomctl get_app_state
openroomctl search_photos --json '{"query":{"rating":4,"rating_mode":"gte"},"limit":10}'
```

`tools` は接続中のアプリが公開している全操作、`describe 操作名` はその引数と入力形式を返します。一覧の各操作は `openroomctl 操作名` または `openroomctl call 操作名` で実行できます。長い引数は `--input ファイル名` で、パイプから渡すJSONは `--input -` で読み込めます。[操作の一覧と用途](DEVELOPMENT.md#mcpクライアントの実装)

### 写真を試し現像してから保存する

次は写真IDが `42` の例です。検索結果や `get_app_state` の `active_id` で対象を確かめてください。

```sh
openroomctl preview_photo --json '{"id":42,"bound":384,"patch":{"exposure":0.5}}' --out trial.jpg > trial.json
```

`trial.jpg` を開くと、露出を0.5段上げた写真を確認できます。細部を見るときは `bound` を `1600` にします。試し現像の段階では設定も履歴も変わりません。`--out` は新しいファイルに保存します。省略するとJPEGも標準出力のJSONに含まれます。

採用するときは、同じ調整値と、試し現像で返ったカタログのパス・写真ID・版番号を渡します。次の例は `jq` を使います。

```sh
jq '{id, expected_catalog: .catalog, expected_revision: .revision, patch: {exposure: 0.5}}' trial.json |
  openroomctl update_develop_settings --input -
```

`expected_catalog` は `--if-catalog "カタログのパス"` でも指定できます。カタログや版番号が変わっていれば、保存を中止して終了コード5を返します。

カラーグレーディングの配列はシャドウ・中間調・ハイライト・全体の順です。シャドウだけを変えるときは現在の設定から他の3領域を引き継ぎます。

```sh
openroomctl get_develop_settings --json '{"id":42}' |
  jq '{id, expected_catalog: .catalog, expected_revision: .revision, patch: {grading: (.settings.grading | .[0] = [220, 15, 0])}}' |
  openroomctl update_develop_settings --input -
```

### 書き出しの結果を確認する

`start_export` の `destination` には既存フォルダの絶対パスを渡します。開始時に返る `id` で `openroomctl job wait ジョブID` を実行すると、完了を待って保存先と写真ごとのエラーをJSONで受け取れます。`get_job` と `cancel_job` も一覧から呼び出せます。

| 終了コード | 意味 |
| --- | --- |
| 0 | 成功 |
| 1 | 出力ファイルまたは標準出力への書き込みに失敗 |
| 2 | 引数や入力JSONに誤りがある |
| 3 | 接続・認証・通信に失敗 |
| 4 | アプリが操作を受け付けなかった |
| 5 | 対象カタログまたは現像設定の版番号が一致しない |
| 6 | `job wait` で失敗・一部失敗・中止を確認。詳細は標準出力のJSONに記載 |

保存の応答が途切れたときは、再実行の前に現像設定やジョブの状態を確認してください。`ui_updated: false` は保存後の画面更新に失敗したことを表します。

別のプロファイルを使う場合は、アプリとCLIに同じ `AE_DATA_DIR` を指定します。macOSではキーチェーンへのアクセス許可を求められることがあります。対話できない環境では「AI連携」の「トークンをコピー」を使い、環境変数 `OPENROOM_MCP_TOKEN` で渡せます。接続ポートは `--port` で指定できます。
