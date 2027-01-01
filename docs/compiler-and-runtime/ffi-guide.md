# Working with C

## Call C from Adesh

Declare the function with its C types. This works in the interpreter and in
executables, not in the JITs yet.

```adesh interpreter
extern "C" fn abs(n: i32) -> i32;
extern "C" fn sqrt(x: f64) -> f64;
extern "C" fn strlen(text: string) -> i64;

print(abs(-3), sqrt(2.25), strlen("four"));
```

```text output
3 1.5 4
```

This is the one place where a return type follows `->`.

To use another library:

```bash
adesh build app.adesh -L./lib -lmylib -o app
```

Structs of up to 256 bytes with plain fields can be passed by value. Raw memory needs
[`unsafe`](../language/memory-safety-guide.md#unsafe-code).

## Call Adesh from C

Export functions with fixed-size types:

```adesh
export fn add(a: i32, b: i32): i32 { return a + b; }
```

Build a shared library, and a header with an object file:

```bash
adesh build math.adesh --shared -O2 -o libmath_adesh.so
adesh build math.adesh -c --emit-header math.h -o math.o
```

```c
#include <stdio.h>
#include "math.h"

int main(void) {
    printf("%d\n", add(2, 3));
}
```

```bash
cc main.c ./libmath_adesh.so -o main
```

## Rules

- C can break every promise that Adesh makes. Check what you pass and what you get.
- Memory that C allocated is freed by C.
- An Adesh error must not cross into C. Catch it in the exported function.

Details of layouts and calling conventions are in the [ABI](../architecture/ABI.md).
More examples are in [`examples/ffi`](../../examples/ffi).
