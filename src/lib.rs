// sql-eval: Embedded expression evaluator for DuckDB via ducklink.
//
// Registers `sql_eval(expression, args...)` as a scalar UDF.
// Each SQL row is passed to evalexpr with column values as variables.
//
// SQL usage:
//   FROM ducklink_load('sql_eval');
//   SELECT name, sql_eval('upper(trim(x))', name) FROM users;
//   SELECT sql_eval('a + b * c', a, b, c) FROM numbers;

use std::collections::HashMap;
use std::sync::{atomic::AtomicU32, Mutex, OnceLock};
use std::sync::atomic::Ordering;

use evalexpr::{HashMapContext, Value as EvalValue};

wit_bindgen::generate!({
    path: "./wit",
    world: "duckdb:extension/duckdb-extension",
});

use duckdb::extension::{catalog, runtime, types};
use duckdb::extension::column_types as __col;
use exports::duckdb::extension::{callback_dispatch, guest};

datalink_extcore::__columnar_bridge_conv!(types, __col);

struct SqlEvalExtension;

impl guest::Guest for SqlEvalExtension {
    fn load() -> Result<types::Loadresult, types::Duckerror> {
        register_sql_eval()?;
        Ok(types::Loadresult {
            name: "sql_eval".into(),
            version: Some(env!("CARGO_PKG_VERSION").into()),
            requires: Vec::new().into(),
        })
    }

    fn reconfigure(_keys: Vec<String>) -> Result<bool, types::Duckerror> {
        Ok(false)
    }

    fn shutdown() -> Result<bool, types::Duckerror> {
        Ok(false)
    }
}

impl callback_dispatch::Guest for SqlEvalExtension {
    fn call_scalar_batch_col(
        _handle: u32,
        args: Vec<callback_dispatch::Colvec>,
        ctx: types::Invokeinfo,
    ) -> Result<callback_dispatch::Colvec, types::Duckerror> {
        let base = ctx.rowindex.unwrap_or(0);
        let rows = __bridge_colvecs_to_rows(&args);
        let mut out = Vec::with_capacity(rows.len());
        for (i, a) in rows.into_iter().enumerate() {
            let row_ctx = types::Invokeinfo {
                rowindex: Some(base + i as u64),
                iswindow: ctx.iswindow,
            };
            out.push(Self::call_scalar(0, a, row_ctx)?);
        }
        Ok(__bridge_vals_to_colvec(out))
    }

    fn call_aggregate_col(
        _handle: u32,
        _args: Vec<callback_dispatch::Colvec>,
    ) -> Result<types::Duckvalue, types::Duckerror> {
        Err(types::Duckerror::Unsupported("no aggregates".into()))
    }

    fn call_cast_col(
        _handle: u32,
        _arg: callback_dispatch::Colvec,
    ) -> Result<callback_dispatch::Colvec, types::Duckerror> {
        Err(types::Duckerror::Unsupported("no casts".into()))
    }

    fn call_scalar(
        _handle: u32,
        args: Vec<types::Duckvalue>,
        _ctx: types::Invokeinfo,
    ) -> Result<types::Duckvalue, types::Duckerror> {
        // args[0] = expression string, args[1..] = column values
        let expr_str = match args.first() {
            Some(types::Duckvalue::Text(s)) => s.clone(),
            _ => return Err(types::Duckerror::Invalidargument(
                "sql_eval(expr, args...) — first arg must be VARCHAR".into()
            )),
        };

        let mut ctx = HashMapContext::new();
        // Bind column values as variables: $1, $2, $3, ...
        for (i, arg) in args.iter().skip(1).enumerate() {
            let name = format!("${}", i + 1);
            let val = duckval_to_eval(arg);
            ctx.set_value(name, val)
                .map_err(|e| types::Duckerror::Internal(format!("bind error: {e}")))?;
        }

        match evalexpr::eval_with_context(&expr_str, &ctx) {
            Ok(v) => Ok(eval_to_duckval(&v)),
            Err(e) => Err(types::Duckerror::Invalidargument(format!("eval: {e}"))),
        }
    }

    fn call_table(
        _handle: u32,
        _args: Vec<types::Duckvalue>,
    ) -> Result<types::Resultset, types::Duckerror> {
        Err(types::Duckerror::Unsupported("no tables".into()))
    }

    fn call_pragma(
        _handle: u32,
        _args: Vec<types::Duckvalue>,
    ) -> Result<Option<types::Duckvalue>, types::Duckerror> {
        Err(types::Duckerror::Unsupported("no pragmas".into()))
    }

    fn call_cast(_handle: u32, _value: types::Duckvalue) -> Result<types::Duckvalue, types::Duckerror> {
        Err(types::Duckerror::Unsupported("no casts".into()))
    }
}

export!(SqlEvalExtension);

fn register_sql_eval() -> Result<(), types::Duckerror> {
    let capability = runtime::get_capability(types::Capabilitykind::Scalar)
        .ok_or_else(|| types::Duckerror::Internal("no scalar capability".into()))?;
    let registry = match capability {
        runtime::Capability::Scalar(r) => r,
        _ => return Err(types::Duckerror::Internal("unexpected capability".into())),
    };

    let handle = NEXT_SCALAR_HANDLE.fetch_add(1, Ordering::Relaxed);
    scalar_handlers()
        .lock()
        .map_err(|_| types::Duckerror::Internal("lock poisoned".into()))?
        .insert(handle, ScalarHandler::Eval);

    let callback = runtime::ScalarCallback::new(handle);
    let args = vec![
        runtime::Funcarg { name: Some("expression".into()), logical: types::Logicaltype::Text },
        runtime::Funcarg { name: Some("args".into()), logical: types::Logicaltype::Text },
    ];
    let opts = runtime::Funcopts {
        description: Some("Evaluates an expression with column values as variables ($1, $2, ...)".into()),
        tags: vec!["expression".into(), "eval".into()],
        attributes: types::Funcflags::empty(),
    };
    registry.register("sql_eval", &args, &types::Logicaltype::Text, callback, Some(&opts))?;
    Ok(())
}

// Type bridge: DuckDB value → evalexpr value
fn duckval_to_eval(v: &types::Duckvalue) -> EvalValue {
    match v {
        types::Duckvalue::Int64(i) => EvalValue::Int(*i),
        types::Duckvalue::Float64(f) => EvalValue::Float(*f),
        types::Duckvalue::Text(s) => EvalValue::String(s.clone()),
        types::Duckvalue::Boolean(b) => EvalValue::Boolean(*b),
        types::Duckvalue::Null => EvalValue::Empty,
        _ => EvalValue::Empty,
    }
}

fn eval_to_duckval(v: &EvalValue) -> types::Duckvalue {
    match v {
        EvalValue::Int(i) => types::Duckvalue::Int64(*i),
        EvalValue::Float(f) => types::Duckvalue::Float64(*f),
        EvalValue::Boolean(b) => types::Duckvalue::Boolean(*b),
        EvalValue::String(s) => types::Duckvalue::Text(s.clone()),
        EvalValue::Tuple(t) => {
            let items: Vec<String> = t.iter().map(|v| format!("{v}")).collect();
            types::Duckvalue::Text(items.join(", "))
        }
        EvalValue::Empty => types::Duckvalue::Null,
    }
}

#[derive(Clone, Copy)]
enum ScalarHandler { Eval }

static NEXT_SCALAR_HANDLE: AtomicU32 = AtomicU32::new(1);
static SCALAR_HANDLERS: OnceLock<Mutex<HashMap<u32, ScalarHandler>>> = OnceLock::new();

fn scalar_handlers() -> &'static Mutex<HashMap<u32, ScalarHandler>> {
    SCALAR_HANDLERS.get_or_init(|| Mutex::new(HashMap::new()))
}
