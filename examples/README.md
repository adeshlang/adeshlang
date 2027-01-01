# Examples

Each folder shows one thing. Run a file like this:

```bash
adesh run examples/hello.adesh
```

## Start here

| Folder | Shows |
|---|---|
| [`01_Basics`](01_Basics), [`basics`](basics) | First programs |
| [`functions`](functions), [`loops`](loops), [`conditionals`](conditionals) | The building blocks |
| [`arrays`](arrays), [`data_structures`](data_structures), [`datatype`](datatype) | Working with data |
| [`enum`](enum), [`structures`](structures), [`generics`](generics) | Types |
| [`oop`](oop), [`interfaces`](interfaces), [`extend`](extend) | Classes |
| [`errors`](errors), [`defer`](defer) | Errors and cleanup |
| [`formatting`](formatting), [`print`](print) | Output |

## Memory

[`ownership`](ownership), [`borrowing`](borrowing), [`arc`](arc) and
[`region`](region) show how values are owned, lent and shared, and
[`memory_safety`](memory_safety) what the compiler refuses.

## Libraries and programs

| Folder | Shows |
|---|---|
| [`Libraries`](Libraries) | One folder for each library |
| [`phase-21-networking`](phase-21-networking) | TCP, TLS, HTTP and WebSocket, 26 programs |
| [`async`](async), [`parallel`](parallel) | Doing several things at once |
| [`DSA`](DSA), [`searching`](searching) | Algorithms |
| [`ffi`](ffi) | Calling C |
| [`testing`](testing) | Tests with `test fn` |
| [`real_world`](real_world), [`showcase`](showcase) | Longer programs |

## Speed

[`perf/native_core`](perf/native_core) has the eight benchmarks of the
[performance guide](../docs/compiler-and-runtime/performance-guide.md), each in Adesh
and in Rust.

## Engines

`adesh run` uses the interpreter, which runs the most examples. Add `--njit` to
compile while running, or use `adesh build FILE -o app`. Some examples need the
internet or a feature that compiled code does not have yet; see
[status](../docs/status.md).

New to Adesh? Take the [tour](../docs/tour.md) first.
