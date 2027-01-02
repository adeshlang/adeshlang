<script lang="ts">
  import type { LocalDocument } from '../controller';
  import type { TraceReport } from '../ipc/generated/TraceReport';
  import {
    computeLineHeat,
    cumulativeOutputAt,
    estimateComplexity,
    eventLabel,
    filterSteps,
    formatBytes,
    formatDeltaBytes,
    formatUs,
  } from './traceHelpers';

  interface Props {
    document: LocalDocument;
    trusted: boolean;
    report: TraceReport | null;
    loading: boolean;
    error: string | null;
    stepIndex: number;
    maxSteps: number;
    onmaxsteps: (n: number) => void;
    onrun: () => void;
    onstep: (index: number) => void;
    onopenmemory: () => void;
    onlivedebug: () => void;
    onclose: () => void;
  }

  let {
    document: doc,
    trusted,
    report,
    loading,
    error,
    stepIndex,
    maxSteps,
    onmaxsteps,
    onrun,
    onstep,
    onopenmemory,
    onlivedebug,
    onclose,
  }: Props = $props();

  type LeftTab = 'steps' | 'functions';
  let dialogEl = $state<HTMLDivElement | null>(null);
  let leftTab = $state<LeftTab>('steps');
  let playing = $state(false);
  let speed = $state(1);
  let query = $state('');
  let eventFilter = $state('all');
  let fnFilter = $state('all');
  let changedOnly = $state(false);
  let errorsOnly = $state(false);

  let supported = $derived(doc.relative_path.endsWith('.adesh'));
  let sourceLines = $derived(doc.text.split('\n'));
  let steps = $derived(report?.steps ?? []);
  let safeIdx = $derived(Math.min(Math.max(0, stepIndex), Math.max(0, steps.length - 1)));
  let current = $derived(steps[safeIdx] ?? null);
  let nextStep = $derived(safeIdx + 1 < steps.length ? steps[safeIdx + 1] : null);
  let fnNames = $derived([...new Set(steps.map(s => s.function))]);
  let filtered = $derived(filterSteps(steps, { query, event: eventFilter, fn: fnFilter, changedOnly, errorsOnly }));
  let lineHeat = $derived(computeLineHeat(steps));
  let heatByLine = $derived(new Map(lineHeat.map(h => [h.line, h])));
  let codeRows = $derived(
    sourceLines.map((text, idx) => {
      const lineNo = idx + 1;
      const heat = heatByLine.get(lineNo);
      const isCurrent = current?.line === lineNo;
      const isNext = nextStep?.line === lineNo && !isCurrent;
      return { lineNo, text, heat, isCurrent, isNext };
    }),
  );
  let maxDepth = $derived(Math.max(1, report?.peak_depth ?? 1));
  let maxFnUs = $derived(Math.max(1, ...(report?.functions.map(f => f.total_us) ?? [1])));
  let cumOutput = $derived(cumulativeOutputAt(steps, safeIdx));

  let complexity = $derived(
    report
      ? estimateComplexity(
          steps,
          report.peak_depth,
          report.memory.summary.peak_variable_bytes,
          report.memory.live_headers.reduce((s, h) => s + h.header_bytes, 0),
          report.memory.live_headers.reduce((s, h) => s + h.payload_bytes, 0),
        )
      : null,
  );

  let activeInlineDiff = $derived.by(() => {
    if (!current || !current.changes.length) return '';
    return current.changes
      .slice(0, 3)
      .map(c => (c.kind === 'added' ? `${c.name} = ${c.new_value}` : c.kind === 'removed' ? `${c.name} dropped` : `${c.name}: ${c.old_value} → ${c.new_value}`))
      .join('  ·  ');
  });

  $effect(() => {
    dialogEl?.focus({ preventScroll: true });
  });

  $effect(() => {
    if (!playing || steps.length === 0) return;
    const ms = Math.max(40, Math.round(360 / speed));
    const timer = setInterval(() => {
      if (safeIdx >= steps.length - 1) playing = false;
      else onstep(safeIdx + 1);
    }, ms);
    return () => clearInterval(timer);
  });

  // Auto-scroll active source line into view inside the middle code column.
  $effect(() => {
    const line = current?.line;
    if (!line) return;
    const el = document.getElementById(`fs-trace-line-${line}`);
    el?.scrollIntoView({ block: 'nearest' });
  });

  // Auto-scroll active step row inside the left steps column.
  $effect(() => {
    const idx = current?.index;
    if (idx === undefined) return;
    const el = document.getElementById(`fs-trace-step-${idx}`);
    el?.scrollIntoView({ block: 'nearest' });
  });

  function togglePlay() {
    if (!steps.length) return;
    if (safeIdx >= steps.length - 1) onstep(0);
    playing = !playing;
  }

  function jumpToLine(lineNo: number) {
    if (!steps.length) return;
    // Prefer the next occurrence after the current step, otherwise the first.
    let idx = steps.findIndex((s, i) => i > safeIdx && s.line === lineNo);
    if (idx < 0) idx = steps.findIndex(s => s.line === lineNo);
    if (idx >= 0) {
      playing = false;
      onstep(idx);
    }
  }

  function exportJson() {
    if (!report) return;
    const blob = new Blob([JSON.stringify(report, null, 2)], { type: 'application/json' });
    const url = URL.createObjectURL(blob);
    const a = document.createElement('a');
    a.href = url;
    a.download = `${doc.relative_path.split('/').pop() ?? 'trace'}.trace.json`;
    a.click();
    URL.revokeObjectURL(url);
  }

  function handleKey(event: KeyboardEvent) {
    if (event.key === 'Escape') {
      event.preventDefault();
      playing = false;
      onclose();
      return;
    }
    if (!steps.length || event.target instanceof HTMLInputElement || event.target instanceof HTMLSelectElement) return;
    if (event.key === 'ArrowRight' || event.key === 'j') {
      event.preventDefault();
      playing = false;
      onstep(Math.min(steps.length - 1, safeIdx + 1));
    } else if (event.key === 'ArrowLeft' || event.key === 'k') {
      event.preventDefault();
      playing = false;
      onstep(Math.max(0, safeIdx - 1));
    } else if (event.key === 'Home') {
      event.preventDefault();
      playing = false;
      onstep(0);
    } else if (event.key === 'End') {
      event.preventDefault();
      playing = false;
      onstep(steps.length - 1);
    } else if (event.key === ' ') {
      event.preventDefault();
      togglePlay();
    }
  }
</script>

<!-- svelte-ignore a11y_no_noninteractive_tabindex -->
<!-- svelte-ignore a11y_no_noninteractive_element_interactions -->
<div bind:this={dialogEl} class="fs-workbench" role="dialog" aria-modal="true" aria-label="Adesh Code Trace Full Screen" tabindex="-1" onkeydown={handleKey}>
  <header class="fs-topbar">
    <div class="fs-brand">
      <span class="trace-badge">TRACE</span>
      <strong>{doc.relative_path}</strong>
      <div class="fs-mode-switch" role="tablist" aria-label="Workbench mode">
        <button type="button" role="tab" aria-selected="true" class="active">⌖ Code Trace</button>
        <button type="button" role="tab" aria-selected="false" onclick={onopenmemory}>▦ Memory Intel</button>
      </div>
    </div>

    {#if report && complexity}
      <div class="fs-header-stats">
        <span class="fs-pill"><strong>{report.total_steps_recorded}</strong> steps</span>
        <span class="fs-pill"><strong>{formatUs(report.duration_us)}</strong> total</span>
        <span class="fs-pill time" title={complexity.timeBasis}>Time <strong>{complexity.time}</strong></span>
        <span class="fs-pill space" title={complexity.spaceBasis}>Space <strong>{complexity.space}</strong></span>
      </div>
    {/if}

    <div class="fs-actions">
      <select aria-label="Max trace steps" value={maxSteps} onchange={e => onmaxsteps(Number(e.currentTarget.value))}>
        <option value={500}>500 steps</option>
        <option value={2000}>2,000 steps</option>
        <option value={5000}>5,000 steps</option>
        <option value={10000}>10,000 steps</option>
      </select>
      <button type="button" class="primary-button compact" disabled={!supported || !trusted || loading} onclick={onrun}>
        {loading ? 'Tracing…' : report ? 'Re-trace' : 'Run Trace'}
      </button>
      <button type="button" class="subtle-button compact" disabled={!supported || !trusted} onclick={onlivedebug}>Live Debug</button>
      {#if report}
        <button type="button" class="icon-button" title="Export trace JSON" aria-label="Export trace JSON" onclick={exportJson}>⤓</button>
      {/if}
      <button type="button" class="fs-close-btn" title="Close (Esc)" onclick={onclose}>✕ Close</button>
    </div>
  </header>

  {#if error}
    <div class="trace-error" role="alert">{error}</div>
  {/if}

  {#if !supported || !trusted || (!report && !loading)}
    <div class="fs-empty-state">
      {#if !supported}
        <h2>Open a <code>.adesh</code> file</h2>
        <p>Adesh Code Trace records every step, call frame, variable diff, and complexity metric for Adesh programs.</p>
      {:else if !trusted}
        <h2>Trust this workspace first</h2>
        <p>Tracing runs your program on the Adesh interpreter to collect real execution steps, call stacks, and memory state.</p>
      {:else}
        <h2>Full-Screen Step-by-Step Code Trace</h2>
        <p>Left: every tracing step · Middle: full source code with live diffs · Right: next step, call stack, variables, and time/space complexity.</p>
        <button type="button" class="primary-button" onclick={onrun}>Run Trace</button>
      {/if}
    </div>
  {:else if loading && !report}
    <div class="fs-empty-state"><p>Running instrumented trace on Adesh interpreter…</p></div>
  {:else if report && current}
    <div class="fs-transport-bar">
      <button type="button" class="icon-button" title="First step (Home)" aria-label="First step" disabled={safeIdx <= 0} onclick={() => { playing = false; onstep(0); }}>⏮</button>
      <button type="button" class="icon-button" title="Previous step (←)" aria-label="Previous step" disabled={safeIdx <= 0} onclick={() => { playing = false; onstep(Math.max(0, safeIdx - 1)); }}>◀</button>
      <button type="button" class={['transport-play', { active: playing }]} title="Play / Pause (Space)" aria-label={playing ? 'Pause trace' : 'Play trace'} onclick={togglePlay}>{playing ? '⏸' : '▶'}</button>
      <button type="button" class="icon-button" title="Next step (→)" aria-label="Next step" disabled={safeIdx >= steps.length - 1} onclick={() => { playing = false; onstep(Math.min(steps.length - 1, safeIdx + 1)); }}>▶|</button>
      <button type="button" class="icon-button" title="Last step (End)" aria-label="Last step" disabled={safeIdx >= steps.length - 1} onclick={() => { playing = false; onstep(steps.length - 1); }}>⏭</button>
      <input
        type="range"
        class="trace-scrubber"
        aria-label="Trace step scrubber"
        min="0"
        max={Math.max(0, steps.length - 1)}
        value={safeIdx}
        oninput={e => { playing = false; onstep(Number(e.currentTarget.value)); }}
      />
      <span class="trace-counter mono">{safeIdx + 1} / {steps.length}</span>
      <select aria-label="Playback speed" value={speed} onchange={e => { speed = Number(e.currentTarget.value); }}>
        <option value={0.5}>0.5×</option>
        <option value={1}>1×</option>
        <option value={2}>2×</option>
        <option value={5}>5×</option>
      </select>
      <div class="fs-minimap-inline" role="img" aria-label="Execution depth timeline">
        {#each steps as s, i (s.index)}
          {#if steps.length <= 140 || i % Math.ceil(steps.length / 140) === 0 || s.event === 'error' || i === safeIdx}
            <button
              type="button"
              class={['mm-bar', s.event, { active: i === safeIdx }]}
              style:height="{Math.max(20, (s.depth / maxDepth) * 100)}%"
              title="#{i + 1} · {s.function} L{s.line} ({s.event})"
              onclick={() => { playing = false; onstep(i); }}
            ></button>
          {/if}
        {/each}
      </div>
    </div>

    <div class="fs-grid-3">
      <!-- LEFT COLUMN: Tracing Steps -->
      <aside class="fs-col fs-col-left" aria-label="Tracing steps">
        <div class="fs-col-head">
          <button type="button" class={['fs-tab-btn', { active: leftTab === 'steps' }]} onclick={() => { leftTab = 'steps'; }}>Steps ({filtered.length})</button>
          <button type="button" class={['fs-tab-btn', { active: leftTab === 'functions' }]} onclick={() => { leftTab = 'functions'; }}>Functions ({report.functions.length})</button>
        </div>

        {#if leftTab === 'steps'}
          <div class="fs-filters">
            <input type="search" aria-label="Filter trace steps" placeholder="Search line, var, fn…" bind:value={query} />
            <div class="fs-filter-row">
              <select aria-label="Event filter" bind:value={eventFilter}>
                <option value="all">All</option>
                <option value="assign">Assign</option>
                <option value="branch">Branch</option>
                <option value="loop">Loop</option>
                <option value="call">Call</option>
                <option value="return">Return</option>
                <option value="alloc">Mem</option>
                <option value="error">Err</option>
              </select>
              <select aria-label="Function filter" bind:value={fnFilter}>
                <option value="all">All fns</option>
                {#each fnNames as fn}<option value={fn}>{fn}</option>{/each}
              </select>
              <label><input type="checkbox" bind:checked={changedOnly} /> Δ</label>
              <label><input type="checkbox" bind:checked={errorsOnly} /> !</label>
            </div>
          </div>

          <div class="fs-scroll-list">
            {#each filtered as s (s.index)}
              <button
                id="fs-trace-step-{s.index}"
                type="button"
                class={['fs-step-row', { active: s.index === current.index, err: s.event === 'error' }]}
                style:padding-left="{8 + Math.min(6, Math.max(0, s.depth - 1)) * 10}px"
                onclick={() => { playing = false; const idx = steps.indexOf(s); if (idx >= 0) onstep(idx); }}
              >
                <span class="mono muted fs-step-idx">#{s.index + 1}</span>
                <span class="ev-chip {s.event}">{eventLabel(s.event)}</span>
                <span class="mono fs-step-line">L{s.line}</span>
                <span class="mono fs-step-code">{s.source_line || s.function}</span>
                {#if s.changes.length}<span class="tl-chg">{s.changes.length}Δ</span>{/if}
                <span class="mono muted fs-step-time">{formatUs(s.delta_us)}</span>
              </button>
            {/each}
          </div>
        {:else}
          <div class="fs-scroll-list padded">
            {#each report.functions as f (f.name)}
              <button type="button" class="fs-fn-card" onclick={() => {
                const idx = steps.findIndex(s => s.function === f.name);
                if (idx >= 0) { onstep(idx); leftTab = 'steps'; }
              }}>
                <div class="fs-fn-top">
                  <strong class="mono">{f.name}</strong>
                  <span class="mono muted">{formatUs(f.total_us)}</span>
                </div>
                <div class="mini-bar full"><div style:width="{Math.max(5, (f.total_us / maxFnUs) * 100)}%"></div></div>
                <div class="fs-fn-meta mono muted">
                  <span>{f.calls} calls</span>
                  <span>{f.steps} steps</span>
                  <span>depth {f.max_depth}</span>
                  <span>peak {formatBytes(f.peak_bytes)}</span>
                </div>
              </button>
            {/each}
          </div>
        {/if}
      </aside>

      <!-- MIDDLE COLUMN: Full Source Code + Output -->
      <main class="fs-col fs-col-mid" aria-label="Source code">
        <div class="fs-col-head">
          <strong class="mono">{current.function}</strong>
          <span class="mono muted">Line {current.line}:{current.col}</span>
          <span class="ev-chip {current.event}">{eventLabel(current.event)}</span>
          <span class="fs-head-right mono muted">+{formatUs(current.delta_us)} · {formatDeltaBytes(current.memory.delta_bytes)}</span>
        </div>

        <div class="fs-code-scroll">
          {#each codeRows as row (row.lineNo)}
            <button
              id="fs-trace-line-{row.lineNo}"
              type="button"
              class={['fs-code-line', { current: row.isCurrent, next: row.isNext, hit: !!row.heat, err: !!row.heat?.hasError }]}
              onclick={() => jumpToLine(row.lineNo)}
            >
              <span class="fs-ln mono">{row.lineNo}</span>
              <span class="fs-heat">{row.heat ? `${row.heat.count}×` : ''}</span>
              <span class="fs-src mono">{row.text || ' '}</span>
              {#if row.isCurrent && activeInlineDiff}
                <span class="fs-inline-diff mono">{activeInlineDiff}</span>
              {:else if row.isNext}
                <span class="fs-inline-next">next →</span>
              {/if}
            </button>
          {/each}
        </div>

        <div class="fs-output-dock">
          <div class="fs-col-head slim">
            <span>Output (through step #{safeIdx + 1})</span>
            <span class="mono muted">exit {report.exit_code}</span>
          </div>
          <pre class="fs-output-pre">{cumOutput || '(no output emitted yet)'}</pre>
        </div>
      </main>

      <!-- RIGHT COLUMN: Next Step, Call Stack, Time/Space Complexity, Variables -->
      <aside class="fs-col fs-col-right" aria-label="Next step, call stack, and complexity">
        <div class="fs-right-scroll">
          <!-- NEXT STEP -->
          <section class="fs-panel-card next-card">
            <div class="fs-panel-title">
              <span>Next Step</span>
              {#if nextStep}
                <button type="button" class="subtle-button compact" onclick={() => { playing = false; onstep(safeIdx + 1); }}>Step →</button>
              {/if}
            </div>
            {#if nextStep}
              <div class="fs-next-meta">
                <span class="ev-chip {nextStep.event}">{eventLabel(nextStep.event)}</span>
                <strong class="mono">{nextStep.function}</strong>
                <span class="mono muted">L{nextStep.line}:{nextStep.col}</span>
              </div>
              <pre class="fs-mini-code">{nextStep.source_line || '(step)'}</pre>
              <div class="fs-next-hints mono muted">
                <span>#{nextStep.index + 1}</span>
                <span>{nextStep.statement_kind}</span>
                {#if nextStep.depth > current.depth}<span class="pos">↓ enters call</span>
                {:else if nextStep.depth < current.depth}<span class="warn">↑ returns</span>{/if}
              </div>
            {:else}
              <p class="trace-muted">End of trace. Program completed (exit {report.exit_code}).</p>
            {/if}
          </section>

          <!-- TIME & SPACE COMPLEXITY -->
          {#if complexity}
            <section class="fs-panel-card">
              <div class="fs-panel-title">
                <span>Time & Space Complexity</span>
                <span class="mini-badge">runtime est.</span>
              </div>
              <div class="fs-cx-grid">
                <div class="fs-cx-box time">
                  <span>Time</span>
                  <strong class="mono">{complexity.time}</strong>
                  <small>{complexity.timeBasis}</small>
                </div>
                <div class="fs-cx-box space">
                  <span>Space</span>
                  <strong class="mono">{complexity.space}</strong>
                  <small>{complexity.spaceBasis}</small>
                </div>
              </div>
              <div class="fs-cx-metrics mono muted">
                <span>Loops: {complexity.loopSteps}</span>
                <span>Branches: {complexity.branchSteps}</span>
                <span>Calls: {complexity.callSteps}</span>
                <span>Hottest: {complexity.maxLineHits}×</span>
              </div>
            </section>
          {/if}

          <!-- CALL STACK -->
          <section class="fs-panel-card">
            <div class="fs-panel-title">
              <span>Call Stack ({current.stack.length})</span>
              <span class="mono muted">depth {current.depth} / max {report.peak_depth}</span>
            </div>
            <div class="stack-list">
              {#each current.stack as f, idx (`${f.name}-${idx}`)}
                <div class={['stack-row', { top: idx === 0 }]}>
                  <span class="mono muted">#{idx}</span>
                  <span class="mono strong">{f.name}</span>
                  <span class="mono muted">{f.file.split(/[/\\]/).pop()}:{f.line}</span>
                </div>
              {/each}
            </div>
          </section>

          <!-- CURRENT STEP CHANGES -->
          <section class="fs-panel-card">
            <div class="fs-panel-title">
              <span>Step Changes ({current.changes.length})</span>
              <span class={['mono', { pos: current.memory.delta_bytes > 0, neg: current.memory.delta_bytes < 0 }]}>{formatDeltaBytes(current.memory.delta_bytes)}</span>
            </div>
            {#if current.changes.length}
              <div class="change-list">
                {#each current.changes as c (`${c.scope}:${c.name}:${c.kind}`)}
                  <div class="change-row {c.kind}">
                    <span class="chg-tag">{c.kind.toUpperCase()}</span>
                    <span class="mono strong">{c.name}</span>
                    <span class="mono muted">{c.type_name}</span>
                    <span class="mono chg-val">
                      {#if c.kind === 'added'}→ {c.new_value}
                      {:else if c.kind === 'removed'}{c.old_value} → drop
                      {:else}{c.old_value} → {c.new_value}{/if}
                    </span>
                    <span class="mono chg-delta">{formatDeltaBytes(c.delta_bytes)}</span>
                  </div>
                {/each}
              </div>
            {:else}
              <p class="trace-muted">No variable changes on this step.</p>
            {/if}
          </section>

          <!-- VARIABLES IN SCOPE -->
          <section class="fs-panel-card">
            <div class="fs-panel-title">
              <span>Variables ({current.variables.length})</span>
              <span class="mono muted">{formatBytes(current.memory.total_variable_bytes)}</span>
            </div>
            {#if current.variables.length}
              <div class="fs-var-list">
                {#each current.variables as v (`${v.scope}:${v.name}`)}
                  <button type="button" class="fs-var-item" onclick={onopenmemory} title="Inspect header in Memory Intelligence">
                    <span class="mono strong">{v.name}</span>
                    <span class="mono muted fs-var-type">{v.type_name}</span>
                    <span class="mono fs-var-val">{v.value}</span>
                    <span class="mono muted fs-var-sz">{formatBytes(v.size_bytes)}</span>
                  </button>
                {/each}
              </div>
            {:else}
              <p class="trace-muted">No user variables in scope.</p>
            {/if}
          </section>
        </div>
      </aside>
    </div>
  {/if}
</div>
