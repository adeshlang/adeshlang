fn main() {
    let n: i64 = 16;
    let n = std::hint::black_box(n);
    let (mut a, mut b, mut c) = (Vec::new(), Vec::new(), Vec::new());
    for i in 0..n {
        for j in 0..n {
            a.push((i + j + 1) as f64);
            b.push((i - j) as f64);
            c.push(0.0f64);
        }
    }
    for i in 0..n {
        for j in 0..n {
            let mut s = 0.5;
            for k in 0..n {
                s += a[(i * n + k) as usize] * b[(k * n + j) as usize];
            }
            c[(i * n + j) as usize] = s;
        }
    }
    let mut t = 0.0;
    for i in 0..(n * n) {
        t += c[i as usize];
    }
    println!("{}", t + 0.25);
}
