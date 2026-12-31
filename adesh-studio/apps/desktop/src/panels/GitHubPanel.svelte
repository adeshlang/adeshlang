<script lang="ts">
  import type { GitHubInfo } from '../ipc/generated/GitHubInfo';

  interface Props {
    hasWorkspace: boolean;
    trusted: boolean;
    busy: boolean;
    github: GitHubInfo | null;
    onrefresh: () => void;
    ontrust: () => void;
    oncreatePr: (title: string, body: string, base: string | null, draft: boolean) => Promise<boolean>;
  }

  let { hasWorkspace, trusted, busy, github, onrefresh, ontrust, oncreatePr }: Props = $props();

  let showPrForm = $state(false);
  let prTitle = $state('');
  let prBody = $state('');
  let prBase = $state('');
  let prDraft = $state(false);
  let copiedUrl = $state<string | null>(null);

  async function submitPr() {
    if (!prTitle.trim()) return;
    if (await oncreatePr(prTitle.trim(), prBody, prBase.trim() || null, prDraft)) {
      prTitle = ''; prBody = ''; prBase = ''; prDraft = false; showPrForm = false;
    }
  }

  async function copyUrl(url: string) {
    try {
      await navigator.clipboard.writeText(url);
      copiedUrl = url;
      setTimeout(() => { if (copiedUrl === url) copiedUrl = null; }, 1400);
    } catch { /* clipboard unavailable */ }
  }
</script>

<div class="side-heading">
  <span>GitHub</span>
  <div>
    {#if trusted}
      <button class="icon-button" title="New pull request" aria-label="New pull request" disabled={busy || !github?.authenticated || !github?.repo_name} onclick={() => { showPrForm = !showPrForm; if (!prBase && github?.default_branch) prBase = github.default_branch; }}>+</button>
      <button class="icon-button" title="Refresh GitHub" aria-label="Refresh GitHub" disabled={busy} onclick={onrefresh}>↻</button>
    {/if}
  </div>
</div>

{#if !hasWorkspace}
  <p class="sidebar-hint">Open a folder to inspect its GitHub repository.</p>
{:else if !trusted}
  <div class="trust-card">
    <div class="trust-label"><span class="status-dot"></span>Restricted mode</div>
    <p>Trust this workspace to run GitHub CLI (<code>gh</code>) commands.</p>
    <button class="subtle-button" disabled={busy} onclick={ontrust}>Review trust…</button>
  </div>
{:else if !github}
  <p class="sidebar-hint">Loading GitHub status…</p>
  <div class="panel-pad"><button class="subtle-button" disabled={busy} onclick={onrefresh}>Load GitHub</button></div>
{:else if !github.available || !github.authenticated || !github.repo_name}
  <p class="sidebar-hint">{github.message ?? 'GitHub integration unavailable.'}</p>
  <div class="panel-pad"><button class="subtle-button" disabled={busy} onclick={onrefresh}>Retry</button></div>
{:else}
  <div class="gh-repo-card">
    <strong title={github.repo_url ?? ''}>{github.repo_name}</strong>
    <small>{github.account ? `@${github.account}` : 'Signed in'}{github.default_branch ? ` · ${github.default_branch}` : ''}</small>
  </div>

  {#if showPrForm}
    <form class="entry-form gh-pr-form" onsubmit={event => { event.preventDefault(); void submitPr(); }}>
      <label for="pr-title">Pull request title</label>
      <input id="pr-title" bind:value={prTitle} required maxlength="256" placeholder="Short summary" />
      <label for="pr-body">Description</label>
      <textarea id="pr-body" bind:value={prBody} rows="3" placeholder="What changed and why"></textarea>
      <label for="pr-base">Base branch</label>
      <input id="pr-base" bind:value={prBase} placeholder={github.default_branch ?? 'main'} />
      <label class="checkbox-label"><input type="checkbox" bind:checked={prDraft} /> Create as draft</label>
      <div>
        <button type="button" class="subtle-button" onclick={() => { showPrForm = false; }}>Cancel</button>
        <button type="submit" class="primary-button" disabled={busy || !prTitle.trim()}>Create PR</button>
      </div>
    </form>
  {/if}

  <div class="tree gh-tree">
    <div class="git-section-head"><span>Pull Requests</span><span class="count">{github.prs.length}</span></div>
    {#each github.prs as pr (pr.number)}
      <div class="gh-row">
        <div class="gh-row-main">
          <strong>#{pr.number} {pr.title}</strong>
          <small>{pr.is_draft ? 'DRAFT · ' : ''}{pr.head} → {pr.base} · @{pr.author}</small>
        </div>
        <button class="icon-button git-act" title="Copy URL" onclick={() => void copyUrl(pr.url)}>{copiedUrl === pr.url ? '✓' : '⧉'}</button>
      </div>
    {/each}
    {#if !github.prs.length}<p class="git-empty">No open pull requests.</p>{/if}

    <div class="git-section-head"><span>Issues</span><span class="count">{github.issues.length}</span></div>
    {#each github.issues as issue (issue.number)}
      <div class="gh-row">
        <div class="gh-row-main">
          <strong>#{issue.number} {issue.title}</strong>
          <small>@{issue.author}</small>
        </div>
        <button class="icon-button git-act" title="Copy URL" onclick={() => void copyUrl(issue.url)}>{copiedUrl === issue.url ? '✓' : '⧉'}</button>
      </div>
    {/each}
    {#if !github.issues.length}<p class="git-empty">No open issues.</p>{/if}

    <div class="git-section-head"><span>Actions Runs</span><span class="count">{github.runs.length}</span></div>
    {#each github.runs as run (run.id)}
      <div class="gh-row">
        <div class="gh-row-main">
          <strong><span class={["status-dot", { connected: run.conclusion === 'success', failed: run.conclusion === 'failure' }]}></span> {run.name}</strong>
          <small>{run.branch} · {run.conclusion ?? run.status}</small>
        </div>
        <button class="icon-button git-act" title="Copy URL" onclick={() => void copyUrl(run.url)}>{copiedUrl === run.url ? '✓' : '⧉'}</button>
      </div>
    {/each}
    {#if !github.runs.length}<p class="git-empty">No workflow runs.</p>{/if}
  </div>
{/if}
