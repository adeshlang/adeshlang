<script lang="ts">
  import type { GitStatus } from '../ipc/generated/GitStatus';
  import type { GitCommit } from '../ipc/generated/GitCommit';
  import type { GitFileChange } from '../ipc/generated/GitFileChange';
  import { fileBadge } from '../workbench';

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

  let commitMessage = $state('');
  let showNewBranch = $state(false);
  let newBranchName = $state('');
  let showCommits = $state(false);

  let stagedChanges = $derived(git?.changes.filter(c => c.staged) ?? []);
  let unstagedChanges = $derived(git?.changes.filter(c => !c.staged || c.worktree_status !== '.') ?? []);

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

  function toggleCommits() {
    showCommits = !showCommits;
    if (showCommits && !commits.length) onloadLog();
  }
</script>

<div class="side-heading">
  <span>Source Control</span>
  <div>
    {#if git?.is_repo && trusted}
      <button class="icon-button" title="Pull" aria-label="Git pull" disabled={busy} onclick={onpull}>↓</button>
      <button class="icon-button" title="Push" aria-label="Git push" disabled={busy} onclick={onpush}>↑</button>
      <button class="icon-button" title="Refresh Git status" aria-label="Refresh Git" disabled={busy} onclick={onrefresh}>↻</button>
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
    <select class="git-branch-select" aria-label="Switch branch" disabled={busy || !git.branches.length} value={git.branch ?? ''}
      onchange={event => { const next = (event.currentTarget as HTMLSelectElement).value; if (next && next !== git?.branch) oncheckout(next); }}>
      {#if git.detached}<option value={git.branch ?? ''}>{git.branch}</option>{/if}
      {#each git.branches as branch}<option value={branch}>{branch}</option>{/each}
    </select>
    {#if git.ahead || git.behind}<span class="git-sync" title="Ahead / behind upstream">↑{git.ahead} ↓{git.behind}</span>{/if}
    <button class="icon-button" title="New branch" aria-label="New branch" disabled={busy} onclick={() => { showNewBranch = !showNewBranch; }}>+</button>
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

  <form class="git-commit-form" onsubmit={event => { event.preventDefault(); void submitCommit(); }}>
    <textarea bind:value={commitMessage} rows="2" placeholder={stagedChanges.length ? 'Commit message (Ctrl+Enter)' : 'Stage changes to commit'} aria-label="Commit message"
      onkeydown={event => { if ((event.ctrlKey || event.metaKey) && event.key === 'Enter') { event.preventDefault(); void submitCommit(); } }}></textarea>
    <button class="primary-button git-commit-btn" type="submit" disabled={busy || !commitMessage.trim() || !stagedChanges.length}>
      Commit staged ({stagedChanges.length})
    </button>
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

    <button class="git-section-toggle" aria-expanded={showCommits} onclick={toggleCommits}>
      <span>{showCommits ? '▾' : '▸'} Recent Commits</span>
      {#if showCommits}<span class="count">{commits.length}</span>{/if}
    </button>
    {#if showCommits}
      {#each commits as commit (commit.hash)}
        <div class="git-commit-row" title="{commit.hash}\n{commit.author} · {commit.date}">
          <span class="git-hash">{commit.short_hash}</span>
          <span class="git-subject">{commit.subject}</span>
          <small>{commit.date}</small>
        </div>
      {/each}
      {#if !commits.length}<p class="git-empty">No commits yet.</p>{/if}
    {/if}
  </div>
{/if}
