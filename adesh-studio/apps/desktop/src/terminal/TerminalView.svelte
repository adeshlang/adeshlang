<script lang="ts">
  import { onMount } from 'svelte';
  import { Terminal } from '@xterm/xterm';
  import { FitAddon } from '@xterm/addon-fit';
  import '@xterm/xterm/css/xterm.css';
  import type { StudioController } from '../controller';
  import type { Theme } from '../ipc/generated/Theme';
  import type { FontFamily } from '../ipc/generated/FontFamily';
  import { fontStack } from '../appearance';

  interface Props { controller: StudioController; id: string; visible: boolean; fontSize: number; theme: Theme; fontFamily: FontFamily; fontLigatures?: boolean; cursorBlink?: boolean }
  let { controller, id, visible, fontSize, theme, fontFamily, fontLigatures = true, cursorBlink = true }: Props = $props();
  let host: HTMLDivElement;
  let terminal = $state.raw<Terminal>();
  let fit: FitAddon | undefined;
  const appShortcuts = new Set(['`', 'j', 'b', 'p', ',', 'tab']);

  function palette() {
    const style = getComputedStyle(document.documentElement);
    const v = (name: string) => style.getPropertyValue(name).trim();
    return {
      background: v('--terminal-bg'), foreground: v('--text'), cursor: v('--accent'), selectionBackground: v('--selection'),
      black: v('--ansi-black'), red: v('--ansi-red'), green: v('--ansi-green'), yellow: v('--ansi-yellow'),
      blue: v('--ansi-blue'), magenta: v('--ansi-magenta'), cyan: v('--ansi-cyan'), white: v('--ansi-white'),
      brightBlack: v('--ansi-bright-black'), brightRed: v('--ansi-bright-red'), brightGreen: v('--ansi-bright-green'), brightYellow: v('--ansi-bright-yellow'),
      brightBlue: v('--ansi-bright-blue'), brightMagenta: v('--ansi-bright-magenta'), brightCyan: v('--ansi-bright-cyan'), brightWhite: v('--ansi-bright-white'),
    };
  }

  function resize() {
    if (!terminal || !fit || !visible || !host.clientWidth || !host.clientHeight) return;
    fit.fit();
    void controller.terminalResize(id, Math.max(2, terminal.cols), Math.max(1, terminal.rows)).catch(() => {});
  }

  onMount(() => {
    const term = new Terminal({ fontFamily: fontStack(fontFamily), fontSize, cursorBlink,
      allowProposedApi: false, scrollback: 5000, theme: palette(), convertEol: false });
    fit = new FitAddon();
    term.loadAddon(fit);
    term.open(host);
    term.attachCustomKeyEventHandler(event => {
      const key = event.key.toLowerCase();
      if (event.type !== 'keydown') return true;
      if ((event.ctrlKey || event.metaKey) && appShortcuts.has(key)) return false;
      if (event.ctrlKey && key === 'c' && term.hasSelection()) { void navigator.clipboard?.writeText(term.getSelection()); term.clearSelection(); return false; }
      if (event.ctrlKey && (key === 'v' || (event.shiftKey && key === 'v'))) return false;
      return true;
    });
    terminal = term;
    // Writes are serialized so keystrokes reach the shell in order.
    let queue = Promise.resolve();
    const input = term.onData(data => { queue = queue.then(() => controller.terminalWrite(id, data)).catch(() => {}); });
    let alive = true;
    (async () => {
      let delay = 30;
      while (alive) {
        try {
          const { data, exited } = await controller.terminalRead(id);
          if (data.length) { term.write(new Uint8Array(data)); delay = 16; }
          else delay = Math.min(150, delay + 20);
          if (exited) { term.write('\r\n\x1b[2m[Process exited. Close this terminal or open a new one.]\x1b[0m\r\n'); break; }
        } catch { break; }
        await new Promise(resolve => setTimeout(resolve, delay));
      }
    })();
    const observer = new ResizeObserver(() => resize());
    observer.observe(host);
    requestAnimationFrame(resize);
    return () => { alive = false; observer.disconnect(); input.dispose(); term.dispose(); };
  });

  $effect(() => {
    void theme;
    void fontLigatures;
    if (terminal) {
      terminal.options.fontSize = fontSize;
      terminal.options.fontFamily = fontStack(fontFamily);
      terminal.options.cursorBlink = cursorBlink;
      terminal.options.theme = palette();
      resize();
    }
  });
  $effect(() => { if (visible && terminal) requestAnimationFrame(() => { resize(); terminal?.focus(); }); });
</script>

<div class={["terminal-host", { hidden: !visible }]} bind:this={host} role="region" aria-label="Integrated terminal"></div>
