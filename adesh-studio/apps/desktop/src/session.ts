/** The open editors of a workspace, kept in this webview's local storage. Only paths are kept, never text. */
export interface EditorSession { readonly paths: readonly string[]; readonly active: string | null }

const MAX_WORKSPACES = 20, MAX_PATHS = 24;
const KEY = 'studio.sessions';
type Store = Pick<Storage, 'getItem' | 'setItem'>;

function read(store: Store): [string, EditorSession][] {
  try {
    const value: unknown = JSON.parse(store.getItem(KEY) ?? '[]');
    return Array.isArray(value) ? value.filter((entry): entry is [string, EditorSession] =>
      Array.isArray(entry) && typeof entry[0] === 'string' && Array.isArray(entry[1]?.paths) && entry[1].paths.every((p: unknown) => typeof p === 'string')) : [];
  } catch { return []; }
}

export function loadSession(root: string, store: Store = localStorage): EditorSession | null {
  return read(store).find(([key]) => key === root)?.[1] ?? null;
}

export function saveSession(root: string, session: EditorSession, store: Store = localStorage) {
  const rest = read(store).filter(([key]) => key !== root);
  const entry: [string, EditorSession] = [root, { paths: session.paths.slice(0, MAX_PATHS), active: session.active }];
  try { store.setItem(KEY, JSON.stringify([entry, ...rest].slice(0, MAX_WORKSPACES))); } catch { /* storage is full or off: tabs are not restored */ }
}
