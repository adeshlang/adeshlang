# Design principles

1. The compiler remains independent of ADI.
2. Generated code is validated with `adesh check` and, when appropriate, execution.
3. Filesystem and process tools are permission-controlled.
4. Local and offline modes never silently contact cloud providers.
5. Documentation must match implemented syntax. Do not invent APIs.
