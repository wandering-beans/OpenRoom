import { PreviewSource, workflow, type CatalogRemoval, type FolderSelection, type TrashPlan, type Invoke } from './backend';
import type { McpRequest, McpResult, Point, Query, SettingsPatch } from './models';
import { sampleBase } from './components/FilmBasePicker';
import { repairGeometry } from './develop-tools';
import { straightenedAngle } from './straighten';
import { sampleSource } from './repair-tool';
import { language, t } from './i18n';

export interface LocalAction {
  run(): Promise<McpResult>;
  refresh?: boolean;
  afterReply?(): Promise<void>;
}

type Args = McpRequest['arguments'];
type Confirm = (message: string, action: string) => Promise<boolean>;

export function requireInput(condition: unknown, message: string): asserts condition {
  if (!condition) throw Error(message);
}
export function isPoint(value: unknown): value is Point {
  return Array.isArray(value) && value.length === 2 && value.every(n => Number.isFinite(n) && n >= 0 && n <= 1);
}
function validIds(ids: unknown): ids is number[] {
  return Array.isArray(ids) && ids.length > 0 && ids.length <= 10000 &&
    ids.every(id => Number.isSafeInteger(id) && id > 0) && new Set(ids).size === ids.length;
}
export function requestedFolder(a: Args): FolderSelection {
  requireInput(a.folder == null || typeof a.folder === 'string', 'Invalid folder');
  if (a.root_ids != null) {
    requireInput(a.root_id == null && validIds(a.root_ids) && a.folder, 'Invalid parent folder or root IDs');
    return {kind:'parent', path:a.folder, root_ids:a.root_ids};
  }
  requireInput(Number.isSafeInteger(a.root_id) && a.root_id! > 0, 'Invalid root ID');
  return {kind:'folder', path:a.folder ?? '', root_id:a.root_id!};
}
export function visibleFilter(input: Partial<Query> = {}): Query {
  const defaults: Query = {ids:[], text:'', root_id:null, folder:null, rating:null, sort:'name', descending:false,
    flags:[], labels:[], extensions:[], metadata:{}, rating_mode:'gte'};
  requireInput(input && typeof input === 'object' && !Array.isArray(input) &&
    Object.keys(input).every(key => key === 'photo_color' || Object.hasOwn(defaults,key)), 'Unsupported visible filter');
  const q = {...defaults, ...input};
  requireInput((q.rating == null || Number.isInteger(q.rating) && q.rating >= 0 && q.rating <= 5) &&
    Array.isArray(q.labels) && q.labels.every(s => ['', 'red','yellow','green','blue','purple'].includes(s)), 'Invalid rating or color label');
  return q;
}

async function measure(invoke: Invoke, args: Args): Promise<McpResult> {
  const {id, kind, point, index} = args;
  requireInput(Number.isSafeInteger(id) && id > 0 && ['gray_point','film_base','straighten','repair_source'].includes(kind || ''), 'Invalid photo or measurement');
  const {settings, defaults, revision} = await invoke('get_develop', {id});
  if (kind === 'gray_point' || kind === 'film_base') requireInput(isPoint(point), 'Expected a normalized [x,y] point');
  if (kind === 'gray_point') return {id, revision, patch:await invoke('gray_point_patch', {id, settings, point:point!})};
  const recipe = structuredClone(kind === 'film_base' ? defaults : settings);
  if (kind === 'film_base') recipe.film_base = [255,255,255];
  if (kind === 'repair_source') Object.assign(recipe, repairGeometry);
  if (kind === 'repair_source' || kind === 'straighten') {
    recipe.crop = [0,0,1,1]; recipe.constrain_crop = false;
  }
  const frame = await invoke('recipe_thumbnail', {id, settings:recipe, bound:1600});
  let patch: SettingsPatch;
  const source = new PreviewSource(), image = new Image();
  try {
    image.crossOrigin = 'anonymous';
    image.src = source.get(frame); await image.decode();
    if (kind === 'film_base') {
      const base = sampleBase(image, point!);
      requireInput(base, 'Choose an unclipped area of film base');
      patch = {film_base:base};
    } else if (kind === 'straighten') {
      const angle = straightenedAngle(image, settings.angle);
      requireInput(angle != null, 'No horizontal or vertical reference found');
      patch = {angle};
    } else {
      requireInput(kind === 'repair_source' && index != null && Number.isInteger(index) && settings.repairs[index], 'Expected an existing repair index');
      const repairs = structuredClone(settings.repairs), spot = repairs[index];
      spot.source = sampleSource(spot, settings, true, image, {width:image.naturalWidth, height:image.naturalHeight});
      patch = {repairs};
    }
  } finally { source.clear(); }
  return {id, revision, patch};
}

// Only fixed, application-specific commands are reachable. No MCP tool can accept a local dialog.
export async function prepareWorkspaceAction(request: McpRequest, invoke: Invoke, confirm: Confirm,
  rememberPhoto: () => void, remove:(selection:CatalogRemoval, plan?:TrashPlan, generation?:number) => Promise<McpResult>): Promise<LocalAction | undefined> {
  const a = request.arguments;
  const ask = async (message: string, action: string) => {
    if (!await confirm(message, action)) throw Error(t('キャンセル'));
  };
  switch (request.name) {
    case 'measure_photo':
      return {run:() => measure(invoke, a)};
    case 'request_photo_removal': {
      requireInput(a.mode === 'trash' || a.mode === 'catalog', 'Expected catalog or trash');
      const trash = a.mode === 'trash';
      if (a.ids != null) requireInput(validIds(a.ids) && a.root_id == null && a.root_ids == null && a.folder == null,
        'Specify either photo IDs or a catalog folder');
      const selection = a.ids != null ? {kind:'photos' as const, ids:a.ids} : requestedFolder(a);
      const plan = await invoke('plan_disk_removal', {selection});
      const {ids} = plan;
      requireInput(ids.length > 0 || !trash && selection.kind !== 'photos', 'No photos to remove');
      const roots = await invoke('roots');
      const joinPath = (root:string, path:string) => path ? root.replace(/[/\\]$/, '') + (root.includes('\\') ? '\\' : '/') + path : root;
      let folder = '';
      if (selection.kind === 'folder') {
        const root = roots.find(root => root.id === selection.root_id);
        requireInput(root, 'Unknown root ID');
        folder = joinPath(root.path, selection.path);
      } else if (selection.kind === 'parent') folder = selection.path;
      const names = await Promise.all(ids.slice(0,5).map(async id => {
        const {item} = await invoke('detail', {id});
        const root = roots.find(root => root.id === item.root_id)?.path;
        return root ? joinPath(root, item.path) : item.path;
      }));
      const title = trash ? t('ゴミ箱に移動') : t('カタログから削除');
      const scope = folder ? t('フォルダー「{0}」内の登録写真{1}枚（サブフォルダーを含む）', folder, ids.length) : t('{0}枚の写真', ids.length);
      const target = [scope, ...names, ...(ids.length > names.length ? ['…'] : [])].join('\n');
      await ask(trash ? t('{0}の原本をゴミ箱に移動します。プレビュー、現像設定、編集履歴、評価もカタログから削除します。原本をゴミ箱から戻しても、これらの登録情報は戻りません。', target)
        : t('{0}をカタログから削除します。原本ファイルは削除しません。プレビュー、現像設定、編集履歴、評価などの登録情報は削除され、元に戻せません。', target), title);
      return {run:() => remove(selection, trash ? plan : undefined, plan.generation)};
    }
    case 'request_catalog_switch': {
      requireInput(typeof a.create === 'boolean', 'Expected create');
      await ask(a.create ? t('新しいカタログの保存場所を選ぶと、OpenRoomを再起動して開きます。') :
        t('既存のカタログを選ぶと、OpenRoomを再起動して開きます。'), t('カタログを選択'));
      const path = await invoke('choose_catalog', {create:a.create, pickOnly:true});
      requireInput(path, t('キャンセル'));
      return {run:async () => {
        const selected = await invoke('select_picked_catalog', {create:a.create!, path});
        rememberPhoto(); return {catalog:selected, restart_requested:true};
      }, afterReply:() => invoke('restart_catalog')};
    }
    case 'request_update': {
      requireInput(a.install == null || typeof a.install === 'boolean', 'Invalid install option');
      const update = await invoke('check_app_update');
      if (!update || !a.install) return {run:async () => ({update})};
      await ask(t('OpenRoom {0} をインストールして再起動します。', update.version), t('更新して再起動'));
      return {run:async () => { rememberPhoto(); return {version:update.version, installation_requested:true}; },
        afterReply:async () => { await invoke('install_app_update', {expectedVersion:update.version, automatic:false}); await invoke('restart_catalog'); }};
    }
    case 'preferences_action': {
      if (a.action === 'read') return {run:async () => ({language, version:await invoke('app_version'), automatic_updates:await invoke('get_auto_update'), server:await invoke('mcp_status')})};
      if (a.action === 'auto_update') {
        requireInput(typeof a.enabled === 'boolean', 'Expected enabled');
        if (a.enabled) await ask(t('次回以降の起動時に、更新があればインストールしてOpenRoomを再起動します。'), t('起動時に自動更新'));
        return {run:async () => {
          await invoke('set_auto_update',{enabled:a.enabled!});
          document.dispatchEvent(new CustomEvent('auto-update-changed', {detail:a.enabled}));
          return {enabled:a.enabled};
        }};
      }
      if (a.action === 'language') {
        requireInput(a.language === 'en' || a.language === 'ja', 'Invalid language');
        return {run:async () => { await invoke('set_language',{language:a.language!}); rememberPhoto(); return {language:a.language}; },
          afterReply:async () => location.reload()};
      }
      requireInput(['port','stop','rotate_token'].includes(a.action || ''), 'Unknown preference');
      if (a.action === 'port') requireInput(Number.isInteger(a.port) && a.port! > 0 && a.port! <= 65535, 'Invalid port');
      const label = a.action === 'stop' ? t('MCPサーバーを停止') : a.action === 'port' ? t('ポートを保存') + ' ' + a.port : t('トークンを再発行');
      await ask(t('MCP接続の設定を変更します。') + '\n' + label, label);
      return {run:async () => ({change_requested:a.action}), afterReply:async () => {
        const previous = await invoke('mcp_status');
        requireInput(previous.running, 'Enable MCP in OpenRoom first');
        const status = a.action === 'rotate_token' ? await invoke('mcp_rotate') :
          await invoke('mcp_configure',{enabled:a.action !== 'stop', port:a.action === 'port' ? a.port! : previous.port});
        if (status.error && a.action === 'port' && a.port !== previous.port) {
          const restored = await invoke('mcp_configure', {enabled:true, port:previous.port});
          if (restored.error) throw Error(status.error + '\n' + restored.error);
        }
        if (status.error) throw Error(status.error);
      }};
    }
    case 'preset_file': {
      requireInput(a.action === 'import' || a.action === 'export', 'Expected import or export');
      return {refresh:a.action === 'import', run:async () => {
        if (a.action === 'export') {
          const rows = await workflow({action:'list', item_id:null}, invoke);
          const row = rows.find(r => r.id === a.id);
          requireInput(row, 'Preset not found');
          const saved = await invoke('preset_file', {write:true, value:JSON.parse(row.recipe)});
          requireInput(saved, t('キャンセル')); return {exported:true};
        }
        requireInput(typeof a.name === 'string' && a.name.trim(), 'Provide a preset name');
        const patch = await invoke('preset_file',{write:false,value:null});
        requireInput(patch, t('キャンセル'));
        // The native file picker already validates the recipe; store through the same workflow as the GUI.
        const id = await workflow({action:'store', item_id:null, name:a.name, settings:patch,
          fields:Object.keys(patch).filter(key => key !== 'version')}, invoke);
        return {preset_id:id};
      }};
    }
  }
}
