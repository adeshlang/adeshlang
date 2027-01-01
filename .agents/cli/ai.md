# `adesh ai`

ADI is optional. Ordinary `adesh check`, `adesh run`, and `adesh build` never require an API key, a model download, or network access.

Installer layout:

- `<ADESH_HOME>/.agents/` official knowledge notes
- `<ADESH_HOME>/ai/models/` bundled GGUF model when the distribution includes it
- `~/.adesh/config/ai.toml` ADI provider configuration

Useful commands:

```bash
adesh ai setup --provider ollama --base-url http://localhost:11434 --model llama3
adesh ai status
adesh ai diagnose file.adesh
adesh ai knowledge index
adesh ai agent run debugger "explain the last compiler error"
adesh ai agent create ./my-agent.json
adesh ai sessions resume <session-id>
adesh ai workflow resume
```

See `docs/toolchain/cli-guide.md` and `docs/toolchain/ADI.md`.
