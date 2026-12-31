<script lang="ts">
  import { parseAnsiLines } from './ansi';

  interface Props {
    text: string;
    className?: string;
  }
  let { text, className = '' }: Props = $props();
  let lines = $derived(parseAnsiLines(text));
</script>

<pre class={["ansi-output", className]}>{#each lines as spans, i}{#if i > 0}{'\n'}{/if}{#each spans as span}{#if span.className || span.style}<span class={span.className || undefined} style={span.style || undefined}>{span.text}</span>{:else}{span.text}{/if}{/each}{/each}</pre>
