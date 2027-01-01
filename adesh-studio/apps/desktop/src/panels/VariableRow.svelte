<script lang="ts">
  import VariableRow from './VariableRow.svelte';
  import type { DebugVariable } from '../ipc/generated/DebugVariable';

  interface Props {
    variable: DebugVariable;
    /** The reference of what it is a part of; 0 if it cannot be changed. */
    parent: number;
    /** Tells it from the others, also at the next stop. */
    path: string;
    depth: number;
    open: Set<string>;
    load: (reference: number, start: number) => Promise<DebugVariable[]>;
    onset: (parent: number, name: string, value: string) => Promise<DebugVariable>;
    onremove?: () => void;
  }
  let { variable: given, parent, path, depth, open, load, onset, onremove }: Props = $props();
  const PAGE = 100;
  let changed = $state.raw<DebugVariable | null>(null);
  let variable = $derived(changed ?? given);
  let parts = $state.raw<DebugVariable[] | null>(null);
  let more = $state(false);
  let failed = $state<string | null>(null);
  let draft = $state<string | null>(null);
  let isOpen = $derived(open.has(path) && variable.reference > 0);

  $effect(() => { void given; changed = null; });
  $effect(() => {
    const { reference } = variable;
    parts = null; failed = null;
    if (!isOpen) return;
    let current = true;
    load(reference, 0).then(found => { if (current) { parts = found; more = found.length === PAGE; } },
      error => { if (current) failed = error.message; });
    return () => { current = false; };
  });

  async function loadMore() {
    const found = await load(variable.reference, parts!.length);
    parts = [...parts!, ...found];
    more = found.length === PAGE;
  }
  function toggle() { if (!variable.reference) return; if (open.has(path)) open.delete(path); else open.add(path); }
  async function commit() {
    const text = draft;
    draft = null;
    if (text === null || text === variable.value) return;
    try { changed = await onset(parent, variable.name, text); failed = null; }
    catch (error) { failed = error instanceof Error ? error.message : 'The value was not changed.'; }
  }
  const focus = (input: HTMLInputElement) => { input.focus(); input.select(); };
</script>

<div class="variable-row" role="treeitem" aria-selected="false" aria-expanded={variable.reference ? isOpen : undefined} style:padding-left="{8 + depth * 14}px">
  <button class="variable-name" onclick={toggle} disabled={!variable.reference} title={variable.type_name}><span class="twisty">{variable.reference ? (isOpen ? '▾' : '▸') : ''}</span>{variable.name}</button>
  {#if draft !== null}
    <input aria-label="New value of {variable.name}" bind:value={draft} {@attach focus} onblur={() => { draft = null; }}
      onkeydown={event => { if (event.key === 'Enter') void commit(); else if (event.key === 'Escape') { event.stopPropagation(); draft = null; } }} />
  {:else if parent && variable.expression}
    <button class="variable-value" title="{variable.type_name}. Double-click to change." ondblclick={() => { draft = variable.value; }}
      onkeydown={event => { if (event.key === 'Enter') { event.preventDefault(); draft = variable.value; } }}>{variable.value}</button>
  {:else}<span class="variable-value" title={variable.type_name}>{variable.value}</span>{/if}
  {#if onremove}<button class="icon-button" aria-label="Remove watch {variable.name}" title="Remove" onclick={onremove}>×</button>{/if}
</div>
{#if failed}<p class="variable-error" role="alert" style:padding-left="{24 + depth * 14}px">{failed}</p>{/if}
{#if isOpen && parts}
  {#each parts as part, i (`${i}:${part.name}`)}
    <VariableRow variable={part} parent={variable.reference} path="{path}/{part.name}" depth={depth + 1} {open} {load} {onset} />
  {/each}
  {#if more}<button class="variable-more" style:margin-left="{24 + depth * 14}px" onclick={() => void loadMore().catch(error => { failed = error.message; })}>Show more</button>{/if}
{/if}
