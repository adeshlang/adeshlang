use std::time::Instant;

fn main() {
    let n: i64 = 20_000_000;
    let t0 = Instant::now();

    let mut c1: i64 = 0;
    for i in 0..n {
        if (i & 1) == 0 {
            c1 = c1 + 1;
        }
    }

    let mut h: i64 = 0;
    for i in 0..n {
        h = h ^ (i + 7);
    }

    let mut w: i64 = 0;
    let mut j: i64 = 0;
    while j < n {
        w = w + (j & 3);
        j = j + 1;
    }

    let mut ns: i64 = 0;
    for a in 0..4500i64 {
        for b in 0..4500i64 {
            ns = ns + ((a ^ b) & 1);
        }
    }

    let ms = t0.elapsed().as_secs_f64() * 1000.0;
    println!("{} {} {} {} | {:.4} ms", c1, h, w, ns, ms);
}
