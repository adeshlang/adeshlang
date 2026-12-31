<script lang="ts">
  import { isAllowedLocalUrl, renderMarkdownToHtml } from './markdownPreview';

  export type PreviewMode = 'markdown' | 'html' | 'svg' | 'localhost';

  interface Props {
    mode: PreviewMode;
    fileName: string;
    content: string;
    onmode: (mode: PreviewMode) => void;
    onclose: () => void;
  }

  let { mode, fileName, content, onmode, onclose }: Props = $props();

  const QUICK_PORTS = [3000, 5173, 8000, 8080, 1420];
  let localhostInput = $state('http://127.0.0.1:5173');
  let activeUrl = $state('http://127.0.0.1:5173');
  let reloadToken = $state(0);
  let urlError = $state<string | null>(null);
  let svgChecker = $state(true);

  let renderedMarkdown = $derived(mode === 'markdown' ? renderMarkdownToHtml(content) : '');

  function navigateLocalhost() {
    const trimmed = localhostInput.trim();
    if (!isAllowedLocalUrl(trimmed)) {
      urlError = 'Only http://localhost:<port> or http://127.0.0.1:<port> URLs are allowed.';
      return;
    }
    urlError = null;
    activeUrl = trimmed;
    reloadToken += 1;
  }

  function pickPort(port: number) {
    localhostInput = `http://127.0.0.1:${port}`;
    navigateLocalhost();
  }
</script>

<section class="preview-pane" aria-label="Live preview pane">
  <header class="preview-bar">
    <div class="preview-tabs" role="tablist" aria-label="Preview mode">
      {#each [
        ['markdown', 'Markdown'],
        ['html', 'HTML'],
        ['svg', 'SVG'],
        ['localhost', 'Localhost'],
      ] as [id, label]}
        <button type="button" role="tab" aria-selected={mode === id} class={["preview-tab", { active: mode === id }]} onclick={() => onmode(id as PreviewMode)}>{label}</button>
      {/each}
    </div>
    <span class="preview-file" title={fileName}>{fileName}</span>
    <div class="preview-actions">
      {#if mode === 'html' || mode === 'localhost'}
        <button type="button" class="icon-button" title="Reload preview" aria-label="Reload preview" onclick={() => { reloadToken += 1; }}>↻</button>
      {/if}
      {#if mode === 'svg'}
        <button type="button" class="preview-chip" onclick={() => { svgChecker = !svgChecker; }}>{svgChecker ? 'Grid on' : 'Grid off'}</button>
      {/if}
      <button type="button" class="icon-button" title="Close split preview (Ctrl+\)" aria-label="Close split preview" onclick={onclose}>×</button>
    </div>
  </header>

  {#if mode === 'markdown'}
    <article class="md-preview-body">
      {@html renderedMarkdown}
    </article>
  {:else if mode === 'html'}
    {#key reloadToken}
      <iframe
        class="preview-frame"
        title="HTML Live Preview"
        sandbox="allow-scripts allow-forms"
        srcdoc={content}
      ></iframe>
    {/key}
  {:else if mode === 'svg'}
    <div class={["svg-preview-body", { checker: svgChecker }]}>
      <img src={`data:image/svg+xml;utf8,${encodeURIComponent(content)}`} alt={fileName} />
    </div>
  {:else}
    <form class="localhost-bar" onsubmit={e => { e.preventDefault(); navigateLocalhost(); }}>
      <input type="text" bind:value={localhostInput} placeholder="http://127.0.0.1:5173" aria-label="Localhost URL" />
      <button type="submit" class="emb-btn small primary">Go</button>
      <div class="port-chips">
        {#each QUICK_PORTS as p}
          <button type="button" class="preview-chip" onclick={() => pickPort(p)}>:{p}</button>
        {/each}
      </div>
    </form>
    {#if urlError}
      <p class="preview-error" role="alert">{urlError}</p>
    {/if}
    {#key reloadToken}
      <iframe
        class="preview-frame"
        title="Localhost Preview"
        sandbox="allow-scripts allow-forms allow-same-origin"
        src={activeUrl}
      ></iframe>
    {/key}
  {/if}
</section>
