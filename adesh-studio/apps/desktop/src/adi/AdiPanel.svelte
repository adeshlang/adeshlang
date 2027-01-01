<script lang="ts">
  import { onMount, untrack } from 'svelte';
  import type { AdiAttachment } from '../ipc/generated/AdiAttachment';
  import type { Settings } from '../ipc/generated/Settings';
  import { ADI_SLASH_COMMANDS, ADI_TASKS, shownQuestion, taskQuestion, type AdiSlash, type AdiTask } from './blocks';
  import { explainFailure, type AdiChat, type AdiMessage, type EditedFile } from './chat';
  import AdiAnswer from './AdiAnswer.svelte';
  import AdiSetup from './AdiSetup.svelte';
  import { providerName } from './providers';

  interface Props {
    chat: AdiChat;
    settings: Settings;
    trusted: boolean;
    file: { path: string; text: string } | null;
    /** The selected text of the open file, with its lines. */
    selection: { text: string; from: number; to: number } | null;
    /** One problem of the open file per line. */
    problems: readonly string[];
    focusToken?: number;
    request?: { kind: string; token: number } | null;
    onrequested: () => void;
    onclose: () => void;
    onsettings: () => void;
    ontrust: () => void;
    oninsert: (code: string) => void;
    onreview: (file: EditedFile, code: string) => void;
    onstatus: (message: string) => void;
  }
  let { chat, settings, trusted, file, selection, problems, focusToken = 0, request = null, onrequested, onclose, onsettings, ontrust, oninsert, onreview, onstatus }: Props = $props();

  const TOOLS = [
    { heading: 'This file', needsFile: true, items: [
      { kind: 'intel', subcommand: 'explain', label: 'Diagnostics' }, { kind: 'security_scan', label: 'Security scan' },
      { kind: 'intel', subcommand: 'ownership', label: 'Ownership' },
      { kind: 'intel', subcommand: 'trace', label: 'Compiler trace' }, { kind: 'intel', subcommand: 'async', label: 'Async use' },
    ] },
    { heading: 'What ADI knows about the project', needsFile: false, items: [
      { kind: 'index_update', label: 'Index the code' }, { kind: 'index_status', label: 'Code index' },
      { kind: 'rag_index', label: 'Index the documents' }, { kind: 'rag_status', label: 'Document index' },
      { kind: 'index_deps', label: 'Module imports' },
      { kind: 'knowledge_status', label: 'Instruction files' }, { kind: 'usage', label: 'Usage' },
    ] },
  ];

  let view = $derived(chat.state);
  let tab = $state<'chat' | 'history' | 'tools' | 'setup'>('chat');
  let input = $state('');
  let composer = $state<HTMLTextAreaElement | null>(null);
  let list = $state<HTMLElement | null>(null);
  let following = true;
  let attachFile = $state(true);
  let attachProblems = $state(true);
  let slashIndex = $state(0);

  let setup = $derived($view.setup);
  let currentModel = $derived(setup?.models.find(m => m.alias === setup.current_model) ?? null);
  let provider = $derived(setup?.providers.find(p => p.id === setup.current_provider) ?? null);
  let ready = $derived(trusted && !!currentModel && provider?.key !== 'missing');
  let last = $derived($view.messages.at(-1));
  let slash = $derived(/^\/\w*$/.test(input) ? ADI_SLASH_COMMANDS.filter(c => c.cmd.startsWith(input.toLowerCase())) : []);
  $effect(() => { void input; slashIndex = 0; });

  const focusComposer = () => requestAnimationFrame(() => composer?.focus());
  $effect(() => { if (focusToken > 0) { tab = 'chat'; focusComposer(); } });
  let mounted = $state(false);
  $effect(() => {
    if (!request || !mounted) return;
    const { kind } = request;
    onrequested();
    untrack(() => runKind(kind));
  });
  // Follow the answer, unless the reader has scrolled up.
  $effect(() => {
    void $view.messages;
    if (list && following) list.scrollTop = list.scrollHeight;
  });

  function attachments(): AdiAttachment[] {
    const out: AdiAttachment[] = [];
    if (!file) return out;
    // Most important first: ADI cuts from the end when it runs out of room.
    if (attachProblems && problems.length) out.push({ label: `problems in ${file.path}`, text: problems.join('\n') });
    if (attachFile && selection) out.push({ label: `selected in ${file.path}, lines ${selection.from}-${selection.to}`, text: selection.text });
    if (attachFile) out.push({ label: file.path, text: file.text });
    return out;
  }

  function askTask(task: AdiTask, extra = '') {
    if (!file) { onstatus(`Open a file first to ask about it.`); return; }
    const { editsFile } = ADI_TASKS[task];
    const files = attachments();
    if (!files.some(a => a.label === file.path)) files.push({ label: file.path, text: file.text });
    const about = selection ? `lines ${selection.from}-${selection.to} of ${file.path}` : file.path;
    begin({ prompt: taskQuestion(task, about, extra), attachments: files, edits: editsFile ? { path: file.path, text: file.text } : undefined });
  }

  function begin(question: Parameters<AdiChat['ask']>[0]) {
    tab = 'chat';
    if (!ready) { if (trusted) tab = 'setup'; return; }
    following = true;
    void chat.ask(question);
  }

  function runTool(label: string, kind: string, subcommand?: string) {
    tab = 'chat';
    following = true;
    void chat.runTool(label, kind, { file: file?.path, subcommand });
  }

  function runSlash(command: AdiSlash, extra = '') {
    input = '';
    if ('task' in command) askTask(command.task, extra);
    else if ('tool' in command) runTool(command.label, command.tool, command.subcommand);
    else void chat.newChat();
  }

  function runKind(kind: string) {
    if (kind in ADI_TASKS) askTask(kind as AdiTask);
    else runTool(kind.replaceAll('_', ' '), kind);
  }

  function send() {
    const text = input.trim();
    if (!text || $view.running) return;
    const [word, ...rest] = text.split(/\s+/);
    const command = ADI_SLASH_COMMANDS.find(c => c.cmd === word.toLowerCase());
    if (command) { runSlash(command, rest.join(' ')); return; }
    if (!ready) { begin({ prompt: text, attachments: [] }); return; }
    input = '';
    begin({ prompt: text, attachments: attachments() });
  }

  function keydown(event: KeyboardEvent) {
    if (event.isComposing) return;
    if (slash.length && (event.key === 'ArrowDown' || event.key === 'ArrowUp')) {
      event.preventDefault();
      slashIndex = (slashIndex + (event.key === 'ArrowDown' ? 1 : slash.length - 1)) % slash.length;
    } else if (slash.length && (event.key === 'Tab' || (event.key === 'Enter' && !event.shiftKey))) {
      event.preventDefault();
      const command = slash[slashIndex];
      if (event.key === 'Tab') input = `${command.cmd} `; else runSlash(command);
    } else if (event.key === 'Escape' && $view.running) {
      event.preventDefault();
      void chat.stop();
    } else if (event.key === 'ArrowUp' && !input && !$view.running) {
      const previous = $view.messages.findLast(m => m.role === 'user');
      if (previous && shownQuestion(previous.text) === previous.text) { event.preventDefault(); input = previous.text; }
    } else if (event.key === 'Enter' && !event.shiftKey) {
      event.preventDefault();
      send();
    }
  }

  async function copy(text: string, what = 'Copied.') {
    try { await navigator.clipboard.writeText(text); onstatus(what); }
    catch { onstatus('The clipboard is not available.'); }
  }

  async function attempt(work: Promise<unknown>) {
    try { await work; } catch (error) { onstatus(error instanceof Error ? error.message : String(error)); }
  }

  const when = (date: string) => new Date(date).toLocaleString([], { month: 'short', day: 'numeric', hour: '2-digit', minute: '2-digit' });
  const canReview = (message: AdiMessage) => !!message.edits && message.status === 'done' && !message.cutOff;

  onMount(() => {
    attachFile = settings.ai_include_active_file;
    attachProblems = settings.ai_include_diagnostics;
    void chat.loadSetup().then(() => { mounted = true; });
    if (trusted) void chat.loadChats();
  });
</script>

<aside class="adi-panel" aria-label="Adesh Intelligence (ADI) assistant">
  <header class="adi-header">
    <div class="adi-title"><span class="adi-spark" aria-hidden="true">✦</span><strong title={$view.title}>{$view.messages.length ? $view.title : 'ADI'}</strong></div>
    <div class="adi-header-actions">
      <button type="button" class="icon-button" title="Copy the chat as Markdown" aria-label="Copy the chat as Markdown" disabled={!$view.messages.length} onclick={() => void copy(chat.toMarkdown(), 'Chat copied as Markdown.')}>⧉</button>
      <button type="button" class="icon-button" title="New chat" aria-label="New chat" disabled={!$view.messages.length} onclick={() => { tab = 'chat'; void attempt(chat.newChat()); focusComposer(); }}>＋</button>
      <button type="button" class="icon-button" title="ADI preferences" aria-label="ADI preferences" onclick={onsettings}>⚙</button>
      <button type="button" class="icon-button" title="Close (Ctrl+Shift+A)" aria-label="Close ADI panel" onclick={onclose}>×</button>
    </div>
  </header>

  <div class="adi-tabs" role="tablist" aria-label="ADI views">
    <button type="button" role="tab" aria-selected={tab === 'chat'} class={["adi-tab", { active: tab === 'chat' }]} onclick={() => { tab = 'chat'; }}>Chat</button>
    <button type="button" role="tab" aria-selected={tab === 'history'} class={["adi-tab", { active: tab === 'history' }]} onclick={() => { tab = 'history'; if (trusted) void chat.loadChats(); }}>History</button>
    <button type="button" role="tab" aria-selected={tab === 'tools'} class={["adi-tab", { active: tab === 'tools' }]} onclick={() => { tab = 'tools'; }}>Tools</button>
    <button type="button" role="tab" aria-selected={tab === 'setup'} class={["adi-tab", { active: tab === 'setup' }]} onclick={() => { tab = 'setup'; void chat.loadSetup(); }}>Setup</button>
  </div>

  {#if tab === 'chat'}
    <div class="adi-messages" role="log" aria-busy={$view.running} bind:this={list}
      onscroll={() => { if (list) following = list.scrollHeight - list.scrollTop - list.clientHeight < 40; }}>
      {#if !$view.messages.length}
        <div class="adi-empty">
          <div class="adi-empty-icon" aria-hidden="true">✦</div>
          {#if !trusted}
            <strong>Trust this folder to use ADI</strong>
            <p>ADI reads the project's files and its own settings in them. Setup works without trust.</p>
            <button type="button" class="primary-button" onclick={ontrust}>Review trust…</button>
          {:else if $view.setupError}
            <strong>ADI is not available</strong><p>{$view.setupError}</p>
          {:else if setup && !ready}
            <strong>{currentModel ? 'An API key is missing' : 'Connect a model to start'}</strong>
            <p>Use a model on this computer, or your own API key for OpenAI, Anthropic, Gemini or another server.</p>
            <button type="button" class="primary-button" onclick={() => { tab = 'setup'; }}>Set up ADI</button>
          {:else if setup}
            <strong>Ask about your code</strong>
            <p>{file ? `ADI can see ${file.path}.` : 'Open a file to ask about it.'} Type / for commands.</p>
            <div class="adi-starters">
              {#each ['explain', 'review', 'test'] as const as task}<button type="button" disabled={!file} onclick={() => askTask(task)}>{ADI_TASKS[task].label} {file ? file.path.split('/').at(-1) : 'the open file'}</button>{/each}
            </div>
          {/if}
        </div>
      {/if}
      {#each $view.messages as message (message.id)}
        <div class={["adi-msg", message.role]}>
          {#if message.role === 'user'}
            <div class="adi-question">{shownQuestion(message.text)}</div>
            {#if message.attached?.length}<div class="adi-attached">{#each message.attached as name}<span>{name}</span>{/each}</div>{/if}
          {:else if message.role === 'tool'}
            <div class="adi-msg-cmd">{message.status === 'writing' ? `${message.label}…` : `$ ${message.label}`}</div>
            {#if message.text}<pre class="adi-msg-body">{message.text}</pre>{/if}
          {:else}
            {#if message.shortened?.length}<p class="adi-warn">Too long to send whole, so ADI saw only the start of: {message.shortened.join(', ')}.</p>{/if}
            {#if message.text}
              <AdiAnswer text={message.text} oncopy={text => void copy(text)} oninsert={file ? oninsert : undefined}
                onreview={canReview(message) ? code => onreview(message.edits!, code) : undefined} />
            {/if}
            {#if message.status === 'writing'}<div class="adi-writing" role="status"><i></i><i></i><i></i><span class="sr-only">ADI is answering</span></div>{/if}
          {/if}
          {#if message.status === 'stopped'}<p class="adi-note">Stopped.</p>{/if}
          {#if message.cutOff}<p class="adi-warn">The answer reached the length limit ({settings.ai_max_tokens} tokens). Raise it in preferences, or ask ADI to continue.</p>{/if}
          {#if message.error}
            <div class="adi-problem" role="alert">{explainFailure(message.error)}
              {#if ['missing_key', 'auth', 'no_model', 'local_only', 'offline'].includes(message.error.code)}<button type="button" class="adi-copy" onclick={() => { tab = 'setup'; }}>Open Setup</button>{/if}
            </div>
          {/if}
          {#if message === last && message.role === 'assistant' && !$view.running}
            <div class="adi-msg-foot">
              {#if message.model}<small>{message.model}{message.tokens ? ` · ${message.tokens} tokens` : ''}</small>{/if}
              {#if message.text}<button type="button" class="adi-copy" onclick={() => void copy(message.text)}>Copy</button>{/if}
              {#if chat.canRetry}<button type="button" class="adi-copy" onclick={() => { following = true; void chat.retry(); }}>{message.status === 'failed' ? 'Try again' : 'Ask again'}</button>{/if}
            </div>
          {/if}
        </div>
      {/each}
    </div>

    <div class="adi-composer">
      {#if slash.length}
        <div class="adi-slash-menu" role="listbox" aria-label="Commands" id="adi-slash">
          {#each slash as command, index (command.cmd)}
            <button type="button" role="option" aria-selected={index === slashIndex} class={{ active: index === slashIndex }} onclick={() => runSlash(command)}><code>{command.cmd}</code><small>{command.label}</small></button>
          {/each}
        </div>
      {/if}
      {#if file}
        <div class="adi-context-bar" aria-label="Sent with your question">
          <button type="button" aria-pressed={attachFile} class={["adi-ctx", { on: attachFile }]} title={attachFile ? `${file.path} is sent with your question` : 'The open file is not sent'} onclick={() => { attachFile = !attachFile; }}>{file.path.split('/').at(-1)}{selection ? `:${selection.from}-${selection.to}` : ''}</button>
          {#if problems.length}<button type="button" aria-pressed={attachProblems} class={["adi-ctx", { on: attachProblems }]} onclick={() => { attachProblems = !attachProblems; }}>{problems.length} problem{problems.length === 1 ? '' : 's'}</button>{/if}
        </div>
      {/if}
      <textarea bind:this={composer} bind:value={input} rows="3" aria-label="Ask ADI" placeholder={trusted ? 'Ask about your code. Type / for commands.' : 'Trust this folder to ask.'} disabled={!trusted} onkeydown={keydown}></textarea>
      <div class="adi-composer-foot">
        <div class="adi-pickers">
          <select aria-label="Specialist" title="Who answers" disabled={$view.running} value={$view.agent ?? ''} onchange={event => chat.chooseAgent(event.currentTarget.value || null)}>
            <option value="">General</option>
            {#each setup?.agents ?? [] as agent (agent.id)}<option value={agent.id} title={agent.responsibility}>{agent.name.replace(/^Adesh | Agent$/g, '')}</option>{/each}
          </select>
          {#if currentModel && provider}<button type="button" class="adi-model" title="Change the model" onclick={() => { tab = 'setup'; }}>{currentModel.model}<small>{provider.local ? 'local' : providerName(provider.id)}</small></button>{/if}
        </div>
        {#if $view.running}<button type="button" class="adi-send stop" onclick={() => void attempt(chat.stop())}>Stop</button>
        {:else}<button type="button" class="adi-send" disabled={!input.trim() || !trusted} onclick={send}>Send</button>{/if}
      </div>
    </div>
  {:else if tab === 'history'}
    <div class="adi-scroll">
      {#each $view.chats as item (item.id)}
        <div class={["adi-run-row", { running: item.id === $view.chatId }]}>
          <button type="button" class="adi-open" onclick={() => { tab = 'chat'; void attempt(chat.openChat(item.id)); }}><strong>{item.title}</strong><small>{when(item.updated_at)} · {item.messages / 2} question{item.messages === 2 ? '' : 's'}</small></button>
          <button type="button" class="icon-button" title="Delete this chat" aria-label={`Delete the chat ${item.title}`} onclick={() => void attempt(chat.deleteChat(item.id))}>×</button>
        </div>
      {:else}<p class="adi-hint">Your chats about this folder appear here.</p>{/each}
    </div>
  {:else if tab === 'tools'}
    <div class="adi-scroll">
      <p class="adi-hint">These run on this computer and need no model. Results appear in the chat.</p>
      {#each TOOLS as group (group.heading)}
        <section class="adi-section"><h4>{group.heading}</h4>
          <div class="adi-grid">{#each group.items as tool (tool.label)}<button type="button" class="adi-tool-btn" disabled={$view.running || !trusted || (group.needsFile && !file)} onclick={() => runTool(tool.label, tool.kind, 'subcommand' in tool ? tool.subcommand : undefined)}>{tool.label}</button>{/each}</div>
        </section>
      {/each}
    </div>
  {:else}
    <div class="adi-scroll"><AdiSetup {chat} ondone={() => { tab = 'chat'; focusComposer(); }} /></div>
  {/if}
</aside>
