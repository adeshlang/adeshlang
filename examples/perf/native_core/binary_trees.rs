struct Node {
    left: Option<Box<Node>>,
    right: Option<Box<Node>>,
}

fn build(d: i64) -> Option<Box<Node>> {
    if d == 0 {
        return Some(Box::new(Node { left: None, right: None }));
    }
    Some(Box::new(Node { left: build(d - 1), right: build(d - 1) }))
}

fn count(t: &Node) -> i64 {
    match (&t.left, &t.right) {
        (Some(l), Some(r)) => 1 + count(l) + count(r),
        _ => 1,
    }
}

fn main() {
    let n: i64 = 8;
    let n = std::hint::black_box(n);
    let mut total = 0;
    for _ in 0..4 {
        let t = build(n);
        total += count(t.as_ref().unwrap());
    }
    println!("{}", total);
}
