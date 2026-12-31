<script lang="ts">
  import type { AdlStatus } from '../ipc/generated/AdlStatus';
  import type { AdlCommand } from '../ipc/generated/AdlCommand';
  import AnsiOutput from '../terminal/AnsiOutput.svelte';

  interface Props {
    hasWorkspace: boolean;
    trusted: boolean;
    busy: boolean;
    adl: AdlStatus | null;
    output: string;
    onrefresh: () => void;
    ontrust: () => void;
    onaction: (command: AdlCommand, pkg?: string | null, version?: string | null) => Promise<boolean>;
    onopenGraph: () => void;
  }

  let { hasWorkspace, trusted, busy, adl, output, onrefresh, ontrust, onaction, onopenGraph }: Props = $props();

  let pkgName = $state('');
  let pkgVersion = $state('');
  let showAdd = $state(false);

  async function submitAdd() {
    const name = pkgName.trim();
    if (!name) return;
    if (await onaction('add', name, pkgVersion.trim() || null)) {
      pkgName = '';
      pkgVersion = '';
      showAdd = false;
    }
  }
</script>

<div class="side-heading">
  <span>ADL Packages</span>
  <div>
    {#if adl?.available && adl?.has_manifest && trusted}
      <button class="icon-button" title="Add dependency" aria-label="Add dependency" disabled={busy} onclick={() => { showAdd = !showAdd; }}>+</button>
      <button class="icon-button" title="Open dependency graph" aria-label="Open dependency graph" disabled={busy} onclick={onopenGraph}>◎</button>
      <button class="icon-button" title="Refresh ADL status" aria-label="Refresh ADL" disabled={busy} onclick={onrefresh}>↻</button>
    {/if}
  </div>
</div>

{#if !hasWorkspace}
  <p class="sidebar-hint">Open a folder to manage ADL dependencies.</p>
{:else if !trusted}
  <div class="trust-card">
    <div class="trust-label"><span class="status-dot"></span>Restricted mode</div>
    <p>Trust this workspace to run <code>adl</code> package manager commands.</p>
    <button class="subtle-button" disabled={busy} onclick={ontrust}>Review trust…</button>
  </div>
{:else if !adl}
  <p class="sidebar-hint">Loading ADL project status…</p>
  <div class="panel-pad"><button class="subtle-button" disabled={busy} onclick={onrefresh}>Load packages</button></div>
{:else if !adl.available || !adl.has_manifest}
  <p class="sidebar-hint">{adl.message ?? 'No adesh.adl project found.'}</p>
  <div class="panel-pad"><button class="subtle-button" disabled={busy} onclick={onrefresh}>Retry</button></div>
{:else}
  <div class="gh-repo-card">
    <strong>{adl.project_name ?? 'Adesh Project'}{#if adl.project_version} <small>v{adl.project_version}</small>{/if}</strong>
    <small>{adl.packages.length} packages · {adl.nodes.length} graph nodes · {adl.edges.length} edges</small>
  </div>

  <div class="adl-actions">
    <button class="subtle-button" disabled={busy} onclick={() => void onaction('install')}>Install</button>
    <button class="subtle-button" disabled={busy} onclick={() => void onaction('update')}>Update</button>
    <button class="subtle-button" disabled={busy} onclick={onopenGraph}>Graph</button>
  </div>

  {#if showAdd}
    <form class="entry-form" onsubmit={event => { event.preventDefault(); void submitAdd(); }}>
      <label for="adl-pkg-name">Package name</label>
      <input id="adl-pkg-name" bind:value={pkgName} required maxlength="128" placeholder="http" autocomplete="off" />
      <label for="adl-pkg-ver">Version requirement (optional)</label>
      <input id="adl-pkg-ver" bind:value={pkgVersion} maxlength="64" placeholder="^1.0.0" autocomplete="off" />
      <div>
        <button type="button" class="subtle-button" onclick={() => { showAdd = false; }}>Cancel</button>
        <button type="submit" class="primary-button" disabled={busy || !pkgName.trim()}>Add</button>
      </div>
    </form>
  {/if}

  {#if adl.message}
    <p class="field-error panel-pad" role="status">{adl.message}</p>
  {/if}

  <div class="tree">
    <div class="git-section-head"><span>Dependencies</span><span class="count">{adl.packages.length}</span></div>
    {#each adl.packages as pkg (`${pkg.name}-${pkg.version}-${pkg.depth}`)}
      <div class="git-row">
        <button class="git-file-btn" style:padding-left="{10 + Math.max(0, pkg.depth - 1) * 12}px" title="Explain why {pkg.name} is installed"
          disabled={busy} onclick={() => void onaction('why', pkg.name)}>
          <span class="file-badge" style:--badge="#c98a4b">P</span>
          <span class="file-name">{pkg.name}</span>
          <small class="adl-ver">{pkg.version}{#if pkg.source} · {pkg.source}{/if}</small>
        </button>
        {#if pkg.depth <= 1}
          <button class="icon-button git-act" title="Remove {pkg.name}" aria-label="Remove {pkg.name}" disabled={busy}
            onclick={() => void onaction('remove', pkg.name)}>×</button>
        {/if}
      </div>
    {/each}
    {#if !adl.packages.length}<p class="git-empty">No resolved dependencies yet.</p>{/if}

    {#if output}
      <div class="git-section-head"><span>Last Output</span></div>
      <AnsiOutput text={output} className="adl-output" />
    {/if}
  </div>
{/if}
