<script lang="ts">
  import type { DiffState } from '../state/types';

  interface Props {
    diff: DiffState;
    fontSize: number;
    busy: boolean;
    onclose: () => void;
    onstage?: () => void;
    onunstage?: () => void;
    ondiscard?: () => void;
  }

  let { diff, fontSize, busy, onclose, onstage, onunstage, ondiscard }: Props = $props();

  let lines = $derived.by(() => {
    if (!diff.patch) return [];
    return diff.patch.replace(/\r\n/g, '\n').split('\n').map((text, index) => {
      let kind: 'meta' | 'hunk' | 'add' | 'del' | 'ctx' = 'ctx';
      if (text.startsWith('diff --git') || text.startsWith('index ') || text.startsWith('new file') || text.startsWith('deleted file') || text.startsWith('--- ') || text.startsWith('+++ ')) kind = 'meta';
      else if (text.startsWith('@@')) kind = 'hunk';
      else if (text.startsWith('+')) kind = 'add';
      else if (text.startsWith('-')) kind = 'del';
      return { index, text, kind };
    });
  });

  let copied = $state(false);
  async function copyPatch() {
    try {
      await navigator.clipboard.writeText(diff.patch);
      copied = true;
      setTimeout(() => { copied = false; }, 1400);
    } catch { /* clipboard unavailable */ }
  }
</script>

<div class="diff-view">
  <div class="diff-header">
    <div class="diff-title">
      <span class={["diff-badge", { staged: diff.staged }]}>{diff.staged ? 'STAGED' : 'WORKING'}</span>
      <strong title={diff.path}>{diff.path}</strong>
    </div>
    <div class="diff-actions">
      {#if diff.staged && onunstage}<button class="subtle-button" disabled={busy} onclick={onunstage}>Unstage</button>{/if}
      {#if !diff.staged && onstage}<button class="subtle-button" disabled={busy} onclick={onstage}>Stage</button>{/if}
      {#if !diff.staged && ondiscard}<button class="danger-button" disabled={busy} onclick={ondiscard}>Restore</button>{/if}
      <button class="subtle-button" disabled={!diff.patch} onclick={() => void copyPatch()}>{copied ? 'Copied' : 'Copy patch'}</button>
      <button class="icon-button" aria-label="Close diff" title="Close diff" onclick={onclose}>×</button>
    </div>
  </div>
  <div class="diff-body" style:font-size="{fontSize}px">
    {#if lines.length}
      {#each lines as line (line.index)}
        <div class={["diff-line", line.kind]}><span class="diff-ln">{line.index + 1}</span><code>{line.text || ' '}</code></div>
      {/each}
    {:else}
      <p class="sidebar-hint diff-empty">No textual differences for this file.</p>
    {/if}
  </div>
</div>
