# ADI threat model

Untrusted inputs: user prompts, model output, retrieved documents, repository comments, and project `AGENTS.md` files.

Trusted for validity: compiler diagnostics.

Default deny: paths outside the workspace, credential files, and secret-looking memory records. Local/offline modes must not contact cloud providers.
