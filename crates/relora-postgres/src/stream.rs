//! Row streaming for `Database` and `Transaction`.
//!
//! A producer task owns the connection (a pooled connection, or
//! the transaction's connection under its mutex) and decodes
//! rows from sqlx's fetch stream one at a time, forwarding them
//! through a bounded channel. The consumer-facing stream is the
//! channel receiver, so delivery is poll-driven: the producer
//! can run at most [`STREAM_BUFFER`] rows ahead of the
//! consumer (backpressure), and memory stays bounded however
//! large the result. The server may still run ahead into
//! socket buffers — sqlx executes with no portal row limit and
//! Relora opens no server-side cursor — so streaming bounds
//! client memory, not server work.
//!
//! The producer is spawned lazily on first poll, so building a
//! stream acquires no connection and executes nothing, and a
//! stream dropped before first poll never runs. Dropping the
//! stream later closes the channel; the producer notices —
//! while waiting for the next row, while waiting to acquire a
//! pooled connection, and while waiting for the transaction
//! mutex — and exits, releasing the connection back to the
//! pool / transaction. The in-flight statement is not
//! cancelled server-side (sqlx sends no Postgres cancel
//! request). Inside a transaction every producer exit after
//! the statement starts — consumer drop, terminal decode or
//! database error — drains it to completion and records any
//! statement error, so commit cannot silently roll back
//! over a late stream error; producer death (panic/abort)
//! records an unknown abort instead (see `produce_on`).
//!
//! Clean completion is explicit: the producer wrapper sends a
//! terminal `Done` marker after the producer finishes, and
//! only that marker ends the stream with `None`. If the
//! channel closes without it (producer task panicked or was
//! aborted), the consumer receives one terminal `Err` instead
//! of a clean-looking `None` over a truncated result (audit
//! MEDIUM).

use std::future::{Future, poll_fn};
use std::pin::Pin;
use std::task::{Context, Poll};

use relora_core::{Error, Model, ModelStream, Result, Stream, Value};
use sqlx::postgres::PgConnection;
use tokio::sync::mpsc::{Receiver, Sender, channel};

use crate::decode::decode_row;
use crate::error_map::map_error;
use crate::execute::bound_query;

/// Rows the producer may run ahead of the consumer. Small
/// enough to bound memory (16 decoded models), large enough to
/// keep the socket busy while the consumer processes a row.
pub(crate) const STREAM_BUFFER: usize = 16;

/// One channel message from producer to consumer. `Done` is
/// the only clean end-of-stream signal; a closed channel
/// without it means the producer died.
pub(crate) enum StreamItem<M> {
    /// One decoded row, or the terminal error item.
    Row(Result<M>),
    /// Producer finished normally (result exhausted, terminal
    /// error already sent, or consumer went away).
    Done,
}

/// Consumer side of a spawned producer: the channel receiver,
/// plus the not-yet-spawned producer future.
struct SpawnedStream<M> {
    receiver: Receiver<StreamItem<M>>,
    producer: Option<Pin<Box<dyn Future<Output = ()> + Send>>>,
    /// `true` once `Done`, the producer-death error, or the
    /// no-runtime error has been delivered; the stream then
    /// returns `None` forever.
    finished: bool,
}

impl<M> Stream for SpawnedStream<M> {
    type Item = Result<M>;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        // `SpawnedStream` is `Unpin` (receiver plus boxed
        // future), so the pin projection is a plain `get_mut`.
        let this = self.get_mut();
        if this.finished {
            return Poll::Ready(None);
        }
        if let Some(producer) = this.producer.take() {
            if let Ok(handle) = tokio::runtime::Handle::try_current() {
                handle.spawn(producer);
            } else {
                // No runtime to spawn the producer on: fail
                // as one terminal item instead of panicking.
                this.finished = true;
                return Poll::Ready(Some(Err(Error::invalid_config(
                    "fetch_stream must be polled inside a Tokio runtime",
                ))));
            }
        }
        match this.receiver.poll_recv(cx) {
            Poll::Pending => Poll::Pending,
            Poll::Ready(Some(StreamItem::Row(item))) => {
                // The first Err item is terminal: end after
                // it even if the producer then dies without
                // sending Done.
                if item.is_err() {
                    this.finished = true;
                }
                Poll::Ready(Some(item))
            }
            Poll::Ready(Some(StreamItem::Done)) => {
                this.finished = true;
                Poll::Ready(None)
            }
            Poll::Ready(None) => {
                // Channel closed with no `Done`: the producer
                // task panicked or was aborted mid-result.
                // Surface a terminal error — a truncated
                // stream must never look complete.
                this.finished = true;
                Poll::Ready(Some(Err(Error::Database(Box::new(
                    relora_core::DatabaseError {
                        operation: "stream rows".to_owned(),
                        sqlstate: None,
                        constraint: None,
                        table: None,
                        column: None,
                        source: None,
                    },
                )))))
            }
        }
    }
}

/// Builds a [`ModelStream`] whose rows are produced by
/// `produce`, spawned on first poll. `produce` receives the
/// channel sender and must stop when sending fails or the
/// sender reports closed (consumer dropped the stream) —
/// including while waiting to acquire its connection. The
/// wrapper sends the `Done` marker when `produce` returns;
/// if the task dies before that, the consumer gets a
/// terminal error instead of `None`.
pub(crate) fn spawn_stream<M, F, Fut>(produce: F) -> ModelStream<'static, M>
where
    M: Model + 'static,
    F: FnOnce(Sender<StreamItem<M>>) -> Fut + Send + 'static,
    Fut: Future<Output = ()> + Send + 'static,
{
    Box::pin(spawn_producer(produce))
}

/// Generic core of [`spawn_stream`], split out so producer
/// death / clean completion are unit-testable without a
/// model or a database.
fn spawn_producer<T, F, Fut>(produce: F) -> SpawnedStream<T>
where
    T: Send + 'static,
    F: FnOnce(Sender<StreamItem<T>>) -> Fut + Send + 'static,
    Fut: Future<Output = ()> + Send + 'static,
{
    let (sender, receiver) = channel(STREAM_BUFFER);
    let producer = async move {
        produce(sender.clone()).await;
        // Clean completion marker. Fails only when the
        // consumer already dropped the stream.
        let _ = sender.send(StreamItem::Done).await;
    };
    SpawnedStream {
        receiver,
        producer: Some(Box::pin(producer)),
        finished: false,
    }
}

/// Streams decoded models from one connection into `sender`.
///
/// Stops when the result is exhausted, after forwarding one
/// terminal error (bind/encode, database, decode, or model
/// mapping), or when the consumer drops the stream — including
/// while blocked waiting for the next row, via the
/// `sender.closed()` arm. Tracing records only the table,
/// parameter count, and row count — never SQL or values.
///
/// Inside a transaction (`aborted` is `Some`) *every* exit
/// after the statement starts drains it to completion and
/// records any statement error (audit MEDIUM): consumer
/// drop, a failed send, and a terminal decode/database
/// error alike. A decode error is client-side and records
/// nothing itself, but the statement is still running
/// server-side and may yet error (a later row, statement
/// timeout) and abort the transaction; without the drain,
/// a consumer catching the decode error and returning `Ok`
/// would commit over a silent rollback. Draining holds
/// the transaction mutex until the statement finishes —
/// the same wait the next statement on the connection
/// would incur anyway. On a pooled connection the
/// half-polled fetch stream is instead dropped and sqlx
/// drains/closes before reuse, so no drain is needed (and
/// none of the pool's other users can be poisoned).
/// Producer *death* (panic/abort) cannot drain; the
/// transaction-side producer guard records an unknown
/// abort for that exit.
pub(crate) async fn produce_on<M: Model>(
    conn: &mut PgConnection,
    sql: &str,
    params: Vec<Value>,
    sender: Sender<StreamItem<M>>,
    aborted: Option<crate::transaction::AbortedState>,
) {
    let param_count = params.len();
    let query = match bound_query(sql, params) {
        Ok(query) => query,
        Err(error) => {
            // Encode/bind failure: the statement never
            // reached the server, so there is nothing to
            // drain and the transaction is not aborted.
            let _ = sender.send(StreamItem::Row(Err(error))).await;
            return;
        }
    };
    let mut rows = query.fetch(conn);
    let mut streamed: u64 = 0;
    loop {
        // `poll_fn` re-polls sqlx's stream each iteration; if
        // the closed arm wins, the consumer dropped the
        // stream.
        let item = tokio::select! {
            biased;
            () = sender.closed() => {
                drain_rows(&mut rows, aborted.as_ref()).await;
                break;
            },
            item = poll_fn(|cx| rows.as_mut().poll_next(cx)) => item,
        };
        let Some(item) = item else {
            break; // exhausted: nothing left to drain
        };
        let mapped = match item {
            Ok(row) => decode_row(&row).and_then(|row| M::from_values(row.into_values())),
            Err(error) => Err(map_error("stream rows", error)),
        };
        if let (Some(state), Err(err)) = (&aborted, &mapped) {
            // A database error mid-stream aborts the
            // enclosing transaction even if the consumer
            // catches the error item and returns Ok: commit
            // must surface it (audit CRITICAL). Decode
            // errors are client-side and record nothing —
            // but see the drain below.
            crate::transaction::record_aborted(state, err);
        }
        let terminal = mapped.is_err();
        if mapped.is_ok() {
            streamed += 1;
        }
        // A failed send means the consumer dropped the
        // stream. Either way — send failure or terminal
        // error — drain inside a transaction before
        // releasing the connection: the statement may
        // still error server-side after this row.
        let send_failed = sender.send(StreamItem::Row(mapped)).await.is_err();
        if send_failed || terminal {
            drain_rows(&mut rows, aborted.as_ref()).await;
            break;
        }
    }
    tracing::debug!(
        table = M::TABLE.name,
        params = param_count,
        rows = streamed,
        "streamed models"
    );
}

/// Drains a transaction stream's statement to completion,
/// recording its error (if any) in `aborted`. No-op on a
/// pooled connection (`aborted` is `None`; sqlx resets the
/// connection before reuse). Polls until the stream ends
/// even after an error item, so the connection is left
/// clean for the transaction's next statement rather than
/// carrying a half-read result into it.
async fn drain_rows(
    rows: &mut Pin<
        Box<dyn Stream<Item = std::result::Result<sqlx::postgres::PgRow, sqlx::Error>> + Send + '_>,
    >,
    aborted: Option<&crate::transaction::AbortedState>,
) {
    let Some(state) = aborted else {
        return;
    };
    while let Some(item) = poll_fn(|cx| rows.as_mut().poll_next(cx)).await {
        if let Err(error) = item {
            crate::transaction::record_aborted(state, &map_error("stream rows", error));
            // Keep draining to the end of the result; the
            // first error is the one recorded.
        }
    }
}

#[cfg(test)]
mod tests {
    use std::future::poll_fn;

    use super::*;

    async fn next<T>(stream: &mut SpawnedStream<T>) -> Option<Result<T>> {
        poll_fn(|cx| Pin::new(&mut *stream).poll_next(cx)).await
    }

    /// Clean completion: rows, then `None` (via `Done`), and
    /// `None` forever after.
    #[tokio::test]
    async fn clean_completion_ends_with_none() {
        let mut stream = spawn_producer(|sender| async move {
            let _ = sender.send(StreamItem::Row(Ok(1_i64))).await;
            let _ = sender.send(StreamItem::Row(Ok(2_i64))).await;
        });
        assert_eq!(next(&mut stream).await.unwrap().unwrap(), 1);
        assert_eq!(next(&mut stream).await.unwrap().unwrap(), 2);
        assert!(next(&mut stream).await.is_none());
        assert!(next(&mut stream).await.is_none());
    }

    /// Regression (audit MEDIUM): a producer that dies
    /// (panics) mid-stream yields a terminal `Err` after the
    /// rows already delivered — never a clean `None` over a
    /// truncated result.
    #[tokio::test]
    async fn producer_death_is_terminal_error_not_none() {
        let mut stream = spawn_producer(|sender| async move {
            let _ = sender.send(StreamItem::Row(Ok(1_i64))).await;
            panic!("producer exploded");
        });
        assert_eq!(next(&mut stream).await.unwrap().unwrap(), 1);
        let err = next(&mut stream).await.unwrap().unwrap_err();
        assert!(matches!(err, Error::Database(_)), "{err:?}");
        assert!(next(&mut stream).await.is_none());
    }

    /// A producer waiting on `sender.closed()` (the
    /// pool-acquire / tx-mutex wait shape) observes the
    /// consumer dropping the stream and exits.
    #[tokio::test]
    async fn producer_observes_closed_while_waiting() {
        let (done_tx, done_rx) = tokio::sync::oneshot::channel::<()>();
        let stream: SpawnedStream<i64> = spawn_producer(|sender| async move {
            tokio::select! {
                biased;
                () = sender.closed() => {}
                () = std::future::pending::<()>() => {}
            }
            let _ = done_tx.send(());
        });
        // First poll spawns the producer; it then waits.
        let mut stream = stream;
        let waker = std::task::Waker::noop();
        let mut cx = Context::from_waker(waker);
        let first = Pin::new(&mut stream).poll_next(&mut cx);
        assert!(matches!(first, Poll::Pending));
        drop(stream);
        tokio::time::timeout(std::time::Duration::from_secs(5), done_rx)
            .await
            .expect("producer must observe closed and exit")
            .unwrap();
    }

    /// The first `Err` item is terminal even when the
    /// producer then dies without `Done`: no second error.
    #[tokio::test]
    async fn terminal_error_ends_stream_even_if_producer_dies() {
        let mut stream: SpawnedStream<i64> = spawn_producer(|sender| async move {
            let _ = sender
                .send(StreamItem::Row(Err(Error::invalid_query("boom"))))
                .await;
            panic!("producer exploded after terminal error");
        });
        let err = next(&mut stream).await.unwrap().unwrap_err();
        assert!(matches!(err, Error::InvalidQuery { .. }), "{err:?}");
        assert!(next(&mut stream).await.is_none());
    }
}
