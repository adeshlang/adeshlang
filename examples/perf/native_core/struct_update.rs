struct Point {
    x: i64,
    y: i64,
    z: i64,
}

fn main() {
    let n: i64 = 20000;
    let n = std::hint::black_box(n);
    let mut p = Point { x: 1, y: 2, z: 3 };
    for i in 0..n {
        p.x = (p.x + p.y) & 65535;
        p.y = (p.y + p.z + i) & 65535;
        p.z ^= p.x;
    }
    println!("{}", p.x + p.y + p.z);
}
