/**
 * Pure text transformations for everyday IDE editor commands.
 * Preserves line endings (`\n`) and never alters untouched lines.
 */

export function sortLines(text: string, direction: 'asc' | 'desc' = 'asc'): string {
  const lines = text.split('\n');
  lines.sort((a, b) => (direction === 'asc' ? a.localeCompare(b) : b.localeCompare(a)));
  return lines.join('\n');
}

export function trimTrailingWhitespace(text: string): string {
  return text
    .split('\n')
    .map(line => line.replace(/[ \t]+$/, ''))
    .join('\n');
}

export function deduplicateLines(text: string): string {
  const seen = new Set<string>();
  const out: string[] = [];
  for (const line of text.split('\n')) {
    if (!seen.has(line)) {
      seen.add(line);
      out.push(line);
    }
  }
  return out.join('\n');
}

export function joinLines(text: string): string {
  return text
    .split('\n')
    .map(line => line.trim())
    .filter(line => line.length > 0)
    .join(' ');
}

export function toTitleCase(text: string): string {
  return text.replace(/\b([a-zA-Z])([a-zA-Z]*)\b/g, (_m, first: string, rest: string) => first.toUpperCase() + rest.toLowerCase());
}
