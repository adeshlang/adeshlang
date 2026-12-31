<script lang="ts">
  import type { AdobState } from '../state/types';
  import type { AdobMode } from '../ipc/generated/AdobMode';

  interface Props {
    adob: AdobState;
    fontSize: number;
    busy: boolean;
    onmode: (mode: AdobMode) => void;
    onclose: () => void;
  }

  let { adob, fontSize, busy, onmode, onclose }: Props = $props();
  const modes: [AdobMode, string][] = [
    ['inspect', 'Inspect'],
    ['validate', 'Validate'],
    ['symbols', 'Symbols'],
    ['sections', 'Sections'],
    ['relocations', 'Relocations'],
  ];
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
        <button class={["subtle-button", { active: adob.mode === mode }]} disabled={busy} onclick={() => onmode(mode)}>{label}</button>
      {/each}
      <button class="icon-button" aria-label="Close ADOB inspector" title="Close" onclick={onclose}>×</button>
    </div>
  </div>
  <div class="diff-body adob-body" style:font-size="{fontSize}px">
    <pre>{adob.output || 'No output returned by adesh adob.'}</pre>
  </div>
</div>
