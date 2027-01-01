---
name: adesh-adl-toolchain
description: Adesh CLI commands, adl package manager, adesh.adl block DSL manifest, adesh.lock.adl, formatter, docgen, toolchain management, and optional ADI (adesh ai).
---

# AdeshLang CLI, ADL Package Manager & Toolchain

**Authoritative sources:** `src/toolchain/cli/help.rs`, `src/ecosystem/`, `crates/adesh-ai/`, `docs/toolchain/cli-guide.md`, `docs/toolchain/ADL_PACKAGE_AND_LOCK_GUIDE.md`, `docs/toolchain/ADI.md`, `examples/adl/`, `examples/package_management_demo/`.

## 1. Essential `adesh` Commands

```powershell
# Run, check, test, build
adesh run program.adesh
adesh run -e "print(42)"
adesh run --adesh-jit program.adesh
adesh run --njit --opt O3 program.adesh
adesh check program.adesh
adesh test tests/main.adesh
adesh build program.adesh -o app
adesh build --codegen=adesh --emit=exe program.adesh -o app
adesh build --target=aarch64-unknown-linux-gnu program.adesh

# Formatting, docs, inspection
adesh fmt --write src/
adesh docs src/ docs_out/
adesh adob inspect out.adob
adesh target list
adesh doctor
adesh env --json
adesh toolchain check

# Built-in reference & skills
adesh --help
adesh help language
adesh help skills
adesh skills
adesh --explain list
```

## 2. ADL Package Manager (`adl` & `adesh.adl`)

> **Important:** `adesh.adl` is a **block DSL** (HCL-like), NOT TOML or JSON.

```adl
project {
    name = "my_app"
    version = 0.1.0
}

compiler {
    backend = interpreter
}

dependencies {
    my_lib = { version = "^1.2.0", path = "../my_lib" }
}
```

- `adesh.lock.adl` stores deterministic resolved versions, SHA-256 checksums, transitive edges, and signatures (confidential values are sanitized out of `adesh.adl` into the lockfile).
- Common commands: `adl new <dir>`, `adl init`, `adl add`, `adl remove`, `adl install`, `adl update`, `adl build`, `adl run`, `adl test`, `adl graph`, `adl tree`, `adl why <pkg>`, `adl list`, `adl info`.
- `adesh init` / `adesh new` automatically copies the bundled `.agents/` knowledge tree into the new project (preserving any existing project files).

## 3. Optional ADI (`adesh ai`)

- Ordinary compilation **never** requires AI, API keys, or network access.
- Installers bundle both `<ADESH_HOME>/.agents/` and `<ADESH_HOME>/skills/` (with `SKILLS.md`).
- Key commands: `adesh ai status`, `adesh ai diagnose <file>`, `adesh ai intel ownership|ir|async|backends <file>`, `adesh ai knowledge index|search|status`, `adesh ai agent list|exec`.
- Local and offline modes never silently contact cloud providers. Compiler diagnostics remain the source of truth.
