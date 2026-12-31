export interface AnsiSpan {
  text: string;
  className: string;
  style: string;
}

export type AnsiLine = AnsiSpan[];

interface CellStyle {
  bold: boolean;
  dim: boolean;
  italic: boolean;
  underline: boolean;
  strike: boolean;
  inverse: boolean;
  fg: string | null;
  fgRgb: string | null;
  bg: string | null;
  bgRgb: string | null;
}

interface Cell {
  ch: string;
  styleKey: string;
  className: string;
  style: string;
}

const STANDARD_COLORS = ['black', 'red', 'green', 'yellow', 'blue', 'magenta', 'cyan', 'white'] as const;

const BRIGHT_COLORS = [
  'bright-black',
  'bright-red',
  'bright-green',
  'bright-yellow',
  'bright-blue',
  'bright-magenta',
  'bright-cyan',
  'bright-white',
] as const;

const EMPTY_STYLE: CellStyle = {
  bold: false,
  dim: false,
  italic: false,
  underline: false,
  strike: false,
  inverse: false,
  fg: null,
  fgRgb: null,
  bg: null,
  bgRgb: null,
};

function cloneStyle(s: CellStyle): CellStyle {
  return { ...s };
}

function clampByte(n: number): number {
  if (!Number.isFinite(n)) return 0;
  return Math.max(0, Math.min(255, Math.trunc(n)));
}

function ansi256ToCss(index: number): string | null {
  if (!Number.isFinite(index) || index < 0 || index > 255) return null;
  const idx = Math.trunc(index);
  if (idx < 8) return `var(--ansi-${STANDARD_COLORS[idx]})`;
  if (idx < 16) return `var(--ansi-${BRIGHT_COLORS[idx - 8]})`;
  if (idx < 232) {
    const n = idx - 16;
    const r = Math.floor(n / 36);
    const g = Math.floor((n % 36) / 6);
    const b = n % 6;
    const level = (v: number) => (v === 0 ? 0 : 55 + v * 40);
    return `rgb(${level(r)}, ${level(g)}, ${level(b)})`;
  }
  const gray = 8 + (idx - 232) * 10;
  return `rgb(${gray}, ${gray}, ${gray})`;
}

function applySgr(style: CellStyle, paramsRaw: string): void {
  const parts = paramsRaw === '' ? [0] : paramsRaw.split(';').map(p => (p === '' ? 0 : Number.parseInt(p, 10)));
  for (let i = 0; i < parts.length; i++) {
    const code = parts[i];
    if (!Number.isFinite(code)) continue;
    if (code === 0) {
      Object.assign(style, EMPTY_STYLE);
    } else if (code === 1) {
      style.bold = true;
    } else if (code === 2) {
      style.dim = true;
    } else if (code === 3) {
      style.italic = true;
    } else if (code === 4) {
      style.underline = true;
    } else if (code === 7) {
      style.inverse = true;
    } else if (code === 9) {
      style.strike = true;
    } else if (code === 22) {
      style.bold = false;
      style.dim = false;
    } else if (code === 23) {
      style.italic = false;
    } else if (code === 24) {
      style.underline = false;
    } else if (code === 27) {
      style.inverse = false;
    } else if (code === 29) {
      style.strike = false;
    } else if (code >= 30 && code <= 37) {
      style.fg = STANDARD_COLORS[code - 30];
      style.fgRgb = null;
    } else if (code >= 90 && code <= 97) {
      style.fg = BRIGHT_COLORS[code - 90];
      style.fgRgb = null;
    } else if (code === 39) {
      style.fg = null;
      style.fgRgb = null;
    } else if (code >= 40 && code <= 47) {
      style.bg = STANDARD_COLORS[code - 40];
      style.bgRgb = null;
    } else if (code >= 100 && code <= 107) {
      style.bg = BRIGHT_COLORS[code - 100];
      style.bgRgb = null;
    } else if (code === 49) {
      style.bg = null;
      style.bgRgb = null;
    } else if (code === 38 || code === 48) {
      const isFg = code === 38;
      const mode = parts[i + 1];
      if (mode === 5 && i + 2 < parts.length) {
        const css = ansi256ToCss(parts[i + 2]);
        if (css) {
          if (isFg) { style.fg = null; style.fgRgb = css; }
          else { style.bg = null; style.bgRgb = css; }
        }
        i += 2;
      } else if (mode === 2 && i + 4 < parts.length) {
        const r = clampByte(parts[i + 2]);
        const g = clampByte(parts[i + 3]);
        const b = clampByte(parts[i + 4]);
        const css = `rgb(${r}, ${g}, ${b})`;
        if (isFg) { style.fg = null; style.fgRgb = css; }
        else { style.bg = null; style.bgRgb = css; }
        i += 4;
      }
    }
  }
}

function encodeStyle(style: CellStyle): { className: string; style: string; styleKey: string } {
  const classes: string[] = [];
  const rules: string[] = [];
  if (style.bold) classes.push('ansi-bold');
  if (style.dim) classes.push('ansi-dim');
  if (style.italic) classes.push('ansi-italic');
  if (style.underline) classes.push('ansi-underline');
  if (style.strike) classes.push('ansi-strike');

  let fgCss: string | null = style.fgRgb ?? (style.fg ? `var(--ansi-${style.fg})` : null);
  let bgCss: string | null = style.bgRgb ?? (style.bg ? `var(--ansi-${style.bg})` : null);
  if (style.inverse) {
    const prevFg = fgCss;
    fgCss = bgCss ?? 'var(--terminal-bg)';
    bgCss = prevFg ?? 'var(--text)';
  }
  if (fgCss) rules.push(`color:${fgCss}`);
  if (bgCss) rules.push(`background-color:${bgCss}`);

  const className = classes.join(' ');
  const inlineStyle = rules.join(';');
  return { className, style: inlineStyle, styleKey: `${className}|${inlineStyle}` };
}

function flushLine(cells: Cell[], hadCarriageReturn: boolean): AnsiLine {
  let end = cells.length;
  if (hadCarriageReturn) {
    while (end > 0 && cells[end - 1].ch === ' ' && !cells[end - 1].style.includes('background-color')) {
      end--;
    }
  }
  const spans: AnsiLine = [];
  for (let i = 0; i < end; i++) {
    const cell = cells[i];
    const last = spans[spans.length - 1];
    if (last && last.className === cell.className && last.style === cell.style) {
      last.text += cell.ch;
    } else {
      spans.push({ text: cell.ch, className: cell.className, style: cell.style });
    }
  }
  return spans;
}

/**
 * Parses ANSI SGR color/style codes and common terminal line-editing control
 * sequences (`\r`, `\b`, CSI erase-in-line, OSC/unknown ESC stripping) into
 * styled lines suitable for safe declarative rendering without `{@html}`.
 */
export function parseAnsiLines(input: string): AnsiLine[] {
  const lines: AnsiLine[] = [];
  let cells: Cell[] = [];
  let cursor = 0;
  let hadCarriageReturn = false;
  let current = cloneStyle(EMPTY_STYLE);
  let encoded = encodeStyle(current);

  const commitLine = () => {
    lines.push(flushLine(cells, hadCarriageReturn));
    cells = [];
    cursor = 0;
    hadCarriageReturn = false;
  };

  let i = 0;
  const len = input.length;
  while (i < len) {
    const ch = input[i];

    if (ch === '\x1b') {
      const next = input[i + 1];
      if (next === '[') {
        // CSI sequence: ESC [ params intermediate final
        let j = i + 2;
        while (j < len) {
          const code = input.charCodeAt(j);
          if (code >= 0x40 && code <= 0x7e) break;
          j++;
        }
        if (j >= len) break; // incomplete trailing CSI sequence
        const params = input.slice(i + 2, j);
        const final = input[j];
        if (final === 'm') {
          applySgr(current, params);
          encoded = encodeStyle(current);
        } else if (final === 'K') {
          const mode = params === '' ? 0 : Number.parseInt(params, 10);
          if (mode === 0) {
            cells.length = Math.min(cells.length, cursor);
            hadCarriageReturn = true;
          } else if (mode === 1) {
            const empty = encodeStyle(EMPTY_STYLE);
            for (let k = 0; k <= Math.min(cursor, cells.length - 1); k++) {
              cells[k] = { ch: ' ', ...empty };
            }
          } else if (mode === 2) {
            cells = [];
            cursor = 0;
            hadCarriageReturn = true;
          }
        }
        i = j + 1;
        continue;
      }
      if (next === ']') {
        // OSC sequence: ESC ] ... (BEL or ESC \)
        let j = i + 2;
        while (j < len) {
          if (input[j] === '\x07') { j++; break; }
          if (input[j] === '\x1b' && input[j + 1] === '\\') { j += 2; break; }
          j++;
        }
        i = j;
        continue;
      }
      // Other 2-byte ESC sequence
      i += next ? 2 : 1;
      continue;
    }

    if (ch === '\r') {
      if (input[i + 1] === '\n') {
        commitLine();
        i += 2;
      } else {
        cursor = 0;
        hadCarriageReturn = true;
        i++;
      }
      continue;
    }

    if (ch === '\n') {
      commitLine();
      i++;
      continue;
    }

    if (ch === '\b') {
      if (cursor > 0) cursor--;
      i++;
      continue;
    }

    // Ignore other non-printable C0 controls except tab.
    const code = input.charCodeAt(i);
    if (code < 0x20 && ch !== '\t') {
      i++;
      continue;
    }

    // Preserve surrogate pairs (emoji / astral symbols) as a single cell.
    let glyph = ch;
    let step = 1;
    if (code >= 0xd800 && code <= 0xdbff && i + 1 < len) {
      const low = input.charCodeAt(i + 1);
      if (low >= 0xdc00 && low <= 0xdfff) {
        glyph = input.slice(i, i + 2);
        step = 2;
      }
    }

    const cell: Cell = { ch: glyph, ...encoded };
    if (cursor < cells.length) {
      cells[cursor] = cell;
    } else {
      while (cells.length < cursor) {
        cells.push({ ch: ' ', ...encodeStyle(EMPTY_STYLE) });
      }
      cells.push(cell);
    }
    cursor++;
    i += step;
  }

  lines.push(flushLine(cells, hadCarriageReturn));
  return lines;
}
