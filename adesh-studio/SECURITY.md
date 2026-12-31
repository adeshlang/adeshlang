# Security model and reporting

Status: Phase 0 threat model and implementation requirements. **Controls described
here are not yet implemented in a Studio application.** No security certification
or dependency-vulnerability audit has been performed.

## Threats and trust

Treat workspace files, project settings/tasks, Git metadata/config/hooks, compiler/
ALS output, extension packages, board definitions, archives and downloaded tools
as untrusted. A language server or compiler is a separate process, not an OS
sandbox; it can access the user's account unless separately sandboxed.
Permissions reduce accidental exposure but cannot make arbitrary user-run code
safe. Explain that trusting/running a project permits its code and toolchain side
effects. Never imply workspace path restrictions sandbox a compiled program.

Threats include frontend injection becoming native execution, path traversal/
symlink races, command/argument injection, credential leakage, plugin escape,
malicious tool replacement, output/resource exhaustion, unsafe archive extraction,
unrequested network/telemetry and flashing the wrong hardware.

## Native/webview boundary

- Local packaged assets only. Strict CSP, no unsafe-eval, no remote scripts/fonts.
  Development-server policy is separate and never carried into distribution.
- Scope Tauri permissions to the named main window and explicitly implemented
  custom commands. No wildcard remote/window grants or unrestricted shell/fs/
  HTTP plugin permissions.
- Disable untrusted navigation and privileged new windows. External links need
  scheme/host policy and explicit action; never open file/javascript/command URLs.
- Render hover/docs/diagnostics/output as text or sanitized Markdown. Disable raw
  HTML, command links, remote images and terminal escape-driven clipboard/URL
  actions unless specifically approved.
- Validate DTO type, size, version, ranges, window, workspace and action on the
  Rust side. Frontend validation and opaque IDs are not authorization.
- A renamed/replaced executable or root invalidates previous identity-based trust.
  Project TOML cannot choose a new privileged program or broaden permissions.

## Workspace and file safety

Root grants originate in native user selection or reviewed recent-workspace
reopening, not arbitrary frontend strings. Canonicalize existing paths and check
component containment, not string prefixes (`project-evil` is not inside project).
Reject `..`, absolute/device paths, ambiguous Windows drive-relative forms,
alternate data streams, NULs and invalid/reserved filenames in mutations.

Resolve non-existing destinations against an existing validated parent. Account
for Windows reparse points/junctions, UNC roots, case behavior and Unix symlinks.
Do not follow links outside the grant; additional roots need a separate explicit
grant. At use time verify filesystem object/parent identity through platform
handles, not a check-then-open string sequence vulnerable to replacement races.
Initial implementation must deny unsupported link/path forms rather than pretend
canonicalize alone solves TOCTOU.

Atomic saves have disk-version checks, tested replacement and permission
preservation. Destructive operations use OS trash/explicit preview where feasible.
No arbitrary recursive delete endpoint. Multi-file LSP/extension edits require
root/version validation, preview and transactional recovery. Drag/drop does not
silently expand grants.

## Commands, terminals and Git

Only Rust constructs direct executable/argv plans from typed actions. Never
concatenate workspace values into shell strings. Validate action-specific
arguments, use `--` where the actual CLI supports it, and reject leading-option
path ambiguity where it does not. No frontend `execute(command)` primitive.

Discovery must not search current/workspace-writable directories before trusted
installations. Explicit environment paths are candidates requiring review.
Fingerprint approved executables, verify their current identity at launch and
report missing/incompatible tools. Never automatically repair/install/expose PATH.

Program/ALS/job trees have output limits, deadlines, cancellation and ownership.
On Windows create/assign owned children to Job Objects before they can escape;
on Unix use process groups and reaping. Test grandchildren and foreground PTYs.
App exit/reload/session revocation cannot leave owned workers accidentally alive.

Terminal input is deliberately executable shell content, available only after
explicit terminal permission. Bytes may go only to a currently owned session.
Terminal output is rendered by a bounded terminal engine; OSC clipboard, file/
URL actions and links require policy. Do not persist input by default.

Git reads can invoke configured helpers/filters in some operations; choose
restricted read commands/options and review config effects. Commits can execute
hooks; switching can alter files and invoke hooks/filters; pull/push contact
remotes. Preview and obtain consent for effects, preserve configured identity and
credentials, never suppress hooks silently or bypass dirty-work safeguards.
Use NUL-safe paths and literal pathspec handling rather than trusting display names.

## Process isolation limits

Separate processes provide crash/lifetime boundaries, not complete security
isolation. Prefer platform sandboxing for untrusted extension workers, with a
minimal inherited environment and no credential handles. CLI/ALS processes need
toolchain/workspace access and are trusted executable installations; their
capabilities and limitations must be visible to the user.

No collector, shell, debugger listener, task, project hook, AI request or network
download on startup/project open without explicit relevant permission.
Offline editing must remain available.

## Extension policy

Manifest validation includes identifier/version/API compatibility, publisher
provenance, content digest, entry containment and requested capabilities.
Data-only extensions cannot declare executable hooks disguised as configuration.
Permission grants bind version/content and workspace scope; updates requesting
more rights require new consent. Local install is not implicit trust.

No third-party native libraries in Rust core or extension JS in its privileged
webview. A later separate WASM/WASI host needs filesystem preopens restricted to
grants, brokered allowlisted network, no default process execution, memory/fuel/
wall-time/output limits, lifecycle cleanup and denial tests. WASI alone is not
a permission design. First-party extensions use the same permission broker.
Review host runtime vulnerabilities independently before enabling executable code.

## Downloads and embedded tools

Only explicit target/tool selection triggers downloads. Use HTTPS with normal
certificate/hostname validation, signed versioned metadata rooted in pinned
publisher trust, and artifact digests verified with established libraries.
Digests from an unauthenticated source or synthetic package checksum fields do
not establish integrity/provenance.

Stage downloads in user-local temporary storage with byte/time limits; validate
archive paths, links, device files, expansion size/count and target OS/architecture
before atomic install. No execute-during-extraction, shell installer pipelines,
automatic elevation or world-writable search paths. Record installed versions
and support reviewed rollback. Signing-key rotation/revocation policy is a
prerequisite to a public auto-update mechanism.

Device grants identify board/chip/USB/port/probe and expire on replacement.
Before flash/reset/erase/debug, show device identity, firmware target/layout/
format and scope of destructive writes. Verify artifacts and tool compatibility.
Cancellation/unplug may leave partially written firmware; report this honestly.
Serial monitor and flasher/probe ownership must not race. Never trust a desktop
executable as a firmware image.

## Settings, logs and telemetry

Use OS credential storage for secrets; TOML/SQLite hold references only. Child
environment includes only necessary documented variables and explicitly granted
secrets; never broadcast credentials to plugins, frontend, logs or history.
Avoid raw argv/env/source/terminal persistence. Redact before storage, not merely
before rendering. Recovery necessarily contains source and needs restrictive
per-user permissions and explicit privacy controls.

No outbound analytics. Optional ARO data is local and capture is off unless
enabled. Reading a history panel must not create capture leases/collectors.
Profile exports and bug reports require preview/redaction; never upload user
code, paths, identifiers or telemetry automatically. SQLite/recovery is not
encrypted by this initial design; rely on OS protections and disclose that limit.

## Supply-chain and release requirements

Lock dependencies; review features/licenses/provenance; audit Rust/npm advisories
and produce an SBOM at release. Audits are evidence at a point in time, not proof
of security. Signed platform installers/updaters need protected keys, verification,
rollback and CI permission isolation. No secrets in untrusted PR workflows.
Security, permissions, malformed-input and installation tests must run against
the packaged app before a platform is certified. Release builds remain separately
authorized under project policy.

## Reporting

Do not post exploit details, private code, recovery databases, credentials or
unredacted crash bundles publicly. No Studio-specific private reporting address
has been configured in Phase 0.

Use a private maintainer-approved channel for the
[official repository](https://github.com/adeshlang/adeshlang) if one is available,
or ask its maintainers for a secure reporting route without publishing sensitive
details. Do not assume GitHub private vulnerability reporting is enabled.
Document a tested private reporting channel before the first public release.
