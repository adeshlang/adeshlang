import { get } from 'svelte/store';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import type { Action } from '../ipc/generated/Action';
import type { AdiAskRequest } from '../ipc/generated/AdiAskRequest';
import type { AdiTurnEvent } from '../ipc/generated/AdiTurnEvent';
import type { Value } from '../ipc/generated/Value';
import { AdiChat, explainFailure } from './chat';
import { ADI_TASKS, parseAdiSegments, shownQuestion, taskQuestion } from './blocks';
import { diffLines } from './lineDiff';
import { isLocalAddress } from './providers';

const done = (text: string): AdiTurnEvent => ({ type: 'done', text, provider: 'ollama', model: 'coder', prompt_tokens: 5, completion_tokens: 2, cut_off: false });
const started = (session = 'chat-1'): AdiTurnEvent => ({ type: 'started', session, title: 'First question', shortened: [] });

function fixture() {
  const calls: Action[] = [];
  const control = { ask: null as (() => Promise<Value>) | null, stop: null as (() => void) | null, turns: 0 };
  const chat = new AdiChat(async action => {
    calls.push(action);
    if (action.kind === 'adi_ask') return control.ask ? control.ask() : { kind: 'adi_asked', turn_id: `t${++control.turns}` };
    if (action.kind === 'adi_stop') { control.stop?.(); return { kind: 'done' }; }
    if (action.kind === 'adi_chats') return { kind: 'adi_chats', chats: [] };
    if (action.kind === 'adi_chat') return { kind: 'adi_chat', chat: { id: action.id, title: 'Old', agent: 'syntax', messages: [{ role: 'user', content: 'Q' }, { role: 'assistant', content: 'A' }] } };
    return { kind: 'done' };
  });
  const asks = () => calls.filter((c): c is Extract<Action, { kind: 'adi_ask' }> => c.kind === 'adi_ask').map(c => c.request as AdiAskRequest);
  return { chat, calls, control, asks, view: () => get(chat.state) };
}

describe('AdiChat', () => {
  beforeEach(() => { vi.useFakeTimers(); return () => vi.useRealTimers(); });

  it('streams an answer and continues the same chat', async () => {
    const { chat, asks, view } = fixture();
    await chat.ask({ prompt: 'One', attachments: [{ label: 'main.adesh', text: 'x' }] });
    chat.handle('t1', started());
    chat.handle('t1', { type: 'delta', text: 'Hel' });
    chat.handle('t1', { type: 'delta', text: 'lo' });
    vi.advanceTimersByTime(50);
    expect(view().messages[1]).toMatchObject({ text: 'Hello', status: 'writing' });
    expect(view().running).toBe(true);
    await chat.ask({ prompt: 'ignored while running', attachments: [] });
    chat.handle('t1', done('Hello!'));
    expect(view().messages[1]).toMatchObject({ text: 'Hello!', status: 'done', model: 'coder', tokens: 2 });
    await chat.ask({ prompt: 'Two', attachments: [] });
    expect(asks().map(a => [a.prompt, a.chat])).toEqual([['One', null], ['Two', 'chat-1']]);
  });

  it('accepts an answer that arrives before Studio names the turn', async () => {
    const { chat, control, view } = fixture();
    control.ask = async () => {
      chat.handle('early', started());
      chat.handle('early', done('Fast'));
      return { kind: 'adi_asked', turn_id: 'early' };
    };
    await chat.ask({ prompt: 'One', attachments: [] });
    expect(view()).toMatchObject({ running: false, chatId: 'chat-1' });
    control.ask = null;
    await chat.ask({ prompt: 'Two', attachments: [] });
    chat.handle('early', { type: 'delta', text: 'late' });
    vi.advanceTimersByTime(50);
    expect(view().messages.at(-1)!.text).toBe('');
  });

  it('ignores an answer from the folder that was open before', async () => {
    const { chat, control, view } = fixture();
    control.ask = async () => {
      chat.handle('old', { type: 'delta', text: 'from before' });
      chat.handle('new', started());
      chat.handle('old', done('from before'));
      return { kind: 'adi_asked', turn_id: 'new' };
    };
    await chat.ask({ prompt: 'One', attachments: [] });
    vi.advanceTimersByTime(50);
    expect(view().running).toBe(true);
    expect(view().messages.at(-1)).toMatchObject({ text: '', status: 'writing' });
  });

  it('keeps what was written when stopped, and waits for the real end', async () => {
    const { chat, control, view } = fixture();
    await chat.ask({ prompt: 'One', attachments: [] });
    chat.handle('t1', started());
    chat.handle('t1', { type: 'delta', text: 'Part' });
    let ended = false;
    const stopping = chat.stop().then(() => { ended = true; });
    await Promise.resolve();
    expect(ended).toBe(false);
    control.stop = null;
    chat.handle('t1', { type: 'stopped' });
    await stopping;
    expect(view().messages[1]).toMatchObject({ text: 'Part', status: 'stopped' });
    expect(view().chatId).toBe('chat-1');
  });

  it('asks again in place of the last answer', async () => {
    const { chat, asks, view } = fixture();
    await chat.ask({ prompt: 'One', attachments: [] });
    chat.handle('t1', started()); chat.handle('t1', done('A'));
    await chat.ask({ prompt: 'Two', attachments: [] });
    chat.handle('t2', { type: 'error', code: 'rate_limited', message: 'slow down' });
    await chat.retry();
    chat.handle('t3', done('B'));
    await chat.retry();
    chat.handle('t4', done('C'));
    expect(asks().map(a => a.keep_messages)).toEqual([null, null, 2, 2]);
    expect(view().messages.map(m => m.text)).toEqual(['One', 'A', 'Two', 'C']);
  });

  it('does not continue a chat that was never saved', async () => {
    const { chat, asks, view } = fixture();
    await chat.ask({ prompt: 'One', attachments: [] });
    chat.handle('t1', started());
    chat.handle('t1', { type: 'error', code: 'auth', message: 'no' });
    expect(view().messages[1].error?.code).toBe('auth');
    await chat.retry();
    expect(asks()[1]).toMatchObject({ chat: null, keep_messages: 0 });
  });

  it('opens a saved chat, and forgets everything with the folder', async () => {
    const { chat, asks, view } = fixture();
    await chat.openChat('old');
    expect(view()).toMatchObject({ chatId: 'old', agent: 'syntax' });
    await chat.ask({ prompt: 'More', attachments: [] });
    expect(asks()[0].chat).toBe('old');
    chat.reset(null);
    chat.handle('t1', done('too late'));
    expect(view()).toMatchObject({ messages: [], running: false, chatId: null });
  });

  it('shows a refusal by Studio as a failed answer', async () => {
    const { chat, control, view } = fixture();
    control.ask = async () => { throw new Error('Trust this folder first.'); };
    await chat.ask({ prompt: 'One', attachments: [] });
    expect(view()).toMatchObject({ running: false });
    expect(explainFailure(view().messages[1].error!)).toBe('Trust this folder first.');
  });
});

describe('answers', () => {
  it('shows a block as code while it is still being written', () => {
    expect(parseAdiSegments('See:\n```adesh\nlet x')).toEqual([{ kind: 'text', content: 'See:' }, { kind: 'code', lang: 'adesh', content: 'let x' }]);
  });

  it('keeps inner fences and removes the indent of a list', () => {
    expect(parseAdiSegments('1. Do\n   ```sh\n   a\n     b\n   ```\n````md\n```\nx\n```\n````').slice(1)).toEqual([
      { kind: 'code', lang: 'sh', content: 'a\n  b' }, { kind: 'code', lang: 'md', content: '```\nx\n```' }]);
  });

  it('names a built-in request and leaves others alone', () => {
    expect(taskQuestion('fix', 'a.adesh')).toContain(ADI_TASKS.fix.prompt);
    expect(shownQuestion(taskQuestion('fix', 'a.adesh', 'Keep the names.'))).toBe('Fix a.adesh.\n\nKeep the names.');
    expect(shownQuestion('Why?')).toBe('Why?');
  });

  it('asks for whole files only where they can be applied', () => {
    for (const task of Object.values(ADI_TASKS)) expect(task.prompt.includes('complete new file')).toBe(task.editsFile);
  });
});

it('finds the changed lines', () => {
  const diff = diffLines('a\nb\nc\nd', 'a\nB\nc\nd\ne');
  expect(diff.map(l => `${l.kind} ${l.text}`)).toEqual(['same a', 'del b', 'add B', 'same c', 'same d', 'add e']);
  expect(diffLines('same', 'same').every(l => l.kind === 'same')).toBe(true);
});

it('knows local addresses from remote ones that only look local', () => {
  expect(['http://localhost:11434', 'http://127.0.0.1/v1', 'http://[::1]:80'].every(isLocalAddress)).toBe(true);
  expect(['http://localhost.evil.com', 'https://api.openai.com', 'http://127.0.0.1.evil.com'].some(isLocalAddress)).toBe(false);
});
