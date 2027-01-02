import { get, readonly, writable } from 'svelte/store';
import type { Action } from '../ipc/generated/Action';
import type { AdiAttachment } from '../ipc/generated/AdiAttachment';
import type { AdiChatInfo } from '../ipc/generated/AdiChatInfo';
import type { AdiConnectRequest } from '../ipc/generated/AdiConnectRequest';
import type { AdiFailure } from '../ipc/generated/AdiFailure';
import type { AdiState } from '../ipc/generated/AdiState';
import type { AdiTurnEvent } from '../ipc/generated/AdiTurnEvent';
import type { Value } from '../ipc/generated/Value';

/** A file as it was when ADI was asked to change it. */
export interface EditedFile { readonly path: string; readonly text: string }

export interface AdiMessage {
  readonly id: number;
  readonly role: 'user' | 'assistant' | 'tool';
  readonly text: string;
  readonly status: 'writing' | 'done' | 'stopped' | 'failed';
  readonly error?: AdiFailure;
  /** Names of what was sent along with a question. */
  readonly attached?: readonly string[];
  /** The ones that were too long to send whole. */
  readonly shortened?: readonly string[];
  /** The command behind a tool's answer. */
  readonly label?: string;
  readonly model?: string;
  readonly tokens?: number | null;
  readonly cutOff?: boolean;
  /** The file whose new version this answer gives. */
  readonly edits?: EditedFile;
}

export interface AdiView {
  readonly setup: AdiState | null;
  /** Why the setup could not be read. */
  readonly setupError: string | null;
  readonly chatId: string | null;
  readonly title: string;
  readonly messages: readonly AdiMessage[];
  readonly chats: readonly AdiChatInfo[];
  readonly running: boolean;
  /** Null asks without a specialist. */
  readonly agent: string | null;
}

export interface Question {
  readonly prompt: string;
  readonly attachments: readonly AdiAttachment[];
  readonly edits?: EditedFile;
}

const EMPTY: AdiView = { setup: null, setupError: null, chatId: null, title: 'New chat', messages: [], chats: [], running: false, agent: null };
const FLUSH_MS = 40;
const text = (error: unknown) => (error instanceof Error ? error.message : String(error));

/** What went wrong and what to do about it. */
export function explainFailure(failure: AdiFailure): string {
  switch (failure.code) {
    case 'missing_key': return 'No API key is saved for this provider. Add one in Setup.';
    case 'auth': return 'The provider refused the API key. Check it, or enter a new one in Setup.';
    case 'rate_limited': return 'The provider is limiting requests, or the account has no credit left. Wait a moment and try again.';
    case 'timeout': return 'The provider stopped answering. Try again, or choose a faster model.';
    case 'no_model': return 'No model is chosen yet. Pick one in Setup.';
    case 'local_only': return 'ADI is in local mode, so it did not contact a cloud provider. Connect the provider in Setup to allow it.';
    case 'offline': return 'ADI is in offline mode, so it did not contact any provider. Connect a provider in Setup to change that.';
    default: return failure.message;
  }
}

/**
 * ADI's conversation and setup. It lives outside the panel, so closing the
 * panel neither stops an answer nor loses the chat.
 */
export class AdiChat {
  private readonly view = writable<AdiView>(EMPTY);
  readonly state = readonly(this.view);
  private nextId = 1;
  /** `starting` until Studio names the turn. */
  private turn: string | null = null;
  private pending = '';
  private flushTimer: ReturnType<typeof setTimeout> | null = null;
  private last: { question: Question; keep: number } | null = null;
  private finished: (() => void)[] = [];
  private epoch = 0;
  /** Events that came before the reply that names their turn. */
  private early: [string, AdiTurnEvent][] = [];

  constructor(private readonly rpc: (action: Action) => Promise<Value>) {}

  private get current() { return get(this.view); }
  private set(change: Partial<AdiView>) { this.view.update(view => ({ ...view, ...change })); }
  private add(message: Omit<AdiMessage, 'id'>) {
    const added = { ...message, id: this.nextId++ };
    this.set({ messages: [...this.current.messages, added] });
    return added.id;
  }
  private patchLast(change: (message: AdiMessage) => Partial<AdiMessage>) {
    const messages = [...this.current.messages];
    const message = messages.pop();
    if (message) this.set({ messages: [...messages, { ...message, ...change(message) }] });
  }

  /** Forgets everything that belongs to the folder that was open. */
  reset(agent: string | null) {
    this.epoch++;
    this.endTurn();
    this.last = null;
    this.view.set({ ...EMPTY, agent });
  }

  async loadSetup() {
    const epoch = this.epoch;
    try {
      const value = await this.rpc({ kind: 'adi_state' });
      if (epoch === this.epoch && value.kind === 'adi_state') this.set({ setup: value.state, setupError: null });
    } catch (error) {
      const message = text(error);
      if (epoch === this.epoch) {
        if (message.includes('ai.inference') || message.includes("No module named 'ai'")) {
          this.set({ setupError: null });
        } else {
          this.set({ setupError: message });
        }
      }
    }
  }

  async connect(request: AdiConnectRequest): Promise<{ models: string[]; error: AdiFailure | null }> {
    const value = await this.rpc({ kind: 'adi_connect', request });
    await this.loadSetup();
    if (value.kind !== 'adi_connected') throw new Error('Unexpected answer from ADI.');
    return value;
  }

  async disconnect(provider: string) {
    await this.rpc({ kind: 'adi_disconnect', provider });
    await this.loadSetup();
  }

  chooseAgent(agent: string | null) { this.set({ agent }); }

  /** Messages that ADI has saved. A question that got no answer is not. */
  private saved(messages: readonly AdiMessage[]) {
    return messages.filter(m => m.role === 'assistant' && m.text !== '').length * 2;
  }

  async ask(question: Question) {
    if (this.current.running) return;
    await this.send(question, null);
  }

  /** Asks the last question again in place of its answer. */
  async retry() {
    if (this.current.running || !this.last) return;
    const { question, keep } = this.last;
    const index = this.current.messages.findLastIndex(m => m.role === 'user');
    this.set({ messages: this.current.messages.slice(0, index) });
    await this.send(question, keep);
  }

  get canRetry() { return this.last !== null; }

  private async send(question: Question, keep: number | null) {
    const epoch = this.epoch;
    this.last = { question, keep: keep ?? this.saved(this.current.messages) };
    this.add({ role: 'user', text: question.prompt, status: 'done', attached: question.attachments.map(a => a.label) });
    this.add({ role: 'assistant', text: '', status: 'writing', edits: question.edits });
    this.turn = 'starting';
    this.early = [];
    this.set({ running: true });
    try {
      const value = await this.rpc({
        kind: 'adi_ask',
        request: { prompt: question.prompt, chat: this.current.chatId, agent: this.current.agent, attachments: [...question.attachments], keep_messages: keep },
      });
      if (epoch !== this.epoch || value.kind !== 'adi_asked') return;
      this.turn = value.turn_id;
      // The whole answer can arrive before this reply does.
      for (const [id, event] of this.early.splice(0)) this.handle(id, event);
    } catch (error) {
      if (epoch !== this.epoch) return;
      this.patchLast(() => ({ status: 'failed', error: { code: 'studio', message: text(error) } }));
      this.endTurn();
    }
  }

  handle(turnId: string, event: AdiTurnEvent) {
    // An answer from the folder that was open before can still be arriving.
    if (this.turn === 'starting') { this.early.push([turnId, event]); return; }
    if (this.turn !== turnId) return;
    if (event.type === 'delta') {
      this.pending += event.text;
      this.flushTimer ??= setTimeout(() => this.flush(), FLUSH_MS);
      return;
    }
    this.flush();
    switch (event.type) {
      case 'started':
        this.set({ chatId: event.session, title: event.title });
        this.patchLast(() => ({ shortened: event.shortened }));
        return;
      case 'done':
        this.patchLast(() => ({ text: event.text, status: 'done', model: event.model, tokens: event.completion_tokens, cutOff: event.cut_off }));
        break;
      case 'error':
        this.patchLast(() => ({ status: 'failed', error: { code: event.code, message: event.message } }));
        break;
      case 'stopped':
        this.patchLast(() => ({ status: 'stopped' }));
        break;
    }
    // ADI saves a chat with its first answer. Without one there is nothing to go on with.
    if (this.saved(this.current.messages) === 0) this.set({ chatId: null });
    this.endTurn();
    void this.loadChats();
  }

  private flush() {
    if (this.flushTimer) clearTimeout(this.flushTimer);
    this.flushTimer = null;
    if (!this.pending) return;
    const added = this.pending;
    this.pending = '';
    this.patchLast(message => ({ text: message.text + added }));
  }

  private endTurn() {
    if (this.flushTimer) clearTimeout(this.flushTimer);
    this.flushTimer = null;
    this.pending = '';
    this.turn = null;
    this.set({ running: false });
    for (const done of this.finished.splice(0)) done();
  }

  /** Resolves once the answer, or the tool, has really ended. */
  async stop() {
    if (!this.current.running) return;
    const ended = new Promise<void>(resolve => this.finished.push(resolve));
    await this.rpc({ kind: 'adi_stop' });
    await ended;
  }

  async newChat() {
    await this.stop();
    this.last = null;
    this.set({ chatId: null, title: EMPTY.title, messages: [] });
  }

  async loadChats() {
    const epoch = this.epoch;
    try {
      const value = await this.rpc({ kind: 'adi_chats' });
      if (epoch === this.epoch && value.kind === 'adi_chats') this.set({ chats: value.chats });
    } catch { /* The list is a convenience; the chat works without it. */ }
  }

  async openChat(id: string) {
    await this.stop();
    const epoch = this.epoch;
    const value = await this.rpc({ kind: 'adi_chat', id });
    if (epoch !== this.epoch || value.kind !== 'adi_chat') return;
    const { chat } = value;
    this.last = null;
    this.set({
      chatId: chat.id, title: chat.title, agent: chat.agent,
      messages: chat.messages.map(m => ({ id: this.nextId++, role: m.role === 'user' ? 'user' : 'assistant', text: m.content, status: 'done' })),
    });
  }

  async deleteChat(id: string) {
    if (id === this.current.chatId) await this.newChat();
    await this.rpc({ kind: 'adi_delete_chat', id });
    await this.loadChats();
  }

  /** Runs a tool that needs no model and shows its answer in the chat. */
  async runTool(label: string, kind: string, options: { file?: string | null; subcommand?: string; stage?: string } = {}) {
    if (this.current.running) return;
    const epoch = this.epoch;
    this.add({ role: 'tool', text: '', status: 'writing', label });
    this.set({ running: true });
    try {
      const value = await this.rpc({
        kind: 'adi_run',
        request: { kind, file_path: options.file ?? null, subcommand: options.subcommand ?? null, stage: options.stage ?? null },
      });
      if (epoch !== this.epoch || value.kind !== 'adi_output') return;
      const { result } = value;
      this.patchLast(() => ({ text: result.output || 'Nothing to report.', status: 'done', label: result.command }));
    } catch (error) {
      if (epoch !== this.epoch) return;
      const message = text(error);
      this.patchLast(() => message === 'Stopped.' ? { status: 'stopped' } : { status: 'failed', error: { code: 'studio', message } });
    }
    this.endTurn();
  }

  toMarkdown() {
    return this.current.messages.filter(m => m.text)
      .map(m => `## ${m.role === 'user' ? 'Question' : m.role === 'tool' ? m.label : 'ADI'}\n\n${m.text}\n`).join('\n');
  }
}
