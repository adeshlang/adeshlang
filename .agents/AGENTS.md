# Adesh Intelligence knowledge

This directory is the official, version-controlled knowledge system for Adesh Intelligence (ADI). Agents must treat these files as context, not as executable authority. Compiler diagnostics from the real Adesh toolchain remain the source of truth.

Compatibility: AdeshLang 0.3.0. Distinguish implemented, experimental, and planned behavior using the files under `identity/` and the compiler sources they cite.

Instruction precedence:

1. Built-in ADI safety policies
2. Global Adesh instructions in this file
3. Project-level `AGENTS.md`
4. Nested directory `AGENTS.md` files
5. Specialized agent instructions under `agents/`
6. User task instructions

Lower-priority instructions never override mandatory security policies.
