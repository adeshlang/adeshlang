<script lang="ts">
  import { buildHeaderSegments, formatHexOffset } from './traceHelpers';

  interface FieldLike {
    name: string;
    offset: number;
    size: number;
    category: string;
    value?: string;
    type_name?: string;
    note?: string;
  }

  interface Props {
    title: string;
    subtitle?: string;
    totalBytes: number;
    alignBytes: number;
    fields: readonly FieldLike[];
    compact?: boolean;
  }

  let { title, subtitle = '', totalBytes, alignBytes, fields, compact = false }: Props = $props();
  let hovered = $state<FieldLike | null>(null);
  let segments = $derived(buildHeaderSegments(fields, totalBytes));
</script>

<div class={['header-diagram', { compact }]}>
  <div class="hd-head">
    <strong>{title}</strong>
    {#if subtitle}<span class="hd-sub">{subtitle}</span>{/if}
    <span class="hd-meta">{totalBytes} B · align {alignBytes} B</span>
  </div>

  <div class="hd-bar" role="img" aria-label="{title} byte layout ({totalBytes} bytes)">
    {#each segments as seg, i (`${seg.name}-${i}`)}
      <button
        type="button"
        class="hd-seg"
        style:flex="{seg.widthPct} 1 0%"
        style:--seg-color={seg.color}
        title="{seg.name} (+{formatHexOffset(seg.offset)}, {seg.size} B){fields[i]?.type_name ? ` : ${fields[i].type_name}` : ''}{fields[i]?.value ? ` = ${fields[i].value}` : ''}"
        onmouseenter={() => { hovered = fields[i]; }}
        onfocus={() => { hovered = fields[i]; }}
      >
        <span class="hd-off">+{formatHexOffset(seg.offset)}</span>
        <span class="hd-name">{seg.name}</span>
        <span class="hd-size">{seg.size}B</span>
      </button>
    {/each}
  </div>

  {#if hovered}
    <div class="hd-detail">
      <code>+{formatHexOffset(hovered.offset)}</code>
      <strong>{hovered.name}</strong>
      {#if hovered.type_name}<span class="hd-type">{hovered.type_name}</span>{/if}
      <span class="hd-pill">{hovered.size} B · {hovered.category}</span>
      {#if hovered.value}<code class="hd-val">= {hovered.value}</code>{/if}
      {#if hovered.note}<p>{hovered.note}</p>{/if}
    </div>
  {/if}

  {#if !compact}
    <table class="hd-table">
      <thead>
        <tr>
          <th>Offset</th>
          <th>Field</th>
          <th>Size</th>
          <th>{fields.some(f => f.value !== undefined) ? 'Live Value' : 'Type'}</th>
          <th>Role</th>
        </tr>
      </thead>
      <tbody>
        {#each fields as f, i (`row-${f.name}-${i}`)}
          <tr>
            <td class="mono">+{formatHexOffset(f.offset)}</td>
            <td class="mono strong">{f.name}</td>
            <td class="mono">{f.size} B</td>
            <td class="mono muted">{f.value ?? f.type_name ?? ''}</td>
            <td class="muted">{f.note ?? f.category}</td>
          </tr>
        {/each}
      </tbody>
    </table>
  {/if}
</div>
