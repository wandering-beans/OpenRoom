import { Fragment, useEffect, useLayoutEffect, useMemo, useRef, useState, type CSSProperties, type MouseEvent, type KeyboardEvent } from 'react';
import { t, language, metadataValue } from '../i18n';
import type { FolderSelection } from '../backend';
import type { Photo, Preview, Root, PhotoMetadata } from '../models';

export interface ThumbnailLoader {
  (photo: Photo, complete: (preview: Preview) => void, failed: (error: unknown) => void, alive: () => boolean, visible: () => boolean, repair: boolean): void | (() => void);
}
export function PhotoRotationButtons({ grid, disabled, rotate }: {
  grid?: boolean; disabled?: boolean; rotate?(turns: number): void;
}) {
  return ([-1, 1] as const).map(turns => {
    const label = turns < 0 ? t('反時計回りに90度回転') : t('時計回りに90度回転');
    return <button key={turns} id={`${grid ? 'grid' : 'photo'}-rotate-${turns < 0 ? 'left' : 'right'}`}
      title={label} aria-label={label} disabled={disabled} onClick={rotate && (() => rotate(turns))}>
      <svg className="ui-icon" viewBox="0 0 24 24" aria-hidden="true">
        <path transform={turns > 0 ? 'translate(24 0) scale(-1 1)' : undefined} d="M4 10a8 8 0 1 1 1 7M4 4v6h6" />
      </svg>
    </button>;
  });
}
interface TileProps {
  photo: Photo; index: number; film: boolean; visible(): boolean; selected: boolean; active: boolean; adjusted: boolean; style?: CSSProperties;
  source(path: string): string; load: ThumbnailLoader; sizeLabel: string;
  select(event?: { metaKey?: boolean; ctrlKey?: boolean; shiftKey?: boolean }): Promise<boolean>;
  menu(event: MouseEvent | KeyboardEvent): void; open(preview: Preview | null): Promise<void>;
}
export function PhotoTile({ photo, index, film, visible, selected, active, adjusted, style, source, load, sizeLabel, select, menu, open }: TileProps) {
  const flagLabel = photo.flag === -1 ? t('除外') : photo.flag === 1 ? t('採用') : '';
  const ratingLabel = photo.rating ? `${t('評価')} ${photo.rating}/5` : '';
  const [preview, setPreview] = useState<Preview | null>(null);
  const [loaded, setLoaded] = useState(false);
  const [failure, setFailure] = useState('');
  const [attempt, setAttempt] = useState(0);
  const clickSelection = useRef<Promise<boolean> | null>(null);
  const inViewport = useRef(visible);
  inViewport.current = visible;
  const thumb = useRef<HTMLDivElement>(null), image = useRef<HTMLImageElement>(null), badge = useRef<SVGSVGElement>(null);
  useLayoutEffect(() => {
    if (!adjusted || !loaded) return;
    function positionBadge() {
      if (!thumb.current || !image.current || !badge.current) return;
      const frame = thumb.current.getBoundingClientRect(), photo = image.current.getBoundingClientRect();
      badge.current.style.right = `${frame.right - photo.right + 3}px`;
      badge.current.style.bottom = `${frame.bottom - photo.bottom + 3}px`;
    }
    const observer = new ResizeObserver(positionBadge);
    observer.observe(thumb.current!);
    observer.observe(image.current!);
    positionBadge();
    return () => observer.disconnect();
  }, [adjusted, loaded, preview?.path]);
  useEffect(() => {
    let mounted = true;
    const dequeue = load(photo, result => { if (mounted) { setPreview(result); setFailure(''); } }, error => {
      if (!mounted) return;
      setPreview(previous => previous?.inline_image ? null : previous);
      setFailure(String(error));
      if (!attempt) setAttempt(1);
    }, () => mounted, () => inViewport.current(), attempt > 0);
    return () => { mounted = false; dequeue?.(); };
  }, [photo.id, photo.modified, photo.size, attempt, load]);
  return <button className={`${film ? 'film-tile' : 'tile'}${selected ? ' selected' : ''}${active ? ' active-photo' : ''}${photo.flag === -1 ? ' rejected' : ''}`}
    aria-label={[`${film ? t('フィルム ') : ''}${photo.name}`, sizeLabel, flagLabel, ratingLabel, adjusted ? t('調整済み') : ''].filter(Boolean).join('、')} aria-pressed={selected} aria-haspopup="menu" title={photo.name} data-label={photo.label || ''} style={style}
    onClick={event => { if (event.detail < 2) clickSelection.current = select(event); }} onContextMenu={menu}
    onDoubleClick={async () => {
      const selection = clickSelection.current ?? select();
      clickSelection.current = null;
      if (await selection) await open(preview);
    }}
    onKeyDown={event => { if (event.key === 'ContextMenu' || (event.shiftKey && event.key === 'F10')) { event.stopPropagation(); menu(event); } }}>
    <span className="tile-heading">
      {flagLabel && <svg className={`photo-flag ${photo.flag === -1 ? 'flag-rejected' : 'flag-picked'}`} viewBox="0 0 24 24" role="img" aria-label={flagLabel}>
        <title>{flagLabel}</title>
        <path d={photo.flag === -1 ? 'M3 23V2h16v12H3' : 'M5 21V3m0 1c5-4 9 4 14 0v10c-5 4-9-4-14 0'} />
        {photo.flag === -1 && <path className="flag-cross" d="m8 5 6 6m0-6-6 6" />}
      </svg>}
      <span className={film ? 'film-number' : 'grid-number'}>{index + 1}</span>
    </span>
    <div ref={thumb} className="thumb" title={failure || undefined}>
      {preview && <img draggable={false} ref={image} src={preview.inline_image ?? source(preview.path)} alt="" decoding="async" onLoad={() => setLoaded(true)} onError={() => {
        if (preview.inline_image) { setPreview(null); setLoaded(false); return; }
        setPreview(null); setLoaded(false); setFailure(t('プレビュー不可')); if (!attempt) setAttempt(1);
      }} />}
      {(!loaded || !preview) && <span className="placeholder">{failure ? t('プレビュー不可') : photo.extension.toUpperCase()}</span>}
      {!film && <span className="badge">{photo.extension.toUpperCase()}</span>}
      {adjusted && <svg ref={badge} className="adjustment-badge" viewBox="0 0 24 24" role="img" aria-label={t('調整済み')}>
        <title>{t('調整済み')}</title>
        <path d="M3 3h18v18H3zM4 20 20 4M6 9h6M9 6v6M13 16h5" />
      </svg>}
    </div>
    {!film && <div className="tile-name">{photo.name}</div>}
    <span className="tile-rating" role={photo.rating ? 'img' : undefined} aria-label={ratingLabel || undefined} title={ratingLabel || undefined}>{'★'.repeat(photo.rating)}</span>
  </button>;
}

export interface FolderNode { path: string; name: string; count: number; children: Map<string, FolderNode> }
interface FolderProps { root: Root; node: FolderNode; depth: number; filter: string; rootId: number | null; folderPath: string | null; allSelected: boolean; choose(root: Root, node: FolderNode): void; menu(selection: FolderSelection, event: MouseEvent | KeyboardEvent): void }
function matches(node: FolderNode, filter: string): boolean {
  return !filter || node.name.toLocaleLowerCase().includes(filter) || [...node.children.values()].some(child => matches(child, filter));
}
type RootTree = Pick<FolderProps, 'root' | 'node'>;
type FolderControls = Omit<FolderProps, 'root' | 'node' | 'depth'>;
const folderOrder = new Intl.Collator(language, { numeric: true });

function folderMenuKey(event: KeyboardEvent, open: () => void) {
  if (event.key === 'ContextMenu' || (event.shiftKey && event.key === 'F10')) {
    event.stopPropagation(); open();
  }
}

// Catalog commands need the original path, even when Windows uses an extended path prefix.
export function displayFolderPath(path: string) {
  return path.replace(/^\\\\\?\\UNC\\/i, '\\\\').replace(/^\\\\\?\\(?=[a-z]:\\)/i, '');
}

export function folderLabel(path: string) {
  const display = displayFolderPath(path);
  if (/^[a-z]:\\$/i.test(display)) return display;
  return display.split(display.startsWith('/') ? '/' : '\\').filter(Boolean).at(-1) || display;
}

function parentPath(path: string) {
  const separator = path.startsWith('/') ? '/' : '\\';
  const cut = path.lastIndexOf(separator);
  return path.slice(0, Math.max(0, separator === '\\' && path[cut - 1] === ':' ? cut + 1 : cut));
}

export function FolderTree({ trees, ...controls }: FolderControls & { trees: RootTree[] }) {
  const rows = useMemo(() => {
    const siblings = new Map<string | number, RootTree[]>();
    for (const tree of trees) {
      const key = parentPath(tree.root.path) || tree.root.id;
      if (!siblings.has(key)) siblings.set(key, []);
      siblings.get(key)!.push(tree);
    }
    return Array.from(siblings.values(), group => {
      group.sort((a, b) => folderOrder.compare(a.node.name, b.node.name));
      const path = group.length === 1 ? group[0].root.path : parentPath(group[0].root.path);
      return { group, path, name: folderLabel(path) };
    }).sort((a, b) => folderOrder.compare(a.name, b.name) || folderOrder.compare(a.path, b.path));
  }, [trees]);
  return rows.map(({ group, path }) => group.length === 1
    ? <FolderBranch key={`root:${group[0].root.id}:${controls.filter}`} {...group[0]} {...controls} depth={0} />
    : <ParentFolder key={`parent:${path}:${controls.filter}`} path={path} trees={group} {...controls} />);
}

function ParentFolder({ path, trees, filter, ...controls }: FolderControls & { path: string; trees: RootTree[] }) {
  const [expanded, setExpanded] = useState(true);
  const name = folderLabel(path);
  const childFilter = name.toLocaleLowerCase().includes(filter) ? '' : filter;
  if (!trees.some(tree => matches(tree.node, childFilter))) return null;
  const menu = (event: MouseEvent | KeyboardEvent) => controls.menu({ kind: 'parent', path, root_ids: trees.map(tree => tree.root.id) }, event);
  const total = trees.reduce((sum, tree) => sum + tree.node.count, 0);
  return <div className="folder-branch">
    <button type="button" className="folder-row folder-parent" title={displayFolderPath(path)} aria-expanded={expanded} aria-haspopup="menu" onClick={() => setExpanded(!expanded)}
      onContextMenu={menu} onKeyDown={event => folderMenuKey(event, () => menu(event))}>
      <span className="folder-toggle" aria-hidden="true">{expanded ? '▾' : '▸'}</span>
      <span className="folder-label"><span className="folder-icon" /><span>{name}</span></span>
      <span className="folder-count">{total.toLocaleString()}</span>
    </button>
    <div hidden={!expanded}>{trees.map(tree => <FolderBranch key={tree.root.id} {...tree} {...controls} depth={1} filter={childFilter} />)}</div>
  </div>;
}

function FolderBranch({ root, node, depth, filter, rootId, folderPath, allSelected, choose, menu }: FolderProps) {
  // Mount descendants on first expansion, then keep their expansion state on collapse.
  const [expanded, setExpanded] = useState<boolean | undefined>(
    depth === 0 || filter || (rootId === root.id && folderPath?.startsWith(node.path)) ? true : undefined);
  const orderedChildren = useMemo(() => [...node.children.values()].sort((a, b) => folderOrder.compare(a.name, b.name)), [node]);
  if (!matches(node, filter)) return null;
  const childFilter = !filter || node.name.toLocaleLowerCase().includes(filter) ? '' : filter;
  const children = orderedChildren.filter(child => matches(child, childFilter));
  const separator = root.path.startsWith('/') ? '/' : '\\';
  const fullPath = node.path ? root.path + (root.path.endsWith(separator) ? '' : separator) + node.path : root.path;
  const openMenu = (event: MouseEvent | KeyboardEvent) => menu({ kind: 'folder', root_id: root.id, path: node.path }, event);
  const selected = allSelected || (rootId === root.id && folderPath === node.path);
  return <div className="folder-branch">
    <div className={`folder-row${selected ? ' active' : ''}`} style={{ '--depth': depth } as CSSProperties} data-root={root.id} data-folder={node.path}
      onContextMenu={openMenu} onKeyDown={event => folderMenuKey(event, () => openMenu(event))}>
      <button className="folder-toggle" aria-label={t('{0}のサブフォルダーを切り替え', node.name)} disabled={!children.length} aria-expanded={Boolean(expanded)} onClick={() => setExpanded(!expanded)}>{children.length ? expanded ? '▾' : '▸' : '·'}</button>
      <button className="folder-label" aria-pressed={selected} aria-haspopup="menu" title={displayFolderPath(fullPath)} onClick={() => { choose(root, node); setExpanded(true); }}><span className="folder-icon" /><span>{node.name}</span></button>
      <span className="folder-count">{node.count.toLocaleString()}</span>
    </div>
    <div hidden={!expanded}>{expanded !== undefined && children.map(child => <FolderBranch key={child.path} root={root} node={child} depth={depth + 1} filter={childFilter} rootId={rootId} folderPath={folderPath} allSelected={allSelected} choose={choose} menu={menu} />)}</div>
  </div>;
}
export function Properties({ fields }: { fields: PhotoMetadata }) {
  return Object.entries(fields).map(([name, value]) => <Fragment key={name}><dt>{t(name)}</dt><dd>{metadataValue(name, value)}</dd></Fragment>);
}
