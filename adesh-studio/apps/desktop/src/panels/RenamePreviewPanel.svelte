<script lang="ts">
  import type { FileEdits } from '../editor/lsp';
  import { workspaceFileUri } from '../state/uris';

  interface Props { name: string; files: FileEdits[]; root: string; busy: boolean; onapply: () => void; onclose: () => void }
  let { name, files, root, busy, onapply, onclose }: Props = $props();
  let total = $derived(files.reduce((sum, file) => sum + file.edits.length, 0));
  let prefix = $derived(workspaceFileUri(root, ''));
  const label = (uri: string) => decodeURIComponent(uri.startsWith(prefix) ? uri.slice(prefix.length) : uri);
</script>

<div class="diff-view" role="region" aria-label="Rename symbol preview">
  <div class="diff-header">
    <div class="diff-title"><span class="diff-badge">RENAME</span><strong>{name}</strong><small class="graph-stats">{total} edits in {files.length} files</small></div>
    <div class="diff-actions">
      <button class="primary-button" disabled={busy} onclick={onapply}>Apply</button>
      <button class="icon-button" aria-label="Close rename preview" title="Close" onclick={onclose}>×</button>
    </div>
  </div>
  <div class="diff-body" role="list">
    {#each files as file (file.uri)}
      <div class="problem-row" role="listitem"><span class="problem-message">{label(file.uri)}<small class="test-message">{file.edits.map(e => `line ${e.range.start.line + 1}`).join(', ')}</small></span><span class="count">{file.edits.length}</span></div>
    {/each}
  </div>
</div>
