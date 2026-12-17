pub struct Case {
    pub name: &'static str,
    pub source: &'static str,
    pub expected: &'static str,
}

pub const CASES: &[Case] = &[
    Case {
        name: "linear_sum",
        source: "let i = 0; let sum = 0; while i < 1000 { sum = sum + i; i = i + 1; } print(sum);",
        expected: "499500",
    },
    Case {
        name: "nested_loops",
        source: "let i = 0; let count = 0; while i < 20 { let j = 0; while j < 30 { count = count + 1; j = j + 1; } i = i + 1; } print(count);",
        expected: "600",
    },
    Case {
        name: "function_calls",
        source: "fn twice(x: int): int { return x * 2; } let i = 0; let sum = 0; while i < 100 { sum = sum + twice(i); i = i + 1; } print(sum);",
        expected: "9900",
    },
    Case {
        name: "array_lookup",
        source: "let a = [3, 5, 7, 11]; let i = 0; let sum = 0; while i < 100 { sum = sum + a[i % 4]; i = i + 1; } print(sum);",
        expected: "650",
    },
];

pub const ENGINES: &[(&str, &str)] = &[
    ("interp", "--interp"),
    ("njit", "--njit"),
    ("adesh-njit", "--adesh-njit"),
];
