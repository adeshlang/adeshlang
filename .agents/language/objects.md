# AdeshLang Objects, Collections & Native Methods

- Object literals: `let user = { name: "Adesh", active: true };`
- Optional chaining & nullish coalescing: `user?.profile?.email ?? "none"`
- Spread: `[...arr1, 3, 4]`
- Template literals: `` `${name}: ${score:.1f}` ``
- Built-in collection types: `[T]` (dynamic array), `[T; N]` (fixed), `[T; raw]` (raw), `(T1, T2)` (tuple), `set`, `object`.
- **Write-back caveat (`examples/datatype/API_REFERENCE.md`):** Some native datatype methods return a new value unless written back (`arr = arr.push(x)`), whereas `Collections.Vec<T>` mutates in place.
- Both `len(x)` and `x.length` / `x.length()` / `x.len()` appear across examples depending on whether native methods or builtins are used.
