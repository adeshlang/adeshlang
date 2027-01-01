# Types

Adesh is statically typed. Types are checked before a program starts, on every
engine, and most of them are inferred.

```adesh fails=E0308
fn add(a: int, b: int): int { return a + b; }
print(add(1, "two"));
```

```text
error[E0308]: argument 2 expects i32, found String
```

Code without type annotations is allowed. It is checked while it runs instead, and
it is slower. Give functions that matter for speed typed parameters.

## Basic types

| Type | Values |
|---|---|
| `int` | Whole numbers; the usual choice |
| `i8` `i16` `i32` `i64` `i128` | Signed integers of a fixed size |
| `u8` `u16` `u32` `u64` `u128` | Unsigned integers of a fixed size |
| `f32` `f64` | Floating-point numbers |
| `bool` | `true` and `false` |
| `char` `string` | A character and Unicode text |
| `[T]` | An array |
| `(A, B)` | A tuple |
| `{ name: string }` | An object with these fields |
| `T?` | A `T` or `null` |
| `fn(A): B` | A function |
| `Option<T>` `Result<T, E>` | A value that may be missing, or an error |

A number that does not fit its type is an error, at compile time where possible:

```adesh fails=E0308
let small: u8 = 300;
```

```adesh
let largest: i32 = 2147483647;
let one: i32 = 1;
try {
    let sum: i64 = 9223372036854775807;
    sum += one;
    print(sum);
} catch (e) {
    print(e);
}
print(largest, 3.9 as int, 1 as f64);
```

```text output
integer overflow
2147483647 3 1.0
```

## Values that may be missing

```adesh
fn find_email(name: string) {
    if name == "Ada" { return "ada@example.com"; }
    return null;
}

print(find_email("Ada") ?? "unknown", find_email("Bob") ?? "unknown");
let person = { name: "Ada" };
print(person?.address?.city ?? "no city");
```

```text output
ada@example.com unknown
no city
```

`T?` also describes a variable: `let age: int? = null;`. As a return type it does not
work yet, so leave the return type of such a function out, or return an `Option`.

## Names for types

```adesh
type UserId = int;
type User = { id: UserId, name: string };

let user: User = { id: 1, name: "Ada" };
print(user.id, user.name);
```

```text output
1 Ada
```

## Structs

A struct is a value with fixed fields. A local struct of numbers needs no memory
of its own: its fields are plain variables in compiled code.

```adesh
struct Point { x: i32; y: i32; };

extend Geometry on Point {
    fn plus(dx: i32, dy: i32): Point {
        return Point { x: this.x + dx, y: this.y + dy };
    }
}

let p = Point { x: 1, y: 2 };
let q = p.plus(10, 20);
print(q.x, q.y);
```

```text output
11 22
```

`extend NAME on TYPE` adds methods to a struct, a class or an enum from outside.

## Enums

```adesh
enum Payment {
    Cash,
    Card(number),
    Transfer(details)
}

fn label(payment: Payment): string {
    return match payment {
        Cash => "cash",
        Card(number) => `card ${number}`,
        Transfer(details) => `to ${details.bank}`
    };
}

print(label(Payment.Cash()), label(Payment.Card(42)));
print(label(Payment.Transfer({ bank: "Central" })));
```

```text output
cash card 42
to Central
```

A variant without a value is still written as a call: `Payment.Cash()`. An enum
value has its name in `.tag`.

## Option and Result

```adesh
fn half(n: int): Option<int> {
    if n % 2 == 0 { return Some(n / 2); }
    return None();
}

fn check_age(age: int): Result<int, string> {
    if age < 0 { return Result.Err("negative"); }
    return Result.Ok(age);
}

print(match half(8) { Some(n) => n, None => "odd" });
print(match half(7) { Some(n) => n, None => "odd" });
print(match check_age(-1) { Ok(age) => age, Err(why) => why });
```

```text output
4
odd
negative
```

## Generics

```adesh
fn first<T>(items: [T], fallback: T): T {
    if items.length == 0 { return fallback; }
    return items[0];
}

class Box<T> {
    value: T;
    constructor(value: T) { this.value = value; }
    fn map<U>(f) { return new Box(f(this.value)); }
}

print(first([1, 2], 0), first(["a"], "b"));
print(new Box(2).map((n) => n * 10).value);
```

```text output
1 a
20
```

Type parameters are plain names. Bounds such as `<T: Ord>` are not supported yet.

## Sizes of numbers

An integer without a type takes the smallest one that holds its value, and grows when
a larger value is assigned. A written type stays as it is.

```adesh
let small = 42;
let larger = 256;
let negative = -1;
print(typeof small, typeof larger, typeof negative);
small += 1000;
print(small, typeof small);
```

```text output
u8 u16 i8
1042 u16
```

## Conversions

`value as type` converts. To a smaller integer it keeps the low bits, and from a
floating-point number it stops at the limits of the type. Only `as` does this:
arithmetic that does not fit is an error.

```adesh
print(300 as u8, -1 as u8, 1000 as i8);
print(300.75 as u8, 3.9 as int, 1 as f64);
```

```text output
44 255 -24
255 3 1.0
```

`typeof value` gives the name of a type, and `value instanceof Class` tests for a
class. Converting text to a number with `as` is not supported in compiled code yet.
