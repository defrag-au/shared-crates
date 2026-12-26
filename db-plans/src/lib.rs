//! Query-plan guards for SQLite-backed stores.
//!
//! Workers' `SqlStorage` and D1 exist only on Cloudflare, so the statements a
//! Durable Object or a D1 store runs are exercised here against real SQLite. A
//! test seeds a database big enough that the planner has a choice, then checks
//! the shape of `EXPLAIN QUERY PLAN`: no unindexed table scan, no temp b-tree
//! for an `ORDER BY`, and the index the query is supposed to use.
//!
//! This crate is for tests. Depend on it under `[dev-dependencies]` so
//! `rusqlite` never reaches a wasm build.
//!
//! ```
//! use db_plans::Harness;
//!
//! let db = Harness::with_schema(&[
//!     "CREATE TABLE t (id INTEGER PRIMARY KEY, k TEXT NOT NULL)",
//!     "CREATE INDEX idx_t_k ON t(k)",
//! ]);
//! db.seed("INSERT INTO t (k) VALUES ('a'), ('b')");
//!
//! let plan = db.plan("SELECT id FROM t WHERE k = ?");
//! plan.assert_no_unindexed_scan();
//! plan.assert_uses("idx_t_k");
//! ```

use std::collections::BTreeSet;

use rusqlite::{Connection, StatementStatus, params_from_iter};

/// A bind for [`Harness::steps`].
pub use rusqlite::types::Value;

/// A seeded, in-memory SQLite database.
pub struct Harness {
    conn: Connection,
}

impl Harness {
    /// An empty database with no schema.
    #[must_use]
    pub fn empty() -> Self {
        Self {
            conn: Connection::open_in_memory().expect("open in-memory SQLite"),
        }
    }

    /// A database with `statements` applied in order.
    #[must_use]
    pub fn with_schema(statements: &[&str]) -> Self {
        let harness = Self::empty();
        for statement in statements {
            harness.exec(statement);
        }
        harness
    }

    /// Apply one statement, panicking with the statement on failure.
    pub fn exec(&self, statement: &str) {
        self.conn
            .execute(statement, [])
            .unwrap_or_else(|e| panic!("apply `{statement}`: {e}"));
    }

    /// Apply a batch of statements — a seed, usually.
    pub fn seed(&self, batch: &str) {
        self.conn
            .execute_batch(batch)
            .unwrap_or_else(|e| panic!("seed: {e}"));
    }

    /// Explain `sql` with every placeholder bound to one.
    ///
    /// The plan depends on the binds, and SQLite checks the count before
    /// stepping, so a placeholder left unbound is an error rather than a
    /// different plan. One, not zero, so a range predicate still plans as one.
    #[must_use]
    pub fn plan(&self, sql: &str) -> Plan {
        let explain = format!("EXPLAIN QUERY PLAN {sql}");
        let mut stmt = self
            .conn
            .prepare(&explain)
            .unwrap_or_else(|e| panic!("prepare plan for `{sql}`: {e}"));
        let binds = vec![Value::Integer(1); stmt.parameter_count()];

        let lines = stmt
            .query_map(params_from_iter(binds), |row| row.get::<_, String>(3))
            .unwrap_or_else(|e| panic!("run plan for `{sql}`: {e}"))
            .map(Result::unwrap)
            .collect();

        let tables = self.table_names();

        Plan { lines, tables }
    }

    /// The virtual-machine steps `sql` takes to run to completion with `binds`.
    ///
    /// A plan cannot tell a bounded index range from one that walks every
    /// entry a key has: `COUNT(*) WHERE k = ?` is a `SEARCH` either way, and
    /// reads as many rows as `k` has. Steps grow with the rows a statement
    /// touches, so a test that runs it against a small seed and a large one
    /// and compares them catches a read that grows with the table — what a
    /// per-row-read bill charges for.
    #[must_use]
    pub fn steps(&self, sql: &str, binds: &[Value]) -> u64 {
        let mut stmt = self
            .conn
            .prepare(sql)
            .unwrap_or_else(|e| panic!("prepare `{sql}`: {e}"));
        let mut rows = stmt
            .query(params_from_iter(binds.iter()))
            .unwrap_or_else(|e| panic!("run `{sql}`: {e}"));
        while rows
            .next()
            .unwrap_or_else(|e| panic!("step `{sql}`: {e}"))
            .is_some()
        {}
        drop(rows);
        u64::try_from(stmt.get_status(StatementStatus::VmStep)).unwrap_or(0)
    }

    /// The first column of the first row of `sql`, as an integer: for a test
    /// that checks what a write (or a trigger) left behind.
    #[must_use]
    pub fn scalar(&self, sql: &str) -> i64 {
        self.conn
            .query_row(sql, [], |row| row.get(0))
            .unwrap_or_else(|e| panic!("read `{sql}`: {e}"))
    }

    /// The base tables in the schema. A `SCAN` of a name that is not one of
    /// these is a CTE (or a one-row constant), not a table scan.
    fn table_names(&self) -> BTreeSet<String> {
        let mut stmt = self
            .conn
            .prepare("SELECT name FROM sqlite_master WHERE type = 'table'")
            .expect("list tables");

        stmt.query_map([], |row| row.get::<_, String>(0))
            .expect("list tables")
            .map(Result::unwrap)
            .collect()
    }
}

/// The detail lines of an `EXPLAIN QUERY PLAN`, in plan order.
pub struct Plan {
    lines: Vec<String>,
    tables: BTreeSet<String>,
}

impl Plan {
    /// The plan lines as SQLite printed them.
    #[must_use]
    pub fn lines(&self) -> &[String] {
        &self.lines
    }

    /// Fail on a scan of a table with no index behind it.
    ///
    /// `SCAN ... USING INDEX` is an index walk and is allowed. A `SCAN` whose
    /// subject is not a base table is a materialised CTE or a constant row, and
    /// the work that bounded it is elsewhere in the plan.
    pub fn assert_no_unindexed_scan(&self) {
        for line in &self.lines {
            let line = line.trim();
            if !line.starts_with("SCAN ") || line.contains("USING") {
                continue;
            }

            let subject = line
                .strip_prefix("SCAN ")
                .and_then(|rest| rest.split_whitespace().next())
                .unwrap_or_default();

            if subject.starts_with('(') || !self.tables.contains(subject) {
                continue;
            }

            panic!("unindexed table scan in plan: {line}\n{:#?}", self.lines);
        }
    }

    /// Fail when an `ORDER BY` cannot be served by an index.
    pub fn assert_no_order_sort(&self) {
        assert!(
            !self
                .lines
                .iter()
                .any(|line| line.contains("USE TEMP B-TREE FOR ORDER BY")),
            "ORDER BY needed a temp b-tree:\n{:#?}",
            self.lines
        );
    }

    /// Fail unless the plan names `index`.
    pub fn assert_uses(&self, index: &str) {
        assert!(
            self.lines.iter().any(|line| line.contains(index)),
            "expected {index} in plan:\n{:#?}",
            self.lines
        );
    }
}

#[cfg(test)]
mod tests {
    use super::Harness;

    const SCHEMA: &[&str] = &[
        "CREATE TABLE t (id INTEGER PRIMARY KEY, k TEXT NOT NULL, v INTEGER NOT NULL)",
        "CREATE INDEX idx_t_k ON t(k)",
    ];

    fn seeded() -> Harness {
        let db = Harness::with_schema(SCHEMA);
        db.seed(
            "WITH RECURSIVE n(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM n WHERE x < 200)
             INSERT INTO t (k, v)
             SELECT printf('k%03d', x), 1000 + x FROM n;",
        );
        db
    }

    #[test]
    fn an_indexed_read_passes() {
        let plan = seeded().plan("SELECT id FROM t WHERE k = ?");

        plan.assert_no_unindexed_scan();
        plan.assert_uses("idx_t_k");
    }

    #[test]
    fn an_index_walk_is_not_an_unindexed_scan() {
        // `SCAN t USING INDEX idx_t_k` serves the order; it is not a table scan.
        let plan = seeded().plan("SELECT k FROM t ORDER BY k");

        plan.assert_no_unindexed_scan();
        plan.assert_no_order_sort();
        plan.assert_uses("idx_t_k");
    }

    #[test]
    fn a_cte_scan_is_allowed() {
        // A materialised CTE is scanned by name; the inner query is what the
        // index has to serve.
        let plan = seeded().plan(
            "WITH recent AS MATERIALIZED (SELECT id FROM t WHERE k = ?)
             SELECT id FROM recent",
        );

        plan.assert_no_unindexed_scan();
        plan.assert_uses("idx_t_k");
    }

    #[test]
    fn steps_tell_a_bounded_read_from_one_that_counts_every_entry() {
        let small = seeded();
        let large = Harness::with_schema(SCHEMA);
        large.seed(
            "WITH RECURSIVE n(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM n WHERE x < 4000)
             INSERT INTO t (k, v) SELECT 'k', x FROM n;",
        );
        small.seed(
            "WITH RECURSIVE n(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM n WHERE x < 40)
             INSERT INTO t (k, v) SELECT 'k', x FROM n;",
        );
        let key = [super::Value::Text("k".into())];

        // Both plan as a search of `idx_t_k`; only one of them reads every entry.
        let count = "SELECT COUNT(*) FROM t WHERE k = ?1";
        assert!(large.steps(count, &key) > 10 * small.steps(count, &key));
        let one = "SELECT id FROM t WHERE k = ?1 LIMIT 1";
        assert_eq!(large.steps(one, &key), small.steps(one, &key));
        assert_eq!(large.scalar("SELECT COUNT(*) FROM t WHERE k = 'k'"), 4000);
    }

    #[test]
    #[should_panic(expected = "unindexed table scan in plan")]
    fn a_bare_table_scan_is_rejected() {
        let plan = seeded().plan("SELECT id FROM t WHERE v = ?");

        plan.assert_no_unindexed_scan();
    }

    #[test]
    #[should_panic(expected = "temp b-tree")]
    fn an_unordered_read_is_rejected() {
        let plan = seeded().plan("SELECT id FROM t ORDER BY v");

        plan.assert_no_order_sort();
    }

    #[test]
    #[should_panic(expected = "expected idx_t_k")]
    fn a_read_of_the_wrong_index_is_rejected() {
        let plan = seeded().plan("SELECT k FROM t WHERE id = ?");

        plan.assert_uses("idx_t_k");
    }
}
