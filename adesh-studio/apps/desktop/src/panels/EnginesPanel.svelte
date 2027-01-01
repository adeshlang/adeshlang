<script lang="ts">
  import { verdict, type EngineComparison } from '../engines';

  interface Props { comparison: EngineComparison | null; canRun: boolean; running: boolean; oncompare: () => void }
  let { comparison, canRun, running, oncompare }: Props = $props();
  let result = $derived(comparison ? verdict(comparison.results) : null);
  let fastest = $derived(comparison && result?.kind !== 'pending' ? Math.min(...comparison.results.filter(r => !r.interrupted).map(r => r.wallMs)) : null);
  const time = (ms: number) => ms < 10000 ? `${ms.toFixed(0)} ms` : `${(ms / 1000).toFixed(1)} s`;
</script>

<div class="engines-panel">
  <div class="engines-head">
    {#if comparison && result}
      <strong class={['engines-verdict', result.kind]} role="status">{result.summary}</strong>
      <span class="panel-caption">{comparison.path}</span>
    {:else}
      <span class="panel-caption">Runs the saved file on every engine and compares what it prints and its exit code.</span>
    {/if}
    <button class="subtle-button" disabled={!canRun || running} onclick={oncompare}>{comparison ? 'Compare again' : 'Compare engines'}</button>
  </div>
  {#if comparison && result}
    <table class="engines-table">
      <thead><tr><th>Engine</th><th>Process time</th><th>Exit code</th><th>{result.line ? `Output line ${result.line}` : 'Output'}</th></tr></thead>
      <tbody>
        {#each comparison.results as engine, i (engine.mode)}
          <tr>
            <td>{engine.label}</td>
            <td class={{ fastest: engine.phase === 'done' && engine.wallMs === fastest }}>{engine.phase === 'done' && !engine.interrupted ? time(engine.wallMs) : engine.phase === 'running' ? 'running…' : '–'}</td>
            <td class={{ err: engine.phase === 'done' && engine.exitCode !== 0 }}>{engine.phase === 'done' ? engine.interrupted ?? engine.exitCode ?? 'killed' : '–'}</td>
            <td>{#if result.line}{#if result.values[i] === null}<em>ended before this line</em>{:else}<code>{result.values[i]}</code>{/if}{:else if engine.phase === 'done'}{engine.stdout ? `${engine.stdout.trimEnd().split('\n').length} lines` : 'none'}{/if}</td>
          </tr>
        {/each}
      </tbody>
    </table>
    <p class="panel-caption engines-note">One run each, including start-up and compilation of the toolchain build in use. It is not a benchmark.</p>
  {/if}
</div>
