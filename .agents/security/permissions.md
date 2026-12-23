# Permissions

Default ADI policy:

- Read and search inside the workspace: allowed
- Create files: approval configurable
- Modify or delete files: approval required
- Shell execution: approval required
- Access outside the workspace: denied
- System settings: denied

Non-interactive sessions never treat missing approval as permission. Use `--yes` only when the operator explicitly grants the operation.
