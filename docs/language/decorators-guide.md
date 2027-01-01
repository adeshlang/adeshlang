# Decorators

A decorator is a function that changes another function. It gets the function and a
description of it, and returns what takes its place.

```adesh
decorator logged(target, meta) {
    return fn(a, b) {
        print("calling", meta.name);
        return target(a, b);
    };
}

@logged
fn add(a, b) { return a + b; }

print(add(2, 3));
```

```text output
calling add
5
```

`meta` has the `name`, `type` and `params` of what is decorated. With several
decorators, the one closest to the function is applied first.

## Built-in decorators

These work in the interpreter. `adesh build` and the JITs refuse them for now.

| Decorator | What it does |
|---|---|
| `@memoize` | Remembers results |
| `@retry(times, milliseconds)` | Tries again after an error |
| `@timeout(milliseconds)` | Limits the time |
| `@benchmark`, `@trace` | Print the time or the calls |
| `@deprecated("use this")` | Warns when it is called |

```adesh interpreter
@memoize
fn fibonacci(n: int): int {
    if n < 2 { return n; }
    return fibonacci(n - 1) + fibonacci(n - 2);
}
print(fibonacci(50));
```

```text output
12586269025
```
