# Packages

A project has a file `adesh.adl`, which says what it is and what it needs, and
`adesh.lock.adl`, which records what was really used. `adl` works with both.

## Start

```bash
adl new my_app
cd my_app
adesh run src/main.adesh
```

`adl init` does the same in an existing folder.

## adesh.adl

```text
project {
  name = "my_app"
  version = 0.1.0
  template = app
}

compiler {
  backend = interpreter
  opt-level = debug
}

dependencies {
  my_lib = { version = "^0.1.0", path = "../my_lib" }
}
```

It is a format of its own, not TOML or JSON. `^0.1.0` accepts compatible newer
versions, and `path` uses a package from your disk.

| Command | What it does |
|---|---|
| `adl add NAME`, `adl remove NAME` | Changes the dependencies |
| `adl install` | Fetches them into `adl_modules` and writes the lock file |
| `adl update` | Takes newer compatible versions |
| `adl tree`, `adl why NAME` | Shows what needs what |
| `adl graph` | Draws it |
| `adl doctor` | Checks the setup |

In v0.4.0, `adl run` and `adl build` only print the build plan. Use `adesh run` and
`adesh build` for the program itself.

## adesh.lock.adl

`adl install` writes it. Commit it, so that everyone gets the same packages, and do
not edit it. Each package has its version, where it came from and a checksum:

```text
lock {
  version = "1"
  compiler-version = "0.4.0"
  package-id = "my_app"
  dependencies = [
    {
      package-id = "my_lib@0.1.0"
      name = "my_lib"
      version = "0.1.0"
      checksum = "b611dd4ed336b87e"
      source = { kind = "path", location = "../my_lib" }
    }
  ]
}
```

## What is built again

The package system integrates with AdeshLang's cryptographic cache:

```text
               Source Code ───► Source Hash ────┐
                                                │
          Public Signatures ───► Interface Hash ─┼──► ModuleFingerprint
                                                │            │
            Compiler Flags ───► Flags Hash ─────┤            ▼
                                                │     Incremental Cache
          Dependencies Map ───► Dep Hash Map ───┘   (Cache Hit / Rebuild)
```

- **Implementation-only changes**: Modifying a function's private body changes `source_hash`, triggering a rebuild of only that module. Downstream modules skip rebuilding because `interface_hash` is unchanged.
- **Interface changes**: Changing public structs or function signatures changes `interface_hash`, triggering an automatic rebuild of dependent modules.
