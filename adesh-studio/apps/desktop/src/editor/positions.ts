export function offsetAt(text: string, line: number, character: number): number | null {
  if (!Number.isInteger(line) || !Number.isInteger(character) || line < 0 || character < 0) return null;
  let start = 0;
  for (let n = 0; n < line; n++) {
    const next = text.indexOf('\n', start);
    if (next < 0) return null;
    start = next + 1;
  }
  const end = text.indexOf('\n', start);
  const length = (end < 0 ? text.length : end) - start;
  if (character > length) return null;
  const offset = start + character;
  const previous = text.charCodeAt(offset - 1);
  const current = text.charCodeAt(offset);
  if (previous >= 0xd800 && previous <= 0xdbff && current >= 0xdc00 && current <= 0xdfff) return null;
  return offset;
}

export function plainHover(data: unknown): string {
  if (typeof data === 'string') return data;
  if (Array.isArray(data)) return data.map(plainHover).filter(Boolean).join('\n\n');
  if (data && typeof data === 'object' && 'value' in data && typeof data.value === 'string') return data.value;
  return '';
}
