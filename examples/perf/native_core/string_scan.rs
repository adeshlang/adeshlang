fn main() {
    let n: usize = 500;
    let n = std::hint::black_box(n);
    let mut s = String::new();
    for i in 0..n {
        s.push_str(if i % 3 == 0 { "a" } else { "b" });
    }
    let mut hits = 0;
    for i in 0..n {
        if s.as_bytes()[i] == b'a' {
            hits += 1;
        }
    }
    println!("{}", hits);
}
