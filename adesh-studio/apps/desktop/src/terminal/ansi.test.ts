import { describe, expect, it } from 'vitest';
import { parseAnsiLines } from './ansi';

describe('parseAnsiLines', () => {
  it('renders Adesh Interpreter ready ANSI output with styles and collapses 80-space CR clear lines', () => {
    const sample =
      '\r\x1b[1m\x1b[32m✓\x1b[0m \x1b[1mInterpreter ready\x1b[0m \x1b[2m[0.02ms]\x1b[0m\r\n' +
      `\r${' '.repeat(80)}\r\r\n` +
      '--- 1. Classic C-style for loop ---\r\n' +
      'i = 0\n';

    const lines = parseAnsiLines(sample);
    expect(lines[0]).toEqual([
      { text: '✓', className: 'ansi-bold', style: 'color:var(--ansi-green)' },
      { text: ' ', className: '', style: '' },
      { text: 'Interpreter ready', className: 'ansi-bold', style: '' },
      { text: ' ', className: '', style: '' },
      { text: '[0.02ms]', className: 'ansi-dim', style: '' },
    ]);
    expect(lines[1]).toEqual([]);
    expect(lines[2]).toEqual([{ text: '--- 1. Classic C-style for loop ---', className: '', style: '' }]);
    expect(lines[3]).toEqual([{ text: 'i = 0', className: '', style: '' }]);
    expect(lines[4]).toEqual([]);
  });

  it('overwrites earlier spinner text on carriage return and handles erase-to-end-of-line', () => {
    const raw = '\r\x1b[36m⠿\x1b[0m \x1b[1mAnalyzing source...\x1b[0m  \r\x1b[1;32m✓\x1b[0m Done\x1b[K\n';
    const lines = parseAnsiLines(raw);
    expect(lines[0]).toEqual([
      { text: '✓', className: 'ansi-bold', style: 'color:var(--ansi-green)' },
      { text: ' Done', className: '', style: '' },
    ]);
  });

  it('supports bright, 256-color, truecolor, background, inverse, and reset codes', () => {
    const raw =
      '\x1b[91merr\x1b[0m ' +
      '\x1b[38;5;196mhot\x1b[0m ' +
      '\x1b[38;2;12;34;56mrgb\x1b[0m ' +
      '\x1b[44;97mbg\x1b[0m ' +
      '\x1b[7minv\x1b[0m';
    const [line] = parseAnsiLines(raw);
    expect(line[0]).toEqual({ text: 'err', className: '', style: 'color:var(--ansi-bright-red)' });
    expect(line[2]).toEqual({ text: 'hot', className: '', style: 'color:rgb(255, 0, 0)' });
    expect(line[4]).toEqual({ text: 'rgb', className: '', style: 'color:rgb(12, 34, 56)' });
    expect(line[6]).toEqual({
      text: 'bg',
      className: '',
      style: 'color:var(--ansi-bright-white);background-color:var(--ansi-blue)',
    });
    expect(line[8]).toEqual({
      text: 'inv',
      className: '',
      style: 'color:var(--terminal-bg);background-color:var(--text)',
    });
  });

  it('strips OSC sequences, drops incomplete trailing CSI, and leaves HTML literal', () => {
    const raw = '\x1b]0;Window Title\x07<script>alert(1)</script>\x1b[32';
    const lines = parseAnsiLines(raw);
    expect(lines).toEqual([[{ text: '<script>alert(1)</script>', className: '', style: '' }]]);
  });

  it('preserves astral Unicode surrogate pairs without splitting cells', () => {
    const raw = '\x1b[33m🚀\x1b[0m ok';
    const [line] = parseAnsiLines(raw);
    expect(line).toEqual([
      { text: '🚀', className: '', style: 'color:var(--ansi-yellow)' },
      { text: ' ok', className: '', style: '' },
    ]);
  });
});
