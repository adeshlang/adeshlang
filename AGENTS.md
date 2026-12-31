# Development validation

- Use debug builds for local and cloud development, including tests and checks.
- Do not launch release builds, release tests, or other optimized certification builds in either environment. Record release certification as pending when applicable.
- A release build needs a request from the user for that build. It is not part of normal validation.

# Procedure and limits

Follow Part 2 of `docs/compiler-and-runtime/NATIVE_QUALITY_GUIDE.md` for every change to the compiler, the runtime or the linker: which checks to run, the limits for correctness and speed, how to measure, and how to report.

Open work and instructions for continuing it are in `doc_status/prompt.md`.
