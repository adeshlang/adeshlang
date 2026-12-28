fn fill(n: i64) -> Vec<i64> {
    let mut a: Vec<i64> = Vec::new();
    for _ in 0..n {
        a.push(0);
    }
    for i in 0..n {
        a[i as usize] = (i * 7) & 1023;
    }
    a
}

fn sum(a: &[i64], n: i64) -> i64 {
    let mut s = 0;
    for i in 0..n {
        s += a[i as usize];
    }
    s
}

fn main() {
    let n = 1000;
    let n = std::hint::black_box(n);
    let a = fill(n);
    println!("{}", sum(&a, n));
}
