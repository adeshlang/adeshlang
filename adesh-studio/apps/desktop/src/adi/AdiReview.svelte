<script lang="ts">
  import { diffLines } from './lineDiff';

  interface Props { path: string; before: string; after: string; fontSize: number; stale: boolean; onapply: () => void; onclose: () => void }
  let { path, before, after, fontSize, stale, onapply, onclose }: Props = $props();
  let lines = $derived(diffLines(before, after));
  let added = $derived(lines.filter(l => l.kind === 'add').length);
  let removed = $derived(lines.filter(l => l.kind === 'del').length);
  const NEAR = 3;
  /** Changed lines with a little around them; null stands for skipped lines. */
  let shown = $derived.by(() => {
    const keep = new Set<number>();
    lines.forEach((line, i) => { if (line.kind !== 'same') for (let n = i - NEAR; n <= i + NEAR; n++) keep.add(n); });
    const out: (number | null)[] = [];
    lines.forEach((_, i) => {
      if (keep.has(i)) out.push(i);
      else if (out.at(-1) !== null) out.push(null);
    });
    return out;
  });
</script>

<div class="diff-view" role="region" aria-label="Review ADI changes">
  <div class="diff-header">
    <div class="diff-title"><span class="diff-badge">ADI</span><strong title={path}>{path}</strong><small class="graph-stats">+{added} −{removed}</small></div>
    <div class="diff-actions">
      {#if stale}<small class="adi-warn">The file changed since you asked. Check that nothing of yours is lost.</small>{/if}
      <button class="subtle-button" onclick={onclose}>Discard</button>
      <button class="primary-button" disabled={added + removed === 0} onclick={onapply}>Apply</button>
    </div>
  </div>
  <div class="diff-body" style:font-size="{fontSize}px">
    {#if added + removed === 0}<p class="sidebar-hint diff-empty">ADI suggests no changes to this file.</p>{/if}
    {#each shown as index, position (position)}
      {#if index === null}{#if added + removed}<div class="diff-line hunk"><span class="diff-ln"></span><code>⋯</code></div>{/if}
      {:else}<div class={["diff-line", lines[index].kind === 'same' ? 'ctx' : lines[index].kind]}><span class="diff-ln">{lines[index].kind === 'add' ? '+' : lines[index].kind === 'del' ? '−' : ''}</span><code>{lines[index].text || ' '}</code></div>{/if}
    {/each}
  </div>
</div>
