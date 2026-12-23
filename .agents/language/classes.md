# Classes

Classes are implemented in `src/parsing/parser/classes.rs`.

Constructors are methods named after the class. Inheritance uses `extends`. Field initialization and destructor order are part of the Phase 29 ownership work; consult `docs/phase-29/PHASE29_ARCHITECTURE.md` and the compiler rather than assuming Rust drop semantics.
