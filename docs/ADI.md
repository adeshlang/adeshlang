# Adesh Intelligence (ADI)

ADI is the optional, Rust-native AI subsystem of the Adesh toolchain. Every user-facing AI operation lives under `adesh ai`.

## Independence

- Compilation, interpretation, NJIT, AOT, and WASM do not initialize ADI.
- No API key is required for ordinary toolchain use.
- No model is downloaded automatically.
- AI failures cannot change backend execution.

## Setup

```bash
adesh ai setup --provider ollama --base-url http://localhost:11434 --model llama3
adesh ai setup --provider openai --api-key-env OPENAI_API_KEY --model gpt-4.1
adesh ai setup --provider anthropic --api-key-env ANTHROPIC_API_KEY --model claude-sonnet-4-5
adesh ai setup --provider gemini --api-key-env GEMINI_API_KEY --model gemini-2.0-flash
adesh ai setup --provider local --type openai-compatible --base-url http://localhost:1234/v1 --model local-model
```

Configuration is stored in `~/.adesh/config/ai.toml`. API keys may come from environment variables or `~/.adesh/credentials/` (mode 0600 on Unix). Keys are never printed.

## Everyday use

```bash
adesh ai status
adesh ai current
adesh ai mode coding
adesh ai chat
adesh ai generate "write a function that adds two integers"
adesh ai diagnose broken.adesh
adesh ai explain examples/01_Basics/main.adesh
adesh ai fix broken.adesh
adesh ai agent run debugger "explain the last compiler error"
adesh ai memory show
```

`fix` prints a patch and re-checks the proposed source with the compiler. Writing the file requires `--apply --yes`.

## Modes

| Mode | Behavior |
|---|---|
| auto | Use configured defaults and task classification |
| fast | Prefer the fast default model |
| balanced | Prefer the general default |
| reasoning | Prefer the reasoning default |
| coding | Prefer the coding default |
| local | Use only local providers; never fall back to cloud |
| offline | Make no network requests |

## Knowledge and memory

`.agents/` contains verified language and compiler notes. `adesh ai knowledge index` builds a local hybrid index. Persistent memory is inspectable with `adesh ai memory`.

## Legacy commands

`adesh ai download`, `update`, `train`, and `evaluate` still target the bundled GGUF / Python model workflow. They are separate from multi-provider ADI configuration.

## Limitations

- Live cloud calls require the operator's credentials and network.
- CI uses mock HTTP servers and does not call paid APIs.
- Cost reporting does not invent prices when a provider does not expose them.
- Custom third-party plugins are not loaded.
