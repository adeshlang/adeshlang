export interface ProviderChoice {
  readonly id: string;
  readonly name: string;
  readonly local: boolean;
  readonly needsKey: boolean;
  /** Filled in for servers whose address people change. */
  readonly address?: string;
  readonly keyPage?: string;
  readonly hint: string;
}

/** The ids are the ones `adesh ai` knows. */
export const PROVIDERS: readonly ProviderChoice[] = [
  { id: 'ollama', name: 'Ollama', local: true, needsKey: false, address: 'http://localhost:11434', hint: 'Runs models on this computer. Start Ollama and pull a model first.' },
  { id: 'lmstudio', name: 'LM Studio', local: true, needsKey: false, address: 'http://localhost:1234/v1', hint: 'Runs models on this computer. Start its local server first.' },
  { id: 'llamacpp', name: 'llama.cpp', local: true, needsKey: false, address: 'http://localhost:8080/v1', hint: 'Runs a GGUF model on this computer with llama-server.' },
  { id: 'openai', name: 'OpenAI', local: false, needsKey: true, keyPage: 'platform.openai.com/api-keys', hint: 'Needs an API key from your OpenAI account.' },
  { id: 'anthropic', name: 'Anthropic', local: false, needsKey: true, keyPage: 'console.anthropic.com/settings/keys', hint: 'Needs an API key from your Anthropic account.' },
  { id: 'gemini', name: 'Google Gemini', local: false, needsKey: true, keyPage: 'aistudio.google.com/apikey', hint: 'Needs an API key from Google AI Studio.' },
  { id: 'openai-compatible', name: 'Other server', local: false, needsKey: false, address: '', hint: 'Any server with an OpenAI-style API. Enter its address, usually ending in /v1.' },
];

export const providerName = (id: string) => PROVIDERS.find(p => p.id === id)?.name ?? id;

/** Same rule as `is_local_url` in adesh-ai. */
export function isLocalAddress(address: string) {
  return /^https?:\/\/(localhost|127\.0\.0\.1|\[::1\]|0\.0\.0\.0)(?=[:/]|$)/i.test(address.trim());
}
