# Workflow: Create an AdeshLang Project

1. Scaffold with `adesh new my_app` (or `adesh init` in an existing directory). Both copy bundled `.agents/` knowledge notes into the project without overwriting existing files.
2. Check `adesh.adl` (block DSL, NOT TOML/JSON):
   ```adl
   project {
       name = "my_app"
       version = 0.1.0
   }
   compiler {
       backend = interpreter
   }
   ```
3. Write code in `src/main.adesh` following `language/syntax.md` and `skills/SKILLS.md`.
4. Validate with `adesh check src/main.adesh` and run with `adesh run src/main.adesh`.
5. Add tests using `test fn ... { assert_eq(...); }` and run `adesh test`.
