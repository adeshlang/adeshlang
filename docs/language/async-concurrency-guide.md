# Async and parallel code

## Async functions

An `async fn` can wait without blocking. `await` is allowed only inside one.

```adesh
async fn load(id: int): string { return `item ${id}`; }

async fn main() {
    let first = await load(1);
    let second = await load(2);
    print(first, second);
    try { await fail(); } catch (e) { print("caught:", e); }
}

async fn fail() { throw "no connection"; }
main();
```

```text output
item 1 item 2
caught: no connection
```

## Running at the same time

`spawn` starts a call and gives something to wait for:

```adesh
fn sum_to(n: int): int {
    let sum = 0;
    for (i in 1...n) { sum += i; }
    return sum;
}

async fn main() {
    let small = spawn sum_to(10);
    let large = spawn sum_to(1000);
    print(await small, await large);
}
main();
```

```text output
55 500500
```

## Parallel arrays

`Parallel` spreads work over all processor cores. It runs in the interpreter and
the JITs:

```adesh jit
import Parallel;

let numbers = [1, 2, 3, 4, 5];
print(Parallel.map(numbers, (n) => n * n));
print(Parallel.filter(numbers, (n) => n % 2 == 1), Parallel.sum(numbers));
```

```text output
[1, 4, 9, 16, 25]
[1, 3, 5] 15
```

It also has `reduce`, `forEach`, `sort`, `any`, `all`, `min`, `max`, `chunk` and
more.

## Promises and timers

In the interpreter:

```adesh interpreter
async fn square(n: int): int { return n * n; }

setTimeout(() => { print("later"); }, 5);

async fn main() {
    print(await Promise.all([square(2), square(3)]));
}
main();
```

```text output
[4, 9]
later
```

## Lower level

`std:async`, `std:sync` and `std:channel` give compiled programs scopes,
cancellation, locks, semaphores and channels. The runtime uses epoll on Linux, IOCP
on Windows and kqueue on macOS. Its design is described in
[async architecture](../architecture/async/PHASE_20_ARCHITECTURE.md), and working
programs are in [`examples/async`](../../examples/async).
