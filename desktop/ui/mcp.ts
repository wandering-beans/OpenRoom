import type { Invoke, listen as listenEvent, BackendEvent } from './backend';
import type { McpRequest, UiState, ViewMode, McpResult, McpJob, ErrorHandler } from './models';
import { element as $ } from './dom';
import { t } from './i18n';
import type { LocalAction } from './mcp-workspace';
import type { PreferencesHandle } from './components/Preferences';
// MCP requests are acknowledged only after the desktop has applied the operation.
export async function startMcp({ invoke, listen, ready, state, prepare, select, view, refresh, imported, colorsUpdated, busy, error, preferences, workspace }: {
  invoke: Invoke; listen: typeof listenEvent; ready: boolean; state(): UiState; prepare(): Promise<void>;
  select(ids: number[]): Promise<void>; view(mode: ViewMode | 'develop'): Promise<void>; refresh(ids: number[]): Promise<void>;
  imported(ids: number[]): void; colorsUpdated(): void; busy(): boolean; error: ErrorHandler;
  preferences: PreferencesHandle; workspace(request: McpRequest, signal: AbortSignal): Promise<LocalAction | undefined>;
}) {

  let queue = Promise.resolve(), active = false, refreshPending = false;
  let current: {id:string; controller:AbortController} | undefined;
  async function handle(event: BackendEvent<{id: string}>) {
    const id = event.payload.id;
    const controller = new AbortController();
    current = {id, controller};
    let result: McpResult | null = null, failure: string | null = null, locked = false, priorInert = false;
    let afterReply: (() => Promise<void>) | undefined;
    try {
      const request = await invoke('mcp_claim', { id });
      if (request.name !== 'get_app_state') {
        if (active || busy() || document.querySelector('dialog[open]')) throw Error(t("画面が操作中です。未保存の編集やダイアログを確認してください。"));
        active = true; priorInert = $('app-shell').inert; $('app-shell').inert = true; locked = true;
        await prepare();
      }
      // The backend checks the deadline again after flushing pending GUI edits.
      // Ask locally before beginning. A late confirmation cannot revive a stopped or expired request.
      const local = await workspace(request, controller.signal);
      result = await invoke('mcp_execute', { id });
      if (local) {
        result = { ...result, ...await local.run() };
        if (result.ui_updated === false) refreshPending = true;
        afterReply = local.afterReply;
        if (local.refresh) {
          try { await refresh(result.updated_ids || []); result.ui_updated = true; }
          catch (failure) { result.ui_updated = false; result.ui_error = String(failure); refreshPending = true; }
        }
      }
      else if (request.name === 'get_app_state') result = { ...result, ...state() };
      else if (request.name === 'select_photos') { await select(request.arguments.ids); result = { ...result, ...state() }; }
      else if (request.name === 'set_view') { await view(request.arguments.view); result = { ...result, ...state() }; }
      else if (request.name === 'index_photo_colors') { if (result.updated) colorsUpdated(); }
      else if (!request.name.startsWith('start_') && request.name !== 'backup_catalog') {
        const newPhotos = request.name === 'import_photos' && Array.isArray(result.ids) ? result.ids as number[] : null;
        try { await refresh(newPhotos ?? result.updated_ids ?? []); result.ui_updated = true; }
        catch (failure) { result.ui_updated = false; result.ui_error = String(failure); refreshPending = true; }
        if (newPhotos?.length) imported(newPhotos);
      }
    } catch (caught) { failure = String(caught); }
    finally {
      try {
        await invoke('mcp_complete', { id, value: result, error: failure });
        if (!failure && afterReply) await afterReply();
      }
      catch (caught) { if (!failure) error(caught); }
      finally { current = undefined; if (locked) { active = false; $('app-shell').inert = priorInert; } }
    }
  }
  await listen<string>('mcp-request-closed', ({payload}) => {
    if (current?.id === payload) current.controller.abort();
  });
  await listen<{id: string}>('mcp-request', event => { queue = queue.then(() => handle(event)).catch(error); });
  await listen<McpJob>('mcp-job', event => {
    const job = event.payload;
    preferences.showJobStatus(`${job.kind}: ${job.status} ${job.error || ''}`);
    if (job.status !== 'running' && (job.kind === 'scan' || job.kind === 'metadata')) refreshPending = true;
  });
  // A completed background job must not discard manual metadata or in-progress gestures.
  setInterval(() => {
    if (!refreshPending || active || busy() || document.querySelector('dialog[open]')) return;
    refreshPending = false;
    queue = queue.then(async () => {
      if (active || busy()) { refreshPending = true; return; }
      const prior = $('app-shell').inert;
      active = true; $('app-shell').inert = true;
      try { await prepare(); await refresh([]); }
      catch { refreshPending = true; }
      finally { active = false; $('app-shell').inert = prior; }
    }).catch(error);
  }, 1000);
  preferences.showStatus(await invoke(ready ? 'mcp_ready' : 'mcp_status'));
}
