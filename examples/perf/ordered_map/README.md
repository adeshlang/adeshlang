# Ordered map insertion

Compile the same driver against both versions of the map. Keep the driver in
place when comparing with a version that predates this example. For example,
copy this directory to the same location in a separate worktree.

```sh
rustc --edition=2024 examples/perf/ordered_map/insert.rs -o /tmp/map-insert
/tmp/map-insert
valgrind --tool=callgrind --callgrind-out-file=/tmp/map-count /tmp/map-insert
```

The driver prepares 4,096 distinct borrowed keys once and inserts them via
the entry API into 32 preallocated maps. Checksum 128000. Alternate the
executables on an idle host and compare at least 10 runs after warmup.

On Linux x86-64 with rustc 1.100.1 in debug mode, 31 samples per version gave
a median of 44.52 ms at 67648d45 and 13.64 ms after reusing the vacant probe
slot and allocating the requested bucket capacity. Callgrind 3.24 counted
824.0 and 243.4 million instructions respectively. The collision regression
also checks that 32 reserved insertions hash the keys exactly 32 times.

This measures the compiler and interpreter map implementation. It does not
measure the linked runtime's separate FieldMap or the native quality gate.
