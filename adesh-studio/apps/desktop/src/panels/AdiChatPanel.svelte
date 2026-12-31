<script lang="ts">
  import { onMount } from 'svelte';
  import { ADI_SLASH_COMMANDS, parseAdiSegments } from './adiBlocks';
  import type { StudioController } from '../controller';
  import type { Settings } from '../ipc/generated/Settings';
  import type { AdiAgentInfo } from '../ipc/generated/AdiAgentInfo';

  interface ChatMessage {
    id: string;
    role: 'user' | 'assistant' | 'error';
    label: string;
    command?: string;
    text: string;
    time: string;
    ok?: boolean;
  }

  interface AgentRun {
    id: string;
    label: string;
    agent: string;
    command: string;
    status: 'running' | 'done' | 'error';
    startedAt: number;
    durationMs?: number;
  }

  interface Props {
    controller: StudioController;
    settings: Settings;
    trusted: boolean;
    activePath: string | null;
    diagnosticCount: number;
    focusToken?: number;
    quickRequest?: { kind: string; token: number } | null;
    onclose: () => void;
    onopenSettings: () => void;
    oninsertCode?: (code: string) => void;
  }

  let { controller, settings, trusted, activePath, diagnosticCount, focusToken = 0, quickRequest = null, onclose, onopenSettings, oninsertCode }: Props = $props();

  const IR_STAGES = ['ast', 'hir', 'mir', 'lir', 'vir', 'ssa', 'machine', 'optimize', 'regalloc', 'link'];
  const INTEL_CMDS = [
    { id: 'explain', label: 'Explain' },
    { id: 'ownership', label: 'Ownership' },
    { id: 'trace', label: 'Trace' },
    { id: 'async', label: 'Async' },
    { id: 'backends', label: 'Backends' },
    { id: 'memory', label: 'Memory' },
  ];
  const QUICK_ACTIONS = [
    { kind: 'explain', label: 'Explain' },
    { kind: 'diagnose', label: 'Diagnose' },
    { kind: 'fix', label: 'Fix' },
    { kind: 'review', label: 'Review' },
    { kind: 'optimize', label: 'Optimize' },
    { kind: 'refactor', label: 'Refactor' },
    { kind: 'document', label: 'Document' },
    { kind: 'security_scan', label: 'Security' },
  ];

  type PanelTab = 'chat' | 'agents' | 'intel' | 'status';
  let tab = $state<PanelTab>('chat');
  let agents = $state<AdiAgentInfo[]>([]);
  let selectedAgent = $state('syntax');
  let chatMode = $state<'generate' | 'agent' | 'orchestrate'>('agent');
  let input = $state('');
  let composerEl = $state<HTMLTextAreaElement | null>(null);
  let running = $state(false);
  let agentRuns = $state<AgentRun[]>([]);
  let messages = $state<ChatMessage[]>([]);
  let statusText = $state('');
  let currentText = $state('');
  let attachFile = $state(true);
  let attachDiagnostics = $state(true);

  let activeRuns = $derived(agentRuns.filter(r => r.status === 'running'));
  let slashMatches = $derived(
    input.startsWith('/') && !input.includes('\n') && !input.includes(' ')
      ? ADI_SLASH_COMMANDS.filter(c => c.cmd.startsWith(input.toLowerCase()))
      : []
  );
  $effect(() => {
    void focusToken;
    if (focusToken > 0) {
      tab = 'chat';
      requestAnimationFrame(() => composerEl?.focus());
    }
  });
  let lastQuickToken = 0;
  $effect(() => {
    if (quickRequest && quickRequest.token !== lastQuickToken) {
      lastQuickToken = quickRequest.token;
      void runQuick(quickRequest.kind, quickRequest.kind.replaceAll('_', ' '));
    }
  });

  function runSlash(cmd: (typeof ADI_SLASH_COMMANDS)[number]) {
    input = '';
    if (cmd.kind === 'clear') { messages = []; return; }
    if (cmd.kind === 'status') { tab = 'status'; void refreshStatus(); return; }
    if (cmd.kind === 'intel_ownership') { void runIntel('ownership'); return; }
    void runQuick(cmd.kind, cmd.label);
  }

  async function exportChat() {
    if (!messages.length) return;
    const md = messages.map(m => `### ${m.label} (${m.time})\n${m.command ? `\`$ ${m.command}\`\n\n` : ''}${m.text}\n`).join('\n---\n\n');
    try {
      await navigator.clipboard?.writeText(md);
      pushMessage({ role: 'assistant', label: 'Export', text: 'Copied conversation transcript as Markdown to clipboard.' });
    } catch {
      pushMessage({ role: 'error', label: 'Export', text: 'Could not access clipboard.' });
    }
  }

  const nowTime = () => new Date().toLocaleTimeString([], { hour: '2-digit', minute: '2-digit' });

  function pushMessage(msg: Omit<ChatMessage, 'id' | 'time'>) {
    messages = [...messages.slice(-79), { ...msg, id: crypto.randomUUID(), time: nowTime() }];
  }

  async function execAdi(label: string, payload: {
    kind: string;
    prompt?: string;
    file_path?: string | null;
    agent?: string | null;
    subcommand?: string | null;
    stage?: string | null;
    mode?: string | null;
    provider?: string | null;
    model?: string | null;
    base_url?: string | null;
    api_key_env?: string | null;
  }) {
    if (!trusted) {
      pushMessage({ role: 'error', label, text: 'Trust the workspace first before running Adesh Intelligence commands.' });
      return;
    }
    const runId = crypto.randomUUID();
    const startedAt = Date.now();
    const agentName = payload.agent ?? payload.kind;
    agentRuns = [{ id: runId, label, agent: agentName, command: `adesh ai ${payload.kind}`, status: 'running', startedAt }, ...agentRuns.slice(0, 19)];
    running = true;
    try {
      const result = await controller.adiRun({
        kind: payload.kind,
        prompt: payload.prompt ?? '',
        file_path: payload.file_path ?? null,
        agent: payload.agent ?? null,
        subcommand: payload.subcommand ?? null,
        stage: payload.stage ?? null,
        mode: payload.mode ?? null,
        provider: payload.provider ?? null,
        model: payload.model ?? null,
        base_url: payload.base_url ?? null,
        api_key_env: payload.api_key_env ?? null,
      });
      agentRuns = agentRuns.map(r => r.id === runId ? { ...r, command: result.command, status: result.ok ? 'done' : 'error', durationMs: Date.now() - startedAt } : r);
      pushMessage({
        role: result.ok ? 'assistant' : 'error',
        label,
        command: result.command,
        text: result.output.trim() || (result.ok ? 'Completed with no output.' : `Exited with code ${result.exit_code ?? 'unknown'}.`),
        ok: result.ok,
      });
      return result;
    } catch (error) {
      agentRuns = agentRuns.map(r => r.id === runId ? { ...r, status: 'error', durationMs: Date.now() - startedAt } : r);
      pushMessage({
        role: 'error',
        label,
        text: error instanceof Error ? error.message : String(error),
      });
      return null;
    } finally {
      running = false;
    }
  }

  async function send() {
    const raw = input.trim();
    if (!raw || running) return;
    if (raw.startsWith('/')) {
      const hit = ADI_SLASH_COMMANDS.find(c => c.cmd === raw.split(/\s+/)[0].toLowerCase());
      if (hit) { runSlash(hit); return; }
    }
    input = '';
    const contextParts: string[] = [];
    if (attachFile && activePath) contextParts.push(`File: ${activePath}`);
    if (attachDiagnostics && diagnosticCount > 0) contextParts.push(`${diagnosticCount} active diagnostic(s)`);
    const label = chatMode === 'agent' ? `Agent · ${selectedAgent}` : chatMode === 'orchestrate' ? 'Orchestrate' : 'Generate';
    pushMessage({
      role: 'user',
      label: contextParts.length ? `${label} (${contextParts.join(', ')})` : label,
      text: raw,
    });
    const promptWithContext = contextParts.length ? `${raw}\n\n[Context: ${contextParts.join('; ')}]` : raw;
    await execAdi(label, {
      kind: chatMode,
      prompt: promptWithContext,
      file_path: attachFile ? activePath : null,
      agent: chatMode === 'agent' ? selectedAgent : null,
    });
  }

  async function runQuick(kind: string, label: string) {
    tab = 'chat';
    pushMessage({ role: 'user', label: activePath ? `${label} · ${activePath}` : label, text: `Run \`adesh ai ${kind.replaceAll('_', ' ')}\`` });
    await execAdi(label, { kind, file_path: activePath });
  }

  async function runIntel(subcommand: string, stage: string | null = null) {
    tab = 'chat';
    const label = stage ? `IR · ${stage.toUpperCase()}` : `Intel · ${subcommand}`;
    pushMessage({ role: 'user', label, text: stage ? `Inspect ${stage.toUpperCase()} for ${activePath ?? '(no file)'}` : `Run intel ${subcommand}` });
    await execAdi(label, { kind: 'intel', subcommand, stage, file_path: activePath });
  }

  async function refreshStatus() {
    if (!trusted) {
      statusText = 'Open and trust a workspace to query `adesh ai status`.';
      return;
    }
    running = true;
    try {
      const [s, c] = await Promise.all([
        controller.adiRun({ kind: 'status', prompt: '', file_path: null, agent: null, subcommand: null, stage: null, mode: null, provider: null, model: null, base_url: null, api_key_env: null }),
        controller.adiRun({ kind: 'current', prompt: '', file_path: null, agent: null, subcommand: null, stage: null, mode: null, provider: null, model: null, base_url: null, api_key_env: null }),
      ]);
      statusText = s.output.trim() || `Exit ${s.exit_code ?? 'unknown'}`;
      currentText = c.output.trim() || `Exit ${c.exit_code ?? 'unknown'}`;
    } catch (error) {
      statusText = error instanceof Error ? error.message : String(error);
    } finally {
      running = false;
    }
  }

  async function syncSettingsToCli() {
    tab = 'chat';
    pushMessage({ role: 'user', label: 'Sync ADI Setup', text: `Sync Studio AI settings (${settings.ai_provider} / ${settings.ai_model} / ${settings.ai_mode}) to \`adesh ai\`.` });
    await execAdi('ADI Setup', {
      kind: 'setup',
      provider: settings.ai_provider,
      model: settings.ai_model,
      base_url: settings.ai_base_url || null,
      api_key_env: settings.ai_api_key_env || null,
    });
    await execAdi('ADI Mode', {
      kind: 'mode',
      mode: settings.ai_mode,
    });
    await refreshStatus();
  }

  async function copyText(text: string) {
    try { await navigator.clipboard?.writeText(text); } catch { /* ignore */ }
  }

  function handleKey(event: KeyboardEvent) {
    if (event.key === 'Enter' && !event.shiftKey) {
      event.preventDefault();
      void send();
    }
  }

  onMount(() => {
    selectedAgent = settings.ai_default_agent || 'syntax';
    attachFile = settings.ai_include_active_file ?? true;
    attachDiagnostics = settings.ai_include_diagnostics ?? true;
    void controller.adiAgents().then(list => { agents = list; }).catch(() => {});
  });
</script>

<aside class="adi-panel" aria-label="Adesh Intelligence (ADI) assistant">
  <header class="adi-header">
    <div class="adi-title">
      <span class="adi-spark" aria-hidden="true">✦</span>
      <strong>ADI</strong>
      <span class="adi-mode-pill">{settings.ai_mode}</span>
    </div>
    <div class="adi-header-actions">
      <button type="button" class="icon-button" title="Export chat as Markdown to clipboard" aria-label="Export chat" disabled={!messages.length} onclick={() => void exportChat()}>⇩</button>
      <button type="button" class="icon-button" title="New chat" aria-label="Clear chat" onclick={() => { messages = []; }}>＋</button>
      <button type="button" class="icon-button" title="ADI Settings" aria-label="Open AI & ADI settings" onclick={onopenSettings}>⚙</button>
      <button type="button" class="icon-button" title="Close ADI panel (Ctrl+Shift+A)" aria-label="Close ADI panel" onclick={onclose}>×</button>
    </div>
  </header>

  <div class="adi-tabs" role="tablist" aria-label="ADI views" style="grid-template-columns: repeat(4, 1fr);">
    <button type="button" role="tab" aria-selected={tab === 'chat'} class={["adi-tab", { active: tab === 'chat' }]} onclick={() => { tab = 'chat'; }}>Chat</button>
    <button type="button" role="tab" aria-selected={tab === 'agents'} class={["adi-tab", { active: tab === 'agents' }]} onclick={() => { tab = 'agents'; }}>Agents{#if activeRuns.length} ●{/if}</button>
    <button type="button" role="tab" aria-selected={tab === 'intel'} class={["adi-tab", { active: tab === 'intel' }]} onclick={() => { tab = 'intel'; }}>Tools</button>
    <button type="button" role="tab" aria-selected={tab === 'status'} class={["adi-tab", { active: tab === 'status' }]} onclick={() => { tab = 'status'; void refreshStatus(); }}>Status</button>
  </div>

  {#if tab === 'chat'}
    <div class="adi-quick-row" aria-label="Quick actions">
      {#each QUICK_ACTIONS as action}
        <button type="button" class="adi-chip" disabled={running || !trusted || (!activePath && action.kind !== 'security_scan')} onclick={() => void runQuick(action.kind, action.label)}>
          {action.label}
        </button>
      {/each}
    </div>

    <div class="adi-messages" role="log" aria-live="polite">
      {#if !messages.length}
        <div class="adi-empty">
          <div class="adi-empty-icon">✦</div>
          <strong>Adesh Intelligence (ADI)</strong>
          <p>Backed by the real <code>adesh ai</code> CLI. Local mode never falls back to cloud providers.</p>
          <div class="adi-empty-meta">
            <span>Provider: <strong>{settings.ai_provider}</strong></span>
            <span>Model: <strong>{settings.ai_model}</strong></span>
            <span>Agent: <strong>{selectedAgent}</strong></span>
          </div>
          {#if !trusted}
            <p class="adi-warn">Trust this workspace to run ADI commands and compiler intelligence.</p>
          {/if}
          <div class="adi-starters">
            <button type="button" onclick={() => { input = 'Explain how ownership and borrowing work in the active file.'; }}>Explain ownership in this file</button>
            <button type="button" onclick={() => { input = 'Write an idiomatic Adesh binary search function with error handling.'; }}>Generate binary search in Adesh</button>
            <button type="button" onclick={() => void runQuick('diagnose', 'Diagnose')}>Run compiler diagnostics</button>
          </div>
        </div>
      {:else}
        {#each messages as msg (msg.id)}
          <div class={["adi-msg", msg.role]}>
            <div class="adi-msg-head">
              <strong>{msg.label}</strong>
              <small>{msg.time}</small>
              {#if msg.role === 'assistant'}
                <button type="button" class="adi-copy" title="Copy response" onclick={() => void copyText(msg.text)}>Copy</button>
              {/if}
            </div>
            {#if msg.command}
              <div class="adi-msg-cmd">$ {msg.command}</div>
            {/if}
            {#if msg.role === 'assistant'}
              {#each parseAdiSegments(msg.text) as seg}
                {#if seg.kind === 'code'}
                  <div class="adi-code-block">
                    <div class="adi-code-head">
                      <span>{seg.lang}</span>
                      <div>
                        <button type="button" class="adi-copy" onclick={() => void copyText(seg.content)}>Copy</button>
                        {#if oninsertCode && activePath}
                          <button type="button" class="adi-copy accent" onclick={() => oninsertCode!(seg.content)}>Insert</button>
                        {/if}
                      </div>
                    </div>
                    <pre class="adi-msg-body">{seg.content}</pre>
                  </div>
                {:else}
                  <pre class="adi-msg-body">{seg.content}</pre>
                {/if}
              {/each}
            {:else}
              <pre class="adi-msg-body">{msg.text}</pre>
            {/if}
          </div>
        {/each}
        {#if running}
          <div class="adi-msg assistant adi-thinking">Running <code>adesh ai</code>…</div>
        {/if}
      {/if}
    </div>

    <div class="adi-composer">
      <div class="adi-context-bar">
        <button type="button" class={["adi-ctx", { on: attachFile && !!activePath }]} disabled={!activePath} onclick={() => { attachFile = !attachFile; }}>
          @{activePath ? activePath.split('/').at(-1) : 'no file'}
        </button>
        <button type="button" class={["adi-ctx", { on: attachDiagnostics && diagnosticCount > 0 }]} onclick={() => { attachDiagnostics = !attachDiagnostics; }}>
          ● {diagnosticCount} diag
        </button>
      </div>
      {#if slashMatches.length}
        <div class="adi-slash-menu" role="listbox" aria-label="ADI slash commands">
          {#each slashMatches as item (item.cmd)}
            <button type="button" role="option" aria-selected="false" onclick={() => runSlash(item)}>
              <code>{item.cmd}</code>
              <small>{item.label}</small>
            </button>
          {/each}
        </div>
      {/if}
      <textarea
        bind:this={composerEl}
        bind:value={input}
        rows="3"
        placeholder="Ask ADI, type / for commands, or run an agent… (Ctrl+I)"
        onkeydown={handleKey}
      ></textarea>
      <div class="adi-composer-foot">
        <div class="adi-pickers">
          <select bind:value={chatMode} aria-label="ADI mode">
            <option value="agent">Agent</option>
            <option value="generate">Generate</option>
            <option value="orchestrate">Orchestrate</option>
          </select>
          {#if chatMode === 'agent'}
            <select bind:value={selectedAgent} aria-label="ADI agent persona">
              {#if agents.length}
                {#each agents as a (a.id)}
                  <option value={a.id} title={a.responsibility}>{a.name}</option>
                {/each}
              {:else}
                <option value="syntax">Syntax</option>
                <option value="architect">Architect</option>
                <option value="compiler">Compiler</option>
                <option value="debugger">Debugger</option>
                <option value="memory-safety">Memory Safety</option>
                <option value="async">Async</option>
              {/if}
            </select>
          {/if}
        </div>
        <button type="button" class="adi-send" disabled={running || !input.trim() || !trusted} onclick={() => void send()}>
          {running ? '…' : 'Send ↵'}
        </button>
      </div>
    </div>
  {:else if tab === 'agents'}
    <div class="adi-scroll">
      <section class="adi-section">
        <h4>Running &amp; Recent Agents ({activeRuns.length} running)</h4>
        {#if !agentRuns.length}
          <p class="emb-muted">No agent runs yet. Run any agent below or send a prompt with Ctrl+I.</p>
        {:else}
          <div class="adi-runs">
            {#each agentRuns as run (run.id)}
              <div class={["adi-run-row", run.status]}>
                <span class={["emb-dot", { ok: run.status === 'done' }]}></span>
                <div>
                  <strong>{run.label}</strong>
                  <small>{run.command}</small>
                </div>
                <span class="adi-run-status">{run.status === 'running' ? 'running…' : run.durationMs ? `${(run.durationMs / 1000).toFixed(1)}s` : run.status}</span>
              </div>
            {/each}
          </div>
        {/if}
      </section>
      <section class="adi-section">
        <h4>Built-in ADI Agents</h4>
        <div class="adi-runs">
          {#each (agents.length ? agents : [
            { id: 'architect', name: 'Architect', responsibility: 'Language & project architecture' },
            { id: 'syntax', name: 'Syntax', responsibility: 'Syntax, types & stdlib APIs' },
            { id: 'compiler', name: 'Compiler', responsibility: 'AST, HIR, MIR, LIR, VIR, SSA & codegen' },
            { id: 'debugger', name: 'Debugger', responsibility: 'Compile failures & runtime bugs' },
            { id: 'memory-safety', name: 'Memory Safety', responsibility: 'Ownership, borrowing & ARC' },
            { id: 'async', name: 'Async', responsibility: 'Futures, channels & concurrency' },
          ]) as a (a.id)}
            <div class="adi-run-row">
              <div>
                <strong>{a.name}</strong>
                <small>{a.responsibility}</small>
              </div>
              <button type="button" class="adi-chip" onclick={() => { selectedAgent = a.id; chatMode = 'agent'; tab = 'chat'; requestAnimationFrame(() => composerEl?.focus()); }}>Use</button>
            </div>
          {/each}
        </div>
        <div class="adi-grid">
          <button type="button" class="adi-tool-btn" disabled={running || !trusted} onclick={() => void runQuick('agent_list', 'Agent List')}>agent list</button>
          <button type="button" class="adi-tool-btn" disabled={running || !trusted} onclick={() => void runQuick('agent_checkpoints', 'Checkpoints')}>checkpoints</button>
          <button type="button" class="adi-tool-btn" disabled={running || !trusted} onclick={() => void runQuick('workflow_list', 'Workflows')}>workflow list</button>
          <button type="button" class="adi-tool-btn" disabled={running || !trusted} onclick={() => void runQuick('change_list', 'Changes')}>change list</button>
        </div>
      </section>
    </div>
  {:else if tab === 'intel'}
    <div class="adi-scroll">
      <section class="adi-section">
        <h4>IR Pipeline Stages</h4>
        <div class="adi-grid">
          {#each IR_STAGES as stage}
            <button type="button" class="adi-tool-btn" disabled={running || !trusted || !activePath} onclick={() => void runIntel('ir', stage)}>{stage.toUpperCase()}</button>
          {/each}
        </div>
      </section>
      <section class="adi-section">
        <h4>Compiler Intelligence</h4>
        <div class="adi-grid">
          {#each INTEL_CMDS as cmd}
            <button type="button" class="adi-tool-btn" disabled={running || !trusted} onclick={() => void runIntel(cmd.id)}>{cmd.label}</button>
          {/each}
        </div>
      </section>
      <section class="adi-section">
        <h4>Project, Knowledge, RAG &amp; Index</h4>
        <div class="adi-grid">
          <button type="button" class="adi-tool-btn" disabled={running || !trusted} onclick={() => void runQuick('project_analyze', 'Project Analyze')}>Project Analyze</button>
          <button type="button" class="adi-tool-btn" disabled={running || !trusted} onclick={() => void runQuick('project_map', 'Project Map')}>Project Map</button>
          <button type="button" class="adi-tool-btn" disabled={running || !trusted} onclick={() => void runQuick('knowledge_status', 'Knowledge Status')}>Knowledge</button>
          <button type="button" class="adi-tool-btn" disabled={running || !trusted} onclick={() => void runQuick('knowledge_index', 'Knowledge Index')}>Index Knowledge</button>
          <button type="button" class="adi-tool-btn" disabled={running || !trusted} onclick={() => void runQuick('rag_status', 'RAG Status')}>RAG Status</button>
          <button type="button" class="adi-tool-btn" disabled={running || !trusted} onclick={() => void runQuick('rag_index', 'RAG Index')}>Index RAG</button>
          <button type="button" class="adi-tool-btn" disabled={running || !trusted} onclick={() => void runQuick('index_status', 'Index Status')}>Index Status</button>
          <button type="button" class="adi-tool-btn" disabled={running || !trusted} onclick={() => void runQuick('index_update', 'Index Update')}>Index Update</button>
          <button type="button" class="adi-tool-btn" disabled={running || !trusted} onclick={() => void runQuick('index_deps', 'Dependencies')}>Deps</button>
          <button type="button" class="adi-tool-btn" disabled={running || !trusted} onclick={() => void runQuick('index_calls', 'Call Graph')}>Call Graph</button>
          <button type="button" class="adi-tool-btn" disabled={running || !trusted} onclick={() => void runQuick('memory_show', 'Memory Show')}>Memory</button>
          <button type="button" class="adi-tool-btn" disabled={running || !trusted} onclick={() => void runQuick('memory_stats', 'Memory Stats')}>Memory Stats</button>
        </div>
      </section>
      <section class="adi-section">
        <h4>Governance, Providers &amp; Protocols</h4>
        <div class="adi-grid">
          <button type="button" class="adi-tool-btn" disabled={running || !trusted} onclick={() => void runQuick('dashboard', 'Dashboard')}>Dashboard</button>
          <button type="button" class="adi-tool-btn" disabled={running || !trusted} onclick={() => void runQuick('audit', 'Audit')}>Audit</button>
          <button type="button" class="adi-tool-btn" disabled={running || !trusted} onclick={() => void runQuick('stats', 'Stats')}>Stats</button>
          <button type="button" class="adi-tool-btn" disabled={running || !trusted} onclick={() => void runQuick('usage', 'Usage')}>Usage</button>
          <button type="button" class="adi-tool-btn" disabled={running || !trusted} onclick={() => void runQuick('cost', 'Cost')}>Cost</button>
          <button type="button" class="adi-tool-btn" disabled={running || !trusted} onclick={() => void runQuick('bench', 'Bench')}>Bench</button>
          <button type="button" class="adi-tool-btn" disabled={running || !trusted} onclick={() => void runQuick('permissions_show', 'Permissions')}>Permissions</button>
          <button type="button" class="adi-tool-btn" disabled={running || !trusted} onclick={() => void runQuick('sessions_list', 'Sessions')}>Sessions</button>
          <button type="button" class="adi-tool-btn" disabled={running || !trusted} onclick={() => void runQuick('providers_list', 'Providers')}>Providers</button>
          <button type="button" class="adi-tool-btn" disabled={running || !trusted} onclick={() => void runQuick('models_list', 'Models')}>Models</button>
          <button type="button" class="adi-tool-btn" disabled={running || !trusted} onclick={() => void runQuick('mcp_list', 'MCP')}>MCP List</button>
          <button type="button" class="adi-tool-btn" disabled={running || !trusted} onclick={() => void runQuick('a2a_card', 'A2A Card')}>A2A Card</button>
        </div>
      </section>
    </div>
  {:else}
    <div class="adi-scroll">
      <section class="adi-section">
        <h4>Studio ADI Settings</h4>
        <dl class="adi-dl">
          <dt>Provider</dt><dd>{settings.ai_provider}</dd>
          <dt>Model</dt><dd><code>{settings.ai_model}</code></dd>
          <dt>Mode</dt><dd>{settings.ai_mode}</dd>
          <dt>Base URL</dt><dd><code>{settings.ai_base_url || '(default)'}</code></dd>
          <dt>API Key Env</dt><dd><code>{settings.ai_api_key_env || '(none)'}</code></dd>
          <dt>Temperature</dt><dd>{settings.ai_temperature}</dd>
          <dt>Max Tokens</dt><dd>{settings.ai_max_tokens}</dd>
          <dt>Cloud Fallback</dt><dd>{settings.ai_allow_cloud_fallback ? 'Allowed' : 'Disabled'}</dd>
        </dl>
        <div class="adi-status-actions">
          <button type="button" class="subtle-button" onclick={onopenSettings}>Edit Settings…</button>
          <button type="button" class="primary-button" disabled={running || !trusted} onclick={() => void syncSettingsToCli()}>Sync to CLI</button>
        </div>
      </section>
      <section class="adi-section">
        <h4>Current Provider (`adesh ai current`)</h4>
        <pre class="adi-status-pre">{currentText || 'Click Refresh to query.'}</pre>
      </section>
      <section class="adi-section">
        <h4>Engine Status (`adesh ai status`)</h4>
        <pre class="adi-status-pre">{statusText || 'Click Refresh to query.'}</pre>
        <button type="button" class="subtle-button" disabled={running || !trusted} onclick={() => void refreshStatus()}>↻ Refresh Status</button>
      </section>
    </div>
  {/if}
</aside>
