import { useLayoutEffect, useState } from 'react';
import { createPortal } from 'react-dom';
import { t } from '../i18n';
import { element as $ } from '../dom';

function RecipePanel({kind}: {kind: 'preset' | 'snapshot'}) {
  const preset = kind === 'preset';
  const label = t(preset ? 'プリセット' : 'スナップショット');
  const [editor, setEditor] = useState<'new' | 'manage' | null>(null);
  useLayoutEffect(() => {
    if (!editor) return;
    const input = $(preset ? 'recipe-name' : 'snapshot-name');
    input.value = editor === 'new' ? '' : $(preset ? 'user-presets' : 'snapshot-list').querySelector('.recipe-row[aria-pressed=true] span')?.textContent ?? '';
    input.focus();
    input.select();
  }, [editor, preset]);
  return <details className="panel recipe-panel" id={preset ? 'presets-panel' : 'snapshots-panel'} open={preset}>
    <summary>{label}</summary>
    <div className="recipe-commands">
      <button aria-label={t('{0}を作成', label)} aria-expanded={editor === 'new'} onClick={() => setEditor(editor === 'new' ? null : 'new')}>＋</button>
      <button aria-label={t('{0}を管理', label)} aria-expanded={editor === 'manage'} onClick={() => setEditor(editor === 'manage' ? null : 'manage')}>⋯</button>
    </div>
    <div className="recipe-list" id={preset ? 'user-presets' : 'snapshot-list'} aria-label={label} />
    {!preset && <div className="recipe-actions"><button id="snapshot-compare">{t('比較')}</button><button id="snapshot-end" hidden>{t('比較を終了')}</button><button id="snapshot-restore">{t('復元')}</button></div>}
    <div className="recipe-editor" data-mode={editor} hidden={!editor}>
      <input id={preset ? 'recipe-name' : 'snapshot-name'} maxLength={80} aria-label={t('{0}名',label)} placeholder={t('{0}名',label)} />
      {preset && <details hidden={editor !== 'new'}><summary>{t('保存する補正')}</summary><div id="copy-fields" className="workflow-fields" /><button id="fields-modified">{t('変更済みのグループを選択')}</button></details>}
      <div className="recipe-actions" hidden={editor !== 'new'}><button id={kind+'-save'}>{t('保存')}</button></div>
      <div className="recipe-actions" hidden={editor !== 'manage'}>
        <button id={kind+'-rename'}>{t('名前変更')}</button><button id={kind+'-delete'}>{t('削除')}</button>
        {preset && <><button id="preset-import">{t('読み込み…')}</button><button id="preset-export">{t('書き出し…')}</button></>}
      </div>
    </div>
    {!preset && <details className="comparison-options"><summary>{t('比較設定')}</summary><div className="tool-options">
      <label>{t('比較表示')}<select id="compare-mode"><option value="">{t('なし')}</option><option value="side">{t('左右に比較')}</option><option value="split">{t('分割して比較')}</option></select></label>
      <button id="compare-current">{t('現在の状態を比較基準に')}</button><button id="compare-default">{t('初期状態を比較基準に')}</button>
    </div></details>}
  </details>;
}

export function RecipePanels() {
  return <>
    {createPortal(<RecipePanel kind="preset" />, $('develop-left-panels'))}
    {createPortal(<RecipePanel kind="snapshot" />, $('develop-snapshots'))}
    {createPortal(<><label><input id="auto-sync" type="checkbox" />{t('自動同期')}</label>
      <button id="sync-open" aria-haspopup="dialog">{t('同期')}</button>
      <small id="sync-hint">{t('複数選択で有効')}</small>
      <dialog id="sync-dialog" aria-labelledby="sync-heading"><h2 id="sync-heading">{t('選択写真に同期')}</h2>
        <p id="sync-targets" /><div id="sync-fields" className="workflow-fields" />
        <button id="sync-modified">{t('変更済みのグループを選択')}</button>
        <div className="recipe-actions"><button onClick={() => $<HTMLDialogElement>('sync-dialog').close()}>{t('キャンセル')}</button><button id="develop-sync">{t('同期')}</button></div>
      </dialog></>, $('sync-bar'))}
  </>;
}
