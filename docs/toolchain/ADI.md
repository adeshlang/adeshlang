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
| `~/.adesh/` | User ADI config, credentials, memory, RAG index, code index, sessions, checkpoints |

`ADESH_HOME` (or the legacy `ADESHLANG_HOME` alias) tells ADI where the installed knowledge tree lives. A source checkout also indexes the repository `.agents/` and `docs/` trees. `ADESH_AI_HOME` overrides the user ADI home.

Release scripts copy `.agents/` independently of the optional GGUF model:

- `scripts/release/package_unix.sh`
- `scripts/release/build_windows_dist.ps1`
- Windows Inno / MSI, Linux tarball / deb / rpm, macOS pkg / dmg installers

## Architecture

ADI is a separate crate (`crates/adesh-ai`). The `adesh` binary implements `CompilerHost` in `src/cli/adi.rs` and loads ADI only for `adesh ai`.

| Layer | Modules | Role |
|---|---|---|
| CLI | `cli.rs` | Command dispatch |
| Runtime | `runtime.rs`, `routing.rs`, `providers/` | Provider fallback, retries, streaming, usage |
| Context | `context.rs`, `rag.rs`, `sessions.rs` | Budgeted assembly, summarization, prior sessions |
| Code intelligence | `codeindex.rs` | Incremental symbol, import, and call index |
| Compiler intelligence | `intel.rs`, `compiler.rs` | Diagnostics, ownership notes, AST/HIR/MIR |
| Agents | `agents.rs`, `agent_loop.rs`, `agent_runtime.rs`, `orchestrator.rs`, `tools.rs` | State machine, budgets, allowlisted tools, checkpoints, delegation |
| Protocols | `mcp.rs`, `a2a.rs` | MCP client/server and A2A 1.0 task delegation |
| Changes | `changes.rs` | Preview, approve, apply, and rollback of multi-file proposals |
| Workflow | `workflow.rs` | Requirement analysis through final report, with skipped-stage reasons |
| Safety | `fs_sandbox.rs`, `permissions.rs`, `guardrails.rs`, `redact.rs` | Workspace confinement, approvals, secret redaction |
| Reliability | `reliability.rs`, `logging.rs`, `schema.rs` | Retries, rate limits, health, structured logs, SQLite versioning |

## Setup

```bash
adesh ai setup --provider ollama --base-url http://localhost:11434 --model llama3
adesh ai setup --provider openai --api-key-env OPENAI_API_KEY --model gpt-4.1
adesh ai setup --provider anthropic --api-key-env ANTHROPIC_API_KEY --model claude-sonnet-4-5
adesh ai setup --provider gemini --api-key-env GEMINI_API_KEY --model gemini-2.0-flash
adesh ai setup --provider local --type openai-compatible --base-url http://localhost:1234/v1 --model local-model
```

Configuration is stored in `~/.adesh/config/ai.toml`. API keys may come from environment variables or `~/.adesh/credentials/` (mode 0600 on Unix). Keys are never printed.

Optional budget fields:

```toml
[budgets]
max_iterations = 8
timeout_ms = 60000
context_chars = 24000
requests_per_minute = 60
# max_cost_usd = 1.0

[models.gpt]
provider = "openai"
model = "gpt-4.1"
# input_price_per_mtok = 0.0
# output_price_per_mtok = 0.0
```

Cost estimates appear only when a provider reports token usage and prices are configured. ADI does not invent prices.

## Everyday use

```bash
adesh ai status
adesh ai current
adesh ai mode coding
adesh ai chat
adesh ai generate "write a function that adds two integers"
adesh ai diagnose broken.adesh
adesh ai intel explain broken.adesh
adesh ai intel ownership broken.adesh
adesh ai intel ir examples/01_Basics/main.adesh mir
adesh ai intel ir examples/01_Basics/main.adesh lir
adesh ai intel ir examples/01_Basics/main.adesh ssa
adesh ai intel ir examples/01_Basics/main.adesh regalloc
adesh ai intel trace examples/01_Basics/main.adesh
adesh ai mcp inspect
adesh ai a2a card
adesh ai dashboard
adesh ai change list
adesh ai explain examples/01_Basics/main.adesh
adesh ai fix broken.adesh
adesh ai index update
adesh ai index search pyramid
adesh ai agent run debugger "explain the last compiler error"
adesh ai agent exec debugger "check main.adesh"
adesh ai agent create ./my-agent.json
adesh ai knowledge index
adesh ai memory show
adesh ai sessions resume <session-id>
adesh ai workflow resume
adesh ai bench
```

`fix` prints a patch and re-checks the proposed source with the compiler. Writing the file requires `--apply --yes`. `diagnose` and intel commands read files only inside the authorized workspace.

## Editors

Adesh Studio has ADI built in. Another editor can use `adesh ai editor`, which reads one JSON request from standard input and writes JSON, so that prompts and keys are never visible in the process list.

| Command | Request | Answer |
|---|---|---|
| `adesh ai editor state` | none | Providers, models and agents, and where each key comes from |
| `adesh ai editor connect` | `provider`, and optionally `base_url`, `model`, `api_key`, `api_key_env` | `models`, or `error` |
| `adesh ai editor turn` | `prompt`, and optionally `session`, `agent`, `model`, `instructions`, `attachments` (`label`, `text`), `keep_messages` | One JSON object a line: started, text as it arrives, then done or an error |
| `adesh ai editor sessions` | none | The chats of this project |
| `adesh ai editor session <id>` | none | The messages of one chat |

Run it from the project folder. `keep_messages` drops the later messages of the chat first, to ask an earlier question again.

## Agents

Built-in agents share one execution protocol and the same sandboxed tools:

- research, coding, architect / architecture
- debugger / debugging
- testing, documentation, security
- syntax, compiler, memory-safety, async, performance, project
- reviewer, manager

`adesh ai agent run` is a single completion. `adesh ai agent exec` runs the bounded tool loop, writes a checkpoint, and can resume or cancel that checkpoint. Mutation tools stay blocked in the loop. File writes require the approved CLI apply path.

## Engineering workflow

```bash
adesh ai workflow run engineer "inspect the project"
adesh ai workflow run engineer "inspect the project" --yes
```

Without `--yes`, ADI prints a plan and inspected symbols, then stops. With `--yes`, the coding agent may inspect files and compiler diagnostics. The workflow does not write repository files on its own. Compiler diagnostics remain the default gate.

## Context, index, and RAG

- Conversation history is compacted to the configured token budget, using the active model `context_window` when it is set. Dropped turns are summarized.
- Relevant earlier sessions can be retrieved by keyword overlap.
- `adesh ai index update` builds an incremental SQLite symbol index over `.adesh` and `.rs` files.
- `adesh ai knowledge index` / `rag` keep the hybrid retrieval index. Retrieved text is wrapped as untrusted context.

## MCP and A2A

MCP provides tools, resources, and prompts. A2A provides agent discovery and task delegation. They are separate protocols.

```bash
adesh ai mcp list
adesh ai mcp add local-fs --command some-mcp-server
adesh ai mcp start
adesh ai mcp start --http 127.0.0.1:8765
adesh ai mcp tools
adesh ai mcp inspect
adesh ai a2a card
adesh ai a2a serve --bind 127.0.0.1:8766
adesh ai a2a discover http://127.0.0.1:8766
```

The MCP server implements dual-era negotiation: `server/discover` for 2026-07-28 and `initialize` for 2025-11-25. Tool, resource, and prompt methods stay unavailable until discovery succeeds or the client sends `notifications/initialized`. The A2A server publishes `/.well-known/agent-card.json` and accepts `SendMessage`, `GetTask`, and `CancelTask`, plus the 0.3 method names. When ADI is configured, an A2A task without a workspace `.adesh` path enters the research agent runtime.

## Security model

- Filesystem tools are confined to the project workspace.
- Path traversal, sensitive names (`.env`, keys, credentials), and symlink escapes are rejected.
- Retrieved documents, comments, and model output are untrusted. Prompt-injection markers are tagged, not granted extra permissions.
- Mutating operations require approval (`--yes` in non-interactive sessions).
- Destructive tools are blocked in the agent loop.
- Logs and memory redact secrets.
- Shell execution is not an ADI tool.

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

Provider calls use configured timeouts, bounded retries for timeouts / rate limits / HTTP failures, and a per-runtime request rate limit. `adesh ai providers test` records health.

## Knowledge and memory

`adesh new`, `adesh init`, `adl new`, and `adl init` copy the bundled `.agents/` tree into the new project. Existing files are left unchanged. Other AI tools can read those notes directly; the copy does not initialize ADI.

`.agents/` contains verified language and compiler notes. Instruction precedence:

1. Built-in ADI safety policies
2. Bundled `<ADESH_HOME>/.agents/AGENTS.md`
3. Project `.agents/AGENTS.md` and `AGENTS.md`
4. Nested `AGENTS.md` files
5. Specialized agent files under `agents/`
6. User task instructions

Compiler diagnostics from the real toolchain are the source of truth for validity.

## Troubleshooting

| Symptom | What to check |
|---|---|
| `ADI is not configured` | `adesh ai setup --provider ...` |
| `offline` / `local mode` | `adesh ai mode` and provider `local` flags |
| `outside the authorized workspace` | Run from the project root; do not pass `..` paths |
| `approval required` | Re-run with `--yes` after reviewing the plan or patch |
| Empty index | `adesh ai index update` |
| Missing agent instructions | `adesh ai knowledge verify` and `ADESH_HOME` |
| Cost shows unconfigured | Set `input_price_per_mtok` only if you want estimates |

## Legacy commands

`adesh ai download`, `update`, `train`, and `evaluate` still target the bundled GGUF / Python model workflow. They are separate from multi-provider ADI configuration.

## Limitations

- Live cloud calls require the operator's credentials and network.
- CI uses mock HTTP servers and does not call paid APIs.
- Cost reporting does not invent prices when a provider does not expose them.
- Custom third-party plugins are not loaded.
- OS keyring storage is not used; credentials stay in environment variables or the credentials directory.
- Custom agents are local JSON specs under `~/.adesh/agents/` and cannot override built-in agent ids.
- CompilerHost inspects AST, HIR, MIR, LIR, VIR SSA, CFG/dominators, native Machine IR, the O2 optimization pipeline, register allocation, and linking from the current compiler. Linking reports object and linker facts and does not execute the produced binary. Runtime execution is reported only when that stage actually runs.
- Backend compatibility notes come from `.agents/runtime/backends.md` and a frontend diagnose pass. ADI does not automatically execute every backend.
- First repository index of a large checkout is slower than incremental updates.
- OpenAI-compatible streaming assembles native `tool_calls` deltas. Other providers still rely on non-streaming tool calls or `TOOL` lines.
- The agent loop does not apply file writes. Operators preview proposals with `adesh ai change` and apply them with `--yes`, or use `fix --apply --yes`.
- MCP and A2A servers bind to localhost only. Mutating MCP tools stay disabled unless the server is started with `--yes`.
- MCP Streamable HTTP accepts POST JSON-RPC and a GET `text/event-stream` session response. Independent client certification is still pending.
- A2A tasks are persisted and cancellation is checked before a result is published. Configured servers run non-file tasks through the research agent. Streaming and push notifications stay unadvertised.
- Memory retrieval can filter by project. `adesh ai memory backup` writes a SQLite backup and keeps the newest five copies. `adesh ai memory retain` deletes expired records.
- MCP stdio clients time out after 30 seconds. Approved test and git tools also have process timeouts.
- Tool arguments must be valid JSON objects that match the registered schema. Malformed arguments are rejected.
- Filesystem writes use unique temporary files, hash checks, and path revalidation. Create and write use separate permissions.
- Live provider, Windows, and macOS verification remain environment-dependent. Debug builds are the validation path; release certification stays pending.
