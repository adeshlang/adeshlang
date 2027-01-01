# Language reference

What the language has and how it is written. The [tour](../tour.md) is a gentler
start. Programs on this page run in the tests.

- [Source files](#source-files)
- [Literals](#literals)
- [Variables](#variables)
- [Operators](#operators)
- [Control flow](#control-flow)
- [Functions](#functions)
- [Arrays, tuples and objects](#arrays-tuples-and-objects)
- [Strings and templates](#strings-and-templates)
- [Structs, enums and classes](#structs-enums-and-classes)
- [Matching](#matching)
- [Errors](#errors)
- [Modules](#modules)
- [Tests](#tests)
- [Words](#words)
- [If you know another language](#if-you-know-another-language)

## Source files

Files end in `.adesh` and are UTF-8. Statements at the top of a file run in order.
If a file has a function `main`, it is called after them unless the file calls it
itself. Statements end with `;`. Comments are `// line`, `# line` and `/* block */`;
`/** ... */` documents what follows it.

## Literals

```adesh
print(1_000_000, 0xFF, 0b101, 0o17);
print(1.5, 1e3, 200u8, 2.5f32);
print(true, null, 'c', "text", r"raw \n");
print(123456789012345678901234567890n * 2n);
```

```text output
1000000 255 5 15
1.5 1000.0 200 2.5
true null c text raw \n
246913578024691357802469135780
```

`n` makes a big integer, which has no limit. An integer without a type takes the
[smallest one that fits](type-system-guide.md#sizes-of-numbers).

## Variables

`let` declares a variable and `const` one that is not assigned again. The type is
inferred unless it is written. A name must be declared before it is assigned.

```adesh
let count = 1;
let ratio: f64 = 0.5;
const LIMIT = 10;
let x, y = 1, 2;
x, y = y, x;
let (left, right) = (3, "four");
print(count, ratio, LIMIT, x, y, left, right);
```

```text output
1 0.5 10 2 1 3 four
```

Variables live in the block that declares them. An inner one may hide an outer one.

## Operators

| Kind | Operators |
|---|---|
| Arithmetic | `+` `-` `*` `/` `%` `**` `~/` |
| Bits | `&` `\|` `^` `~` `<<` `>>` |
| Comparison | `==` `!=` `<` `<=` `>` `>=` |
| Logic | `&&` `\|\|` `!`, also written `and` `or` |
| Null | `?.` `??` `??=` |
| Ranges | `a..b` without `b`, `a...b` with `b` |
| Other | `condition ? a : b`, `as`, `typeof`, `instanceof`, `in` |

`/` between two integers gives an integer, and `~/` always does. `+` with a text
joins. Arithmetic has the forms `+=`, `-=` and so on, and `++` and `--`.

```adesh
print(7 / 2, 7.0 / 2, 7 ~/ 2, 7 % 3, 2 ** 10);
print("a" + 1, 5 > 3 and !false, null ?? "fallback");
print(3.9 as int, 1 as f64, typeof "a");
```

```text output
3 3.5 3 1 1024
a1 true fallback
3 1.0 string
```

Integer overflow, division by zero and a shift count outside the type are errors,
not wrong results. See [bitwise operations](bitwise-operations.md) too.

## Control flow

```adesh
let n = 3;
if n > 5 { print("big"); } elif n > 2 { print("medium"); } else { print("small"); }

while n > 0 { n -= 1; if n == 1 { continue; } print("while", n); }
do { n += 1; } while (n < 2);

for (let i = 0; i < 2; i++) { print("for", i); }
for (i in 1...3) { if i == 3 { break; } print("range", i); }
for (item in ["a", "b"]) { print(item); }
for (key in { one: 1, two: 2 }) { print(key); }
```

```text output
medium
while 2
while 0
for 0
for 1
range 1
range 2
a
b
one
two
```

Parentheses around the condition of `if` and `while` are optional. Going through
an object gives its keys, in the order in which they were added.

## Functions

```adesh
fn area(width: f64, height: f64 = 1.0): f64 { return width * height; }

fn sum(first, ...others) {
    for (n in others) { first += n; }
    return first;
}

fn twice(f: fn(int): int, n: int): int { return f(f(n)); }

let add_three = fn(n: int): int { return n + 3; };
print(area(2.0), area(2.0, 3.0), sum(1, 2, 3), twice(add_three, 1));
print([1, 2].map((n) => n * 10));
```

```text output
2.0 6.0 6 7
[10, 20]
```

The return type follows `:`. Functions are values, and closures share the
variables they use. Functions and methods may have the same name if they take a
different number of arguments.

## Arrays, tuples and objects

```adesh
let numbers: [int] = [3, 1, 2];
numbers.push(4);
numbers.sort();
print(numbers, numbers.length, numbers[0], numbers[-1]);
print([0, ...numbers].slice(0, 3), numbers.reduce((a, b) => a + b, 0));
print(numbers.find((n) => n > 2), numbers.some((n) => n > 9), numbers.join("-"));

let pair: (int, string) = (1, "one");
print(pair.0, pair.1);

let user = { name: "Ada", langs: ["Adesh"] };
user.city = "London";
print(user.name, user["city"], "age" in user, { ...user, name: "Grace" }.name);
```

```text output
[1, 2, 3, 4] 4 1 4
[0, 1, 2] 10
3 false 1-2-3-4
1 one
Ada London false Grace
```

Reading an index outside an array is an error. Reading a key that an object does
not have gives `null`.

## Strings and templates

Strings are Unicode. Length and positions count characters, not bytes.

```adesh
let word = "Wörld";
print(word.length, word[1], word.toUpperCase(), word.includes("rl"));
print("a, b".split(", "), " trim ".trim(), "ab".repeat(2), "x-y".replace("-", "+"));
print(`${word}: ${3.14159:.2f} ${255:HEX} ${10:bin} ${42:0>6}`);
```

```text output
5 ö WÖRLD true
["a", "b"] trim abab x+y
Wörld: 3.14 FF 1010 000042
```

`print` writes its arguments with spaces between them and a new line at the end. A
last argument like `{ color: "red" }` or `{ end: "" }` changes how.

## Structs, enums and classes

See [types](type-system-guide.md) for structs, enums and generics, and
[classes](oop-guide.md).

## Matching

`match` is an expression. It compares with literals or takes a variant apart, and
`_` stands for everything else.

```adesh
enum Order {
    Empty,
    Items(count)
}

fn describe(order: Order): string {
    return match order {
        Empty => "nothing",
        Items(count) => `${count} items`
    };
}

print(describe(Order.Empty()), describe(Order.Items(3)));
print(match 7 { 1 => "one", 7 => "seven", _ => "other" });
```

```text output
nothing 3 items
seven
```

A `match` in which no arm fits gives `null`, so end with `_` when in doubt.

## Errors

Any value can be thrown. Errors of your own extend `Error`:

```adesh
class NotFound extends Error {
    constructor(what: string) { super(`${what} not found`); }
}

fn load(name: string) {
    defer { print("done with", name); }
    throw new NotFound(name);
}

try {
    load("config");
} catch (e) {
    print(e.message, e instanceof NotFound);
}

let zero = 0;
try { print(1 / zero); } catch (e) { print(e); }
```

```text output
done with config
config not found true
Division by zero
```

There is no `finally`; [`defer`](defer-guide.md) does its work. For failures that
are expected, return a `Result`. An error that nothing catches ends the program
with its message and a non-zero exit code.

## Modules

```adesh no-run
// shapes.adesh
export fn area(side: f64): f64 { return side * side; }

// main.adesh
import { area } from "./shapes.adesh";
import "./shapes.adesh" as shapes;
import Math;

print(area(2.0), shapes.area(3.0), Math.sqrt(16));
```

Libraries such as `Math` are imported by name. The
[library guide](../stdlib-and-networking/stdlib-guide.md) lists them.

## Tests

```adesh test
fn add(a: int, b: int): int { return a + b; }

test fn adds_two_numbers() {
    assert_eq(add(2, 3), 5);
    assert_ne(add(2, 2), 5);
    assert(add(1, 1) == 2, "one and one is two");
}
```

`adesh test FILE` runs them. See the [testing guide](../toolchain/testing-guide.md).

## Words

These cannot be used as names:

`abstract` `alloc` `and` `as` `async` `atomic` `await` `break` `catch` `class`
`const` `constructor` `continue` `decorator` `default` `defer` `do` `elif` `else`
`enum` `export` `extend` `extends` `extern` `false` `fn` `for` `free` `from` `get`
`if` `implements` `import` `in` `instanceof` `interface` `let` `match` `new` `not`
`null` `of` `operator` `or` `private` `protected` `public` `region` `return`
`sealed` `set` `share` `spawn` `static` `strong` `struct` `super` `test` `this`
`throw` `true` `try` `type` `typeof` `unsafe` `weak` `while`

## If you know another language

| You may expect | Adesh |
|---|---|
| `fn f(x: i32) -> i32` | `fn f(x: i32): i32`; `->` only in `extern "C"` |
| `let mut x` | `let x` |
| `&mut x` | `&x` |
| `1..=5` | `1...5` |
| `trait` and `impl` | `interface` and `extend` |
| `f"{x}"` | `` `${x}` `` |
| `finally` | `defer` |
| `else if` | works, and `elif` too |
