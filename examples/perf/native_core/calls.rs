#[inline(never)]
fn fib(n: i64) -> i64 {
    if n < 2 {
        return n;
    }
    fib(n - 1) + fib(n - 2)
}

fn mix(a: i64, b: i64) -> i64 {
    ((a * 31) ^ b) & 1048575
}

fn main() {
    let n: i64 = 22;
    let n = std::hint::black_box(n);
    let mut h = 7;
    for i in 0..(n * 10000) {
        h = mix(h, i);
    }
    println!("{}", fib(n) + h);
}
