# A tour of Adesh

Ten minutes, the whole language. Each program here runs as it stands.

## Values and variables

```adesh
let count = 3;              // the type is inferred
let price: f64 = 9.5;       // or written down
const LIMIT = 100;          // cannot be assigned again
count += 1;

print(`${count} for ${price:.2f}, at most ${LIMIT}`);
print(10 / 3, 10.0 / 4, 2 ** 10, 0xFF, 1_000_000);
```

```text output
4 for 9.50, at most 100
3 2.5 1024 255 1000000
```

Backticks make a template. `${value:.2f}` formats what it inserts.

## Functions

```adesh
fn power(base: int, exponent: int = 2): int {
    return base ** exponent;
}

fn counter() {
    let n = 0;
    return () => { n += 1; return n; };
}

let next = counter();
next();
print(power(5), power(2, 8), next());
```

```text output
25 256 2
```

## Conditions and loops

`if` needs no parentheses. `0..3` leaves out its end and `1...3` includes it.

```adesh
for (i in 0..3) { print(i); }

let n = 20;
while n > 1 { n /= 2; }

if n == 1 { print("one"); } elif n == 0 { print("zero"); } else { print("more"); }

for (word in ["fast", "safe"]) { print(word.toUpperCase()); }
```

```text output
0
1
2
one
FAST
SAFE
```

## Arrays and objects

```adesh
let primes = [2, 3, 5];
primes.push(7);
print(primes.map((p) => p * p).filter((p) => p > 10), primes.length);

let user = { name: "Ada", role: "engineer" };
user.city = "London";
print(user.name, user["city"], user?.email ?? "no email");
```

```text output
[25, 49] 4
Ada London no email
```

## Structs, classes and interfaces

A struct is a plain value. A class has methods, inheritance and, if you want, a
`drop` that runs when the instance goes away.

```adesh
struct Point { x: i32; y: i32; };

interface Greeter { fn greet(): string; }

class Person implements Greeter {
    private name: string;
    constructor(name: string) { this.name = name; }
    fn greet(): string { return `I'm ${this.name}`; }
}

class Engineer extends Person {
    constructor(name: string) { super(name); }
    fn role(): string { return "engineer"; }
}

let p = Point { x: 3, y: 4 };
let ada = new Engineer("Ada");
print(p.x + p.y, ada.greet(), ada.role());
```

```text output
7 I'm Ada engineer
```

## Enums and matching

Variants can carry values, and `match` takes them apart.

```adesh
enum Message {
    Quit,
    Move(steps),
    Say(text)
}

fn show(message: Message): string {
    return match message {
        Quit => "bye",
        Move(steps) => `move ${steps}`,
        Say(text) => text
    };
}

for (m in [Message.Move(3), Message.Say("hi"), Message.Quit()]) { print(show(m)); }
```

```text output
move 3
hi
bye
```

`Option` and `Result` are built in:

```adesh
fn divide(a: int, b: int): Result<int, string> {
    if b == 0 { return Result.Err("cannot divide by zero"); }
    return Result.Ok(a / b);
}

for (b in [5, 0]) {
    print(match divide(10, b) { Ok(value) => value, Err(why) => why });
}
```

```text output
2
cannot divide by zero
```

## Generics

```adesh
fn first<T>(items: [T], fallback: T): T {
    if items.length == 0 { return fallback; }
    return items[0];
}

print(first([10, 20], 0), first(["a", "b"], "none"));
```

```text output
10 a
```

## Errors and cleanup

`defer` runs when its block is left, whichever way that happens.

```adesh
fn work() {
    print("open");
    defer { print("close"); }
    throw new Error("it broke");
}

try { work(); } catch (e) { print("caught:", e.message); }
```

```text output
open
close
caught: it broke
```

## Ownership

A value has one owner. Assigning it moves it. Numbers and booleans are copied
instead. Borrow with `&` to look at a value without taking it:

```adesh
let numbers = [1, 2, 3];
let view = &numbers;
print(view.length);
numbers.push(4);
print(numbers.length);
```

```text output
3
4
```

To share one value between several owners, count them:

```adesh
share config = { port: 8080 };
strong also = config;
print(also.port, config.strong_count());
```

```text output
8080 2
```

The [memory safety guide](language/memory-safety-guide.md) has the rest.

## Async and parallel

```adesh
fn square(n: int): int { return n * n; }

async fn main() {
    let a = spawn square(6);
    let b = spawn square(7);
    print(await a + await b);
}
main();
```

```text output
85
```

```adesh jit
import Parallel;

let squares = Parallel.map([1, 2, 3, 4], (n) => n * n);
print(squares, Parallel.sum(squares));
```

```text output
[1, 4, 9, 16] 30
```

## Modules and libraries

Export with `export fn`, import with `import { name } from "./file.adesh";`.
Libraries are imported by name:

```adesh
import HTTP;

let app = HTTP.Router();
app.get("/hello", fn(req, res) { return res.text("Hello, Ada"); });

let reply = HTTP.TestClient(app).get("/hello");
print(reply.status, reply.text());
```

```text output
200 Hello, Ada
```

## Next

- [Language reference](language/language-reference.md)
- [Libraries](stdlib-and-networking/stdlib-guide.md)
- [Engines](compiler-and-runtime/backends-guide.md)
