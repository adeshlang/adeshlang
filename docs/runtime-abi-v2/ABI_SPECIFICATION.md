# ABI specification

Version is 2. adesh_v2_negotiate accepts an exact version and required feature bits. Bits 0 and 1 indicate handles and tagged values. Unknown required bits fail. Descriptor contains u32 version, u32 size and u64 features. Negotiation contains u32 status, u32 reserved and Descriptor.

Value contains u32 tag, u32 reserved, u64 payload and u64 runtime. Tags 0 through 4 mean null, boolean, signed 64-bit integer, IEEE binary64 and reference. Reserved is zero. Null has zero payload and runtime. Boolean payload is 0 or 1. Integer payload holds two's complement bits and float payload holds IEEE bits. Primitives have runtime zero. References hold a nonzero runtime identity and nonzero token. Reference validity requires table lookup.

All structures use repr(C), with the target C ABI's alignment for their fields. On supported 64-bit test hosts Value is 24 bytes, Descriptor 16 and Reply 32. Alignment and by-value calling conventions must be checked per target. Reply contains u32 status, u32 reserved and Value. Status values are defined by Status in abi_v2.rs. Callers must inspect status before using the value.

Strings, arrays, tuples and objects are opaque references. String input is borrowed UTF-8 bytes. Array append creates a new array and preserves both inputs. Index returns an owned value when the result is a reference. Array and tuple indices are zero-based. Out-of-range currently returns InvalidHandle. Object field operations, enum, struct, Option, Result, closure, shared/weak and resource wire operations remain unsupported. No Rust layout is exported.

Exports use the target C calling convention. See source for signatures. Status codes distinguish version mismatch, unsupported capability, invalid handle, invalid pointer, allocation failure, type mismatch, runtime failure and ownership errors. Allocation failure reporting covers explicit fallible reservations only. Process allocator exhaustion can still abort.
