# Testing Framework (`adesh test`)

Authoritative sources: `src/testing/`, `docs/toolchain/testing-guide.md`, `examples/testing/`.

- Syntax: `test fn my_test() { assert(cond, "msg"); assert_eq(a, b); assert_ne(a, b); }`
- Grouped suites: `test math { test fn add() { ... } }`
- Decorators & keywords: `@test`, `@ignore`, `@tag("...")`, `expect_fail`.
- Commands:
  - `adesh test tests/main.adesh`
  - `adesh test --list` / `--exact` / `--skip` / `--format json`
  - `adesh test --backend-check tests/main.adesh`
  - `adesh test --runtimes=interpreter,njit,aot,wasm`
- Workers use `64 MiB` stacks (`TEST_THREAD_STACK_SIZE`) for recursive interpreter execution.
