# AdeshLang Modules & Imports

Observed import styles (`examples/modules/`, `examples/Libraries/`, `examples/phase-21-networking/`):

- Relative file: `import "./utils.adesh";` or `import "./utils.adesh" as utils;`
- Package import: `import "my_lib" as lib;`
- Stdlib module: `import HTTP;`, `import Math;`, `import "fs";`, `import "Math" as Math;`
- Phase 21 native `std:*`: `import "std:http" as http;`, `import "std:net" as net;`, `import "std:atp" as atp;`
- Named import: `import { name } from Module;` or `from "./utils.adesh" import sum, PI;`
- Exports: `export fn greet(name) { ... }`, `export class Foo { ... }`

For JIT, Native AOT, and WASM, `src/cli/static_imports.rs` (`link_ast`) flattens and module-mangles imports before lowering to HIR.
