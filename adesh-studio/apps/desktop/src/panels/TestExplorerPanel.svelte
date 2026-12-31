<script lang="ts">
  import type { TestRunReport } from '../ipc/generated/TestRunReport';

  interface Props {
    report: TestRunReport | null;
    running: boolean;
    trusted: boolean;
    hasActiveDoc: boolean;
    onrun: () => void;
    onparseoutput: () => void;
  }

  let { report, running, trusted, hasActiveDoc, onrun, onparseoutput }: Props = $props();

  function statusClass(status: string): string {
    if (status === 'passed') return 'ok';
    if (status === 'failed') return 'err';
    return 'warn';
  }
</script>

<div class="history-list" aria-label="Test Explorer">
  <div class="problem-row" style="justify-content: space-between; gap: 8px;">
    <div style="display: flex; align-items: center; gap: 8px;">
      {#if report}
        <span class="count ok">Passed {report.passed}</span>
        <span class={["count", report.failed > 0 ? 'err' : 'ok']}>Failed {report.failed}</span>
        <span class="count warn">Skipped {report.skipped}</span>
        {#if !report.schema_version}
          <span class="panel-caption">unversioned JSON</span>
        {/if}
      {:else}
        <span class="panel-caption">No structured test report loaded yet.</span>
      {/if}
    </div>
    <div style="display: flex; align-items: center; gap: 6px;">
      <button class="subtle-button" disabled={!trusted || !hasActiveDoc || running} onclick={onrun}>Run Tests</button>
      <button class="subtle-button" disabled={running} onclick={onparseoutput}>Parse Output JSON</button>
    </div>
  </div>

  {#if report && report.tests.length}
    <div role="list" aria-label="Test cases">
      {#each report.tests as test (`${test.name}-${test.status}`)}
        <div class="problem-row" role="listitem" style="flex-direction: column; align-items: flex-start; gap: 2px;">
          <div style="display: flex; align-items: center; gap: 8px;">
            <span class={["count", statusClass(test.status)]}>{test.status}</span>
            <strong>{test.name}</strong>
            {#if test.duration_ms !== null}
              <span class="panel-caption">{test.duration_ms.toFixed(1)} ms</span>
            {/if}
            {#if test.file}
              <span class="panel-caption">{test.file}{test.line ? `:${test.line}` : ''}</span>
            {/if}
          </div>
          {#if test.message}
            <span class="panel-caption">{test.message}</span>
          {/if}
        </div>
      {/each}
    </div>
  {:else if !report}
    <p class="panel-empty">
      Run <code>adesh test</code> on an open <code>.adesh</code> file, or parse JSON output from the Output panel.
      Source locations are shown only when reported upstream.
    </p>
  {:else}
    <p class="panel-empty">Test report contained 0 test cases.</p>
  {/if}
</div>
