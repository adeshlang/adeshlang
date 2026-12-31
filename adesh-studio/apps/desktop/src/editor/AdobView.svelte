<script lang="ts">
  import type { AdobState } from '../state/types';
  import type { AdobMode } from '../ipc/generated/AdobMode';

  interface Props {
    adob: AdobState;
    fontSize: number;
    busy: boolean;
    onmode: (mode: AdobMode) => void;
    onhex?: (offset: number, length: number) => void;
    onclose: () => void;
  }

  let { adob, fontSize, busy, onmode, onhex, onclose }: Props = $props();
  const pageSize = 1024;
  let filter = $state('');
  const modes: [AdobMode, string][] = [
    ['inspect', 'Inspect'],
    ['validate', 'Validate'],
    ['symbols', 'Symbols'],
    ['sections', 'Sections'],
    ['relocations', 'Relocations'],
  ];

  let filteredHexLines = $derived.by(() => {
    const lines = adob.hexPage?.hex_lines ?? [];
    const q = filter.trim().toLowerCase();
    return q ? lines.filter(line => line.toLowerCase().includes(q)) : lines;
  });
</script>

<div class="diff-view">
  <div class="diff-header">
    <div class="diff-title">
      <span class="diff-badge">ADOB</span>
      <strong title={adob.path}>{adob.path}</strong>
      <small class="graph-stats">read-only binary</small>
    </div>
    <div class="diff-actions">
      {#each modes as [mode, label]}
        <button class={["subtle-button", { active: !adob.hexActive && adob.mode === mode }]} disabled={busy} onclick={() => onmode(mode)}>{label}</button>
      {/each}
      {#if onhex}
        <button class={["subtle-button", { active: Boolean(adob.hexActive) }]} disabled={busy} onclick={() => onhex(adob.hexPage?.offset ?? 0, pageSize)}>Hex</button>
      {/if}
      <button class="icon-button" aria-label="Close ADOB inspector" title="Close" onclick={onclose}>×</button>
    </div>
  </div>
  {#if adob.hexActive && adob.hexPage}
    <div class="diff-header">
      <div class="diff-title">
        <small class="graph-stats">
          Bytes {adob.hexPage.offset}–{adob.hexPage.offset + adob.hexPage.length} of {adob.hexPage.total_bytes}
          {#if adob.hexPage.truncated} (page truncated){/if}
        </small>
      </div>
      <div class="diff-actions">
        <input class="field" type="text" placeholder="Filter hex/ASCII…" aria-label="Filter hex lines" bind:value={filter} />
        <button class="subtle-button" disabled={busy || adob.hexPage.offset <= 0} onclick={() => onhex?.(Math.max(0, adob.hexPage!.offset - pageSize), pageSize)}>Prev</button>
        <button class="subtle-button" disabled={busy || !adob.hexPage.truncated} onclick={() => onhex?.(adob.hexPage!.offset + pageSize, pageSize)}>Next</button>
      </div>
    </div>
    <div class="diff-body adob-body" style:font-size="{fontSize}px">
      <pre>{filteredHexLines.join('\n') || 'No matching bytes in current page.'}</pre>
    </div>
  {:else}
    <div class="diff-body adob-body" style:font-size="{fontSize}px">
      <pre>{adob.output || 'No output returned by adesh adob.'}</pre>
    </div>
  {/if}
</div>
