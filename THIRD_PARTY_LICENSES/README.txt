THIRD-PARTY LICENSES AND NOTICES — AdeshLang v0.4.0
==============================================================================

AdeshLang ships a self-contained native toolchain (native codegen, ADOB object
format, `adeshlink` linker, and native runtime). External LLVM, Clang, LLD,
MLIR, GCC, and MSVC toolchains are NOT bundled or installed during setup; they
are strictly opt-in external bridges registered after installation
(`adesh toolchain --external install llvm`).

Each third-party component that AdeshLang includes, links against, or
optionally interoperates with remains the property of its respective authors
and is governed by its own license:

1. Cranelift & Wasmtime (Bundled JIT / WASM crates)
   - License: Apache License v2.0 with LLVM Exceptions / MIT License
   - Copyright: Bytecode Alliance Contributors
   - Purpose: JIT code generation (`--backend=njit`) and WebAssembly tooling.
   - Details: https://github.com/bytecodealliance/wasmtime

2. Cryptographic & Networking Crates (Bundled runtime/stdlib)
   - Licenses: MIT / Apache-2.0 / BSD (e.g., rustls, ring, quinn-proto,
     AES-GCM, ChaCha20, Ed25519, Argon2, BLAKE3, SHA-1/2/3).
   - Purpose: TLS, HTTP/1.1, HTTP/2, HTTP/3 (QUIC), WebSocket, DNS, URL, and
     ATP networking plus cryptography primitives.

3. AI Neural Engine & GGUF Runtime (Optional / local `adesh ai` tooling)
   - Licenses: MIT / Apache-2.0 / PSF License (llama.cpp, ggml, Python).
   - Purpose: Optional local model inference and training workflows.

4. Platform C Runtime & System Libraries (Host OS, not redistributed)
   - Windows: Microsoft Universal C Runtime (UCRT) and Windows SDK system
     libraries (Microsoft Software License Terms).
   - Linux / macOS: System libc and OS frameworks.

5. Optional External Toolchain Bridges (NOT bundled or installed by default)
   - LLVM / Clang / LLD / MLIR — Apache License v2.0 with LLVM Exceptions
     (https://llvm.org/LICENSE.txt).
   - GCC / GNU Binutils — GPLv3 with GCC Runtime Library Exception
     (https://www.gnu.org/licenses/).

Release packaging populates this directory with the full license texts for
any redistributed third-party crates or optional assets included in a specific
distribution archive.
