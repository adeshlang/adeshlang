//! Loop optimization parity tests across execution engines:
//! Interpreter, Cranelift Native JIT (`--njit`), and Adesh Native JIT (`--adesh-njit`).
//!
//! Covers both closed-form `for-range` reductions and non-foldable raw loops
//! (`if`/branch, `break`/`continue`, bitwise XOR/AND, `while`, nested `for-range`,
//! and `i128`/`u128` loops).

use std::process::Command;

fn adesh() -> Command {
    Command::new(env!("CARGO_BIN_EXE_adesh"))
}

fn write_temp(src: &str) -> tempfile::NamedTempFile {
    let mut f = tempfile::Builder::new()
        .suffix(".adesh")
        .tempfile()
        .expect("tempfile");
    use std::io::Write;
    f.write_all(src.as_bytes()).unwrap();
    f.flush().unwrap();
    f
}

fn run_backend(args: &[&str], path: &std::path::Path) -> String {
    let out = adesh().args(args).arg(path).output().expect("run adesh");
    assert!(
        out.status.success(),
        "backend {:?} failed: stderr={}",
        args,
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout)
        .replace("\r\n", "\n")
        .trim()
        .to_string()
}

fn assert_all_three_engines(src: &str, expected: &str) {
    let f = write_temp(src);
    let interp = run_backend(&["run", "--backend=interpreter", "--quiet"], f.path());
    let njit = run_backend(&["run", "--njit", "--quiet"], f.path());
    let adesh_njit = run_backend(&["run", "--adesh-njit", "--quiet"], f.path());

    assert_eq!(interp, expected, "interpreter mismatch");
    assert_eq!(njit, expected, "cranelift njit mismatch");
    assert_eq!(adesh_njit, expected, "adesh-njit mismatch");
}

#[test]
fn closed_form_for_range_parity() {
    assert_all_three_engines(
        r#"
fn main() {
    let c1 = 0;
    for (i in 0..1000) {
        c1 = c1 + 1;
    }
    print(c1);

    let c2 = 10;
    for (i in 0..100) {
        c2 = c2 + 3;
    }
    print(c2);

    let c3 = 500;
    for (i in 0..100) {
        c3 = c3 - 2;
    }
    print(c3);

    let c4 = 0;
    for (i in 0...10) {
        c4 = c4 + 1;
    }
    print(c4);

    let c5 = 42;
    for (i in 10..5) {
        c5 = c5 + 1;
    }
    print(c5);

    let s1 = 0;
    for (i in 0..100) {
        s1 = s1 + i;
    }
    print(s1);

    let s2 = 0;
    for (i in 0..101) {
        s2 = s2 + i;
    }
    print(s2);

    let s3 = 0;
    for (i in 5..15) {
        s3 = s3 + i;
    }
    print(s3);

    let s4 = 0;
    for (i in 0..10) {
        s4 = s4 + i * 2;
    }
    print(s4);

    let big = 0;
    for (i in 0..1000000000) {
        big = big + 1;
    }
    print(big);
    return 0;
}
"#,
        "1000\n310\n300\n11\n42\n4950\n5050\n95\n90\n1000000000",
    );
}

#[test]
fn non_foldable_raw_loops_parity() {
    assert_all_three_engines(
        r#"
fn main() {
    let c1 = 0;
    for (i in 0..1000) {
        if ((i & 1) == 0) {
            c1 = c1 + 1;
        }
    }
    print(c1);

    let h = 0;
    for (i in 0..1000) {
        h = h ^ (i + 7);
    }
    print(h);

    let w = 0;
    let j = 0;
    while (j < 1000) {
        w = w + (j & 3);
        j = j + 1;
    }
    print(w);

    let k = 0;
    let acc = 0;
    while (k < 200) {
        k = k + 1;
        if ((k % 3) == 0) {
            continue;
        }
        if (k == 150) {
            break;
        }
        acc = acc ^ k;
    }
    print(acc);

    let ns = 0;
    for (a in 0..40) {
        for (b in 0..40) {
            ns = ns + ((a ^ b) & 1);
        }
    }
    print(ns);
    return 0;
}
"#,
        "500\n1000\n1500\n205\n800",
    );
}

#[test]
fn int128_and_uint128_loops_parity() {
    assert_all_three_engines(
        r#"
fn main() {
    let a: i128 = 0;
    for (i in 0..1000) {
        a = a + (i ^ 3);
    }
    print(a);

    let b: u128 = 0;
    for (j in 0..1000) {
        if ((j & 1) == 0) {
            b = b + 2;
        }
    }
    print(b);
    return 0;
}
"#,
        "499500\n1000",
    );
}

#[test]
fn for_range_inclusive_and_break_continue_parity() {
    assert_all_three_engines(
        r#"
fn main() {
    let b1 = 0;
    for (i in 0..20) {
        if ((i & 1) == 0) {
            continue;
        }
        b1 = b1 + i;
    }
    print(b1);

    let b2 = 0;
    for (i in 0...5) {
        if (i >= 0) {
            b2 = b2 + i;
        }
    }
    print(b2);

    let b3 = 0;
    for (i in 0..100) {
        if (i == 7) {
            break;
        }
        b3 = b3 + i;
    }
    print(b3);
    return 0;
}
"#,
        "100\n15\n21",
    );
}

#[test]
fn reduction_tail_lengths_all_ops_parity() {
    // Exhaustively test unroll factor 4 boundary lengths: 0..=9 and 15..=17
    // across +, ^, &, |, *, and branchless if (+/- 1) with non-zero initial values.
    let mut src = String::from("fn main() {\n");
    let mut expected = Vec::new();
    for &n in &[0i64, 1, 2, 3, 4, 5, 6, 7, 8, 9, 15, 16, 17] {
        let mut s_add = 10i64;
        let mut s_xor = 0x55i64;
        let mut s_and = 0xffi64;
        let mut s_or = 0x100i64;
        let mut s_mul = 2i64;
        let mut s_if_inc = 7i64;
        let mut s_if_dec = 100i64;
        for i in 0..n {
            s_add = s_add.wrapping_add(i + 3);
            s_xor ^= i + 7;
            s_and &= i | 0xaa;
            s_or |= (i * 3) & 0x3f;
            s_mul = s_mul.wrapping_mul((i & 1) + 1);
            if (i & 1) == 0 {
                s_if_inc += 1;
            }
            if (i & 1) == 1 {
                s_if_dec -= 1;
            }
        }
        src.push_str(&format!(
            "    {{\n\
                 let a = 10; let x = 85; let d = 255; let o = 256; let m = 2; let p = 7; let q = 100;\n\
                 for (i in 0..{n}) {{ a = a + (i + 3); }}\n\
                 for (i in 0..{n}) {{ x = x ^ (i + 7); }}\n\
                 for (i in 0..{n}) {{ d = d & (i | 170); }}\n\
                 for (i in 0..{n}) {{ o = o | ((i * 3) & 63); }}\n\
                 for (i in 0..{n}) {{ m = m * ((i & 1) + 1); }}\n\
                 for (i in 0..{n}) {{ if ((i & 1) == 0) {{ p = p + 1; }} }}\n\
                 for (i in 0..{n}) {{ if ((i & 1) == 1) {{ q = q - 1; }} }}\n\
                 print(a); print(x); print(d); print(o); print(m); print(p); print(q);\n\
             }}\n"
        ));
        for v in [s_add, s_xor, s_and, s_or, s_mul, s_if_inc, s_if_dec] {
            expected.push(v.to_string());
        }
    }
    src.push_str("    return 0;\n}\n");
    assert_all_three_engines(&src, &expected.join("\n"));
}

#[test]
fn reduction_inclusive_negative_and_empty_ranges_parity() {
    assert_all_three_engines(
        r#"
fn main() {
    // Inclusive ranges across unroll boundary
    let a1 = 0; for (i in 0...0) { a1 = a1 ^ (i + 5); } print(a1);
    let a2 = 0; for (i in 0...2) { a2 = a2 ^ (i + 5); } print(a2);
    let a3 = 0; for (i in 0...3) { a3 = a3 ^ (i + 5); } print(a3);
    let a4 = 0; for (i in 0...4) { a4 = a4 ^ (i + 5); } print(a4);
    let a5 = 0; for (i in 0...7) { a5 = a5 + (i * 2); } print(a5);

    // Negative start ranges
    let n1 = 0; for (i in -5..5) { n1 = n1 + (i ^ 1); } print(n1);
    let n2 = 0; for (i in -7...1) { if ((i & 1) == 0) { n2 = n2 + 1; } } print(n2);

    // Empty and reversed ranges (must be no-ops)
    let e1 = 99; for (i in 5..5) { e1 = e1 + (i ^ 3); } print(e1);
    let e2 = 88; for (i in 10..5) { e2 = e2 ^ (i + 1); } print(e2);
    let e3 = 77; for (i in 5...4) { e3 = e3 + (i & 3); } print(e3);
    return 0;
}
"#,
        "5\n4\n12\n5\n56\n-5\n4\n99\n88\n77",
    );
}

#[test]
fn counted_while_and_flow_edge_cases_parity() {
    assert_all_three_engines(
        r#"
fn main() {
    // Canonical while with <=
    let j = 0;
    let w1 = 0;
    while (j <= 9) {
        w1 = w1 ^ (j + 3);
        j = j + 1;
    }
    print(w1);

    // Initially false while
    let k = 10;
    let w2 = 42;
    while (k < 5) {
        w2 = w2 + (k & 3);
        k = k + 1;
    }
    print(w2);

    // While with break and continue (must NOT be mis-transformed)
    let m = 0;
    let w3 = 0;
    while (m < 20) {
        m = m + 1;
        if ((m & 1) == 0) {
            continue;
        }
        if (m == 13) {
            break;
        }
        w3 = w3 + m;
    }
    print(w3);

    // While mutating bound inside body (must NOT hoist bound)
    let p = 0;
    let lim = 5;
    let w4 = 0;
    while (p < lim) {
        w4 = w4 + 1;
        if (p == 2) {
            lim = 8;
        }
        p = p + 1;
    }
    print(w4);
    return 0;
}
"#,
        "15\n42\n36\n8",
    );
}

#[test]
fn self_referencing_rhs_not_misreduced_parity() {
    assert_all_three_engines(
        r#"
fn main() {
    // RHS reads accumulator `x`: MUST NOT be 4-way split!
    let x = 1;
    for (i in 0..10) {
        x = x + x;
    }
    print(x);

    let y = 3;
    for (i in 0..12) {
        y = y ^ (y + i);
    }
    print(y);
    return 0;
}
"#,
        "1024\n2047",
    );
}

#[test]
fn div_mod_lea_and_conditional_select_parity() {
    assert_all_three_engines(
        r#"
fn pick(a: i64, b: i64) -> i64 {
    if (a > b) {
        return a * 5 + 3;
    }
    return b * 9 - 1;
}

fn main() {
    let sum = 0;
    for (i in 1..25) {
        let m3 = i * 3;
        let m5 = i * 5;
        let m9 = i * 9;
        let d3 = m3 / 3;
        let r7 = (m5 + m3) % 7;
        sum = sum + pick(d3, r7);
    }
    print(sum);

    // Non-power-of-two unsigned-style reductions
    let acc = 0;
    for (k in 0..100) {
        acc = acc + (k / 10) + (k % 10);
    }
    print(acc);
    return 0;
}
"#,
        "1632\n900",
    );
}

#[test]
fn float_loop_promotion_and_raw_array_parity() {
    assert_all_three_engines(
        r#"
fn main() {
    // Float accumulator in register-promoted loop
    let fsum = 0.0;
    for (i in 0..100) {
        fsum = fsum + (i * 0.5);
    }
    print(fsum);

    // Non-escaping fixed-raw array indexing
    let arr: [i64; 4; raw] = [10, 20, 30, 40];
    let total = 0;
    for (k in 0..4) {
        arr[k] = arr[k] + k;
        total = total + arr[k];
    }
    print(total);
    return 0;
}
"#,
        "2475.0\n106",
    );
}
