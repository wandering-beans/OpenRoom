import { filmLooks } from '../models';
import { revealLabel, t } from '../i18n';
import { WarningBanner } from './WarningBanner';
import { PhotoRotationButtons } from './Library';

export function Workspace() {
  const switchHint = t('カタログを切り替えると、編集を保存して再起動します。');
  return <>
  <div id="app-shell" inert>
  <button id="toggle-modulebar" aria-label="モジュールバーを切り替え" aria-expanded="true" title="モジュールバー (F5)">▴</button>
  <header id="module-bar" className="module-bar">
    <div className="identity"><img draggable={false} className="app-mark" src="branding/openroom-icon-small.png" width="40" height="40" alt="" /><div><small>OpenRoom</small></div></div>
    <nav aria-label="モジュール">
      <button id="module-library" className="module" aria-current="page">ライブラリ</button>
      <button id="module-develop" className="module" title="現像 (D)">現像</button>
    </nav>
  </header>

  <div className="workspace-shell">
    <button id="toggle-sidebar" className="panel-edge" aria-label="左パネルを切り替え" aria-controls="sidebar" aria-expanded="true" />
    <div id="workspace" className="workspace">
      <aside id="sidebar" className="sidebar" aria-label="ライブラリとフォルダ">
        <details id="navigator-panel" className="navigator panel" open>
          <summary className="panel-heading"><h2>ナビゲーター</h2><div className="navigator-zoom tool-row"><button id="navigator-fit" aria-pressed="true">全体</button><button id="navigator-100" aria-pressed="false">100%</button><button id="navigator-50" aria-pressed="false">50%</button></div></summary>
          <div id="navigator-preview" className="navigator-preview"><img draggable={false} id="navigator-image" alt="選択した写真" hidden /><div id="navigator-viewport" aria-hidden="true" hidden></div><span id="navigator-empty">写真を選択してください</span></div>
          <div id="navigator-resize" className="panel-resize" role="separator" tabIndex={0} aria-label="ナビゲーターの高さ" aria-orientation="horizontal" aria-controls="navigator-preview" title="ドラッグまたは上下キーで高さを調整。ダブルクリックまたはEnterで元に戻す"></div>
        </details>
        <div className="sidebar-scroll">
          <details className="panel catalog-panel" open>
            <summary>カタログ</summary>
            <div className="catalog-identity">
              <svg className="ui-icon" viewBox="0 0 18 18" aria-hidden="true"><ellipse cx="9" cy="4" rx="6.5" ry="2.6" /><path d="M2.5 4v10c0 3.5 13 3.5 13 0V4M2.5 9c0 3.5 13 3.5 13 0" /></svg>
              <strong id="catalog-name" />
              <div className="catalog-actions">
                <button id="catalog-open" aria-label="既存のカタログを開く" title={t('既存のカタログを開く') + '\n' + switchHint}>
                  <svg className="ui-icon" viewBox="0 0 18 18" aria-hidden="true"><path d="M2 14.5V3.5h5L9 6h6v2M2 14.5l2.5-6H17l-2.5 6H2Z" /></svg>
                </button>
                <button id="catalog-new" aria-label="カタログを作成" title={t('カタログを作成') + '\n' + switchHint}>
                  <svg className="ui-icon" viewBox="0 0 18 18" aria-hidden="true"><path d="M2.5 9h13M9 2.5v13" /></svg>
                </button>
                <button id="catalog-location" aria-label={revealLabel} title={revealLabel}>
                  <svg className="ui-icon" viewBox="0 0 18 18" aria-hidden="true"><path d="M9 16c2-2.4 5.5-5.8 5.5-9A5.5 5.5 0 0 0 3.5 7c0 3.2 3.5 6.6 5.5 9Z" /><circle cx="9" cy="7" r="1.9" /></svg>
                </button>
              </div>
            </div>
            <button id="all" className="folder-row active">
              <svg className="ui-icon" viewBox="0 0 18 18" aria-hidden="true"><rect x="2" y="3" width="14" height="12" rx="1.4" /><path d="m2 13 4-4 3 3 3-4 4 4" /><circle cx="6" cy="6.5" r=".85" fill="currentColor" stroke="none" /></svg>
              <span>すべての写真</span><span id="catalog-count" className="folder-count" />
            </button>
          </details>
          <details id="folder-panel" className="panel folder-panel" open>
            <summary className="panel-heading"><h2>フォルダー</h2>
              <button id="toggle-folder-search" className="small-icon" aria-label="フォルダーをフィルタリング" aria-controls="folder-search" aria-expanded="false"><svg className="ui-icon" viewBox="0 0 24 24" aria-hidden="true"><circle cx="10.5" cy="10.5" r="6.5" /><path d="m16 16 5 5" /></svg></button>
              <button id="add-small" className="small-icon" aria-label="フォルダを追加"><svg className="ui-icon" viewBox="0 0 24 24" aria-hidden="true"><path d="M5 12h14M12 5v14" /></svg></button>
            </summary>
            <div id="folder-content">
            <label className="folder-search"><svg className="ui-icon" viewBox="0 0 24 24" aria-hidden="true"><circle cx="10.5" cy="10.5" r="6.5" /><path d="m16 16 5 5" /></svg><input id="folder-search" type="search" aria-label="フォルダーをフィルタリング" placeholder="フォルダーをフィルタリング" /></label>
            <div id="roots"></div>
            <p id="no-folders" className="panel-note" hidden>写真またはフォルダーを読み込んでください。</p>
            </div>
            <div id="folder-resize" className="panel-resize" role="separator" tabIndex={0} aria-label="フォルダーの高さ" aria-orientation="horizontal" aria-controls="folder-content" title="ドラッグまたは上下キーで高さを調整。ダブルクリックまたはEnterで元に戻す"></div>
          </details>
          <fieldset id="develop-left-controls" className="develop-left"><div id="develop-left-panels"></div>
            <details id="film-looks" className="panel film-looks"><summary>フィルムルック</summary>
              <button type="button" data-film-look="" aria-pressed="true">なし</button>
              {Object.entries(filmLooks).map(([id, name]) =>
                <button key={id} type="button" data-film-look={id} aria-pressed="false">{name}</button>)}
              <div id="develop-film" hidden></div>
              <p id="film-grain-override" className="panel-note" hidden>「効果」の粒子の適用量を0にすると、フィルムの粒を調整できます。</p>
            </details>
            <div id="develop-snapshots"></div>
          </fieldset>
          <details id="develop-history-panel" className="panel" hidden><summary>ヒストリー</summary><details className="history-options"><summary>履歴の操作</summary><label>履歴クリック時<select id="history-action"><option value="restore">復元</option><option value="reference">比較基準に指定</option><option value="rename">名前変更</option></select></label><input id="history-name" maxLength={80} placeholder="新しい名前" aria-label="新しい名前" hidden /></details><div id="develop-history-list"></div><p id="develop-history-empty" className="panel-note">編集履歴はまだありません。</p><button id="develop-history-more" hidden>以前の履歴を表示</button></details>
        </div>
        <div className="import-actions tool-row">
          <button id="add" aria-haspopup="dialog">
            <svg className="ui-icon" viewBox="0 0 24 24" aria-hidden="true"><path d="M12 2v13m-4-4 4 4 4-4M4 15v5h16v-5" /></svg>読み込み
          </button>
          <button id="export-selected" aria-haspopup="dialog" disabled>
            <svg className="ui-icon" viewBox="0 0 24 24" aria-hidden="true"><path d="M12 16V3m-4 4 4-4 4 4M4 15v5h16v-5" /></svg>書き出し
          </button>
        </div>
      </aside>
      <div id="sidebar-resize" className="panel-resize sidebar-resize" role="separator" tabIndex={0} aria-label="左パネルの幅" aria-orientation="vertical" aria-controls="sidebar" title="ドラッグまたは左右キーで幅を調整"></div>

      <main className="library-main">
        <section id="filter-panel" className="filter-panel" aria-label="ライブラリフィルター">
          <div className="filter-heading"></div><div id="filter-text"><label className="search"><input id="search" type="search" placeholder="名前・タグ・メモを検索" aria-label="名前・タグ・メモを検索" autoComplete="off" /><kbd>⌘ F</kbd></label><button id="scan" title="フォルダを再走査">↻ 再読み込み</button></div><div id="attribute-filters"></div><div id="metadata-filters"></div><div id="photo-color-filters" hidden></div>
        </section>
        <div id="progress" role="status" hidden><span id="progress-text"></span><button id="cancel">中止</button></div>
        <WarningBanner id="error" />
        <div id="ai-selection" hidden>AI選択 <button id="ai-selection-clear">絞り込みを解除</button></div>
        <div className="photo-stage">
          <section id="viewport" aria-label="写真一覧" tabIndex={0} hidden><div id="grid" role="group"></div></section>
          <section id="viewer" aria-label="ルーペ表示" tabIndex={0}>
            <svg id="develop-overlay" tabIndex={-1} aria-label="写真上の編集範囲"></svg><div id="image-area"><img draggable={false} id="compare-image" alt="比較基準" hidden /><img draggable={false} id="full-image" crossOrigin="anonymous" alt="" hidden /><img id="develop-region" draggable={false} alt="" hidden /><p id="view-message" role="status" hidden></p></div>
          </section>
          <section id="review-view" aria-label="写真の比較・選別" hidden>
            <div className="review-toolbar"><p id="review-message" role="status"></p><div id="compare-controls"><button id="compare-swap">入れ替え</button><button id="compare-promote" title="右の写真を左に移し、右に次の写真を表示します">右を左に移して次へ</button><label><input id="compare-linked" type="checkbox" defaultChecked />拡大・移動を連動</label></div></div>
            <div id="review-photos"></div>
          </section>
          <div id="empty" hidden><h1 id="empty-title">写真またはフォルダーを読み込んでください</h1><p id="empty-description">原本を移動せず、写真をカタログで管理できます。</p><button id="empty-add" aria-haspopup="dialog">読み込み…</button></div>
        </div>
        <div className="view-tools" aria-label="表示ツール">
          <div className="library-actions">
            <div className="view-modes tool-row"><button id="grid-view" className="tool" aria-label="グリッド表示" aria-pressed="false" title="グリッド表示 (G)"><svg className="ui-icon" viewBox="0 0 24 24" aria-hidden="true"><rect x="3" y="4" width="18" height="16" rx="1" /><path d="M9 4v16M15 4v16M3 12h18" /></svg></button><button id="loupe-view" className="tool active" aria-label="ルーペ表示" aria-pressed="true" title="ルーペ表示 (E)"><svg className="ui-icon" viewBox="0 0 24 24" aria-hidden="true"><rect x="3" y="4" width="18" height="16" rx="1" /><rect x="6" y="7" width="12" height="10" /></svg></button><button id="compare-view" className="tool" aria-label="比較表示" aria-pressed="false" title="比較表示 (C)"><svg className="ui-icon" viewBox="0 0 24 24" aria-hidden="true"><rect x="2" y="5" width="8" height="14" rx="1" /><rect x="14" y="5" width="8" height="14" rx="1" /><path d="M12 3v18" /></svg></button><button id="survey-view" className="tool" aria-label="選別表示" aria-pressed="false" title="選別表示 (N)"><svg className="ui-icon" viewBox="0 0 24 24" aria-hidden="true"><rect x="3" y="4" width="8" height="7" rx="1" /><rect x="14" y="4" width="7" height="7" rx="1" /><rect x="6" y="14" width="12" height="6" rx="1" /></svg></button></div>
            <span className="tool-divider"></span>
            <div id="photo-flags" className="tool-row" aria-label="選択した写真のフラグ"><button data-flag="1" title="採用 (P)" aria-label="採用"><svg className="ui-icon" viewBox="0 0 24 24" aria-hidden="true"><path fill="currentColor" d="M5 21V3m0 1c5-4 9 4 14 0v10c-5 4-9-4-14 0" /></svg></button><button data-flag="-1" title="除外 (X)" aria-label="除外"><svg className="ui-icon" viewBox="0 0 24 24" aria-hidden="true"><path d="M5 21V3m0 1c5-4 9 4 14 0v7M14 14l7 7m0-7-7 7" /></svg></button></div>
            <select id="photo-label" aria-label="カラーラベル"><option value="">ラベルなし</option><option value="red">レッド</option><option value="yellow">イエロー</option><option value="green">グリーン</option><option value="blue">ブルー</option><option value="purple">パープル</option></select>
            <div id="rating-stars" className="rating-stars" aria-label="選択した写真の評価"><button data-rating="1" aria-label="評価1"><svg className="ui-icon" viewBox="0 0 24 24" aria-hidden="true"><path d="m12 3 2.8 5.7 6.2.9-4.5 4.4 1.1 6.2-5.6-3-5.6 3 1.1-6.2L3 9.6l6.2-.9Z" /></svg></button><button data-rating="2" aria-label="評価2"><svg className="ui-icon" viewBox="0 0 24 24" aria-hidden="true"><path d="m12 3 2.8 5.7 6.2.9-4.5 4.4 1.1 6.2-5.6-3-5.6 3 1.1-6.2L3 9.6l6.2-.9Z" /></svg></button><button data-rating="3" aria-label="評価3"><svg className="ui-icon" viewBox="0 0 24 24" aria-hidden="true"><path d="m12 3 2.8 5.7 6.2.9-4.5 4.4 1.1 6.2-5.6-3-5.6 3 1.1-6.2L3 9.6l6.2-.9Z" /></svg></button><button data-rating="4" aria-label="評価4"><svg className="ui-icon" viewBox="0 0 24 24" aria-hidden="true"><path d="m12 3 2.8 5.7 6.2.9-4.5 4.4 1.1 6.2-5.6-3-5.6 3 1.1-6.2L3 9.6l6.2-.9Z" /></svg></button><button data-rating="5" aria-label="評価5"><svg className="ui-icon" viewBox="0 0 24 24" aria-hidden="true"><path d="m12 3 2.8 5.7 6.2.9-4.5 4.4 1.1 6.2-5.6-3-5.6 3 1.1-6.2L3 9.6l6.2-.9Z" /></svg></button></div>
          </div>
          <div id="develop-view-tools" className="develop-actions tool-row"><button id="develop-before" aria-pressed="false" title="変更前と比較">変更前と比較</button><button id="develop-undo" aria-label="取り消し" title="取り消し"><svg className="ui-icon" viewBox="0 0 24 24" aria-hidden="true"><path d="m8 4-5 5 5 5M3 9h10a7 7 0 0 1 7 7v4" /></svg></button><button id="develop-redo" aria-label="やり直し" title="やり直し"><svg className="ui-icon" viewBox="0 0 24 24" aria-hidden="true"><path d="m16 4 5 5-5 5m5-5H11a7 7 0 0 0-7 7v4" /></svg></button></div>
          <div id="loupe-tools" className="loupe-tools tool-row"><button id="zoom-out" aria-label="縮小"><svg className="ui-icon" viewBox="0 0 24 24" aria-hidden="true"><path d="M5 12h14" /></svg></button><span id="zoom-level" aria-label="表示倍率"></span><button id="zoom-in" aria-label="拡大"><svg className="ui-icon" viewBox="0 0 24 24" aria-hidden="true"><path d="M5 12h14M12 5v14" /></svg></button><button id="high-quality" hidden title="表示倍率を保ったまま原寸で読み込む">原寸で読み込む</button></div>
          <div id="photo-rotation" className="loupe-tools tool-row" aria-label="写真の回転"><PhotoRotationButtons /></div>
          <div id="grid-tools" className="grid-tools" hidden><span id="similar-color-order" hidden>色が近い順</span><select id="sort" aria-label="並び順"><option value="name">名前順</option><option value="added">登録日順</option><option value="modified">更新日順</option><option value="size">サイズ順</option></select><button id="descending" aria-label="昇順・降順" aria-pressed="false">↑</button><label className="thumbnail-size">サムネール<input id="tile-size" type="range" min="150" max="500" defaultValue="400" step="10" aria-label="サムネイルの大きさ" /></label></div>
          <div className="develop-save-tools tool-row"><p id="develop-status" role="status">写真を選択してください</p><button id="develop-reload" hidden>変更を破棄して読み直す</button><button id="develop-save">今すぐ保存</button></div>
          <button id="toggle-filters" className="toolbar-end" aria-label="ライブラリフィルターを切り替え" aria-expanded="false" title={"ライブラリフィルター (\\\\)"}><svg className="ui-icon" viewBox="0 0 24 24" aria-hidden="true"><circle cx="10.5" cy="10.5" r="6.5" /><path d="m16 16 5 5" /></svg></button>
        </div>
      </main>

      <aside id="develop-panel" className="develop-panel" aria-label="現像設定" hidden>
        <div className="develop-scroll">
        <details className="panel histogram-panel" open>
          <summary>
            <span className="clip-report">
              <span id="develop-clip-shadows" className="histogram-clip" role="img" aria-label="黒つぶれ：未取得" title="黒つぶれ：未取得"><span>黒つぶれ</span></span>
              <span id="develop-clip-highlights" className="histogram-clip" role="img" aria-label="白飛び：未取得" title="白飛び：未取得"><span>白飛び</span></span>
            </span>
            ヒストグラム
          </summary>
          <div className="histogram-frame">
            <div className="histogram-plot">
              <svg id="develop-histogram" viewBox="0 0 255 90" preserveAspectRatio="none" aria-label="RGBヒストグラム" role="img"><polygon id="develop-hist-0" /><polygon id="develop-hist-1" /><polygon id="develop-hist-2" /><polygon id="develop-hist-common" /></svg>
            </div>
            <div id="develop-photo-info" aria-label="撮影情報"><span data-photo-field="ISO">—</span><span data-photo-field="焦点距離">—</span><span data-photo-field="絞り">—</span><span data-photo-field="シャッター速度">—</span></div>
          </div>
        </details>
        <div id="develop-toolstrip" className="develop-toolstrip tool-row"></div>
        <fieldset id="develop-controls" disabled>
          <div id="develop-tools-layout"></div>
          <details className="panel" open><summary>基本補正</summary><label className="develop-check"><input id="develop-mono" type="checkbox" />白黒</label><div id="develop-basic" className="develop-group"></div></details>
          <details id="tone-curve-panel" className="panel" open><summary>トーンカーブ</summary><div id="curve-channel-buttons" role="group" aria-label="トーンカーブのチャンネル"><button data-channel="0" aria-label="RGBカーブ"><svg className="ui-icon" viewBox="0 0 24 24" aria-hidden="true"><circle cx="12" cy="12" r="6" fill="currentColor" stroke="none" /></svg></button><button data-channel="1" aria-label="赤カーブ"><svg className="ui-icon" viewBox="0 0 24 24" aria-hidden="true"><circle cx="12" cy="12" r="6" fill="currentColor" stroke="none" /></svg></button><button data-channel="2" aria-label="緑カーブ"><svg className="ui-icon" viewBox="0 0 24 24" aria-hidden="true"><circle cx="12" cy="12" r="6" fill="currentColor" stroke="none" /></svg></button><button data-channel="3" aria-label="青カーブ"><svg className="ui-icon" viewBox="0 0 24 24" aria-hidden="true"><circle cx="12" cy="12" r="6" fill="currentColor" stroke="none" /></svg></button></div><select hidden id="develop-curve-channel" aria-label="カーブのチャンネル"><option value="0">RGB</option><option value="1">レッド</option><option value="2">グリーン</option><option value="3">ブルー</option></select><svg className="tone-curve" viewBox="0 0 256 256" tabIndex={0} role="application" aria-label="ポイントトーンカーブ。クリックで追加、ドラッグで調整、Deleteで削除"><path d="M64 0V256M128 0V256M192 0V256M0 64H256M0 128H256M0 192H256" /><polyline id="develop-curve-line" /><g id="curve-handles"></g></svg><div id="curve-point-controls"><label>入力<input id="curve-input" type="number" min="0" max="255" /></label><label>出力<input id="curve-output" type="number" min="0" max="255" /></label><button id="curve-delete">点を削除</button><button id="curve-reset">直線に戻す</button>
            <button type="button" id="curve-copy">カーブをコピー</button>
            <button type="button" id="curve-paste" disabled>カーブを貼り付け</button>
          </div><div id="develop-curves" className="develop-group" hidden></div></details>
          <details className="panel"><summary>カラーミキサー</summary><select id="develop-mixer-channel" aria-label="ミキサーの色"><option value="0">レッド</option><option value="1">オレンジ</option><option value="2">イエロー</option><option value="3">グリーン</option><option value="4">アクア</option><option value="5">ブルー</option><option value="6">パープル</option><option value="7">マゼンタ</option></select><div id="develop-mixer" className="develop-group"></div></details>
          <details id="color-grading-panel" className="panel"><summary>カラーグレーディング</summary><div id="develop-grading"></div></details>
          <details className="panel"><summary>ディテール</summary><div id="develop-detail" className="develop-group"></div><button type="button" id="develop-ai-denoise" aria-haspopup="dialog" hidden>AIノイズ除去…</button></details>
          <details id="lens-correction-panel" className="panel"><summary>レンズ補正</summary>
            <label className="develop-check"><input id="develop-lens-profile" type="checkbox" />レンズプロファイル補正</label>
            <select id="develop-lens-model" aria-label="撮影レンズ" hidden></select>
            <p id="develop-lens-status" className="panel-note"></p>
            <label className="develop-check"><input id="develop-ca-auto" type="checkbox" />色収差を自動補正</label>
            <div id="develop-lens" className="develop-group"></div>
            <label className="develop-check"><input id="develop-defringe" type="checkbox" />フリンジを除去</label>
            <div id="develop-fringe" className="develop-group"></div>
          </details>
          <details className="panel"><summary>変形</summary><div id="develop-geometry" className="develop-group"></div></details>
          <details className="panel"><summary>効果</summary><div id="develop-effects" className="develop-group"></div></details>
          <div className="develop-actions"><button id="develop-copy">設定をコピー</button><button id="develop-paste">貼り付け</button></div>
        </fieldset>
        </div>
        <fieldset id="mask-palette" hidden aria-label="マスクレイヤー"></fieldset>
        <div className="develop-bottom"><div className="develop-actions">
          <fieldset id="sync-bar" disabled />
          <button id="develop-reset">全補正をリセット</button>
        </div><small id="sync-limit" role="status" hidden>同期先は10,000枚まで選択できます。</small></div>
      </aside>
      <aside id="library-inspector" className="library-inspector" aria-label="選択した写真の詳細" hidden>
        <details className="panel" open><summary>クイック情報</summary><div id="selection-empty" className="panel-note">写真を選択してください。</div><div id="selection-content" hidden><h2 id="selection-name"></h2><form id="annotation-form"><label>評価<select id="annotation-rating"><option value="0">未評価</option><option value="1">★</option><option value="2">★★</option><option value="3">★★★</option><option value="4">★★★★</option><option value="5">★★★★★</option></select></label><label>キーワード<input id="annotation-tags" maxLength={25600} placeholder="旅行, 作品候補" /></label><label>メモ<textarea id="annotation-memo" rows={3} maxLength={65536}></textarea></label><button id="annotation-save" type="submit">保存</button><span id="annotation-status" role="status"></span></form></div></details>
        <details className="panel" open><summary>メタデータ</summary><p id="photo-status" className="panel-note"></p><dl id="photo-details"></dl></details>
        <details className="panel"><summary>ファイル情報</summary><dl id="selection-details"></dl><button id="selection-reveal" className="reveal-button">保存場所を開く</button></details>
      </aside>
    </div>
    <button id="toggle-inspector" className="panel-edge" aria-label="右パネルを切り替え" aria-controls="library-inspector" aria-expanded="false" />
  </div>

  <div id="filmstrip-bar" className="filmstrip-bar"><div className="filmstrip-navigation"><button id="film-grid" aria-label="グリッド表示に切り替え"><svg className="ui-icon" viewBox="0 0 24 24" aria-hidden="true"><rect x="3" y="4" width="18" height="16" rx="1" /><path d="M9 4v16M15 4v16M3 12h18" /></svg></button><button id="film-previous" aria-label="前の写真へ"><svg className="ui-icon" viewBox="0 0 24 24" aria-hidden="true"><path d="m10 5-7 7 7 7M3 12h18" /></svg></button><button id="film-next" aria-label="次の写真へ"><svg className="ui-icon" viewBox="0 0 24 24" aria-hidden="true"><path d="m14 5 7 7-7 7M21 12H3" /></svg></button></div><h1 id="title">すべての写真</h1><span id="result-count">カタログを読み込み中</span><span id="selection-count"></span><span id="view-title"></span><label className="filmstrip-filter">フィルター：<select id="rating-filter" aria-label="評価で絞り込み"><option value="">フィルターオフ</option><option value="0">未評価</option><option value="1">★</option><option value="2">★★</option><option value="3">★★★</option><option value="4">★★★★</option><option value="5">★★★★★</option></select></label></div>
  <section id="filmstrip" aria-label="フィルムストリップ" tabIndex={0}><div id="filmstrip-track"></div></section>
  <footer><span id="status">準備中</span><button id="toggle-filmstrip" className="panel-edge" aria-label="フィルムストリップを切り替え" aria-controls="filmstrip-bar filmstrip" aria-expanded="true" /></footer>
  <dialog id="import-dialog" aria-labelledby="import-title">
    <h2 id="import-title">読み込み</h2>
    <button id="import-photos" className="import-option">
      <svg className="ui-icon" viewBox="0 0 24 24" aria-hidden="true"><rect x="3" y="4" width="18" height="16" rx="2" /><circle cx="8" cy="9" r="1.5" /><path d="m4 17 5-5 3 3 4-5 5 6" /></svg>
      <span><strong>写真を選択…</strong><small>選んだ写真だけを追加</small></span>
    </button>
    <button id="import-folders" className="import-option">
      <svg className="ui-icon" viewBox="0 0 24 24" aria-hidden="true"><path d="M3 7V5a1 1 0 0 1 1-1h5l2 3h9a1 1 0 0 1 1 1v11a1 1 0 0 1-1 1H4a1 1 0 0 1-1-1V7Z" /></svg>
      <span><strong>フォルダーを選択…</strong><small>サブフォルダーの写真もまとめて追加</small></span>
    </button>
    <form method="dialog"><button>キャンセル</button></form>
  </dialog>
  <dialog id="relink-dialog" aria-labelledby="relink-message"><p id="relink-message">サブフォルダを含めて原本を検索中…</p><button id="relink-cancel">中止</button></dialog>
  <dialog id="discard-dialog" aria-labelledby="discard-title" aria-describedby="discard-message"><form method="dialog"><h2 id="discard-title">未保存の変更</h2><p id="discard-message"></p><div><button value="cancel" autoFocus>キャンセル</button><button value="discard">変更を破棄</button></div></form></dialog>
  </div>
  </>;
}
