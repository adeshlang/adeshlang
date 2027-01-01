<script lang="ts">
  import { renderHoverDom, tokenizeCode } from '../editor/hoverMarkdown';
  import { parseAdiSegments } from './blocks';

  interface Props {
    text: string;
    /** Set when the answer holds a new version of a file. */
    onreview?: (code: string) => void;
    oninsert?: (code: string) => void;
    oncopy: (text: string) => void;
  }
  let { text, onreview, oninsert, oncopy }: Props = $props();
  let segments = $derived(parseAdiSegments(text));
  /** The longest block is the file; shorter ones are excerpts from it. */
  let whole = $derived(segments.reduce((best, s, i) => s.kind === 'code' && s.content.length > (segments[best]?.content.length ?? 0) ? i : best, -1));

  const prose = (content: string) => (node: HTMLElement) => { node.replaceChildren(...renderHoverDom(content).childNodes); };
</script>

{#each segments as segment, index (index)}
  {#if segment.kind === 'code'}
    <div class="adi-code-block">
      <div class="adi-code-head">
        <span>{segment.lang}</span>
        <div>
          <button type="button" class="adi-copy" onclick={() => oncopy(segment.content)}>Copy</button>
          {#if oninsert}<button type="button" class="adi-copy" title="Insert at the cursor, in place of the selection" onclick={() => oninsert(segment.content)}>Insert</button>{/if}
          {#if onreview && index === whole}<button type="button" class="adi-copy accent" onclick={() => onreview(segment.content)}>Review changes</button>{/if}
        </div>
      </div>
      <pre class="adi-code"><code>{#each tokenizeCode(segment.content) as token}<span class="tok-{token.kind}">{token.text}</span>{/each}</code></pre>
    </div>
  {:else}
    <div class="adi-prose" {@attach prose(segment.content)}></div>
  {/if}
{/each}
