<script lang="ts">
  import { tick, untrack } from 'svelte';
  import { SvelteSet } from 'svelte/reactivity';
  import VariableRow from './VariableRow.svelte';
  import { describe } from '../editor/debugging';
  import type { Debugger } from '../debug/debugger';
  import type { Breakpoint } from '../debug/breakpoints';
  import type { DebugErrors } from '../ipc/generated/DebugErrors';
  import type { DebugFrame } from '../ipc/generated/DebugFrame';

  interface Props {
    dbg: Debugger;
    canStart: boolean;
    /** A breakpoint to edit, asked for in the editor. */
    editing: { path: string; line: number } | null;
    act: (action: () => Promise<unknown>) => void;
    onstart: () => void;
    onrestart: () => void;
    onopen: (path: string, line: number) => void;
  }
  let { dbg, canStart, editing = $bindable(), act, onstart, onrestart, onopen }: Props = $props();
  // The app has one debugger for its whole life.
  const view = untrack(() => dbg.state);
  const open = new SvelteSet<string>(['scope/Local', 'scope/Closure']);
  const REASONS: Record<string, string> = { entry: 'Stopped at the start', breakpoint: 'Stopped at a breakpoint', step: 'Stopped after a step', pause: 'Paused', exception: 'Stopped at an error' };
  let watch = $state('');
  let form = $state({ condition: '', hit_count: '', log_message: '' });
  let points = $derived(Object.entries($view.breakpoints).sort(([a], [b]) => a.localeCompare(b)).flatMap(([path, list]) => list.map(point => ({ path, point }))));
  const load = (reference: number, start: number) => dbg.variables(reference, start);
  const set = (parent: number, name: string, value: string) => dbg.setVariable(parent, name, value);
  const isEdited = (path: string, line: number) => editing?.path === path && editing.line === line;

  $effect(() => {
    if (!editing) return;
    const point = dbg.view.breakpoints[editing.path]?.find(point => point.line === editing!.line);
    form = { condition: point?.condition ?? '', hit_count: point?.hit_count ?? '', log_message: point?.log_message ?? '' };
    void tick().then(() => document.querySelector<HTMLInputElement>('.breakpoint-form input')?.focus());
  });
  function saveForm() {
    const { path, line } = editing!;
    editing = null;
    act(() => dbg.update(path, line, { condition: form.condition.trim() || null, hit_count: form.hit_count.trim() || null, log_message: form.log_message.trim() || null }));
  }
  function select(frame: DebugFrame) {
    act(() => dbg.selectFrame(frame.id));
    if (frame.path) onopen(frame.path, frame.line);
  }
  const notes = (point: Breakpoint) => describe(point).title;
</script>

<div class="debug-panel">
  <section aria-label="Call stack">
    <header>
      <span>Call stack</span>
      {#if $view.phase === 'stopped'}<strong class={{ danger: $view.reason === 'exception' }} role="status">{REASONS[$view.reason] ?? 'Stopped'}</strong>
      {:else if $view.phase !== 'off'}<strong role="status">{$view.phase === 'starting' ? 'Starting…' : 'Running'}</strong>{/if}
    </header>
    {#if $view.stale}<p class="debug-note">You edited a file, so lines may differ from the running program. <button onclick={onrestart}>Restart</button></p>{/if}
    {#if $view.text}<p class="debug-error">{$view.text}</p>{/if}
    {#each $view.frames as frame (frame.id)}
      <button class={['frame-row', { selected: frame.id === $view.frameId, outside: !frame.path }]} onclick={() => select(frame)}>
        <span>{frame.name}</span><small>{frame.path ?? (frame.file || 'built in')}{frame.line ? `:${frame.line}` : ''}</small>
      </button>
    {/each}
    {#if $view.phase === 'off'}
      <div class="debug-empty"><p>Click left of a line number to set a breakpoint, then start the program. It runs on the interpreter; its output goes to the Output panel.</p>
        <button class="subtle-button" disabled={!canStart} onclick={onstart}>Debug file <kbd>Alt F5</kbd></button></div>
    {/if}
  </section>

  <section aria-label="Variables and watches">
    <header><span>Variables</span></header>
    {#if $view.phase === 'stopped'}
      {#key $view.stop}
        <div role="tree" aria-label="Variables">
          {#each $view.scopes as scope (scope.reference)}
            <VariableRow variable={{ name: scope.name, value: '', type_name: '', reference: scope.reference, count: 0, expression: null }} parent={0} path="scope/{scope.name}" depth={0} {open} {load} onset={set} />
          {/each}
        </div>
      {/key}
    {:else}<p class="debug-empty">{$view.phase === 'off' ? 'Shown while a program is stopped.' : 'The program is running.'}</p>{/if}
    <header><span>Watch</span></header>
    <form onsubmit={event => { event.preventDefault(); const text = watch; watch = ''; act(() => dbg.addWatch(text)); }}>
      <input aria-label="Expression to watch" placeholder="Add an expression, such as items.length" bind:value={watch} maxlength="4096" autocomplete="off" spellcheck="false" />
    </form>
    <div role="tree" aria-label="Watches">
      {#each $view.watches as item (item.expression)}
        <VariableRow variable={item.value ?? { name: item.expression, value: item.error ?? '', type_name: '', reference: 0, count: 0, expression: null }} parent={0} path="watch/{item.expression}" depth={0} {open} {load} onset={set}
          onremove={() => dbg.removeWatch(item.expression)} />
      {/each}
    </div>
  </section>

  <section aria-label="Breakpoints">
    <header><span>Breakpoints</span>
      <button class="panel-clear" disabled={!points.length} onclick={() => act(() => dbg.removeAll())}>Remove all</button></header>
    <label class="debug-errors">Stop at errors
      <select value={$view.errors} onchange={event => { const errors = event.currentTarget.value as DebugErrors; act(() => dbg.setErrors(errors)); }}>
        <option value="none">Never</option><option value="uncaught">Not caught</option><option value="all">All</option>
      </select></label>
    {#each points as { path, point } (`${path}:${point.line}`)}
      <div class="breakpoint-row">
        <input type="checkbox" checked={point.enabled} aria-label="Enable breakpoint {path}:{point.line}" onchange={event => { const enabled = event.currentTarget.checked; act(() => dbg.update(path, point.line, { enabled })); }} />
        <span class="cm-breakpoint {describe(point).look}"></span>
        <button class="breakpoint-place" title={notes(point)} onclick={() => onopen(path, point.line)}>{path}:{point.line}<small>{notes(point).replace(/^(Disabled breakpoint|Breakpoint|Log point)[,.]? ?/, '')}</small></button>
        <button class="icon-button" aria-label="Edit breakpoint {path}:{point.line}" title="Condition, hit count, log message" onclick={() => { editing = isEdited(path, point.line) ? null : { path, line: point.line }; }}>✎</button>
        <button class="icon-button" aria-label="Remove breakpoint {path}:{point.line}" title="Remove" onclick={() => act(() => dbg.toggle(path, point.line))}>×</button>
      </div>
      {#if isEdited(path, point.line)}
        <form class="breakpoint-form" onsubmit={event => { event.preventDefault(); saveForm(); }}>
          <label>Stop only if<input bind:value={form.condition} placeholder="count > 10" maxlength="4096" autocomplete="off" spellcheck="false" /></label>
          <label>Hit count<input bind:value={form.hit_count} placeholder="5, >= 5, or % 5" maxlength="64" autocomplete="off" spellcheck="false" /></label>
          <label>Print instead of stopping<input bind:value={form.log_message} placeholder={'total is {total}'} maxlength="4096" autocomplete="off" spellcheck="false" /></label>
          <div class="dialog-actions"><button type="button" class="subtle-button" onclick={() => { editing = null; }}>Cancel</button><button type="submit" class="primary-button">Apply</button></div>
        </form>
      {/if}
    {/each}
    {#if !points.length}<p class="debug-empty">None. F9 sets one on the line of the cursor.</p>{/if}
  </section>
</div>
