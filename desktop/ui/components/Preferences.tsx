import { useEffect, useImperativeHandle, useRef, useState, type Ref } from 'react';
import { createRoot } from 'react-dom/client';
import { createPortal, flushSync } from 'react-dom';
import { command, listen, type Language, type McpStatus, type Unlisten } from '../backend';
import { errorText, language, t } from '../i18n';
import { UpdateSettings } from './UpdateSettings';
import licenseText from '../../../LICENSE?raw';

interface PreferencesActions {
  changeLanguage(value: Language): Promise<void>;
  prepareUpdate(): Promise<void>;
  canAutoUpdate(): boolean;
  error(failure: unknown): void;
}
export interface PreferencesHandle {
  showStatus(status: McpStatus): void;
  showJobStatus(message: string): void;
}

function Preferences({ changeLanguage, prepareUpdate, canAutoUpdate, error, ref }: PreferencesActions & { ref: Ref<PreferencesHandle> }) {
  const dialog = useRef<HTMLDialogElement>(null);
  const [page, setPage] = useState('general');
  const pages = { general: t('一般'), updates: t('アップデート'), ai: t('AI連携'), license: t('ライセンス') };
  const [enabled, setEnabled] = useState(false);
  const [port, setPort] = useState('39127');
  const [url, setUrl] = useState('');
  const [status, setStatus] = useState(t('停止中'));
  const [token, setToken] = useState('');
  const tokenRequest = useRef(0);
  const [tokenVisible, setTokenVisible] = useState(false);
  const [pending, setPending] = useState(false);
  const [selectedLanguage, setSelectedLanguage] = useState<Language>(language);
  const [languagePending, setLanguagePending] = useState(false);
  const [languageStatus, setLanguageStatus] = useState('');
  const [jobStatus, setJobStatus] = useState('');
  const [updating, setUpdating] = useState(false);

  function showStatus(value: McpStatus) {
    setEnabled(value.enabled);
    setPort(String(value.port));
    setUrl(value.url);
    setStatus(value.error || (value.running ? t('接続を受け付けています') : t('停止中')));
  }
  function clearToken() { tokenRequest.current++; setToken(''); setTokenVisible(false); }
  useImperativeHandle(ref, () => ({ showStatus, showJobStatus: setJobStatus }));

  useEffect(() => {
    async function open() {
      const choosingFirstCatalog = document.getElementById('catalog-setup')?.hidden === false;
      if ((document.getElementById('app-shell')?.inert && !choosingFirstCatalog)
        || document.body.dataset.catalogBusy || document.querySelector('dialog[open]')) return;
      setPage('general');
      dialog.current?.showModal();
      clearToken();
      try { showStatus(await command('mcp_status')); }
      catch (failure) { setStatus(errorText(failure)); }
    }
    let disposed = false;
    let unlisten: Unlisten | undefined;
    document.addEventListener('open-preferences', open);
    listen('open-preferences', open).then(stop => { if (disposed) stop(); else unlisten = stop; }).catch(error);
    return () => {
      disposed = true;
      unlisten?.();
      document.removeEventListener('open-preferences', open);
    };
  }, [error]);

  async function settingsAction(action: () => Promise<McpStatus>) {
    setPending(true);
    try { showStatus(await action()); clearToken(); }
    catch (failure) { setStatus(errorText(failure)); }
    finally { setPending(false); }
  }
  async function showToken() {
    try {
      const request = ++tokenRequest.current;
      const value = await command('mcp_token');
      if (dialog.current?.open && request === tokenRequest.current) { setToken(value); setTokenVisible(true); }
    } catch (failure) { setStatus(errorText(failure)); }
  }
  async function copyText(value: string) {
    try { await navigator.clipboard.writeText(value); }
    catch {
      const field = document.createElement('textarea');
      field.value = value;
      dialog.current!.append(field);
      field.select();
      const copied = document.execCommand('copy');
      field.remove();
      if (!copied) throw Error(t('コピーできません。表示された値を選択してコピーしてください。'));
    }
  }
  async function copyToken() {
    try { await copyText(await command('mcp_token')); setStatus(t('認証トークンをコピーしました')); }
    catch (failure) { setStatus(errorText(failure)); }
  }
  async function copyUrl() {
    try { await copyText(url); setStatus(t('接続URLをコピーしました')); }
    catch (failure) { setStatus(errorText(failure)); }
  }
  async function selectLanguage(value: Language) {
    setSelectedLanguage(value);
    setLanguagePending(true);
    try { await changeLanguage(value); }
    catch (failure) { setLanguageStatus(errorText(failure)); }
    finally { setSelectedLanguage(language); setLanguagePending(false); }
  }

  return <dialog id="preferences-dialog" ref={dialog} aria-labelledby="preferences-title" onClose={clearToken}
    onCancel={event => { if (updating) event.preventDefault(); }}>
    <h2 id="preferences-title">{t('環境設定')}</h2>
    <fieldset disabled={updating}>
      <div className="preferences-layout">
        <nav aria-label={t('環境設定')}>
          {Object.entries(pages).map(([id, label]) => <button key={id} id={'preferences-' + id}
            aria-current={page === id ? 'page' : undefined} aria-controls={'settings-' + id}
            onClick={() => { clearToken(); setPage(id); }}>{label}</button>)}
        </nav>
        <div className="preferences-content">
          <section id="settings-general" hidden={page !== 'general'}>
            <h3>{pages.general}</h3>
            <label className="language-setting" htmlFor="ui-language">{t('言語 / Language')}<select id="ui-language" value={selectedLanguage}
              disabled={languagePending} onChange={event => { void selectLanguage(event.target.value as Language); }}>
              <option value="ja">日本語</option><option value="en">English</option>
            </select></label>
            <p className="panel-note">{t('言語を変更すると、編集を保存して画面を再読み込みします。')}</p>
            <p id="language-status" role="status">{languageStatus}</p>
          </section>
          <div id="settings-updates" hidden={page !== 'updates'}>
            <UpdateSettings prepareUpdate={prepareUpdate} setUpdating={setUpdating} beginAutoUpdate={() => {
              if (!canAutoUpdate() || document.querySelector('dialog[open]:not(#preferences-dialog)')) return false;
              setPage('updates');
              if (!dialog.current?.open) dialog.current?.showModal();
              clearToken();
              return true;
            }} />
          </div>
          <section id="settings-ai" hidden={page !== 'ai'}>
            <h3 id="mcp-title">{pages.ai}</h3>
            <p>{t('同じPCのAIエージェントから、開いているカタログを操作できます。')}</p>
            <p id="mcp-status" role="status">{status}</p>
            <fieldset id="mcp-settings" disabled={pending}>
              <label className="mcp-enable"><input id="mcp-enabled" type="checkbox" checked={enabled} onChange={event => setEnabled(event.target.checked)} />{t('MCPサーバーを有効にする')}</label>
              <p className="panel-note">{t('有効状態を保存し、次回起動時にも接続を受け付けます。接続後の編集・書き出しはそのまま実行されます。')}</p>
              <label>{t('ポート')}<input id="mcp-port" type="number" min="1" max="65535" value={port} onChange={event => setPort(event.target.value)} /></label>
              <button id="mcp-apply" onClick={() => settingsAction(() => command('mcp_configure', { enabled, port: Number(port) }))}>{t('設定を適用')}</button>
              <label>{t('接続URL')}<input id="mcp-url" value={url} readOnly /></label><button id="mcp-copy-url" onClick={copyUrl}>{t('URLをコピー')}</button>
              <label>{t('認証トークン')}<input id="mcp-token" type={tokenVisible ? 'text' : 'password'} value={token} readOnly autoComplete="off" /></label>
              <div className="mcp-actions"><button id="mcp-show-token" onClick={showToken}>{t('表示')}</button><button id="mcp-copy-token" onClick={copyToken}>{t('トークンをコピー')}</button><button id="mcp-rotate" onClick={() => settingsAction(() => command('mcp_rotate'))}>{t('再発行')}</button></div>
              <p className="panel-note">{t('接続方式はStreamable HTTPです。Authorizationヘッダーに「Bearer 」とトークンを指定してください。再発行すると以前のトークンは使えなくなります。')}</p>
            </fieldset>
            <p id="mcp-job-status" role="status">{jobStatus}</p>
          </section>
          <div id="settings-license" hidden={page !== 'license'}>
            <section id="legal-notice" aria-labelledby="legal-title">
              <h3 id="legal-title">{t('ライセンス・無保証・免責')}</h3>
              <p>Copyright (C) 2026 OpenRoom contributors · GPL-3.0-or-later</p>
              <p>{t('OpenRoomは取得経路を問わず現状のまま無保証で提供します。使用前に写真原本とカタログをバックアップしてください。')}</p>
              <p>{t('法令により責任が求められる場合または書面で別途合意した場合を除き、開発者・著作権者・配布者は、使用または使用不能によって生じたデータの消失・破損などの損害について責任を負いません。')}</p>
              <p>{t('保証の否認と責任の制限はGPL第15〜17条に従います。法令により免除または制限できない責任は除きます。GPLの条件に従って複製・改変・再配布できます。')}</p>
              <details><summary>{t('GPLライセンス全文（英語）')}</summary><pre lang="en">{licenseText}</pre></details>
            </section>
          </div>
        </div>
      </div>
    <button id="mcp-close" onClick={() => dialog.current?.close()}>{t('閉じる')}</button>
    </fieldset>
  </dialog>;
}

export function createPreferences(actions: PreferencesActions): PreferencesHandle {
  const container = document.getElementById('preferences-root');
  if (!container) throw new Error('Missing preferences root');
  const handle = { current: null as PreferencesHandle | null };
  flushSync(() => createRoot(container).render(createPortal(<Preferences {...actions} ref={handle} />, document.body)));
  return {
    showStatus: status => handle.current!.showStatus(status),
    showJobStatus: message => handle.current!.showJobStatus(message),
  };
}
