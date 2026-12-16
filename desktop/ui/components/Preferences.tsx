import { useEffect, useImperativeHandle, useRef, useState, type Ref } from 'react';
import { createRoot } from 'react-dom/client';
import { createPortal, flushSync } from 'react-dom';
import { command, listen, type Language, type McpStatus, type Unlisten } from '../backend';
import { errorText, language, t } from '../i18n';
import { UpdateSettings } from './UpdateSettings';
import licenseText from '../../../LICENSE?raw';

interface PreferencesActions {
  saveCatalogCopy?(): Promise<void>;
  changeLanguage(value: Language): Promise<void>;
  prepareUpdate(): Promise<void>;
  canAutoUpdate(): boolean;
  error(failure: unknown): void;
}
export interface PreferencesHandle {
  showStatus(status: McpStatus): void;
  showJobStatus(message: string): void;
}

function Preferences({ changeLanguage, saveCatalogCopy, prepareUpdate, canAutoUpdate, error, ref }: PreferencesActions & { ref: Ref<PreferencesHandle> }) {
  const dialog = useRef<HTMLDialogElement>(null);
  const [page, setPage] = useState('general');
  const pages = { general: t('一般'), updates: t('アップデート'), ai: t('AI連携'), license: t('ライセンス') };
  const [server, setServer] = useState<McpStatus | null>(null);
  const [draftPort, setDraftPort] = useState<string | null>(null);
  const port = draftPort ?? String(server?.port ?? 39127);
  const validPort = /^\d+$/.test(port) && Number(port) >= 1 && Number(port) <= 65535;
  const [pending, setPending] = useState('');
  const [actionError, setActionError] = useState('');
  const [token, setToken] = useState('');
  const tokenRequest = useRef(0);
  const [copied, setCopied] = useState<'url' | 'token' | null>(null);
  const copyTimer = useRef<number | undefined>(undefined);
  const [confirmRotate, setConfirmRotate] = useState(false);
  const [selectedLanguage, setSelectedLanguage] = useState<Language>(language);
  const [languagePending, setLanguagePending] = useState(false);
  const [copyingCatalog, setCopyingCatalog] = useState(false);
  const [languageStatus, setLanguageStatus] = useState('');
  const [jobStatus, setJobStatus] = useState('');
  const [updating, setUpdating] = useState(false);

  function clearToken() {
    tokenRequest.current++;
    setToken('');
    setConfirmRotate(false);
    window.clearTimeout(copyTimer.current);
    setCopied(null);
  }
  useImperativeHandle(ref, () => ({ showStatus: setServer, showJobStatus: setJobStatus }));

  useEffect(() => {
    async function open() {
      const choosingFirstCatalog = document.getElementById('catalog-setup')?.hidden === false;
      if ((document.getElementById('app-shell')?.inert && !choosingFirstCatalog)
        || document.body.dataset.catalogBusy || document.querySelector('dialog[open]')) return;
      setPage('general');
      dialog.current?.showModal();
      clearToken();
      setActionError('');
      setServer(null);
      setDraftPort(null);
      try { setServer(await command('mcp_status')); }
      catch (failure) { setActionError(errorText(failure)); }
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

  async function settingsAction(message: string, action: () => Promise<McpStatus>) {
    clearToken();
    setActionError('');
    setPending(message);
    try { setServer(await action()); }
    catch (failure) { setActionError(errorText(failure)); }
    finally { setPending(''); }
  }
  function configure(enabled: boolean, newPort: number, message: string) {
    return settingsAction(message, () => command('mcp_configure', { enabled, port: newPort }));
  }
  async function showToken() {
    if (token) { clearToken(); return; }
    const request = ++tokenRequest.current;
    try {
      const value = await command('mcp_token');
      if (request === tokenRequest.current) setToken(value);
    } catch (failure) { if (request === tokenRequest.current) setActionError(errorText(failure)); }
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
  async function copyConnection(field: 'url' | 'token') {
    if (!server) return;
    const request = tokenRequest.current;
    setActionError('');
    try {
      const value = field === 'url' ? server.url : await command('mcp_token');
      if (request !== tokenRequest.current) return;
      await copyText(value);
      if (request !== tokenRequest.current) return;
      window.clearTimeout(copyTimer.current);
      setCopied(field);
      copyTimer.current = window.setTimeout(() => setCopied(null), 1800);
    } catch (failure) { if (request === tokenRequest.current) setActionError(errorText(failure)); }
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
            {saveCatalogCopy && <button id="catalog-copy" disabled={languagePending || copyingCatalog}
              title={t('カタログと付属プレビューをコピー。原本と現像用キャッシュは含めません')}
              onClick={async () => {
                dialog.current?.close();
                setCopyingCatalog(true);
                try { await saveCatalogCopy(); }
                finally { setCopyingCatalog(false); }
              }}>{t('カタログのコピーを保存')}</button>}
          </section>
          <div id="settings-updates" hidden={page !== 'updates'}>
            <UpdateSettings prepareUpdate={prepareUpdate} setUpdating={setUpdating} warn={error} beginAutoUpdate={() => {
              if (!canAutoUpdate() || document.querySelector('dialog[open]:not(#preferences-dialog)')) return false;
              setPage('updates');
              if (!dialog.current?.open) dialog.current?.showModal();
              clearToken();
              return true;
            }} />
          </div>
          <section id="settings-ai" hidden={page !== 'ai'}>
            <h3 id="mcp-title">{pages.ai}</h3>
            <p>{t('同じPCのAIアプリから、開いているカタログの写真を編集・書き出しできます。')}</p>
            <fieldset id="mcp-settings" disabled={!!pending || !server}>
              <div className="mcp-card mcp-server-row">
                <div><strong>{t('MCPサーバー')}</strong>
                  <p id="mcp-status" role="status" data-running={!!server?.running && !pending}>
                    {pending || (!server ? (actionError ? t('状態を取得できません') : t('状態を確認中…')) : server.running ? t('接続受付中') : t('停止中'))}
                  </p>
                </div>
                <label className="mcp-switch">
                  <span aria-hidden="true">{server?.enabled ? t('オン') : t('オフ')}</span>
                  <input id="mcp-enabled" type="checkbox" role="switch" aria-label={t('MCPサーバーを有効にする')}
                    aria-describedby="mcp-status" checked={server?.enabled ?? false}
                    onChange={event => { const on = event.target.checked;
                      if (server) void configure(on, server.port, on ? t('起動中…') : t('停止しています…')); }} />
                </label>
              </div>
              {server?.error && <div className="mcp-error" role="alert">{server.error}
                {server.enabled && !server.running && <button onClick={() => configure(true, server.port, t('起動中…'))}>{t('再試行')}</button>}
              </div>}
              <h4>{t('接続情報')}</h4>
              <div className="mcp-card mcp-connection">
                <div className="mcp-info-row"><div><strong>{t('接続URL')}</strong><code id="mcp-url">{server?.url}</code></div>
                  <button id="mcp-copy-url" aria-live="polite" onClick={() => copyConnection('url')}>
                    {copied === 'url' ? t('✓ コピーしました') : t('URLをコピー')}</button></div>
                <div className="mcp-info-row"><div><strong>{t('認証トークン')}</strong><code id="mcp-token">{token || '•••• •••• ••••'}</code></div>
                  <button id="mcp-copy-token" aria-live="polite" onClick={() => copyConnection('token')}>
                    {copied === 'token' ? t('✓ コピーしました') : t('トークンをコピー')}</button></div>
              </div>
              <details className="mcp-details" onToggle={event => { if (!event.currentTarget.open) clearToken(); }}>
                <summary>{t('詳細設定')}</summary>
                <p className="panel-note">{t('有効状態を保存し、次回起動時にも接続を受け付けます。接続後の編集・書き出しはそのまま実行されます。')}</p>
                <div className="mcp-port-row"><label htmlFor="mcp-port">{t('ポート')}</label>
                  <input id="mcp-port" type="number" min="1" max="65535" value={port} onChange={event => setDraftPort(event.target.value)} />
                  <button id="mcp-apply" disabled={!validPort || Number(port) === server?.port}
                    onClick={() => server && configure(server.enabled, Number(port), t('ポートを変更中…'))}>{t('ポートを保存')}</button>
                </div>
                <p className="panel-note">{t('接続方式はStreamable HTTPです。Authorizationヘッダーに「Bearer 」とトークンを指定してください。再発行すると以前のトークンは使えなくなります。')}</p>
                <div className="mcp-actions">
                  <button id="mcp-show-token" onClick={showToken}>{token ? t('トークンを隠す') : t('トークンを表示')}</button>
                  <button id="mcp-rotate" onClick={() => setConfirmRotate(true)}>{t('トークンを再発行')}</button>
                </div>
                {confirmRotate && <div className="mcp-confirm">
                  <p>{t('再発行すると、以前のトークンは使えなくなります。')}</p>
                  <div className="mcp-actions"><button onClick={() => setConfirmRotate(false)}>{t('キャンセル')}</button>
                    <button onClick={() => settingsAction(t('再発行中…'), () => command('mcp_rotate'))}>{t('再発行する')}</button></div>
                </div>}
              </details>
            </fieldset>
            {actionError && <p className="mcp-error" role="alert">{actionError}</p>}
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
