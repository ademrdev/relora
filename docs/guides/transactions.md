---
title: Transactions, retry and timeouts
kind: guide
status: accepted
created: 2026-12-31
updated: 2026-12-31
---

# Transactions, retry and timeouts

## Closure transactions

`db.transaction(...)` commits on `Ok` and rolls back on `Err`. The
closure receives the transaction handle; pass it wherever you would
pass `&db`.

```rust
// Fragment, assuming a Postgres `db` and a `User` model.
db.transaction(async |tx| {
    User::insert(tx, NewUser {
        email: "grace@example.com".to_owned(),
        age: 85,
    }).await?;
    Ok(())
}).await
```

## Retry and statement timeout (Postgres)

`db.transaction_retry(retry, f)` (and
`transaction_with_retry(options, retry, f)` to also set `TxOptions`)
retries the *whole* transaction only on serialization failure
(SQLSTATE 40001) or deadlock (40P01) — including when the error
surfaces at `COMMIT` — with bounded attempts and exponential backoff
with jitter (`relora::postgres::RetryOptions`; default 5 attempts
total, 10ms initial backoff doubling to a 1s cap, hard caps
100 attempts / 60s backoff). No other error retries. The closure is
`AsyncFnMut` and may run several times with a fresh transaction each
attempt: re-read state inside it, and keep non-transactional side
effects idempotent or defer them until it returns `Ok`.

`TxOptions::statement_timeout` applies a per-transaction timeout via
`SET LOCAL statement_timeout` (overrides the pool-level
`DatabaseOptions::statement_timeout` for that transaction only; zero
is rejected, sub-millisecond rounds up to 1ms; exceeding it is
`Error::QueryTimeout`).

## Errors and cancellation inside a transaction

Catching a statement error inside a transaction and returning `Ok`
does not commit: any statement error aborts the transaction in
Postgres, so commit rolls back and returns the original error (a
caught 40001/40P01 therefore still retries). Recover inside a
transaction with `tx.savepoint(...)`, which rolls back to before the
error and restores the outer transaction.

Caught cancellation is handled the same way: a statement future
dropped mid-flight inside a transaction (client-side timeout,
`select!` loss) and then `Ok` does not commit — commit rolls back
with `Error::UnknownOutcome` (or the statement's actual error when
it is drained), because the statement may still fail server-side.
Inside a savepoint it is savepoint-scoped; cancelling the savepoint
future itself poisons the whole transaction. `UnknownOutcome` does
not auto-retry.

Dropping or aborting a transaction rolls it back and never commits
partial work, but cancelling mid-statement does not interrupt the
statement server-side (sqlx sends no cancel request) — that pooled
connection stays busy until the statement finishes, so a
`statement_timeout` is recommended where cancellation is expected.
Cancellation racing `COMMIT` itself is unknowable (it may have
committed); reconcile with idempotency keys.

## SQLite

SQLite transactions support savepoints and an immediate mode
(`TxOptions::immediate()`) that excludes all writers database-wide;
there is no row-level locking or `SKIP LOCKED` queue pattern. A
statement error does not abort the whole transaction (unlike
Postgres) — use savepoints to roll back just the fallible part.
Contention past `busy_timeout` (default 5s) surfaces as retryable
`Error::LockTimeout`. There is no SQLite transaction-retry helper
yet.
