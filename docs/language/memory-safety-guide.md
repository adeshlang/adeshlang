# Memory safety

Adesh has no garbage collector and asks for no lifetime annotations. Every value
has an owner, and it is released when its owner goes away. Mistakes are found
before the program starts.

| Mistake | What happens |
|---|---|
| Use of a moved value | Compile error `MEM-E001` |
| A change while something else borrows the value | Compile error `E0502` |
| A reference that outlives its value | Compile error `MEM-E003` |
| An index outside an array | An error you can catch |
| Integer overflow, division by zero | An error you can catch |
| Values released twice | Cannot be written without `unsafe` |

The same checks run on every engine and cannot be turned off by optimizing.

## Moving

Assigning a value or passing it to something that keeps it moves it. Numbers,
booleans and characters are copied.

```adesh fails=MEM-E001
let first = [1, 2, 3];
let second = first;
print(first);
```

`adesh --explain MEM-E001` tells more about an error, with ways to fix it.

## Borrowing

`&` lends a value without giving it away:

```adesh
let numbers = [4, 9, 2];
let view = &numbers;
print(view[1], view.length);
print(numbers.length);
```

```text output
9 3
3
```

A function says with `&[int]` that it only looks at an array. That works in the
interpreter and with `--njit` for now:

```adesh interpreter
fn total(numbers: &[int]): int {
    let sum = 0;
    for (let i = 0; i < numbers.length; i++) { sum += numbers[i]; }
    return sum;
}

let numbers = [4, 9, 2];
print(total(&numbers), numbers.length);
```

```text output
15 3
```

Many may read at once, or one may change. The compiler works out which it is, so
there is no `&mut`:

```adesh fails=E0502
let items = [1, 2, 3];
let view = &items;
items.push(4);
print(view);
```

A borrow ends at its last use, so this is fine:

```adesh
let items = [1, 2, 3];
let view = &items;
print(view.length);
items.push(4);
print(items.length);
```

```text output
3
4
```

A function cannot return a reference to something of its own:

```adesh fails=MEM-E003
fn broken() {
    let local = 5;
    return &local;
}
print(broken());
```

## Sharing

When several places need to own one value, count the owners. `share` makes the
value, `strong` adds an owner, and `weak` looks on without owning:

```adesh
share settings = { port: 8080 };
strong server = settings;
weak monitor = settings;
print(server.port, settings.strong_count(), monitor.is_alive());
```

```text output
8080 2 true
```

The value is released with its last strong owner. Two values that own each other
are never released, so make one of the links weak.

## Release

Values go away at the end of their block, in reverse order, also when an error
passes through. A class can say what happens then with
[`drop`](oop-guide.md#when-an-instance-goes-away), and any block with
[`defer`](defer-guide.md).

## Regions

A region releases everything made in it at once. Nothing can leave it. Regions run
in the interpreter:

```adesh interpreter
region Scratch {
    let buffer = [1, 2, 3, 4];
    print(buffer.length);
}
```

```text output
4
```

## Unsafe code

`unsafe` allows raw memory. The compiler cannot check it, so keep it small:

```adesh
unsafe {
    let numbers = alloc<i32>(4);
    numbers[0] = 7;
    print(numbers[0]);
    free numbers;
}
```

```text output
7
```

[Foreign functions](../compiler-and-runtime/ffi-guide.md) are outside the guarantee
as well.

## How sure is this?

The checks are tested with programs that must be refused, with programs that must
be accepted, and with random programs whose results are compared between engines.
Tests also count that each value is released once. There is no formal proof, and
the [status page](../status.md) lists what is open. Please report a way around the
checks as a [security problem](../../SECURITY.md).
