import { WarningBanner } from './WarningBanner';

export function StartupScreen() {
  return <>
  <section id="startup-screen" className="startup-screen" role="status" aria-label="OpenRoomを起動しています">
    <div className="startup-identity">
      <h1><img draggable={false} src="branding/openroom-wordmark.png" width="650" height="143" alt="OpenRoom — RAW PHOTO EDITOR" /></h1>
    </div>
    <div id="startup-loading" className="startup-status"><div className="startup-track" aria-hidden="true"></div><span>カタログを読み込んでいます…</span></div>
    <div id="catalog-setup" className="catalog-setup" hidden>
      <h2>カタログを作成</h2>
      <button id="catalog-setup-new">新規作成</button>
      <button id="catalog-setup-open">既存のカタログを開く</button>
      <WarningBanner id="catalog-setup-error" />
    </div>
  </section>
  </>;
}
