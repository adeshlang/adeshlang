# Adesh Intelligence (ADI)

ADI is the optional, Rust-native AI subsystem of the Adesh toolchain. Every user-facing AI operation lives under `adesh ai`.

CLI reference: [Adesh Intelligence in the CLI guide](cli-guide.md#adesh-intelligence-adesh-ai) and `adesh help ai`.

## Independence

- Compilation, interpretation, NJIT, AOT, and WASM do not initialize ADI.
- No API key is required for ordinary toolchain use.
- No model is downloaded automatically.
- AI failures cannot change backend execution.

## Installation layout

Installers and portable archives bundle:

| Path | Role |
|---|---|
| `<ADESH_HOME>/.agents/` | Official ADI knowledge notes |
| `<ADESH_HOME>/ai/models/` | Optional bundled GGUF model |
| `<ADESH_HOME>/ai/deploy/` | Ollama / OpenRouter configs |
| `~/.adesh/` | User ADI config, credentials, memory, RAG index, sessions |

`ADESH_HOME` (or the legacy `ADESHLANG_HOME` alias) tells ADI where the installed knowledge tree lives. A source checkout also indexes the repository `.agents/` and `docs/` trees.

Release scripts copy `.agents/` independently of the optional GGUF model:

- `scripts/release/package_unix.sh`
- `scripts/release/build_windows_dist.ps1`
- Windows Inno / MSI, Linux tarball / deb / rpm, macOS pkg / dmg installers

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
adesh ai agent create ./my-agent.json
adesh ai knowledge index
adesh ai memory show
adesh ai sessions resume <session-id>
adesh ai workflow resume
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

`.agents/` contains verified language and compiler notes. Instruction precedence:

1. Built-in ADI safety policies
2. Bundled `<ADESH_HOME>/.agents/AGENTS.md`
3. Project `.agents/AGENTS.md` and `AGENTS.md`
4. Nested `AGENTS.md` files
5. Specialized agent files under `agents/`
6. User task instructions

`adesh ai knowledge index` builds a local hybrid index. Persistent memory is inspectable with `adesh ai memory`. Retrieved text is treated as untrusted context.

## Legacy commands

`adesh ai download`, `update`, `train`, and `evaluate` still target the bundled GGUF / Python model workflow. They are separate from multi-provider ADI configuration.

## Limitations

- Live cloud calls require the operator's credentials and network.
- CI uses mock HTTP servers and does not call paid APIs.
- Cost reporting does not invent prices when a provider does not expose them.
- Custom third-party plugins are not loaded.
- OS keyring storage is not used; credentials stay in environment variables or the credentials directory.
- Custom agents are local JSON specs under `~/.adesh/agents/` and cannot override built-in agent ids.
