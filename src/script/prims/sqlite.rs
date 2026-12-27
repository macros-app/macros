//! Embedded SQLite (bundled, with FTS5).

use super::*;
use net::{Handles, last_error, or_report, set_last_error};

/// Open SQLite connections, keyed by the id `sqlite-open` hands to Scheme.
/// `Connection` is `Send` (engine-thread only), so a Mutex keeps the static
/// sound. Shares the socket id source so every handle id is globally unique.
static SQLITE: Handles<rusqlite::Connection> = Handles::new();

/// Convert a Scheme bind-parameter list into typed SQLite values.
/// Accepts strings, symbols, integers, finite floats, and booleans; rejects
/// unsupported values instead of silently dropping them (which previously made
/// `sqlite-exec` fall through to `execute_batch` and bind `NULL`s).
fn sql_params(val: &macros_scheme::SchemeValue) -> Result<Vec<rusqlite::types::Value>, String> {
    use macros_scheme::SchemeValue;
    use rusqlite::types::Value as SqlVal;
    let Some(list) = val.as_list() else {
        return Err("expected a list of bind parameters".into());
    };
    let mut out = Vec::with_capacity(list.len());
    for item in list {
        let v = match item {
            SchemeValue::String(s) | SchemeValue::Symbol(s) => SqlVal::Text(s.clone()),
            SchemeValue::Int(i) => SqlVal::Integer(*i),
            SchemeValue::Float(f) if f.is_finite() => SqlVal::Real(*f),
            SchemeValue::Rational(r) if r.to_f64().is_finite() => SqlVal::Real(r.to_f64()),
            SchemeValue::Bool(b) => SqlVal::Integer(i64::from(*b)),
            other => {
                return Err(format!(
                    "unsupported SQL bind parameter (expected string, number, or boolean): {other:?}"
                ));
            }
        };
        out.push(v);
    }
    Ok(out)
}

pub(in crate::script) fn register(reg: &mut Registrar, _ctx: &EngineShared) {
    reg.section(Section::Sqlite);
    // --- SQLite (generic embedded database; bundled, with FTS5) -----------
    // A real database for Scheme packages — a full-text search index, a
    // relational store, whatever. Blocking, engine-thread (like the socket
    // family). Bundled SQLite ships FTS5, so `CREATE VIRTUAL TABLE … USING
    // fts5(…)` + `… MATCH ?` give BM25-ranked full-text search with no extra
    // dependency. Params are bound (never string-spliced), so untrusted text
    // is injection-safe.
    //
    //   (sqlite-open path)          → db id, 0 on failure (":memory:" ok)
    //   (sqlite-exec db sql params) → #t; runs one or more statements. With an
    //     EMPTY params list, `sql` may contain several `;`-separated statements
    //     (schema setup); with params, it is ONE statement and `params` (a list
    //     of strings, numbers, or booleans) binds ?1, ?2, … in order.
    //   (sqlite-query db sql params)→ rows of a SELECT: a list of strings, one
    //     per row, columns joined by US (0x1f); NULLs become "". Bind like exec.
    //   (sqlite-close db)           → #t if the id existed
    //   (sqlite-last-error)         → the most recent failure text
    reg.register_fn("sqlite-open", |path: String| -> usize {
        let expanded = if path == ":memory:" {
            path
        } else {
            crate::util::expand_tilde(&path)
        };
        let conn = rusqlite::Connection::open(&expanded)
            .map_err(|e| format!("sqlite-open {expanded}: {e}"));
        or_report(conn.map(|c| SQLITE.insert(c)), 0)
    });
    // `(sqlite-exec db sql params)` → #t on success. With an empty params list,
    // `sql` may contain multiple `;`-separated statements; with params (strings,
    // symbols, ints, finite floats, booleans), binds ?1, ?2, … in order.
    reg.register_fn(
        "sqlite-exec",
        |NonNeg(id): NonNeg, sql: String, params: macros_scheme::SchemeValue| -> bool {
            let ps = match sql_params(&params) {
                Ok(ps) => ps,
                Err(e) => {
                    set_last_error(format!("sqlite-exec: {e}"));
                    return false;
                }
            };
            let conns = SQLITE.lock();
            let Some(conn) = conns.get(&id) else {
                set_last_error(format!("sqlite-exec: no db {id}"));
                return false;
            };
            let result = if ps.is_empty() {
                // No binds → allow a multi-statement batch (schema setup).
                conn.execute_batch(&sql)
            } else {
                conn.execute(&sql, rusqlite::params_from_iter(ps.iter()))
                    .map(|_| ())
            };
            or_report(
                result
                    .map(|()| true)
                    .map_err(|e| format!("sqlite-exec: {e}")),
                false,
            )
        },
    );
    // `(sqlite-query db sql params)` → list of rows from a SELECT, columns
    // joined by ASCII US (0x1f), NULLs as "". Binds `params` like `sqlite-exec`.
    reg.register_fn(
        "sqlite-query",
        |NonNeg(id): NonNeg, sql: String, params: macros_scheme::SchemeValue| -> Vec<String> {
            let ps = match sql_params(&params) {
                Ok(ps) => ps,
                Err(e) => {
                    set_last_error(format!("sqlite-query: {e}"));
                    return Vec::new();
                }
            };
            let conns = SQLITE.lock();
            let Some(conn) = conns.get(&id) else {
                set_last_error(format!("sqlite-query: no db {id}"));
                return Vec::new();
            };
            let mut stmt = match conn.prepare(&sql) {
                Ok(s) => s,
                Err(e) => {
                    set_last_error(format!("sqlite-query: {e}"));
                    return Vec::new();
                }
            };
            let ncol = stmt.column_count();
            let rows = stmt.query_map(rusqlite::params_from_iter(ps.iter()), |row| {
                let mut cells: Vec<String> = Vec::with_capacity(ncol);
                for i in 0..ncol {
                    // Coerce any column type to text; NULL → "".
                    let v: rusqlite::types::Value = row.get(i)?;
                    cells.push(match v {
                        rusqlite::types::Value::Null => String::new(),
                        rusqlite::types::Value::Integer(n) => n.to_string(),
                        rusqlite::types::Value::Real(f) => f.to_string(),
                        rusqlite::types::Value::Text(s) => s,
                        rusqlite::types::Value::Blob(b) => String::from_utf8_lossy(&b).into_owned(),
                    });
                }
                Ok(cells.join("\u{1f}"))
            });
            let rows = rows
                .and_then(|iter| iter.collect::<Result<Vec<_>, _>>())
                .map_err(|e| format!("sqlite-query: {e}"));
            or_report(rows, Vec::new())
        },
    );
    // `(sqlite-close db)` → #t if handle `db` existed and was closed.
    reg.register_fn("sqlite-close", |NonNeg(id): NonNeg| -> bool {
        SQLITE.remove(id)
    });
    // `(sqlite-last-error)` → most recent SQLite error text, or "".
    reg.register_fn("sqlite-last-error", last_error);
}
