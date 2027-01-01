# Cleaning up with `defer`

`defer { ... }` runs its block when the surrounding block is left: at its end, or by
`return`, `break`, `continue` or an error. Several run in reverse order.

```adesh
fn copy_file() {
    print("open source");
    defer { print("close source"); }
    print("open target");
    defer { print("close target"); }
    print("copy");
}
copy_file();
```

```text output
open source
open target
copy
close target
close source
```

It belongs to its block, so in a loop it runs in every round:

```adesh
fn search(names, wanted: string): bool {
    for (name in names) {
        defer { print("checked", name); }
        if name == wanted { return true; }
    }
    return false;
}
print(search(["Ada", "Grace", "Alan"], "Grace"));
```

```text output
checked Ada
checked Grace
true
```

It also runs when an error passes:

```adesh
fn risky() {
    defer { print("released"); }
    throw new Error("failed");
}
try { risky(); } catch (e) { print(e.message); }
```

```text output
released
failed
```

If a class owns the resource, [`drop`](oop-guide.md#when-an-instance-goes-away)
saves you from writing `defer` at each use.
