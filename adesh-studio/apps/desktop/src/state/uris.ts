export function workspaceFileUri(root: string, relative: string): string {
  root = root.replace(/^\\\\\?\\UNC\\/i, '\\\\').replace(/^\\\\\?\\/, '').replace(/\\/g, '/').replace(/\/$/, '');
  const path = `${root}/${relative}`;
  if (path.startsWith('//')) {
    const [host, ...parts] = path.slice(2).split('/');
    return new URL(`file://${host}/${parts.map(encodeURIComponent).join('/')}`).href;
  }
  if (/^[A-Za-z]:\//.test(path)) {
    const [drive, ...parts] = path.split('/');
    return new URL(`file:///${drive}/${parts.map(encodeURIComponent).join('/')}`).href;
  }
  return new URL(`file://${path.split('/').map(encodeURIComponent).join('/')}`).href;
}

export function canonicalUri(value: string): string | null {
  try {
    const uri = new URL(value);
    if (uri.protocol !== 'file:') return null;
    const text = decodeURI(uri.href);
    return uri.host || /^\/[A-Za-z]:\//.test(uri.pathname) ? text.toLowerCase() : text;
  } catch { return null; }
}
