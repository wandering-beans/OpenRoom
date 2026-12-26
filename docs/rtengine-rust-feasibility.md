# OpenRoomのRAW現像をRustに移す場合の実現性

> この資料には移行前の調査結果を残している。現在の実装は[Rustの現像処理](../crates/develop-core/src/engine/)、ビルドと検証の手順は[開発ガイド](../DEVELOPMENT.md)を参照。

2026年12月8日、OpenRoomのローカル版 `edc1667` と、同版が固定するRawTherapee 5.13を対象に調べた。

**OpenRoomが使う現像機能に限れば、独自エンジンへの段階移行は現実的である。** まずBayer RAWのプレビューを試作する価値がある。全対応機種で既存の編集結果を保つこと、現行版より高速にすること、アプリ全体の配布条件を変えることは、それぞれ別に検証する必要がある。

## 置き換える機能

上流のrtengineには複数のデモザイク方式、ピクセルシフト合成、ダークフレーム・フラットフィールド補正などがある。OpenRoomが公開する操作はその一部で、RGBになった後のトーンカーブ、マスク、フィルム表現などはすでにOpenRoom側が担当する。[RawTherapeeの機能](https://www.rawtherapee.com/)・[OpenRoomの処理の分担](https://github.com/wandering-beans/OpenRoom/blob/edc1667525cf1a95b39c0ba453645b785e2b1035/crates/develop-core/src/rtengine.rs)・[現像パイプライン](../crates/develop-core/src/lib.rs)

| 現行rtengineの担当 | Rust移行で確かめる点 |
| --- | --- |
| RAWの展開、センサー配列からのRGB復元、撮影時のホワイトバランス、白飛びしたチャンネルの復元 | Bayerから着手できる。X-Transや4色センサー、メーカー固有の圧縮は別々に検証する。布地の偽色や白飛びの色かぶりは、縮小画像だけでは見落としやすい。 |
| カメラのICC・DCPプロファイル、露光量、埋め込みJPEGに合わせた初期階調 | 色行列が合っても、同じ写真を開いたときの見え方は変わりうる。露光補正の二重適用、JPEGのないRAW、白を超える値の保持も比較する。彩度合わせの一部はすでにRust側にある。 |
| レンズ候補の照合、歪曲・倍率色収差・周辺減光、Bayerの自動色収差補正、手動の色ずれ・フリンジ除去 | 同名レンズの世代を区別する。歪曲補正後の部分表示は、画面の外側の画素を参照する場合がある。 |
| シャープ、輝度・色ノイズ低減 | RAWに加えてJPEGやTIFFなど通常画像の編集にも影響する。通常画像のEXIFから撮影時の色温度を読み取る処理もネイティブ側にある。 |
| 384・1600・4096pxのプレビュー、等倍の部分表示、フルサイズ書き出し | 同じ写真を編集中は展開済みデータを再利用する。設定を戻したときの再現性、部分表示と全体の切り出しの一致、一覧・編集・書き出しの一貫性を保つ。 |

現行の境界は、RustからC ABIを通してRAWまたは線形RGBAを渡し、浮動小数点の画素と撮影情報を受け取る構成である。独自実装ではこの入出力と設定の意味を比較基準にできる。[C++ブリッジ](https://github.com/wandering-beans/OpenRoom/blob/edc1667525cf1a95b39c0ba453645b785e2b1035/native/rtengine/bridge.cc)・[Rust側の呼び出し](https://github.com/wandering-beans/OpenRoom/blob/edc1667525cf1a95b39c0ba453645b785e2b1035/crates/rtengine/src/lib.rs)

## 再利用できる実装

`develop-core` にはrtengineを無効にした構成があり、`media-core` が同梱のRust製RAWライブラリ `rawler` で読み込む。撮影時の向き、DNGの校正値、カメラの色行列を扱うコードと、DCPを読むコードがすでにある。BayerはPPG、X-Transは双線形補間を使う。この経路では全体を現像してからプレビューを縮小するので、切り替えるだけで操作が速くなるとは見込めない。[RAWの読み込み](../crates/media-core/src/develop_input.rs)・[デモザイク方式](../native/rawler/src/imgop/develop.rs)・[DCPの読み込み](../crates/develop-core/src/camera_profile.rs)

## 速度の比較基準

Apple M1でローカルの既存ライブラリを呼び、実写2枚を測った。エンジン初期化後、長辺1600pxを要求し、写真ごとにセッションを3回開き直した。表は中央値。初回はopenから浮動小数点画素のコピー完了まで、再編集は同じセッションで露光量を+0.5 EVに変えてからコピー完了までを測った。どちらもブリッジの出力は2006×1338画素だった。OSのファイルキャッシュは消去していない。Rust側の最終縮小・圧縮・画面表示は計測外である。

| 実写RAW | セッションを開いて最初の画素を得るまで | 同じ写真で露光量を変更 |
| --- | ---: | ---: |
| Canon EOS M50（CR3） | 939 ms | 9.3 ms |
| Fujifilm X-T2（RAF） | 1,339 ms | 8.0 ms |

この2枚では、写真を開いて最初のプレビューを得るまでの処理に改善の余地がある。どの工程が支配的かはまだ特定していない。最初の試作では展開・デモザイク・色変換・縮小・画素コピーを分けて測る。現行版にはすでに並列処理とセッションの再利用がある。Rust版の優位性は同じ入力と画質で測って判断する。[既存の計測箇所](https://github.com/wandering-beans/OpenRoom/blob/edc1667525cf1a95b39c0ba453645b785e2b1035/crates/develop-core/src/rtengine.rs)・[UIまで含めた過去のWindows測定](../reports/raw-workflow-2026-11-08.md)

現行ライブラリに対して既存のC ABIテストも実行した。合成DNGのDCP露光ゲインの誤差は0で、同一設定での再描画、色収差補正の解除、Canonレンズの世代識別も通った。これらは新旧比較に使える基準である。[テスト](https://github.com/wandering-beans/OpenRoom/blob/edc1667525cf1a95b39c0ba453645b785e2b1035/scripts/test-rtengine-contract.py)

## ライセンスと配布物

RawTherapeeのrtengineはGPL-3.0-or-laterである。GNUの説明では、他言語への翻訳にも元の著作権とライセンスが及ぶ。独自ライセンスを選べるエンジンを目指すなら、DNG仕様や利用条件を確認した資料から実装し、現行版は入出力の比較対象にする。既存Rustコードを取り込む場合も、コードの出所と利用条件を確認する。[GNUの言語移植に関するFAQ](https://www.gnu.org/licenses/gpl-faq.html#TranslateCode)・[AdobeのDNG仕様](https://helpx.adobe.com/camera-raw/desktop/dng-and-file-formats/digital-negative.html)

| 対象 | 配布条件を判断する際の確認事項 |
| --- | --- |
| OpenRoom本体 | 現在の独自コードはGPL-3.0-or-later。今後OpenRoomを別の条件で配布するには、その対象コードの権利者と許諾の範囲を確認する。 |
| rawler | 同梱版はLGPL-2.1。RawTherapeeへの依存だけを外す目的なら試作に使える。許容する依存をMIT・Apache等に限る場合は、RAWの読み込み方法から選び直す。 |
| カメラ・レンズデータ | 現行ビルドはRawTherapeeからカメラ定数とICC・DCPをコピーする。新エンジンに同梱できるものを個別に確認する。LensfunのレンズDBは別途CC BY-SA 3.0。 |
| その他の同梱物 | 現行のネイティブ依存にはGPLのFFTW・Exiv2があり、AIノイズ低減のRawNINDモデルもGPL-3.0である。最終配布物に何が残るかをOS別に確認する。 |

以上から、エンジンの独立は進められるが、OpenRoom全体を別ライセンスで配布できるとは今回の調査からは結論できない。[OpenRoomの著作権表示](../COPYRIGHT.md)・[第三者ライセンス](../THIRD_PARTY.md)・[レンズDBの通知](../licenses/native/lensfun-database/NOTICE.txt)・[現行のデータ配置](https://github.com/wandering-beans/OpenRoom/blob/edc1667525cf1a95b39c0ba453645b785e2b1035/scripts/build-rtengine.py)

## 最初の試作と継続の判断

1. 合成Bayer DNGと実写のCanon CR3で、撮影時のホワイトバランス、露光量、線形RGB出力まで実装する。384px・1600pxのプレビューとフルサイズ書き出しを同じ設定で作る。現行版との比較中はエンジンを選択できるようにし、旧エンジンのキャッシュを新エンジンで読み込まないようにする。
2. 同じMac・同じ写真で初回表示、連続編集のp95、書き出し時間、ピークメモリを比較する。画質は中立色の誤差、ハイライトの色かぶり、細線の偽色、等倍表示と書き出しの一致で評価する。既存の編集設定を再適用して差を確認する。[ハイライト試験](../scripts/test-highlight-recovery.py)・[公開実写の一覧](../reports/raw-heif-samples.json)
3. 画質を保って目的の操作が速くなれば、X-Trans・4色センサー・レンズ補正・ノイズ低減へ広げる。リリースの判断は、macOS・Windows・Linuxで主要機種と通常画像を確認し、旧エンジンを配布物から外せる段階で行う。
