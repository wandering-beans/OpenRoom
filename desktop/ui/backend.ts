import type { Root, Folder, Query, Page, Cursor, Detail, Preview, PhotoMetadata, Settings, SettingsPatch, Recipe, DevelopedPreview, PreviewRegion, HistoryRow, ScanProgress, PreviewProgress, IndexProgress, Facet, WorkflowRequest, WorkflowResult, SavedRecipe, McpRequest, McpResult } from './models';
export type Language = 'ja' | 'en';
export interface TrashPlan { ids: number[]; generation: number }
export interface AvailableUpdate { version: string; notes: string; retry_required?: boolean }
export type ExportFormat = 'jpeg' | 'png' | 'tiff' | 'raw';
export type FolderSelection = { kind: 'folder'; root_id: number; path: string } | { kind: 'parent'; path: string; root_ids: number[] };
export type CatalogRemoval = { kind: 'photos'; ids: number[] } | FolderSelection;

export interface ExportRequest {
  ids: number[];
  folder: string;
  naming: string;
  format: ExportFormat;
  options: {
    quality: number;
    long_edge: number;
    max_bytes: number;
    border: { color: 'white' | 'black'; aspect_ratio: number } | null;
  };
}

export interface ExportReport {
  completed: number;
  total: number;
  cancelled: boolean;
  errors: string[];
  folder: string;
}

export interface McpStatus {
  enabled: boolean;
  running: boolean;
  port: number;
  url: string;
  error: string | null;
}

export interface DenoisePreview {
  before: string;
  after: string;
  metrics: { provider: 'none' | 'cached' | 'analytic' | 'cpu' | 'coreml' | 'directml' | 'webgpu'; tiles: number; denoise_ms: number; peak_rss_bytes: number | null; swap_delta_bytes: number | null };
}

export interface Commands {
  preview_ai_denoise: { args: { id: number; token: string; previousToken?: string; method?: 'ai' | 'analytic'; strength: number; settings: Settings }; result: DenoisePreview };
  accept_ai_denoise: { args: { id: number; token: string }; result: number };
  discard_ai_denoise: { args: { token: string }; result: void };
  start_workspace: { args: undefined; result: boolean };
  accept_terms: { args: undefined; result: void };
  get_auto_update: { args: undefined; result: boolean };
  set_auto_update: { args: { enabled: boolean }; result: void };
  take_startup_update_check: { args: undefined; result: boolean };
  app_version: { args: undefined; result: string };
  check_app_update: { args: undefined; result: AvailableUpdate | null };
  install_app_update: { args: { expectedVersion: string; automatic: boolean }; result: void };
  roots: { args: undefined; result: Root[] };
  folders: { args: undefined; result: Folder[] };
  relink_folder: { args: { selection: FolderSelection }; result: { linked: number; not_found: number; conflicts: number; unreadable: number; first_id: number | null } | null };
  plan_disk_removal: { args: { selection: CatalogRemoval }; result: TrashPlan };
  trash_photos: { args: { plan: TrashPlan }; result: { removed: number; failed: number; errors: string[] } };
  remove_from_catalog: { args: { selection: CatalogRemoval; generation?: number }; result: number };
  search: { args: { query: Query; cursor: Cursor | null }; result: Page };
  count: { args: { query: Query }; result: number };
  detail: { args: { id: number }; result: Detail };
  annotate: { args: { ids: number[]; annotation: { tags: string[]; rating: number; memo: string } }; result: void };
  set_photo_attributes: { args: { ids: number[]; rating: number | null; flag: number | null; label: string | null }; result: void };
  catalog_path: { args: undefined; result: string };
  catalog_needs_creation: { args: undefined; result: boolean };
  choose_catalog: { args: { create: boolean; pickOnly?: boolean }; result: string | null };
  select_picked_catalog: { args: { create: boolean; path: string }; result: string };
  restart_catalog: { args: undefined; result: void };
  reveal_catalog: { args: undefined; result: void };
  save_catalog_copy: { args: undefined; result: string | null };
  choose_photos: { args: undefined; result: { roots: Root[]; ids: number[]; report: ScanProgress } | null };
  choose_folder: { args: undefined; result: (Root & { folder: string })[] };
  scan: { args: { rootId: number | null; folder?: string }; result: ScanProgress & { ids?: number[] } };
  cancel_scan: { args: undefined; result: void };
  prepare_library_previews: { args: { avifSupported: boolean; pendingOnly: boolean; rootId: number | null; ids?: number[] }; result: PreviewProgress };
  set_preview_photo: { args: { id: number | null }; result: void };
  preview: { args: { id: number; large: boolean; bound?: number; cameraFirst?: boolean; viewVersion?: number }; result: Preview };
  cancel_preview: { args: undefined; result: number };
  refresh_library_preview: { args: { id: number }; result: void };
  invalidate_library_preview: { args: { id: number; bound: number }; result: void };
  photo_metadata: { args: { id: number }; result: PhotoMetadata };
  reveal: { args: { id: number }; result: void };
  reveal_folder: { args: { selection: FolderSelection }; result: void };
  arm_close_guard: { args: undefined; result: void };
  close_window: { args: undefined; result: void };
  get_develop: { args: { id: number }; result: Recipe };
  save_develop: { args: { id: number; settings: Settings; expectedRevision: number; steps: { settings: Settings; label: string }[]; undo?: Settings[] }; result: number };
  develop_history: { args: { id: number; before: number | null }; result: HistoryRow[] };
  history_settings: { args: { id: number; historyId: number }; result: Settings };
  develop_preview: { args: { id: number; settings: Settings; bound: number; region?: PreviewRegion; idle?: boolean }; result: DevelopedPreview };
  library_region: { args: { id: number; sourceSize: [number, number]; region: PreviewRegion; idle?: boolean }; result: DevelopedPreview };
  gray_point_balance: { args: { id: number; settings: Settings; point: [number, number] }; result: [number, number] };
  gray_point_patch: { args: { id: number; settings: Settings; point: [number, number] }; result: SettingsPatch };
  recipe_thumbnail: { args: { id: number; settings: Settings; bound?: number }; result: DevelopedPreview };
  warm_develop_preview: { args: { id: number; settings: Settings }; result: void };
  stored_develop_preview: { args: { id: number; revision: number; navigation?: boolean }; result: Preview | null };
  cancel_develop_preview: { args: {gesture?: boolean; referenceOnly?: boolean}; result: void };
  set_develop_prefetch: { args: { ids: number[] }; result: void };
  develop_workflow: { args: { request: WorkflowRequest }; result: SavedRecipe[] | number | null };
  preset_file: { args: { write: boolean; value: SettingsPatch | null }; result: SettingsPatch | null };
  index_photo_colors: { args: { after: number }; result: { after: number; updated: number; failed: number; more: boolean } };
  metadata_facets: { args: { query: Partial<Query>; field: string }; result: Facet[] };
  index_metadata_batch: { args: { query: Partial<Query>; after: number }; result: IndexProgress };
  cancel_metadata_index: { args: undefined; result: void };
  mcp_claim: { args: { id: string }; result: McpRequest };
  mcp_execute: { args: { id: string }; result: McpResult };
  mcp_complete: { args: { id: string; value: McpResult | null; error: string | null }; result: void };
  get_language: { args: undefined; result: Language };
  set_language: { args: { language: Language }; result: void };
  choose_export_folder: { args: undefined; result: string | null };
  cancel_batch_export: { args: undefined; result: void };
  export_develop_batch: { args: { request: ExportRequest }; result: ExportReport };
  mcp_status: { args: undefined; result: McpStatus };
  mcp_ready: { args: undefined; result: McpStatus };
  mcp_configure: { args: { enabled: boolean; port: number }; result: McpStatus };
  mcp_rotate: { args: undefined; result: McpStatus };
  mcp_token: { args: undefined; result: string };
}

export type Unlisten = () => void;
export interface BackendEvent<T> { payload: T }

declare global {
  interface Window {
    __TAURI__: {
      window: { getCurrentWindow(): { setTitle(title: string): Promise<void> } };
      core: {
        invoke<T>(command: string, args?: Record<string, unknown>): Promise<T>;
        convertFileSrc(path: string, protocol?: string): string;
      };
      event: {
        listen<T>(event: string, handler: (event: BackendEvent<T>) => void): Promise<Unlisten>;
      };
    };
  }
}

// The existing Tauri command names and serialized arguments are the backend contract.
export function command<K extends keyof Commands>(
  name: K,
  ...args: Commands[K]['args'] extends undefined ? [] : [Commands[K]['args']]
): Promise<Commands[K]['result']> {
  if (name === 'develop_preview' || name === 'recipe_thumbnail' || name === 'library_region') {
    const params = name === 'library_region' ? args[0] : {...args[0], binary:true, acceptsBitmap:name === 'develop_preview'};
    return window.__TAURI__.core.invoke<DevelopedPreview | ArrayBuffer | number[]>(name, params)
      .then(decodePreview) as Promise<Commands[K]['result']>;
  }
  return window.__TAURI__.core.invoke(name, args[0]);
}

function decodePreview(value: DevelopedPreview | ArrayBuffer | number[]): DevelopedPreview {
  if (!(value instanceof ArrayBuffer) && !Array.isArray(value)) return value;
  const buffer = Array.isArray(value) ? Uint8Array.from(value).buffer : value;
  const end = buffer.byteLength - 4;
  if (end < 1) throw new Error('Invalid preview response');
  const metadataSize = new DataView(buffer).getUint32(end, true);
  const imageSize = end - metadataSize;
  if (imageSize <= 0 || !metadataSize) throw new Error('Invalid preview size');
  const frame: DevelopedPreview = JSON.parse(new TextDecoder().decode(new Uint8Array(buffer, imageSize, metadataSize)));
  if (frame.image_bytes !== imageSize) throw new Error('Incomplete preview image');
  const bytes = new Uint8Array(buffer, 0, imageSize);
  const type = bytes[0] === 0x42 && bytes[1] === 0x4d ? 'image/bmp' : 'image/png';
  frame.blob = new Blob([bytes], {type});
  return frame;
}

// Each displayed view owns at most one object URL. A pending decoder owns its own until it commits.
export class PreviewSource {
  private blob?: Blob;
  private url = '';
  get(frame: DevelopedPreview) {
    if (this.blob !== frame.blob) {
      this.clear();
      if (frame.blob) {
        this.url = URL.createObjectURL(frame.blob);
        this.blob = frame.blob;
      }
    }
    return this.url || frame.inline_image || convertFileSrc(frame.path);
  }
  clear() {
    if (this.url) URL.revokeObjectURL(this.url);
    this.url = '';
    this.blob = undefined;
  }
}

export type Invoke = typeof command;
export const invoke = command;

export function workflow<R extends WorkflowRequest>(request: R, invoke: Invoke = command): Promise<WorkflowResult<R>> {
  return invoke('develop_workflow', { request }) as Promise<WorkflowResult<R>>;
}

export function listen<T>(event: string, handler: (event: BackendEvent<T>) => void): Promise<Unlisten> {
  return window.__TAURI__.event.listen(event, handler);
}

export function setWindowTitle(title: string) {
  return window.__TAURI__.window.getCurrentWindow().setTitle(title);
}

export function convertFileSrc(path: string): string {
  return window.__TAURI__.core.convertFileSrc(path);
}
