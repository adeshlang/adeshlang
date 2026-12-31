<script lang="ts">
  import type { WorkspaceEditPreview } from '../editor/workspaceEditPreview';

  interface Props {
    preview: WorkspaceEditPreview | null;
    symbolName: string;
    onclose: () => void;
  }

  let { preview, symbolName, onclose }: Props = $props();
</script>

{#if preview}
  <div class="diff-view" role="region" aria-label="Rename symbol preview">
    <div class="diff-header">
      <div class="diff-title">
        <span class="diff-badge">RENAME PREVIEW</span>
        <strong>{symbolName}</strong>
        <small class="graph-stats">{preview.totalEdits} edit(s) across {preview.files.length} file(s) — read-only preview</small>
      </div>
      <div class="diff-actions">
        <button class="icon-button" aria-label="Close rename preview" title="Close" onclick={onclose}>×</button>
      </div>
    </div>
    <div class="diff-body">
      {#if !preview.files.length}
        <p class="panel-empty">ALS returned no edits for this symbol.</p>
      {:else}
        <div role="list">
          {#each preview.files as file (file.uri)}
            <div class="problem-row" role="listitem">
              <span class="problem-message">{file.uri}</span>
              <span class="count">{file.editCount}</span>
            </div>
          {/each}
        </div>
      {/if}
    </div>
  </div>
{/if}
