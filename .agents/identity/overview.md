# AdeshLang Overview

AdeshLang (`v0.3.0`) is a statically-typed, zero-GC, multi-backend programming language with compile-time memory safety, deterministic ownership, and a self-contained native toolchain (`adesh-codegen`, ADOB object format, and `adeshlink`).

Verified entry points:
- Compiler CLI: `adesh` (`src/main.rs`)
- Package/project CLI: `adl` (`src/bin/adl.rs`)
- Library crate: `src/lib.rs`
- Agent skills index: `skills/SKILLS.md` (`adesh skills` / `adesh help skills`)
- Bundled knowledge tree: `.agents/AGENTS.md`

Ordinary compilation never requires AI. ADI is reached only through `adesh ai`.
