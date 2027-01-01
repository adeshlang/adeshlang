<script lang="ts">
  import { onMount } from 'svelte';
  import { EditorState } from '@codemirror/state';
  import { EditorView, highlightSpecialChars, keymap, lineNumbers } from '@codemirror/view';
  import { foldGutter, foldKeymap } from '@codemirror/language';
  import { searchKeymap, highlightSelectionMatches } from '@codemirror/search';
  import { languageSupport, studioHighlighting } from '../editor/languages';

  let { text, fontSize }: { text: string; fontSize: number } = $props();
  let host: HTMLDivElement;
  let view = $state.raw<EditorView>();
  onMount(() => {
    // The stages are printed in Rust's debug notation.
    view = new EditorView({ parent: host, state: EditorState.create({ doc: text, extensions: [
      EditorState.readOnly.of(true), lineNumbers(), foldGutter(), highlightSpecialChars(), highlightSelectionMatches(),
      languageSupport('stage.rs'), studioHighlighting(), keymap.of([...searchKeymap, ...foldKeymap]), EditorView.contentAttributes.of({ 'aria-label': 'Compiler stage' }),
    ] }) });
    return () => view?.destroy();
  });
  $effect(() => {
    if (!view) return;
    const old = view.state.doc.toString();
    if (old === text) return;
    // Replace only what changed, so that scroll position and folds survive an edit of the source.
    let from = 0, end = old.length, to = text.length;
    while (from < end && from < to && old[from] === text[from]) from++;
    while (end > from && to > from && old[end - 1] === text[to - 1]) { end--; to--; }
    view.dispatch({ changes: { from, to: end, insert: text.slice(from, to) } });
  });
</script>

<div class="ir-text" bind:this={host} style:font-size="{fontSize - 1}px"></div>
