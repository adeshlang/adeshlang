# Syntax

Authoritative sources: `src/parsing/lexer.rs`, `src/parsing/parser/`, `src/parsing/ast.rs`.

Implemented forms observed in the parser and examples:

- Functions: `fn name(...): ReturnType { ... }`
- Bindings: `let`
- Control flow: `if`, `while`, `for`, `return`
- Classes: `class Name { fn Name(...) { ... } ... }`
- Imports: `import module;` and `import { name } from Module;`
- Print: `print(...)`

Examples in this repository use both annotated and untyped parameters. Prefer the style already used by the file being edited.

Working example from `src/parsing/parser/mod.rs` tests:

```adesh
class Person {
    fn Person(name) { this.name = name; }
    fn greet() { print("Hello", this.name); }
}

import utils as math;
```
