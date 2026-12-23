# Errors and diagnostics

`adesh check` reports parse, type, and memory-safety diagnostics. ADI `diagnose` wraps the same compiler path and prints structured JSON.

Preserve error codes and `file:line:col` locations from `src/diagnostics/`. A generated explanation is secondary to the compiler message.
