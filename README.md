# sql-eval

Embedded expression evaluator for DuckDB via ducklink.

> 🧪 Prototype for embedding scripting languages (Python, JS, Lua) as DuckDB UDFs through WASM components.

## SQL

```sql
FROM ducklink_load('sql_eval');

-- Column values as $1, $2, ...
SELECT sql_eval('$1 + $2 * $3', a, b, c) FROM numbers;

-- Simple transformations
SELECT name, sql_eval('upper(trim($1))', name) FROM users;
```

## Architecture

```
DuckDB SQL
  → ducklink (wasmtime)
    → sql-eval.wasm (this component)
      → evalexpr engine
        → result per row
```

The same architecture supports **any** embeddable interpreter:
- **MicroPython WASM** (~300KB) — Python UDFs in DuckDB
- **QuickJS WASM** (~500KB) — JavaScript UDFs  
- **Lua WASM** (~200KB) — Lua UDFs
- **Pyodide** (~8MB) — Full CPython + pandas/numpy

## Status

- ✅ evalexpr cross-compiles to wasm32-wasip2
- ✅ Standalone demo verifies per-row expression evaluation
- ✅ Component source complete (registration + dispatch + type bridge)
- ⏳ Needs ducklink monorepo for full `cargo component build`

## License

MIT
