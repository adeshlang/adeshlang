<script lang="ts">
  import type { BuildRunRecord } from '../ipc/generated/BuildRunRecord';

  interface Props {
    runs: BuildRunRecord[];
    busy: boolean;
    hasWorkspace: boolean;
    onopen: (path: string) => void;
    onrefresh: () => void;
  }

  let { runs, busy, hasWorkspace, onopen, onrefresh }: Props = $props();

  function statusLabel(run: BuildRunRecord): string {
    if (run.cancelled) return 'Stopped';
    if (run.timed_out) return 'Timed out';
    if (run.exit_code === 0) return 'OK';
    return run.exit_code === null ? 'Unknown' : `Exit ${run.exit_code}`;
  }

  function statusClass(run: BuildRunRecord): string {
    if (run.cancelled || run.timed_out) return 'warn';
    return run.exit_code === 0 ? 'ok' : 'err';
  }

  function formatTime(ms: number): string {
    return new Date(ms).toLocaleTimeString([], { hour: '2-digit', minute: '2-digit', second: '2-digit' });
  }
</script>

{#if !hasWorkspace}
  <p class="panel-empty">Open a workspace to view build and run history.</p>
{:else if !runs.length}
  <p class="panel-empty">
    No recorded runs yet for this workspace.
    <button class="subtle-button" disabled={busy} onclick={onrefresh}>Refresh</button>
  </p>
{:else}
  <div class="history-list" role="list" aria-label="Build and run history">
    {#each runs as run (run.id)}
      <div class="problem-row" role="listitem">
        <span class={["count", statusClass(run)]}>{statusLabel(run)}</span>
        <span class="badge">{run.mode}</span>
        <button class="link-button" title="Open {run.document_path}" onclick={() => onopen(run.document_path)}>
          {run.document_path}
        </button>
        <span class="panel-caption">{Math.round(run.wall_duration_ms)} ms wall</span>
        <span class="panel-caption">{formatTime(run.started_at_ms)}</span>
      </div>
    {/each}
  </div>
{/if}
