<script lang="ts">
  import type { LocalDocument } from '../controller';
  import type { LiveMemoryHeader } from '../ipc/generated/LiveMemoryHeader';
  import type { MemoryHeaderSchema } from '../ipc/generated/MemoryHeaderSchema';
  import type { TraceReport } from '../ipc/generated/TraceReport';
  import HeaderDiagram from './HeaderDiagram.svelte';
  import {
    buildAreaPath,
    buildCategorySlices,
    computeLineMemoryDeltas,
    estimateComplexity,
    findNextMemoryStepIndex,
    formatBytes,
    formatDeltaBytes,
  } from './traceHelpers';

  interface Props {
    document: LocalDocument;
    trusted: boolean;
    report: TraceReport | null;
    loading: boolean;
    error: string | null;
    stepIndex: number;
    onrun: () => void;
    onjumpstep: (index: number) => void;
    onopentrace: () => void;
    onclose: () => void;
  }

  let {
    document: doc,
    trusted,
    report,
    loading,
    error,
    stepIndex,
    onrun,
    onjumpstep,
    onopentrace,
    onclose,
  }: Props = $props();

  type LeftTab = 'headers' | 'vars' | 'steps' | 'containers';
  let dialogEl = $state<HTMLDivElement | null>(null);
  let leftTab = $state<LeftTab>('headers');
  let query = $state('');
  let selectedSchemaId = $state<string>('arc_header');
  let selectedLiveName = $state<string | null>(null);

  let supported = $derived(doc.relative_path.endsWith('.adesh'));
  let sourceLines = $derived(doc.text.split('\n'));
  let steps = $derived(report?.steps ?? []);
  let safeIdx = $derived(Math.min(Math.max(0, stepIndex), Math.max(0, steps.length - 1)));
  let current = $derived(steps[safeIdx] ?? null);
  let mem = $derived(report?.memory ?? null);

  let categories = $derived(mem ? buildCategorySlices(mem.categories) : []);
  let varSeries = $derived(buildAreaPath(steps.map(s => s.memory.total_variable_bytes), 920, 56, 4));
  let heapSeries = $derived(buildAreaPath(steps.map(s => s.memory.heap_memory), 920, 56, 4));
  let lineMemDeltas = $derived(computeLineMemoryDeltas(steps));
  let memCodeRows = $derived(
    sourceLines.map((text, idx) => {
      const lineNo = idx + 1;
      const delta = lineMemDeltas.get(lineNo);
      const isCurrent = current?.line === lineNo;
      return { lineNo, text, delta, isCurrent };
    }),
  );
  let nextMemIdx = $derived(findNextMemoryStepIndex(steps, safeIdx));
  let nextMemStep = $derived(nextMemIdx >= 0 ? steps[nextMemIdx] : null);

  let complexity = $derived(
    report && mem
      ? estimateComplexity(
          steps,
          report.peak_depth,
          mem.summary.peak_variable_bytes,
          mem.live_headers.reduce((s, h) => s + h.header_bytes, 0),
          mem.live_headers.reduce((s, h) => s + h.payload_bytes, 0),
        )
      : null,
  );

  let memSteps = $derived(
    steps.filter(s => s.memory.delta_bytes !== 0 || s.memory.delta_allocs !== 0 || s.event === 'alloc'),
  );

  let filteredVars = $derived.by(() => {
    const list = mem?.variables ?? [];
    const q = query.trim().toLowerCase();
    return q ? list.filter(v => v.name.toLowerCase().includes(q) || v.type_name.toLowerCase().includes(q)) : list;
  });

  let activeLiveHeader = $derived.by<LiveMemoryHeader | null>(() => {
    if (!selectedLiveName) return null;
    return current?.variables.find(v => v.name === selectedLiveName)?.header
      ?? mem?.live_headers.find(h => h.name === selectedLiveName)
      ?? null;
  });

  let activeSchema = $derived<MemoryHeaderSchema | null>(
    mem?.header_schemas.find(s => s.id === selectedSchemaId) ?? mem?.header_schemas[0] ?? null,
  );

  let maxVarBytes = $derived(Math.max(1, ...(mem?.variables.map(v => v.size_bytes) ?? [1])));

  $effect(() => {
    dialogEl?.focus({ preventScroll: true });
  });

  $effect(() => {
    const line = current?.line;
    if (!line) return;
    const el = document.getElementById(`fs-mem-line-${line}`);
    el?.scrollIntoView({ block: 'nearest' });
  });

  function jumpToLine(lineNo: number) {
    let idx = steps.findIndex((s, i) => i > safeIdx && s.line === lineNo);
    if (idx < 0) idx = steps.findIndex(s => s.line === lineNo);
    if (idx >= 0) onjumpstep(idx);
  }

  function selectVar(name: string) {
    selectedLiveName = name;
    const stepIdx = steps.findIndex(s => s.changes.some(c => c.name === name));
    if (stepIdx >= 0) onjumpstep(stepIdx);
  }

  function handleKey(event: KeyboardEvent) {
    if (event.key === 'Escape') {
      event.preventDefault();
      onclose();
    } else if (event.key === 'ArrowRight' && steps.length && !(event.target instanceof HTMLInputElement)) {
      event.preventDefault();
      onjumpstep(Math.min(steps.length - 1, safeIdx + 1));
    } else if (event.key === 'ArrowLeft' && steps.length && !(event.target instanceof HTMLInputElement)) {
      event.preventDefault();
      onjumpstep(Math.max(0, safeIdx - 1));
    }
  }

  function exportJson() {
    if (!mem || !report) return;
    const blob = new Blob([JSON.stringify({ source_path: report.source_path, pointer_width_bits: report.pointer_width_bits, memory: mem }, null, 2)], { type: 'application/json' });
    const url = URL.createObjectURL(blob);
    const a = document.createElement('a');
    a.href = url;
    a.download = `${doc.relative_path.split('/').pop() ?? 'memory'}.memory-intel.json`;
    a.click();
    URL.revokeObjectURL(url);
  }
</script>

<!-- svelte-ignore a11y_no_noninteractive_tabindex -->
<!-- svelte-ignore a11y_no_noninteractive_element_interactions -->
<div bind:this={dialogEl} class="fs-workbench memory" role="dialog" aria-modal="true" aria-label="Adesh Code Memory Intelligence Full Screen" tabindex="-1" onkeydown={handleKey}>
  <header class="fs-topbar">
    <div class="fs-brand">
      <span class="trace-badge mem">MEM</span>
      <strong>{doc.relative_path}</strong>
      <div class="fs-mode-switch" role="tablist" aria-label="Workbench mode">
        <button type="button" role="tab" aria-selected="false" onclick={onopentrace}>⌖ Code Trace</button>
        <button type="button" role="tab" aria-selected="true" class="active mem">▦ Memory Intel</button>
      </div>
    </div>

    {#if report && mem && complexity}
      <div class="fs-header-stats">
        <span class="fs-pill">Peak <strong>{formatBytes(mem.summary.peak_variable_bytes)}</strong></span>
        <span class="fs-pill">Heap <strong>{formatBytes(mem.categories.heap_memory)}</strong></span>
        <span class="fs-pill">Hdr Overhead <strong>{complexity.headerOverheadPct.toFixed(0)}%</strong></span>
        <span class="fs-pill space" title={complexity.spaceBasis}>Space <strong>{complexity.space}</strong></span>
        <span class="fs-pill time" title={complexity.timeBasis}>Time <strong>{complexity.time}</strong></span>
      </div>
    {/if}

    <div class="fs-actions">
      <button type="button" class="primary-button compact" disabled={!supported || !trusted || loading} onclick={onrun}>
        {loading ? 'Analyzing…' : mem ? 'Re-analyze' : 'Analyze Memory'}
      </button>
      {#if report}
        <button type="button" class="icon-button" title="Export memory JSON" aria-label="Export memory JSON" onclick={exportJson}>⤓</button>
      {/if}
      <button type="button" class="fs-close-btn" title="Close (Esc)" onclick={onclose}>✕ Close</button>
    </div>
  </header>

  {#if error}
    <div class="trace-error" role="alert">{error}</div>
  {/if}

  {#if !supported || !trusted || (!mem && !loading)}
    <div class="fs-empty-state">
      {#if !supported}
        <h2>Open a <code>.adesh</code> file</h2>
        <p>Memory Intelligence visualizes every runtime header, allocation step, heap/stack category, and complexity bound.</p>
      {:else if !trusted}
        <h2>Trust this workspace first</h2>
        <p>Analyzing memory runs your program on the Adesh interpreter to inspect real runtime headers and allocator telemetry.</p>
      {:else}
        <h2>Full-Screen Memory & Header Intelligence</h2>
        <p>Left: runtime headers, variables, and allocation steps · Middle: source code with byte deltas + live header byte diagram · Right: next allocation, call stack footprint, space/time complexity, and insights.</p>
        <button type="button" class="primary-button" onclick={onrun}>Analyze Memory</button>
      {/if}
    </div>
  {:else if loading && !mem}
    <div class="fs-empty-state"><p>Collecting live memory headers and allocator telemetry…</p></div>
  {:else if report && mem && current}
    <!-- Full-width memory scrubber timeline -->
    <div class="fs-mem-timeline">
      <div class="fs-mem-tl-label mono muted">
        <span>Step {safeIdx + 1}/{steps.length}</span>
        <span>Var {formatBytes(current.memory.total_variable_bytes)}</span>
        <span>Heap {formatBytes(current.memory.heap_memory)}</span>
        <span>Stack {formatBytes(current.memory.stack_memory)}</span>
      </div>
      <div class="fs-mem-tl-chart">
        <svg viewBox="0 0 920 56" preserveAspectRatio="none" aria-label="Memory usage timeline">
          <path class="mem-tl-area" d={varSeries.areaPath} />
          <path class="mem-tl-line" d={varSeries.linePath} />
          <path class="mem-tl-heap" d={heapSeries.linePath} />
          {#if varSeries.points[safeIdx]}
            <line class="mem-tl-cursor" x1={varSeries.points[safeIdx].x} y1="0" x2={varSeries.points[safeIdx].x} y2="56" />
          {/if}
        </svg>
        <input
          type="range"
          class="fs-mem-range"
          aria-label="Scrub memory timeline"
          min="0"
          max={Math.max(0, steps.length - 1)}
          value={safeIdx}
          oninput={e => onjumpstep(Number(e.currentTarget.value))}
        />
      </div>
    </div>

    <div class="fs-grid-3">
      <!-- LEFT COLUMN: Memory Headers / Variables / Alloc Steps / Containers -->
      <aside class="fs-col fs-col-left" aria-label="Memory headers and variables">
        <div class="fs-col-head">
          <button type="button" class={['fs-tab-btn', { active: leftTab === 'headers' }]} onclick={() => { leftTab = 'headers'; }}>Headers</button>
          <button type="button" class={['fs-tab-btn', { active: leftTab === 'vars' }]} onclick={() => { leftTab = 'vars'; }}>Vars ({mem.variables.length})</button>
          <button type="button" class={['fs-tab-btn', { active: leftTab === 'steps' }]} onclick={() => { leftTab = 'steps'; }}>Δ Steps ({memSteps.length})</button>
          <button type="button" class={['fs-tab-btn', { active: leftTab === 'containers' }]} onclick={() => { leftTab = 'containers'; }}>Arr/Str</button>
        </div>

        {#if leftTab === 'headers'}
          <div class="fs-scroll-list padded">
            <div class="fs-subhead">Runtime Header Schemas ({mem.header_schemas.length})</div>
            {#each mem.header_schemas as s (s.id)}
              <button type="button" class={['fs-mem-card', { active: !selectedLiveName && selectedSchemaId === s.id }]} onclick={() => { selectedLiveName = null; selectedSchemaId = s.id; }}>
                <div class="fs-fn-top">
                  <strong class="mono">{s.name}</strong>
                  <span class="mono acc">{s.total_bytes} B</span>
                </div>
                <div class="fs-fn-meta mono muted"><span>{s.repr}</span><span>align {s.align_bytes}B</span></div>
              </button>
            {/each}

            {#if mem.live_headers.length}
              <div class="fs-subhead">Live Value Headers ({mem.live_headers.length})</div>
              {#each mem.live_headers as h (`lh-${h.scope}:${h.name}`)}
                <button type="button" class={['fs-mem-card', { active: selectedLiveName === h.name }]} onclick={() => selectVar(h.name)}>
                  <div class="fs-fn-top">
                    <strong class="mono">{h.name}</strong>
                    <span class="mono acc">{h.total_bytes} B</span>
                  </div>
                  <div class="fs-fn-meta mono muted"><span>{h.header_kind}</span><span>{h.header_bytes}H / {h.payload_bytes}D</span></div>
                </button>
              {/each}
            {/if}
          </div>
        {:else if leftTab === 'vars'}
          <div class="fs-filters">
            <input type="search" aria-label="Filter variables" placeholder="Filter variable or type…" bind:value={query} />
          </div>
          <div class="fs-scroll-list padded">
            {#each filteredVars as v (`mv-${v.name}:${v.type_name}`)}
              <button type="button" class={['fs-mem-card', { active: selectedLiveName === v.name }]} onclick={() => selectVar(v.name)}>
                <div class="fs-fn-top">
                  <strong class="mono">{v.name}</strong>
                  <span class="mono acc">{formatBytes(v.size_bytes)}</span>
                </div>
                <div class="mini-bar full accent2"><div style:width="{Math.max(4, (v.size_bytes / maxVarBytes) * 100)}%"></div></div>
                <div class="fs-fn-meta mono muted"><span>{v.type_name}</span><span>{v.is_const ? 'const' : 'let'}</span></div>
              </button>
            {/each}
          </div>
        {:else if leftTab === 'steps'}
          <div class="fs-scroll-list">
            {#each memSteps as s (s.index)}
              <button type="button" class={['fs-step-row', { active: s.index === current.index }]} onclick={() => onjumpstep(steps.indexOf(s))}>
                <span class="mono muted fs-step-idx">#{s.index + 1}</span>
                <span class="mono fs-step-line">L{s.line}</span>
                <span class="mono fs-step-code">{s.source_line || s.function}</span>
                <span class={['mono fs-step-delta', { pos: s.memory.delta_bytes > 0, neg: s.memory.delta_bytes < 0 }]}>{formatDeltaBytes(s.memory.delta_bytes)}</span>
              </button>
            {/each}
          </div>
        {:else}
          <div class="fs-scroll-list padded">
            <div class="fs-subhead">Arrays ({mem.arrays.length})</div>
            {#each mem.arrays as a (`ma-${a.scope}:${a.name}`)}
              <button type="button" class="fs-mem-card" onclick={() => selectVar(a.name)}>
                <div class="fs-fn-top"><strong class="mono">{a.name} [{a.element_type}]</strong><span class="mono acc">{formatBytes(a.total_bytes)}</span></div>
                <div class="fs-fn-meta mono muted"><span>len {a.length}/{a.capacity}</span><span>meta {a.metadata_bytes}B</span><span>slack {a.slack_bytes}B</span></div>
              </button>
            {/each}
            <div class="fs-subhead">Strings ({mem.strings.length})</div>
            {#each mem.strings as s (`ms-${s.scope}:${s.name}`)}
              <button type="button" class="fs-mem-card" onclick={() => selectVar(s.name)}>
                <div class="fs-fn-top"><strong class="mono">{s.name}</strong><span class="mono acc">{s.byte_len}B</span></div>
                <div class="fs-fn-meta mono muted"><span>{s.sso_eligible ? 'SSO ≤22B' : 'Heap'}</span><span>hdr {s.header_bytes}B</span></div>
              </button>
            {/each}
            <div class="fs-subhead">Objects / Instances ({mem.objects.length})</div>
            {#each mem.objects as o (`mo-${o.scope}:${o.name}`)}
              <button type="button" class="fs-mem-card" onclick={() => selectVar(o.name)}>
                <div class="fs-fn-top"><strong class="mono">{o.name} ({o.class_name})</strong><span class="mono acc">{formatBytes(o.total_bytes)}</span></div>
                <div class="fs-fn-meta mono muted"><span>{o.field_count} fields</span><span>hdr {o.header_bytes}B</span><span>{o.packed_layout ? 'Packed' : 'HashMap'}</span></div>
              </button>
            {/each}
          </div>
        {/if}
      </aside>

      <!-- MIDDLE COLUMN: Source Code (memory-annotated) + Visual Header Byte Layout -->
      <main class="fs-col fs-col-mid" aria-label="Memory annotated code and header diagram">
        <div class="fs-col-head">
          <strong class="mono">{current.function}</strong>
          <span class="mono muted">Line {current.line} · {formatBytes(current.memory.total_variable_bytes)} live</span>
          <span class={['fs-head-right mono', { pos: current.memory.delta_bytes > 0, neg: current.memory.delta_bytes < 0 }]}>{formatDeltaBytes(current.memory.delta_bytes)}</span>
        </div>

        <div class="fs-code-scroll">
          {#each memCodeRows as row (row.lineNo)}
            <button
              id="fs-mem-line-{row.lineNo}"
              type="button"
              class={['fs-code-line', { current: row.isCurrent, 'mem-pos': (row.delta ?? 0) > 0, 'mem-neg': (row.delta ?? 0) < 0 }]}
              onclick={() => jumpToLine(row.lineNo)}
            >
              <span class="fs-ln mono">{row.lineNo}</span>
              <span class="fs-src mono">{row.text || ' '}</span>
              {#if row.delta !== undefined && row.delta !== 0}
                <span class={['fs-mem-badge mono', { pos: row.delta > 0, neg: row.delta < 0 }]}>{formatDeltaBytes(row.delta)}</span>
              {/if}
            </button>
          {/each}
        </div>

        <div class="fs-header-dock">
          {#if activeLiveHeader}
            <HeaderDiagram
              title="{activeLiveHeader.name} — {activeLiveHeader.header_kind}"
              subtitle="{activeLiveHeader.scope} · {activeLiveHeader.storage} · header {activeLiveHeader.header_bytes} B / payload {activeLiveHeader.payload_bytes} B"
              totalBytes={activeLiveHeader.total_bytes}
              alignBytes={activeLiveHeader.align_bytes}
              fields={activeLiveHeader.fields}
            />
          {:else if activeSchema}
            <HeaderDiagram
              title={activeSchema.name}
              subtitle="{activeSchema.repr} · {activeSchema.source}"
              totalBytes={activeSchema.total_bytes}
              alignBytes={activeSchema.align_bytes}
              fields={activeSchema.fields.map(f => ({ name: f.name, offset: f.offset, size: f.size, category: f.category, type_name: f.type_name, note: f.note }))}
            />
          {/if}
        </div>
      </main>

      <!-- RIGHT COLUMN: Next Allocation, Call Stack Memory, Complexity, Categories & Insights -->
      <aside class="fs-col fs-col-right" aria-label="Next allocation, call stack memory, and complexity">
        <div class="fs-right-scroll">
          <!-- NEXT ALLOCATION / MEMORY EVENT -->
          <section class="fs-panel-card next-card">
            <div class="fs-panel-title">
              <span>Next Memory Event</span>
              {#if nextMemStep}
                <button type="button" class="subtle-button compact" onclick={() => onjumpstep(nextMemIdx)}>Jump →</button>
              {/if}
            </div>
            {#if nextMemStep}
              <div class="fs-next-meta">
                <span class="ev-chip alloc">#{nextMemStep.index + 1}</span>
                <strong class="mono">{nextMemStep.function}</strong>
                <span class="mono muted">L{nextMemStep.line}</span>
                <span class={['mono', { pos: nextMemStep.memory.delta_bytes > 0, neg: nextMemStep.memory.delta_bytes < 0 }]}>{formatDeltaBytes(nextMemStep.memory.delta_bytes)}</span>
              </div>
              <pre class="fs-mini-code">{nextMemStep.source_line || '(allocation)'}</pre>
            {:else}
              <p class="trace-muted">No further memory delta steps after #{safeIdx + 1}.</p>
            {/if}
          </section>

          <!-- SPACE & TIME COMPLEXITY -->
          {#if complexity}
            <section class="fs-panel-card">
              <div class="fs-panel-title">
                <span>Space & Time Complexity</span>
                <span class="mini-badge">runtime est.</span>
              </div>
              <div class="fs-cx-grid">
                <div class="fs-cx-box space">
                  <span>Space</span>
                  <strong class="mono">{complexity.space}</strong>
                  <small>{complexity.spaceBasis}</small>
                </div>
                <div class="fs-cx-box time">
                  <span>Time</span>
                  <strong class="mono">{complexity.time}</strong>
                  <small>{complexity.timeBasis}</small>
                </div>
              </div>
              <div class="fs-cx-metrics mono muted">
                <span>Peak: {formatBytes(complexity.peakBytes)}</span>
                <span>Hdr: {complexity.headerOverheadPct.toFixed(1)}%</span>
                <span>Ptr: {report.pointer_width_bits}b</span>
              </div>
            </section>
          {/if}

          <!-- CALL STACK FOOTPRINT -->
          <section class="fs-panel-card">
            <div class="fs-panel-title">
              <span>Call Stack Memory ({current.stack.length})</span>
              <span class="mono muted">{formatBytes(current.memory.stack_memory)}</span>
            </div>
            <div class="stack-list">
              {#each current.stack as f, idx (`${f.name}-${idx}`)}
                <div class={['stack-row', { top: idx === 0 }]}>
                  <span class="mono muted">#{idx}</span>
                  <span class="mono strong">{f.name}</span>
                  <span class="mono muted">~128 B · L{f.line}</span>
                </div>
              {/each}
            </div>
          </section>

          <!-- LAYOUT CATEGORIES -->
          <section class="fs-panel-card">
            <div class="fs-panel-title">
              <span>Layout Categories</span>
              <span class="mono muted">{formatBytes(mem.categories.heap_memory)} heap</span>
            </div>
            {#if categories.length}
              <div class="stacked-bar">
                {#each categories as c (c.key)}
                  <div class="stacked-seg" style:width="{Math.max(2, c.pct)}%" style:background={c.color} title="{c.label}: {formatBytes(c.bytes)}"></div>
                {/each}
              </div>
              <div class="fs-cat-list">
                {#each categories as c (c.key)}
                  <div class="fs-cat-row">
                    <span><span class="cat-dot" style:background={c.color}></span>{c.label}</span>
                    <span class="mono">{formatBytes(c.bytes)} <small class="muted">({c.pct.toFixed(0)}%)</small></span>
                  </div>
                {/each}
              </div>
            {/if}
          </section>

          <!-- ALLOCATORS & CACHE -->
          <section class="fs-panel-card">
            <div class="fs-panel-title">
              <span>Allocators & Cache</span>
              <span class="mono muted">{mem.allocator.total_allocations} allocs</span>
            </div>
            <div class="fs-cx-metrics mono muted">
              <span>Heap: {mem.allocator.heap_allocations}A/{mem.allocator.heap_deallocations}D</span>
              <span>Arena: {mem.allocator.arena_allocations}A</span>
              <span>Bump: {mem.allocator.bump_allocations}A</span>
              <span>Frag: {mem.allocator.bump_fragmentation_bp}bp</span>
              <span>ARC: {mem.allocator.active_shared}S/{mem.allocator.active_weak}W</span>
              <span>Cache: {mem.summary.method_cache_hit_pct.toFixed(0)}%</span>
            </div>
          </section>

          <!-- INSIGHTS -->
          <section class="fs-panel-card">
            <div class="fs-panel-title"><span>Insights ({mem.insights.length})</span></div>
            <div class="insight-list">
              {#each mem.insights as ins, i (`${ins.category}-${i}`)}
                <div class="insight-card {ins.severity}">
                  <div class="insight-head">
                    <span class="ev-chip {ins.severity}">{ins.severity.toUpperCase()}</span>
                    <strong>{ins.title}</strong>
                  </div>
                  <p>{ins.detail}</p>
                </div>
              {/each}
            </div>
          </section>
        </div>
      </aside>
    </div>
  {/if}
</div>
