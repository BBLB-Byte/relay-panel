# Repository Test Parity

The SQLite and PostgreSQL repository test suites are kept in lockstep by
`scripts/check-repo-test-parity.sh`.

## Contract

- SQLite tests live in `crates/panel/src/db/sqlite_repo/tests.rs`.
- PostgreSQL tests live in `crates/panel/src/db/pg_repo/tests.rs` and use a `pg_`
  prefix; the checker strips that prefix before comparing names.
- A test that intentionally exists on only one backend must be documented in
  `scripts/repo-test-parity-allowlist.txt` with a reason.
- PG tests run against `TEST_PG_URL` in CI and return early when it is unset.

## Running

```bash
scripts/check-repo-test-parity.sh
scripts/check-repo-test-parity.sh -v
```

The refactor check invokes the same script, so a single-backend test addition
or deletion without a matching counterpart fails CI.
