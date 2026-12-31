<script lang="ts">
  import type { GitStatus } from '../ipc/generated/GitStatus';
  import type { GitCommit } from '../ipc/generated/GitCommit';
  import type { GitFileChange } from '../ipc/generated/GitFileChange';
  import { fileBadge } from '../workbench';
  import { layoutCommitGraph } from './gitGraphLayout';

  interface Props {
    hasWorkspace: boolean;
    trusted: boolean;
    busy: boolean;
    git: GitStatus | null;
    commits: GitCommit[];
    onrefresh: () => void;
    oninit: () => void;
    ontrust: () => void;
    ondiff: (path: string, staged: boolean) => void;
    onstage: (paths: string[]) => void;
    onstageAll: () => void;
    onunstage: (paths: string[]) => void;
    ondiscard: (path: string) => void;
    oncommit: (message: string) => Promise<boolean>;
    oncheckout: (branch: string) => void;
    oncreateBranch: (name: string) => Promise<boolean>;
    onpull: () => void;
    onpush: () => void;
    onloadLog: () => void;
  }

  let {
    hasWorkspace, trusted, busy, git, commits,
    onrefresh, oninit, ontrust, ondiff, onstage, onstageAll, onunstage, ondiscard,
    oncommit, oncheckout, oncreateBranch, onpull, onpush, onloadLog,
  }: Props = $props();

  const LANE_W = 14;
  const ROW_H = 38;
  const MID_Y = ROW_H / 2;

  let activeTab = $state<'changes' | 'graph'>('changes');
  let commitMessage = $state('');
  let showNewBranch = $state(false);
  let newBranchName = $state('');
  let graphFilter = $state('');
  let selectedHash = $state<string | null>(null);
  let copiedHash = $state<string | null>(null);

  let stagedChanges = $derived(git?.changes.filter(c => c.staged) ?? []);
  let unstagedChanges = $derived(git?.changes.filter(c => !c.staged || c.worktree_status !== '.') ?? []);
  let totalChanges = $derived(stagedChanges.length + unstagedChanges.length);

  let filteredCommits = $derived.by(() => {
    const q = graphFilter.trim().toLowerCase();
    if (!q) return commits;
    return commits.filter(c =>
      c.subject.toLowerCase().includes(q)
      || c.author.toLowerCase().includes(q)
      || c.short_hash.toLowerCase().includes(q)
      || c.hash.toLowerCase().includes(q)
      || (c.refs ?? []).some(r => r.toLowerCase().includes(q))
    );
  });
  let graph = $derived(layoutCommitGraph(filteredCommits));
  let graphWidth = $derived(Math.max(26, Math.min(8, graph.maxLanes) * LANE_W + 10));

  function laneX(lane: number): number {
    return 10 + Math.min(7, lane) * LANE_W;
  }

  function statusLetter(change: GitFileChange, staged: boolean): string {
    if (change.conflicted) return '!';
    if (change.untracked) return 'U';
    return staged ? change.index_status : change.worktree_status;
  }

  function statusClass(letter: string): string {
    if (letter === 'A' || letter === 'U') return 'git-add';
    if (letter === 'D') return 'git-del';
    if (letter === '!') return 'git-conflict';
    return 'git-mod';
  }

  async function submitCommit() {
    const msg = commitMessage.trim();
    if (!msg || !stagedChanges.length) return;
    if (await oncommit(msg)) commitMessage = '';
  }

  async function submitBranch() {
    const name = newBranchName.trim();
    if (!name) return;
    if (await oncreateBranch(name)) {
      newBranchName = '';
      showNewBranch = false;
    }
  }

  function openGraphTab() {
    activeTab = 'graph';
    if (!commits.length) onloadLog();
  }

  async function copyHash(hash: string) {
    try {
      await navigator.clipboard?.writeText(hash);
      copiedHash = hash;
      setTimeout(() => { if (copiedHash === hash) copiedHash = null; }, 1200);
    } catch { /* ignore */ }
  }
</script>

<div class="side-heading">
  <span>Source Control</span>
  <div>
    {#if git?.is_repo && trusted}
      <button class="icon-button" title="Pull" aria-label="Git pull" disabled={busy} onclick={onpull}>↓</button>
      <button class="icon-button" title="Push" aria-label="Git push" disabled={busy} onclick={onpush}>↑</button>
      <button class="icon-button" title="Refresh Git status & graph" aria-label="Refresh Git" disabled={busy} onclick={() => { onrefresh(); onloadLog(); }}>↻</button>
    {/if}
  </div>
</div>

{#if !hasWorkspace}
  <p class="sidebar-hint">Open a folder to use Source Control.</p>
{:else if !trusted}
  <div class="trust-card">
    <div class="trust-label"><span class="status-dot"></span>Restricted mode</div>
    <p>Git commands run with your account permissions and can invoke repo hooks. Trust this folder to enable Source Control.</p>
    <button class="subtle-button" disabled={busy} onclick={ontrust}>Review trust…</button>
  </div>
{:else if !git}
  <p class="sidebar-hint">Loading Git status…</p>
  <div class="panel-pad"><button class="subtle-button" disabled={busy} onclick={onrefresh}>Check repository</button></div>
{:else if !git.available || !git.is_repo}
  <p class="sidebar-hint">{git.message ?? 'Git repository unavailable.'}</p>
  <div class="panel-pad adl-actions">
    {#if git.available}<button class="primary-button" disabled={busy} onclick={oninit}>Initialize Git</button>{/if}
    <button class="subtle-button" disabled={busy} onclick={onrefresh}>Retry</button>
  </div>
{:else}
  <div class="git-branch-bar">
    <span class="git-branch-icon" aria-hidden="true">⎇</span>
    <select class="git-branch-select" aria-label="Switch branch" disabled={busy || !git.branches.length} value={git.branch ?? ''}
      onchange={event => { const next = (event.currentTarget as HTMLSelectElement).value; if (next && next !== git?.branch) oncheckout(next); }}>
      {#if git.detached}<option value={git.branch ?? ''}>{git.branch} (detached)</option>{/if}
      {#each git.branches as branch}<option value={branch}>{branch}</option>{/each}
    </select>
    {#if git.ahead || git.behind}<span class="git-sync" title="Ahead / behind upstream">↑{git.ahead} ↓{git.behind}</span>{/if}
    <button class="icon-button" title="Create new branch" aria-label="New branch" disabled={busy} onclick={() => { showNewBranch = !showNewBranch; }}>+</button>
  </div>

  {#if showNewBranch}
    <form class="entry-form" onsubmit={event => { event.preventDefault(); void submitBranch(); }}>
      <label for="new-branch-name">New branch</label>
      <input id="new-branch-name" bind:value={newBranchName} required maxlength="200" placeholder="feat/my-change" autocomplete="off" />
      <div>
        <button type="button" class="subtle-button" onclick={() => { showNewBranch = false; }}>Cancel</button>
        <button type="submit" class="primary-button" disabled={busy || !newBranchName.trim()}>Create</button>
      </div>
    </form>
  {/if}

  <div class="git-mode-tabs" role="tablist" aria-label="Source control views">
    <button type="button" role="tab" aria-selected={activeTab === 'changes'} class={["git-mode-tab", { active: activeTab === 'changes' }]} onclick={() => { activeTab = 'changes'; }}>
      Changes <span class="count">{totalChanges}</span>
    </button>
    <button type="button" role="tab" aria-selected={activeTab === 'graph'} class={["git-mode-tab", { active: activeTab === 'graph' }]} onclick={openGraphTab}>
      Graph <span class="count">{commits.length}</span>
    </button>
  </div>

  {#if activeTab === 'changes'}
    <form class="git-commit-form" onsubmit={event => { event.preventDefault(); void submitCommit(); }}>
      <textarea bind:value={commitMessage} rows="2" placeholder={stagedChanges.length ? 'Commit message (Ctrl+Enter to commit)' : 'Stage changes to commit'} aria-label="Commit message"
        onkeydown={event => { if ((event.ctrlKey || event.metaKey) && event.key === 'Enter') { event.preventDefault(); void submitCommit(); } }}></textarea>
      <div class="git-commit-foot">
        <small>{commitMessage.trim().length} chars</small>
        <button class="primary-button git-commit-btn" type="submit" disabled={busy || !commitMessage.trim() || !stagedChanges.length}>
          ✓ Commit ({stagedChanges.length})
        </button>
      </div>
    </form>

    <div class="tree git-tree">
      <div class="git-section-head">
        <span>Staged Changes</span>
        <span class="count">{stagedChanges.length}</span>
      </div>
      {#each stagedChanges as change (change.path)}
        <div class="git-row">
          <button class="git-file-btn" title={change.path} onclick={() => ondiff(change.path, true)}>
            <span class="file-badge" style:--badge={fileBadge(change.path).color}>{fileBadge(change.path).text}</span>
            <span class="file-name">{change.path}</span>
            <span class={["git-status", statusClass(statusLetter(change, true))]}>{statusLetter(change, true)}</span>
          </button>
          <button class="icon-button git-act" title="Unstage" aria-label="Unstage {change.path}" disabled={busy} onclick={() => onunstage([change.path])}>−</button>
        </div>
      {/each}
      {#if !stagedChanges.length}<p class="git-empty">No staged changes.</p>{/if}

      <div class="git-section-head">
        <span>Changes</span>
        <span class="count">{unstagedChanges.length}</span>
        {#if unstagedChanges.length}
          <button class="icon-button git-act" title="Stage all changes" aria-label="Stage all changes" disabled={busy} onclick={onstageAll}>+</button>
        {/if}
      </div>
      {#each unstagedChanges as change (change.path)}
        <div class="git-row">
          <button class="git-file-btn" title={change.path} onclick={() => ondiff(change.path, false)}>
            <span class="file-badge" style:--badge={fileBadge(change.path).color}>{fileBadge(change.path).text}</span>
            <span class="file-name">{change.path}</span>
            <span class={["git-status", statusClass(statusLetter(change, false))]}>{statusLetter(change, false)}</span>
          </button>
          {#if !change.untracked}
            <button class="icon-button git-act" title="Restore tracked file (discard changes)" aria-label="Restore {change.path}" disabled={busy} onclick={() => ondiscard(change.path)}>↺</button>
          {/if}
          <button class="icon-button git-act" title="Stage" aria-label="Stage {change.path}" disabled={busy} onclick={() => onstage([change.path])}>+</button>
        </div>
      {/each}
      {#if !unstagedChanges.length}<p class="git-empty">Working tree clean.</p>{/if}
    </div>
  {:else}
    <div class="git-graph-toolbar">
      <input type="search" bind:value={graphFilter} placeholder="Filter commits, authors, tags, SHA…" aria-label="Filter commit graph" />
      <button type="button" class="icon-button" title="Reload commit graph" aria-label="Reload graph" disabled={busy} onclick={onloadLog}>↻</button>
    </div>
    <div class="tree git-graph-list" role="list" aria-label="Git commit and version graph">
      {#if !graph.rows.length}
        <p class="git-empty">{commits.length ? 'No matching commits.' : 'No commits yet. Make a commit or click ↻.'}</p>
      {:else}
        {#each graph.rows as row (row.commit.hash)}
          <div class={["gg-item", { selected: selectedHash === row.commit.hash }]} role="listitem">
            <button type="button" class="gg-row" onclick={() => { selectedHash = selectedHash === row.commit.hash ? null : row.commit.hash; }}>
              <svg class="gg-svg" width={graphWidth} height={ROW_H} viewBox="0 0 {graphWidth} {ROW_H}" aria-hidden="true">
                {#each row.passThrough as pt}
                  <line x1={laneX(pt.lane)} y1="0" x2={laneX(pt.lane)} y2={ROW_H} stroke={pt.color} stroke-width="1.8" stroke-opacity="0.85" />
                {/each}
                {#each row.incoming as edge}
                  <path d="M {laneX(edge.fromLane)} 0 C {laneX(edge.fromLane)} {MID_Y * 0.6}, {laneX(edge.toLane)} {MID_Y * 0.4}, {laneX(edge.toLane)} {MID_Y}"
                    fill="none" stroke={edge.color} stroke-width="1.8" stroke-opacity="0.9" />
                {/each}
                {#if row.incoming.length === 0 && !row.isHead}
                  <line x1={laneX(row.lane)} y1="0" x2={laneX(row.lane)} y2={MID_Y} stroke={row.color} stroke-width="1.8" stroke-opacity="0.85" />
                {/if}
                {#each row.outgoing as edge}
                  {#if edge.fromLane === edge.toLane}
                    <line x1={laneX(edge.fromLane)} y1={MID_Y} x2={laneX(edge.toLane)} y2={ROW_H} stroke={edge.color} stroke-width="1.8" stroke-opacity="0.85" />
                  {:else}
                    <path d="M {laneX(edge.fromLane)} {MID_Y} C {laneX(edge.fromLane)} {MID_Y + (ROW_H - MID_Y) * 0.6}, {laneX(edge.toLane)} {MID_Y + (ROW_H - MID_Y) * 0.4}, {laneX(edge.toLane)} {ROW_H}"
                      fill="none" stroke={edge.color} stroke-width="1.8" stroke-dasharray={edge.isMerge ? '3 2' : 'none'} stroke-opacity="0.9" />
                  {/if}
                {/each}
                {#if row.isHead}
                  <circle cx={laneX(row.lane)} cy={MID_Y} r="5.5" fill="var(--bg)" stroke={row.color} stroke-width="2.2" />
                  <circle cx={laneX(row.lane)} cy={MID_Y} r="2.2" fill={row.color} />
                {:else}
                  <circle cx={laneX(row.lane)} cy={MID_Y} r={row.isMerge ? 4.2 : 3.5} fill={row.isMerge ? 'var(--bg)' : row.color} stroke={row.color} stroke-width="1.8" />
                {/if}
              </svg>
              <div class="gg-info">
                <div class="gg-line1">
                  {#if row.parsedRefs.length}
                    {#each row.parsedRefs.slice(0, 2) as ref}
                      <span class={["gg-ref", ref.kind]}>{ref.kind === 'tag' ? '🏷 ' : ''}{ref.label}</span>
                    {/each}
                    {#if row.parsedRefs.length > 2}<span class="gg-ref more">+{row.parsedRefs.length - 2}</span>{/if}
                  {/if}
                  <span class="gg-subject">{row.commit.subject}</span>
                </div>
                <div class="gg-line2">
                  <span class="gg-author">{row.commit.author}</span>
                  <span>·</span>
                  <span class="gg-date">{row.commit.date}</span>
                  <span class="gg-sha">{row.commit.short_hash}</span>
                </div>
              </div>
            </button>
            {#if selectedHash === row.commit.hash}
              <div class="gg-detail">
                <div><strong>Commit:</strong> <code>{row.commit.hash}</code></div>
                <div><strong>Author:</strong> {row.commit.author} · {row.commit.date}</div>
                {#if row.commit.parents?.length}
                  <div><strong>Parents:</strong> {row.commit.parents.map(p => p.slice(0, 7)).join(', ')}</div>
                {/if}
                {#if row.parsedRefs.length}
                  <div class="gg-detail-refs">
                    {#each row.parsedRefs as ref}
                      <span class={["gg-ref", ref.kind]}>{ref.kind === 'tag' ? '🏷 ' : ''}{ref.label}</span>
                    {/each}
                  </div>
                {/if}
                <div class="gg-detail-actions">
                  <button type="button" class="subtle-button" onclick={() => void copyHash(row.commit.hash)}>
                    {copiedHash === row.commit.hash ? '✓ Copied SHA' : 'Copy SHA'}
                  </button>
                </div>
              </div>
            {/if}
          </div>
        {/each}
      {/if}
    </div>
  {/if}
{/if}
