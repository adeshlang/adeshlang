<script lang="ts">
  import { explainFailure, type AdiChat } from './chat';
  import { isLocalAddress, PROVIDERS, providerName } from './providers';

  interface Props { chat: AdiChat; ondone?: () => void }
  let { chat, ondone }: Props = $props();
  let view = $derived(chat.state);
  let setup = $derived($view.setup);

  let chosen = $state<string | null>(null);
  let id = $derived(chosen ?? setup?.current_provider ?? 'ollama');
  let choice = $derived(PROVIDERS.find(p => p.id === id) ?? { id, name: id, local: true, needsKey: false, address: '', hint: '' });
  let saved = $derived(setup?.providers.find(p => p.id === id) ?? null);
  let savedModel = $derived(setup?.models.find(m => m.provider === id)?.model ?? '');
  let isCurrent = $derived(setup?.current_provider === id && !!savedModel);

  let address = $state('');
  let apiKey = $state('');
  let keyEnv = $state('');
  let useEnv = $state(false);
  let model = $state('');
  let models = $state<string[] | null>(null);
  let typesModel = $state(false);
  let busy = $state(false);
  let problem = $state<string | null>(null);
  let filled: string | null = null;

  // Start from what is saved, once, so that typing is never overwritten.
  $effect(() => {
    if (!setup || filled === id) return;
    filled = id;
    address = saved?.base_url ?? choice.address ?? '';
    keyEnv = saved?.api_key_env ?? '';
    useEnv = !!saved?.api_key_env && saved.key !== 'saved';
    model = savedModel;
    apiKey = '';
    models = null;
    typesModel = false;
    problem = null;
  });

  let sendsAway = $derived(choice.address === undefined || !isLocalAddress(address));
  let plainHttp = $derived(sendsAway && /^http:/i.test(address.trim()));
  let needsKeyNow = $derived(choice.needsKey && !(saved && (saved.key === 'saved' || saved.key === 'environment')) && !(useEnv ? keyEnv.trim() : apiKey.trim()));

  async function connect(withModel: boolean) {
    if (busy) return;
    busy = true;
    problem = null;
    try {
      const answer = await chat.connect({
        provider: id,
        base_url: choice.address === undefined ? null : address.trim() || null,
        model: withModel ? model.trim() : null,
        api_key: !useEnv && apiKey.trim() ? apiKey.trim() : null,
        api_key_env: useEnv ? keyEnv.trim() || null : null,
      });
      // The key is saved now and has no reason to stay in the window.
      apiKey = '';
      if (answer.error) { problem = explainFailure(answer.error); return; }
      models = answer.models;
      if (withModel) ondone?.();
      else if (models.length && !models.includes(model)) model = models.length === 1 || choice.local ? models[0] : '';
      if (!models.length && choice.local) problem = `${choice.name} is running but has no models. Add one there, then connect again.`;
    } catch (error) {
      problem = error instanceof Error ? error.message : String(error);
    } finally {
      busy = false;
    }
  }

  async function remove() {
    busy = true;
    problem = null;
    try { await chat.disconnect(id); filled = null; models = null; }
    catch (error) { problem = error instanceof Error ? error.message : String(error); }
    finally { busy = false; }
  }
</script>

<div class="adi-setup">
  {#if $view.setupError}<p class="adi-problem" role="alert">{$view.setupError}</p>{/if}
  <div class="adi-providers" role="radiogroup" aria-label="Provider">
    {#each PROVIDERS as provider (provider.id)}
      <button type="button" role="radio" aria-checked={id === provider.id} class={["adi-provider", { active: id === provider.id }]} disabled={busy} onclick={() => { chosen = provider.id; }}>
        <strong>{provider.name}</strong>
        <small>{setup?.current_provider === provider.id && setup.models.some(m => m.provider === provider.id) ? 'In use' : setup?.providers.some(p => p.id === provider.id) ? 'Saved' : provider.local ? 'On this computer' : provider.needsKey ? 'Your API key' : 'Your server'}</small>
      </button>
    {/each}
  </div>
  <p class="adi-hint">{choice.hint}</p>

  {#if choice.address !== undefined}
    <label>Server address<input type="url" bind:value={address} placeholder="http://localhost:8000/v1" spellcheck="false" disabled={busy} /></label>
  {/if}
  {#if choice.needsKey || choice.id === 'openai-compatible'}
    {#if useEnv}
      <label>Environment variable<input type="text" bind:value={keyEnv} placeholder="OPENAI_API_KEY" spellcheck="false" autocomplete="off" disabled={busy} />
        <small>{saved?.key === 'environment' ? 'Studio can read this variable.' : 'Studio reads it when it starts. Apps opened from a menu often do not see variables set in a terminal.'}</small></label>
    {:else}
      <label>API key{choice.needsKey ? '' : ' (if the server asks for one)'}
        <input type="password" bind:value={apiKey} placeholder={saved?.key === 'saved' ? 'A key is saved. Enter a new one to replace it.' : 'Paste your key'} spellcheck="false" autocomplete="off" disabled={busy} />
        <small>Saved in <code>~/.adesh/credentials</code>, readable only by your account.{#if choice.keyPage} Get one at <code>{choice.keyPage}</code>.{/if}</small></label>
    {/if}
    <button type="button" class="adi-link" onclick={() => { useEnv = !useEnv; }}>{useEnv ? 'Enter the key instead' : 'Use an environment variable instead'}</button>
  {/if}

  {#if problem}<p class="adi-problem" role="alert">{problem}</p>{/if}
  {#if plainHttp}<p class="adi-warn">This address is not encrypted. Others on the network could read your key and code.</p>{/if}

  <div class="adi-setup-actions">
    {#if saved}<button type="button" class="subtle-button" disabled={busy} onclick={() => void remove()}>Remove</button>{/if}
    <button type="button" class={models ? 'subtle-button' : 'primary-button'} disabled={busy || needsKeyNow || (choice.address !== undefined && !address.trim())} onclick={() => void connect(false)}>{busy ? 'Connecting…' : models ? 'Reconnect' : saved ? 'Check connection' : 'Connect'}</button>
  </div>

  {#if models || savedModel}
    {#if models?.length && !typesModel}
      <label>Model
        <select bind:value={model} disabled={busy}>
          <option value="" disabled>Choose from {models.length} model{models.length === 1 ? '' : 's'}</option>
          {#if model && !models.includes(model)}<option value={model}>{model} (not offered any more)</option>{/if}
          {#each models as name (name)}<option value={name}>{name}</option>{/each}
        </select>
      </label>
      <button type="button" class="adi-link" onclick={() => { typesModel = true; }}>Type a name instead</button>
    {:else}
      <label>Model<input type="text" bind:value={model} placeholder="Model name" spellcheck="false" disabled={busy} /></label>
    {/if}
    <div class="adi-setup-actions">
      <button type="button" class="primary-button" disabled={busy || !model.trim() || (isCurrent && model.trim() === savedModel)} onclick={() => void connect(true)}>{isCurrent && model.trim() === savedModel ? 'In use' : 'Use this model'}</button>
    </div>
  {/if}

  <p class="adi-hint">{sendsAway
    ? `Your questions, and the code you attach to them, are sent to ${id === 'openai-compatible' ? 'this server' : providerName(id)}. Values that look like passwords or keys are removed first.`
    : 'Everything stays on this computer. In this mode ADI refuses to contact cloud providers.'}</p>
</div>
