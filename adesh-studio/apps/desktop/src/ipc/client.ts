import { Channel, invoke, isTauri } from '@tauri-apps/api/core';
import type { Action } from './generated/Action';
import type { Reply } from './generated/Reply';
import type { StudioEvent } from './generated/StudioEvent';
import type { Value } from './generated/Value';

export type Transport = (action: Action, workspaceId: string | null, events?: (event: StudioEvent) => void) => Promise<Value>;
export const desktopAvailable = isTauri();

export const nativeTransport: Transport = async (payload, workspace_id, onEvent) => {
  if (!desktopAvailable) throw new Error('Open the desktop app to access files and the installed toolchain. Browser previews have no filesystem or process access.');
  const request_id = crypto.randomUUID();
  const channel = new Channel<StudioEvent>();
  channel.onmessage = onEvent ?? (() => {});
  const reply = await invoke<Reply>('studio', {
    request: { protocol_version: 1, request_id, workspace_id, payload },
    events: channel,
  });
  if (reply.protocol_version !== 1 || reply.request_id !== request_id) throw new Error('Studio returned an incompatible response.');
  if (reply.result.status === 'error') throw new Error(reply.result.error.message);
  return reply.result.value;
};
