<script lang="ts">
  import { onMount } from 'svelte';
  import Editor from '../editor/Editor.svelte';
  import type { LanguageClient } from '../editor/languageFeatures';
  import type { StudioController, LocalDocument } from '../controller';
  import type { Settings } from '../ipc/generated/Settings';
  import type { Diagnostic } from '../ipc/generated/Diagnostic';
  import type { LanguageInfo } from '../ipc/generated/LanguageInfo';
  import type { BoardProfile } from '../ipc/generated/BoardProfile';
  import type { SerialPortInfo } from '../ipc/generated/SerialPortInfo';
  import type { FlasherInfo } from '../ipc/generated/FlasherInfo';

  interface Props {
    controller: StudioController;
    settings: Settings;
    language: LanguageInfo | null;
    client: LanguageClient;
    boards: BoardProfile[];
    trusted: boolean;
    activeDocument: LocalDocument | null;
    diagnostics: Diagnostic[];
    busy: boolean;
    onclose: () => void;
    onverify: () => void;
    onbuild: () => void;
    onformat: () => void;
    onsave: () => void;
    ontoggleAls: () => void;
  }

  let { controller, settings, language, client, boards, trusted, activeDocument, diagnostics, busy, onclose, onverify, onbuild, onformat, onsave, ontoggleAls }: Props = $props();

  const BAUD_RATES = [9600, 19200, 38400, 57600, 115200, 230400, 460800, 921600];
  const SKETCHES = [
    {
      name: 'Blink LED',
      desc: 'Classic pin toggle loop (embedded starter)',
      code: `// Blink LED starter sketch (AdeshLang)\nfn delay_cycles(n: Int): Void {\n  let i = 0;\n  while i < n { i = i + 1; }\n}\n\nfn main(): Int {\n  let led_on = false;\n  while true {\n    led_on = !led_on;\n    print(led_on ? "LED: ON" : "LED: OFF");\n    delay_cycles(100000);\n  }\n  return 0;\n}\n`,
    },
    {
      name: 'Serial Echo',
      desc: 'Formatted telemetry line at configured baud',
      code: `// Serial telemetry echo starter sketch\nfn main(): Int {\n  let seq = 0;\n  while seq < 5 {\n    print(\`[telemetry] seq=\${seq} status=OK\`);\n    seq = seq + 1;\n  }\n  return 0;\n}\n`,
    },
    {
      name: 'Sensor Read',
      desc: 'Moving average filter template',
      code: `// Analog sensor moving-average filter\nfn avg3(a: Int, b: Int, c: Int): Int {\n  return (a + b + c) / 3;\n}\n\nfn main(): Int {\n  const filtered = avg3(512, 520, 509);\n  print(\`sensor_avg=\${filtered}\`);\n  return 0;\n}\n`,
    },
    {
      name: 'PWM Fade',
      desc: 'Duty cycle ramp helper for LED / motor control',
      code: `// PWM duty cycle ramp (0...255)\nfn main(): Int {\n  let duty = 0;\n  const step = 5;\n  while duty <= 255 {\n    print(\`pwm_duty=\${duty}\`);\n    duty = duty + step;\n  }\n  return 0;\n}\n`,
    },
  ];

  type SideTab = 'board' | 'tools' | 'examples';
  type BottomTab = 'output' | 'problems' | 'serial';

  let sideTab = $state<SideTab>('board');
  let bottomTab = $state<BottomTab>('output');
  let ports = $state<SerialPortInfo[]>([]);
  let flashers = $state<FlasherInfo[]>([]);
  let selectedBoardId = $state('generic-cortex-m4f');
  let selectedPort = $state('');
  let selectedTool = $state('probe-rs');
  let selectedBaud = $state(115200);
  let firmwarePath = $state('build/firmware.elf');
  let lineEnding = $state<'nl' | 'cr' | 'crlf' | 'none'>('nl');
  let timestamps = $state(true);
  let scanning = $state(false);
  let flashing = $state(false);
  let useScratch = $state(false);
  let scratchName = $state('Blink LED.adesh');
  let scratchCode = $state(SKETCHES[0].code);
  let cursor = $state({ line: 1, column: 1, count: 1 });
  let outputLog = $state<string[]>([
    'Adesh Embedded IDE ready. Connect a board and click ↻ to scan serial ports & flashers.',
  ]);
  let serialLog = $state<string[]>([
    'Serial Monitor ready. Configure baud rate and line ending below.',
  ]);
  let monitorInput = $state('');
  let bottomOpen = $state(true);

  let selectedBoard = $derived(boards.find(b => b.id === selectedBoardId) ?? boards[0] ?? null);
  let selectedFlasher = $derived(flashers.find(f => f.name === selectedTool) ?? null);
  let installedCount = $derived(flashers.filter(f => f.available).length);
  let editorDoc = $derived<LocalDocument>(
    !useScratch && activeDocument
      ? activeDocument
      : {
          document_id: '__embedded_scratch__',
          relative_path: scratchName,
          version: 1,
          saved_version: 1,
          text: scratchCode,
          newline: 'lf',
          has_bom: false,
          recovery_text: null,
          pending: false,
        }
  );
  let isWorkspaceDoc = $derived(!useScratch && !!activeDocument);
  let activeDiagnostics = $derived(isWorkspaceDoc ? diagnostics : []);
  let lineCount = $derived(editorDoc.text.split('\n').length);

  function logOut(line: string) {
    const prefix = timestamps ? `[${new Date().toLocaleTimeString()}] ` : '';
    outputLog = [...outputLog.slice(-199), `${prefix}${line}`];
  }

  function logSerial(line: string) {
    const prefix = timestamps ? `[${new Date().toLocaleTimeString()}] ` : '';
    serialLog = [...serialLog.slice(-199), `${prefix}${line}`];
  }

  async function refreshPorts() {
    scanning = true;
    try {
      const [nextPorts, nextFlashers] = await Promise.all([
        controller.listSerialPorts(),
        controller.listFlashers(),
      ]);
      ports = nextPorts;
      flashers = nextFlashers;
      if (!selectedPort && ports.length > 0) selectedPort = ports[0].port;
      if (flashers.length > 0 && !flashers.some(f => f.name === selectedTool)) {
        selectedTool = flashers.find(f => f.available)?.name ?? flashers[0].name;
      }
      logOut(`Scan complete: ${ports.length} serial port(s), ${flashers.filter(f => f.available).length}/${flashers.length} flasher tool(s) detected.`);
    } catch (error) {
      logOut(`Scan error: ${error instanceof Error ? error.message : String(error)}`);
    } finally {
      scanning = false;
    }
  }

  async function runFlash(dryRun: boolean) {
    bottomOpen = true;
    bottomTab = 'output';
    flashing = true;
    try {
      const targetBoard = selectedBoard?.mcu || selectedBoardId;
      const result = await controller.flashFirmware({
        tool: selectedTool,
        port: selectedPort || null,
        board_id: targetBoard,
        firmware_path: firmwarePath.trim(),
        baud: Number(selectedBaud),
        dry_run: dryRun,
      });
      logOut(`$ ${result.command}`);
      for (const line of result.output.split(/\r?\n/)) {
        if (line.trim()) logOut(line);
      }
      if (result.executed) {
        logOut(`Flash finished with exit code ${result.exit_code ?? 'unknown'}.`);
      }
    } catch (error) {
      logOut(`Flash error: ${error instanceof Error ? error.message : String(error)}`);
    } finally {
      flashing = false;
    }
  }

  function loadSketch(name: string, code: string) {
    useScratch = true;
    scratchName = `${name}.adesh`;
    scratchCode = code;
    logOut(`Loaded example sketch "${name}" into embedded scratch editor (Adesh syntax + multi-cursor enabled).`);
  }

  async function copySketch() {
    try {
      await navigator.clipboard?.writeText(editorDoc.text);
      logOut(`Copied "${editorDoc.relative_path}" to clipboard.`);
    } catch {
      logOut('Could not access clipboard.');
    }
  }

  function sendMonitor() {
    const msg = monitorInput;
    if (!msg) return;
    const ending = lineEnding === 'nl' ? '\\n' : lineEnding === 'cr' ? '\\r' : lineEnding === 'crlf' ? '\\r\\n' : '';
    logSerial(`TX (${selectedPort || 'no port'} @ ${selectedBaud}): ${msg}${ending}`);
    logSerial('Note: Interactive UART RX/TX requires an external serial monitor (e.g. picocom, screen, or arduino-cli monitor) in the Terminal.');
    monitorInput = '';
  }

  function handleChange(id: string, text: string) {
    if (id === '__embedded_scratch__') scratchCode = text;
    else controller.edit(id, text);
  }

  onMount(() => {
    if (!boards.length) void controller.loadBoards().catch(() => {});
    if (!activeDocument) useScratch = true;
    void refreshPorts();
  });
</script>

<section class="embedded-fullscreen" aria-label="Adesh Embedded IDE">
  <header class="emb-toolbar">
    <div class="emb-toolbar-group">
      <span class="emb-brand">EMBEDDED IDE</span>
      <button type="button" class="emb-btn primary" disabled={busy || !trusted || !activeDocument} title="Verify active .adesh file" onclick={onverify}>✓ Verify</button>
      <button type="button" class="emb-btn" disabled={busy || !trusted || !activeDocument} title="Build active .adesh file (dev profile)" onclick={onbuild}>⚙ Build</button>
      <button type="button" class="emb-btn" disabled={flashing || !trusted} title="Preview flasher command without writing hardware" onclick={() => void runFlash(true)}>Dry-Run</button>
      <button type="button" class="emb-btn upload" disabled={flashing || !trusted} title="Upload firmware to selected board/port" onclick={() => void runFlash(false)}>→ Upload</button>
      <button
        type="button"
        class={["chip", { connected: !!language }]}
        disabled={!trusted || busy}
        title={language ? 'Stop Adesh Language Server (ALS)' : 'Start Adesh Language Server (ALS) for hover, autocomplete & diagnostics'}
        onclick={ontoggleAls}
      >
        <span class={["status-dot", { connected: !!language }]}></span>
        {language ? `ALS ${language.version ?? ''}` : 'ALS off'}
      </button>
    </div>

    <div class="emb-toolbar-group emb-selectors">
      <label class="emb-field">
        <span>Board</span>
        <select bind:value={selectedBoardId} aria-label="Target board">
          {#each boards as board (board.id)}
            <option value={board.id}>{board.name}</option>
          {/each}
          <option value="esp32">ESP32 (esptool)</option>
          <option value="atmega328p">Arduino Uno / ATmega328P</option>
          <option value="rp2040">Raspberry Pi Pico / RP2040</option>
        </select>
      </label>

      <label class="emb-field">
        <span>Port</span>
        <select bind:value={selectedPort} aria-label="Serial port">
          {#if !ports.length}
            <option value="">No ports detected</option>
          {/if}
          {#each ports as p (p.port)}
            <option value={p.port}>{p.port} — {p.description}</option>
          {/each}
        </select>
      </label>

      <button type="button" class="emb-btn icon-only" disabled={scanning} title="Refresh serial ports and flashers" aria-label="Refresh ports" onclick={() => void refreshPorts()}>
        {scanning ? '…' : '↻'}
      </button>

      <label class="emb-field">
        <span>Flasher</span>
        <select bind:value={selectedTool} aria-label="Flasher tool">
          {#each flashers as tool (tool.name)}
            <option value={tool.name}>{tool.name}{tool.available ? ' ✓' : ' (missing)'}</option>
          {/each}
        </select>
      </label>

      <label class="emb-field">
        <span>Baud</span>
        <select bind:value={selectedBaud} aria-label="Baud rate">
          {#each BAUD_RATES as b}
            <option value={b}>{b}</option>
          {/each}
        </select>
      </label>
    </div>

    <button type="button" class="emb-btn exit-btn" title="Exit Embedded IDE and return to Code Editor" onclick={onclose}>← Back to Editor</button>
  </header>

  <div class={["emb-workspace", { 'bottom-closed': !bottomOpen }]}>
    <aside class="emb-side">
      <div class="emb-side-tabs" role="tablist" aria-label="Embedded sidebar">
        <button type="button" role="tab" aria-selected={sideTab === 'board'} class={["emb-side-tab", { active: sideTab === 'board' }]} onclick={() => { sideTab = 'board'; }}>Board</button>
        <button type="button" role="tab" aria-selected={sideTab === 'tools'} class={["emb-side-tab", { active: sideTab === 'tools' }]} onclick={() => { sideTab = 'tools'; }}>Tools ({installedCount})</button>
        <button type="button" role="tab" aria-selected={sideTab === 'examples'} class={["emb-side-tab", { active: sideTab === 'examples' }]} onclick={() => { sideTab = 'examples'; }}>Examples</button>
      </div>

      <div class="emb-side-body">
        {#if sideTab === 'board'}
          <div class="emb-card">
            <div class="emb-card-head">
              <strong>Target Board</strong>
              {#if selectedBoard}
                <span class="emb-pill">{selectedBoard.support_state.replaceAll('_', ' ')}</span>
              {/if}
            </div>
            {#if selectedBoard}
              <dl class="emb-meta">
                <dt>MCU</dt><dd>{selectedBoard.mcu}</dd>
                <dt>Triple</dt><dd><code>{selectedBoard.arch}</code></dd>
                <dt>ISA / ABI</dt><dd>{selectedBoard.isa} / {selectedBoard.abi}</dd>
                <dt>Toolchain</dt><dd>{selectedBoard.required_toolchain}</dd>
              </dl>
              {#if selectedBoard.memory_map.length}
                <div class="emb-mem-list">
                  {#each selectedBoard.memory_map as region}
                    <div class="emb-mem-row">
                      <span>{region.name} ({region.permissions})</span>
                      <span>{Math.round(region.size_bytes / 1024)} KiB @ 0x{region.base_addr.toString(16)}</span>
                    </div>
                  {/each}
                </div>
              {/if}
              {#if selectedBoard.limitations.length}
                <ul class="emb-limits">
                  {#each selectedBoard.limitations as lim}
                    <li>{lim}</li>
                  {/each}
                </ul>
              {/if}
            {:else}
              <p class="emb-muted">Custom target ID: <code>{selectedBoardId}</code></p>
            {/if}
          </div>

          <div class="emb-card">
            <div class="emb-card-head"><strong>Firmware Artifact</strong></div>
            <label class="emb-stack">
              <span>Path relative to workspace (or absolute)</span>
              <input type="text" bind:value={firmwarePath} placeholder="build/firmware.elf" />
            </label>
            {#if selectedFlasher && !selectedFlasher.available}
              <p class="emb-warn"><code>{selectedFlasher.name}</code> is not on PATH. Use Dry-Run to inspect the command, or install it and refresh.</p>
            {/if}
            {#if !trusted}
              <p class="emb-warn">Trust the workspace before running Verify, Build, or Upload.</p>
            {/if}
          </div>
        {:else if sideTab === 'tools'}
          <div class="emb-card">
            <div class="emb-card-head">
              <strong>Detected Flashers</strong>
              <span class="emb-pill">{installedCount}/{flashers.length}</span>
            </div>
            <div class="emb-tool-list">
              {#each flashers as tool (tool.name)}
                <div class="emb-tool-row">
                  <span class={["emb-dot", { ok: tool.available }]}></span>
                  <div>
                    <strong>{tool.name}</strong>
                    <small>{tool.path ?? tool.purpose}</small>
                  </div>
                </div>
              {/each}
            </div>
          </div>
        {:else}
          <div class="emb-card">
            <div class="emb-card-head"><strong>Starter Sketches</strong></div>
            <div class="emb-sketch-list">
              {#each SKETCHES as sketch (sketch.name)}
                <div class="emb-sketch-row">
                  <div>
                    <strong>{sketch.name}</strong>
                    <small>{sketch.desc}</small>
                  </div>
                  <button type="button" class="emb-btn small primary" onclick={() => loadSketch(sketch.name, sketch.code)}>Load</button>
                </div>
              {/each}
            </div>
          </div>
        {/if}
      </div>
    </aside>

    <div class="emb-main">
      <div class="emb-editor-pane">
        <div class="emb-editor-head">
          <div class="emb-sketch-tab">
            <span class="emb-dot ok"></span>
            <strong>{editorDoc.relative_path.split('/').at(-1)}</strong>
            <small>{isWorkspaceDoc ? (language ? 'Adesh · ALS live' : 'Adesh · Workspace file') : 'Adesh · Scratch'} · {lineCount} lines · Ln {cursor.line}, Col {cursor.column}{cursor.count > 1 ? ` (${cursor.count} cursors)` : ''}</small>
          </div>
          <div class="emb-editor-actions">
            {#if activeDocument && useScratch}
              <button type="button" class="emb-btn small" onclick={() => { useScratch = false; }}>Active File</button>
            {/if}
            {#if isWorkspaceDoc}
              <button type="button" class="emb-btn small" disabled={busy || !trusted || !editorDoc.relative_path.endsWith('.adesh')} onclick={onformat}>Format</button>
              <button type="button" class="emb-btn small" disabled={busy} onclick={onsave}>Save</button>
            {/if}
            <button type="button" class="emb-btn small" onclick={() => void copySketch()}>Copy Code</button>
            <button type="button" class="emb-btn small" onclick={() => { bottomOpen = !bottomOpen; }}>{bottomOpen ? 'Hide Console' : 'Show Console'}</button>
          </div>
        </div>
        <div class="emb-codemirror-host">
          <Editor
            document={editorDoc}
            openIds={[editorDoc.document_id]}
            {settings}
            diagnostics={activeDiagnostics}
            target={null}
            readOnly={false}
            onchange={handleChange}
            onsave={() => { if (isWorkspaceDoc) onsave(); }}
            onrun={() => { if (isWorkspaceDoc) onverify(); }}
            oncursor={(line, column, count) => { cursor = { line, column, count }; }}
            client={isWorkspaceDoc ? client : null}
            onstatus={message => controller.setStatus(message)}
            onapply={action => void controller.perform(() => controller.applyEdits(action.edits))}
            language={isWorkspaceDoc ? (...args) => controller.languageResult(...args) : async () => null}
          />
        </div>
      </div>

      {#if bottomOpen}
        <section class="emb-console-pane">
          <div class="emb-console-head">
            <div class="emb-console-tabs">
              <button type="button" class={["emb-side-tab", { active: bottomTab === 'output' }]} onclick={() => { bottomTab = 'output'; }}>Output &amp; Flash Log</button>
              <button type="button" class={["emb-side-tab", { active: bottomTab === 'problems' }]} onclick={() => { bottomTab = 'problems'; }}>Problems ({activeDiagnostics.length})</button>
              <button type="button" class={["emb-side-tab", { active: bottomTab === 'serial' }]} onclick={() => { bottomTab = 'serial'; }}>Serial Monitor ({selectedBaud})</button>
            </div>
            <div class="emb-console-controls">
              {#if bottomTab !== 'problems'}
                <label class="emb-check"><input type="checkbox" bind:checked={timestamps} /> Timestamps</label>
              {/if}
              {#if bottomTab === 'serial'}
                <select bind:value={lineEnding} aria-label="Line ending">
                  <option value="nl">Newline (LF)</option>
                  <option value="cr">Carriage Return (CR)</option>
                  <option value="crlf">Both NL &amp; CR</option>
                  <option value="none">No line ending</option>
                </select>
              {/if}
              {#if bottomTab !== 'problems'}
                <button type="button" class="emb-btn small" onclick={() => { if (bottomTab === 'output') outputLog = []; else serialLog = []; }}>Clear</button>
              {/if}
              <button type="button" class="emb-btn small" aria-label="Close console" onclick={() => { bottomOpen = false; }}>×</button>
            </div>
          </div>
          {#if bottomTab === 'problems'}
            <div class="emb-log" role="region" aria-label="ALS diagnostics">
              {#if !activeDiagnostics.length}
                <div class="emb-log-line" style="color: var(--dim);">{language ? 'No problems reported by ALS.' : 'Start ALS in the toolbar to inspect live diagnostics for workspace .adesh files.'}</div>
              {:else}
                {#each activeDiagnostics as diag}
                  <div class="emb-log-line">[{diag.severity === 1 ? 'ERROR' : diag.severity === 2 ? 'WARN' : 'INFO'}] Ln {diag.range.start.line + 1}, Col {diag.range.start.character + 1}: {diag.message}</div>
                {/each}
              {/if}
            </div>
          {:else}
            <div class="emb-log" role="log" aria-live="polite">
              {#each (bottomTab === 'output' ? outputLog : serialLog) as line}
                <div class="emb-log-line">{line}</div>
              {/each}
            </div>
          {/if}
          {#if bottomTab === 'serial'}
            <form class="emb-monitor-input" onsubmit={e => { e.preventDefault(); sendMonitor(); }}>
              <input type="text" bind:value={monitorInput} placeholder="Send message to serial monitor log (uses selected baud & line ending)…" />
              <button type="submit" class="emb-btn primary">Send</button>
            </form>
          {/if}
        </section>
      {/if}
    </div>
  </div>
</section>
