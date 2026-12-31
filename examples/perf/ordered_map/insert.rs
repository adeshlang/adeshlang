#[path = "../../../src/utils/index_map.rs"]
mod ordered;
fn main() {
    let keys: Vec<_> = (0..4096)
        .map(|i| format!("dictionary_field_name_{i:08}"))
        .collect();
    let mut total = 0;
    for _ in 0..32 {
        let mut m = ordered::IndexMap::with_capacity(keys.len());
        for (i, k) in keys.iter().enumerate() {
            m.entry(k.as_str()).or_insert(i);
        }
        total += *std::hint::black_box(&m)
            .get("dictionary_field_name_00004000")
            .unwrap();
    }
    println!("{total}");
}
