<script lang="ts">
  import type { LocalDocument } from '../controller';
  import type { IrArtifact } from '../ipc/generated/IrArtifact';
  import type { IrStage } from '../ipc/generated/IrStage';
  import { HEADER_HEIGHT, LINE_HEIGHT, layoutCfg } from './cfgLayout';
  import IrText from './IrText.svelte';

  interface Props {
    document: LocalDocument;
    trusted: boolean;
    fontSize: number;
    inspect: (id: string, stage: IrStage) => Promise<IrArtifact>;
    onclose: () => void;
  }
  let { document: doc, trusted, fontSize, inspect, onclose }: Props = $props();

  const stages: readonly { readonly id: IrStage; readonly label: string; readonly title: string }[] = [
    { id: 'cfg', label: 'CFG', title: 'Control flow of each function' },
    { id: 'ast', label: 'AST', title: 'Syntax tree' },
    { id: 'hir', label: 'HIR', title: 'High-level IR' },
    { id: 'mir', label: 'MIR', title: 'Ownership and drops' },
    { id: 'vir', label: 'VIR', title: 'Typed virtual registers' },
    { id: 'lir', label: 'LIR', title: 'Low-level IR' },
    { id: 'mlir', label: 'MLIR', title: 'MLIR text' },
  ];
  let stage = $state<IrStage>('cfg');
  let artifact = $state.raw<IrArtifact | null>(null);
  // Not reactive: the effect below both reads and writes it.
  let shownFor = '';
  let failure = $state<string | null>(null);
  let loading = $state(false);
  let functionName = $state('');
  let supported = $derived(doc.relative_path.endsWith('.adesh'));
  let fn = $derived(artifact?.cfg.find(f => f.function_name === functionName) ?? artifact?.cfg[0]);
  let layout = $derived(fn ? layoutCfg(fn) : null);

  let request = 0;
  $effect(() => {
    const id = doc.document_id, wanted = stage;
    void doc.text;
    if (!supported || !trusted) { artifact = null; failure = null; return; }
    const key = `${id} ${wanted}`, current = ++request;
    if (shownFor !== key) artifact = null;
    const timer = setTimeout(async () => {
      loading = true;
      try {
        const next = await inspect(id, wanted);
        if (current !== request) return;
        artifact = next; shownFor = key; failure = null;
      } catch (error) { if (current === request) failure = error instanceof Error ? error.message : 'The stage could not be read.'; }
      finally { if (current === request) loading = false; }
    }, shownFor === key ? 450 : 0);
    return () => clearTimeout(timer);
  });
</script>

<section class="lab" aria-label="Compiler Lab">
  <div class="lab-head">
    <div class="lab-stages" role="tablist" aria-label="Compiler stage">
      {#each stages as s}<button role="tab" aria-selected={stage === s.id} class={{ active: stage === s.id }} title={s.title} onclick={() => { stage = s.id; }}>{s.label}</button>{/each}
    </div>
    {#if stage === 'cfg' && artifact?.cfg.length}
      <select aria-label="Function" value={fn?.function_name} onchange={e => { functionName = e.currentTarget.value; }}>
        {#each artifact.cfg as f}<option>{f.function_name}</option>{/each}
      </select>
    {/if}
    <span class="lab-state" role="status">{loading ? 'Compiling…' : ''}</span>
    <button class="icon-button" aria-label="Close Compiler Lab" title="Close Compiler Lab" onclick={onclose}>×</button>
  </div>
  {#if failure}<p class="lab-failure" role="alert">{failure}{artifact ? ' The last result is shown below.' : ''}</p>{/if}
  {#if !supported}<p class="lab-empty">Compiler Lab shows the stages of <code>.adesh</code> files. Open one to start.</p>
  {:else if !trusted}<p class="lab-empty">Trust the workspace to run the compiler. Compiler Lab never runs your program.</p>
  {:else if artifact}
    {#if artifact.completeness !== 'complete'}<p class="lab-note">{artifact.diagnostics.join(' ') || 'This stage is incomplete.'}</p>{/if}
    <div class={['lab-body', { stale: !!failure }]}>
      {#if stage === 'cfg'}
        {#if layout && fn}
          <svg style:width="{layout.width}px" style:height="{layout.height}px" role="img" aria-label="Control-flow graph of {fn.function_name}">
            <defs><marker id="cfg-arrow" viewBox="0 0 8 8" refX="7" refY="4" markerWidth="7" markerHeight="7" orient="auto-start-reverse"><path d="M0,0.5 L7.5,4 L0,7.5z" /></marker></defs>
            {#each layout.edges as edge}
              <path class={['cfg-edge', edge.label, { back: edge.back }]} d={edge.path} marker-end="url(#cfg-arrow)" />
            {/each}
            {#each layout.nodes as node (node.id)}
              <g class={['cfg-node', node.kind]} transform="translate({node.x},{node.y})">
                <rect width={node.width} height={node.height} rx="6" />
                <text class="cfg-title" x="10" y="14">{node.title}</text>
                {#each node.lines as line, i}<text x="10" y={HEADER_HEIGHT + 12 + i * LINE_HEIGHT}><title>{line.raw}</title>{line.text}</text>{/each}
                {#if node.more}<text class="cfg-more" x="10" y={HEADER_HEIGHT + 12 + node.lines.length * LINE_HEIGHT}>{node.more} more</text>{/if}
              </g>
            {/each}
          </svg>
          {#if layout.hidden}<p class="lab-note">{layout.hidden} empty unreachable {layout.hidden === 1 ? 'block' : 'blocks'} hidden.</p>{/if}
        {:else}<p class="lab-empty">This file declares no functions.</p>{/if}
      {:else}<IrText text={artifact.text ?? ''} {fontSize} />{/if}
    </div>
  {:else if !failure}<p class="lab-empty">Compiling…</p>{/if}
</section>
