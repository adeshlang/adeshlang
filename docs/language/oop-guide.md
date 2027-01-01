# Classes and interfaces

## Classes

```adesh
class Counter {
    private count: int = 0;
    step: int;

    constructor(step: int = 1) { this.step = step; }

    fn next(): int {
        this.count += this.step;
        return this.count;
    }
}

let by_two = new Counter(2);
by_two.next();
print(by_two.next(), new Counter().next());
```

```text output
4 1
```

Fields have a type, a default value or both. `constructor` runs when `new` makes an
instance. Methods reach the instance through `this`.

## Inheritance

```adesh
abstract class Shape {
    abstract fn area(): f64;
    fn describe(): string { return `area ${this.area():.1f}`; }
}

class Square extends Shape {
    side: f64;
    constructor(side: f64) { super(); this.side = side; }
    fn area(): f64 { return this.side * this.side; }
}

class Circle extends Shape {
    radius: f64;
    constructor(radius: f64) { super(); this.radius = radius; }
    fn area(): f64 { return 3.14159 * this.radius * this.radius; }
}

for (shape in [new Square(2.0), new Circle(1.0)]) { print(shape.describe()); }
```

```text output
area 4.0
area 3.1
```

## Interfaces

```adesh
interface Greeter { fn greet(): string; }

class Person implements Greeter {
    name: string;
    constructor(name: string) { this.name = name; }
    fn greet(): string { return `Hello from ${this.name}`; }
}

fn welcome(greeter: Greeter) { print(greeter.greet()); }
welcome(new Person("Ada"));
```

```text output
Hello from Ada
```

## Overloads

Methods and constructors may share a name if they take a different number of
arguments:

```adesh
class Range {
    low: int;
    high: int;
    constructor(high: int) { this.low = 0; this.high = high; }
    constructor(low: int, high: int) { this.low = low; this.high = high; }
    fn size(): int { return this.high - this.low; }
}

print(new Range(10).size(), new Range(4, 10).size());
```

```text output
10 6
```

## Static members

```adesh
class Temperature {
    degrees: f64;
    constructor(degrees: f64) { this.degrees = degrees; }
    static fn boiling() { return new Temperature(100.0); }
}

print(Temperature.boiling().degrees);
```

```text output
100.0
```

Static fields (`static count = 0;`) work in the interpreter only.

## When an instance goes away

`drop` runs as soon as the last owner is gone, not at some later time:

```adesh
class Connection {
    name: string;
    constructor(name: string) { this.name = name; print("open", name); }
    drop() { print("close", this.name); }
}

fn query() {
    let connection = new Connection("db");
    print("use", connection.name);
}

query();
print("after");
```

```text output
open db
use db
close db
after
```

## Getters and operators

These work in the interpreter and not yet in compiled code:

```adesh interpreter
class Vector {
    x: int;
    constructor(x: int) { this.x = x; }
    operator +(other) { return new Vector(this.x + other.x); }
    get double() { return this.x * 2; }
}

let v = new Vector(1) + new Vector(2);
print(v.x, v.double);
```

```text output
3 6
```

## Access

`public` is the default. `private` members are for the class, and `protected` ones
for its subclasses too. `sealed` classes cannot be extended and `abstract` ones not
instantiated. The interpreter enforces these rules. Compiled code does not check
them yet, so run your tests in the interpreter as well.

```adesh interpreter
class Safe {
    private code: int = 42;
    fn open(guess: int): bool { return guess == this.code; }
}

let safe = new Safe();
try { print(safe.code); } catch (e) { print("refused"); }
print(safe.open(42));
```
