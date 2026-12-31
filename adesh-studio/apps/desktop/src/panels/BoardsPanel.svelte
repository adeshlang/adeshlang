<script lang="ts">
  import type { BoardProfile } from '../ipc/generated/BoardProfile';

  interface Props {
    boards: BoardProfile[];
    busy: boolean;
    onrefresh: () => void;
  }

  let { boards, busy, onrefresh }: Props = $props();

  function stateLabel(state: BoardProfile['support_state']): string {
    return state.replaceAll('_', ' ');
  }

  function stateClass(state: BoardProfile['support_state']): string {
    if (state === 'production_supported' || state === 'debug_verified' || state === 'runtime_verified') return 'ok';
    if (state === 'experimental' || state === 'build_verified' || state === 'flash_verified') return 'warn';
    return 'err';
  }
</script>

{#if !boards.length}
  <p class="panel-empty">
    Board capability registry not loaded yet.
    <button class="subtle-button" disabled={busy} onclick={onrefresh}>Load Registry</button>
  </p>
{:else}
  <div class="history-list" role="list" aria-label="Embedded board capability registry">
    {#each boards as board (board.id)}
      <div class="problem-row" role="listitem" style="flex-direction: column; align-items: flex-start; gap: 4px;">
        <div style="display: flex; align-items: center; gap: 8px; flex-wrap: wrap;">
          <strong>{board.name}</strong>
          <span class={["count", stateClass(board.support_state)]}>{stateLabel(board.support_state)}</span>
          <span class="badge">{board.arch}</span>
          <span class="panel-caption">{board.isa} / {board.abi}</span>
        </div>
        {#if board.memory_map.length}
          <div class="panel-caption">
            Memory:
            {#each board.memory_map as region, i}
              <span>{i > 0 ? ', ' : ''}{region.name} @ 0x{region.base_addr.toString(16)} ({Math.round(region.size_bytes / 1024)} KiB, {region.permissions})</span>
            {/each}
          </div>
        {/if}
        {#each board.limitations as limitation}
          <div class="panel-caption">• {limitation}</div>
        {/each}
      </div>
    {/each}
  </div>
{/if}
