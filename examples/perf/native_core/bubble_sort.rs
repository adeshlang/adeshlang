fn main() {
    let n: i64 = 200;
    let n = std::hint::black_box(n);
    let mut a: Vec<i64> = Vec::new();
    let mut x: i64 = 12345;
    for _ in 0..n {
        x = (x * 1103 + 12289) % 65536;
        a.push(x);
    }
    for i in 0..n {
        for j in 0..(n - 1 - i) {
            let p = a[j as usize];
            let q = a[(j + 1) as usize];
            if p > q {
                a[j as usize] = q;
                a[(j + 1) as usize] = p;
            }
        }
    }
    let mut check: i64 = 0;
    for i in 0..n {
        check = (check * 31 + a[i as usize]) % 1000003;
    }
    println!("{}", check);
}
