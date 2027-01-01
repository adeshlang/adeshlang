<script lang="ts">
  import type { TestRunReport } from '../ipc/generated/TestRunReport';

  interface Props {
    report: TestRunReport | null;
    running: boolean;
    canRun: boolean;
    trusted: boolean;
    onrun: () => void;
    onopen: (name: string) => void;
  }
  let { report, running, canRun, trusted, onrun, onopen }: Props = $props();
  let failedOnly = $state(false);
  let shown = $derived(report?.tests.filter(t => !failedOnly || t.status === 'failed') ?? []);
  const marks: Record<string, string> = { passed: '✓', failed: '✕', skipped: '–', unknown: '?' };
  const time = (ms: number | null) => ms === null ? '' : `${ms.toFixed(ms < 10 ? 1 : 0)} ms`;
</script>

<div class="tests-panel" aria-label="Test Explorer">
  <div class="engines-head">
    {#if report}
      <strong class={['engines-verdict', report.failed ? 'differ' : 'agree']} role="status">{report.failed ? `${report.failed} of ${report.total} failed` : `${report.passed} passed`}</strong>
      {#if report.skipped}<span class="panel-caption">{report.skipped} skipped</span>{/if}
      {#if report.failed}<label class="tests-filter"><input type="checkbox" bind:checked={failedOnly} /> Failed only</label>{/if}
    {:else if running}<span class="panel-caption">Running tests…</span>
    {:else}<span class="panel-caption">{trusted ? 'Runs every test fn in the saved file.' : 'Trust the workspace to run tests.'}</span>{/if}
    <button class="subtle-button" disabled={!canRun || running} onclick={onrun}>Run tests</button>
  </div>
  {#each shown as test (test.name)}
    <button class="problem-row test-row" onclick={() => onopen(test.name)} title="Go to test">
      <span class={['test-mark', test.status]} aria-label={test.status}>{marks[test.status]}</span>
      <span class="problem-message"><strong>{test.name}</strong>
        {#if test.message}<small class="test-message">{test.message}</small>{/if}
        {#if test.backends.length > 1}<small>{#each test.backends as b}<span class={['test-backend', b.status]}>{marks[b.status]} {b.backend} {time(b.duration_ms)}</span>{/each}</small>{/if}
      </span>
      <span>{time(test.duration_ms)}</span>
    </button>
  {/each}
  {#if report && !report.tests.length}<p class="panel-empty">The file has no <code>test fn</code>.</p>{/if}
</div>
