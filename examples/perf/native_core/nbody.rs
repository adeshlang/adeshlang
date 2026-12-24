fn main() {
    let n: i64 = 200;
    let n = std::hint::black_box(n);
    let mut px = vec![0.0, 4.0, 8.0, 12.0, 15.0];
    let mut py = vec![0.0, 1.0, 4.0, 14.0, 25.0];
    let mut vx = vec![0.0, 0.5, 0.25, 0.125, 0.0625];
    let mut vy = vec![0.0, 0.25, 0.5, 0.0625, 0.125];
    let m = vec![40.0, 0.5, 0.25, 0.125, 0.0625];
    for _ in 0..n {
        for i in 0..5 {
            for j in 0..5 {
                if i != j {
                    let dx: f64 = px[i] - px[j];
                    let dy: f64 = py[i] - py[j];
                    let d2 = dx * dx + dy * dy + 1.0;
                    let f = m[j] * 0.001 / (d2 * d2);
                    vx[i] -= dx * f;
                    vy[i] -= dy * f;
                }
            }
        }
        for i in 0..5 {
            px[i] += vx[i] * 0.001;
            py[i] += vy[i] * 0.001;
        }
    }
    let mut e = 0.0;
    for i in 0..5 {
        e += m[i] * (vx[i] * vx[i] + vy[i] * vy[i]);
    }
    println!("{}", e);
}
