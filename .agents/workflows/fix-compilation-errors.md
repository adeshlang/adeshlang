# Workflow: fix-compilation-errors

1. Run the real compiler (`diagnose`).
2. Retrieve relevant `.agents/` notes.
3. Propose a minimal patch.
4. Recompile the proposed source.
5. Write the file only after `--apply --yes`.

CLI: `adesh ai workflow run fix-compilation-errors <file>`
