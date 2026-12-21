//! Row streaming for `Database` and `Transaction`.
//!
//! A producer task owns the connection (a pooled connection, or
//! the transaction's connection under its mutex) and decodes
//! rows from sqlx's fetch stream one at a time, forwarding them
//! through a bounded channel. Delivery is poll-driven: the
//! producer can run at most [`STREAM_BUFFER`] rows ahead of the
//! consumer (backpressure), so memory stays bounded however
//! large the result. The producer spawns lazily on first poll,
//! so building a stream acquires no connection and executes
//! nothing. Dropping the stream closes the channel; the
//! producer notices — while waiting for the next row, while
//! waiting to acquire a pooled connection, and while waiting
//! for the transaction mutex — and exits, releasing the
//! connection. Clean completion is explicit via a terminal
//! `Done` marker; a channel that closes without it (producer
//! panicked/aborted) yields one terminal `Err`, never a clean
//! `None` over a truncated result.

use std::future::{Future, poll_fn};
use std::pin::Pin;
use std::task::{Context, Poll};

use relora_core::{Error, Model, ModelStream, Result, Stream, Value};
use sqlx::sqlite::SqliteConnection;
use tokio::sync::mpsc::{Receiver, Sender, channel};

use crate::error_map::map_error;
use crate::execute::{bound_query, decode_model};

/// Rows the producer may run ahead of the consumer.
pub(crate) const STREAM_BUFFER: usize = 16;

/// One channel message from producer to consumer. `Done` is
/// the only clean end-of-stream signal.
pub(crate) enum StreamItem<M> {
    /// One decoded row, or the terminal error item.
    Row(Result<M>),
    /// Producer finished normally.
    Done,
}

/// Consumer side of a spawned producer.
struct SpawnedStream<M> {
    receiver: Receiver<StreamItem<M>>,
    producer: Option<Pin<Box<dyn Future<Output = ()> + Send>>>,
    /// `true` once the terminal item was delivered.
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
                this.finished = true;
                return Poll::Ready(Some(Err(Error::invalid_config(
                    "fetch_stream must be polled inside a Tokio runtime",
                ))));
            }
        }
        match this.receiver.poll_recv(cx) {
            Poll::Pending => Poll::Pending,
            Poll::Ready(Some(StreamItem::Row(item))) => {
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
/// `produce`, spawned on first poll. `produce` must stop when
/// sending fails or the sender reports closed.
pub(crate) fn spawn_stream<M, F, Fut>(produce: F) -> ModelStream<'static, M>
where
    M: Model + 'static,
    F: FnOnce(Sender<StreamItem<M>>) -> Fut + Send + 'static,
    Fut: Future<Output = ()> + Send + 'static,
{
    Box::pin(spawn_producer(produce))
}

/// Generic core of [`spawn_stream`], split out so producer
/// death / clean completion are unit-testable without a model.
fn spawn_producer<T, F, Fut>(produce: F) -> SpawnedStream<T>
where
    T: Send + 'static,
    F: FnOnce(Sender<StreamItem<T>>) -> Fut + Send + 'static,
    Fut: Future<Output = ()> + Send + 'static,
{
    let (sender, receiver) = channel(STREAM_BUFFER);
    let producer = async move {
        produce(sender.clone()).await;
        let _ = sender.send(StreamItem::Done).await;
    };
    SpawnedStream {
        receiver,
        producer: Some(Box::pin(producer)),
        finished: false,
    }
}

/// Streams decoded models from one connection into `sender`.
/// Stops at exhaustion, after one terminal error, or when the
/// consumer drops the stream. Tracing records only the table,
/// parameter count, and row count.
///
/// Lock contention before the first row is retried until
/// the busy deadline (audit11 M1: shared-cache
/// `SQLITE_LOCKED` bypasses `busy_timeout`, so without
/// this a stream over a contended in-memory database
/// fails instantly instead of waiting). Once a row has
/// been delivered a lock error is terminal
/// [`Error::LockTimeout`]: re-running the query would
/// re-deliver rows, and there is no reliable resume
/// point. The retry sleep also stops when the consumer
/// drops the stream.
pub(crate) async fn produce_on<M: Model>(
    conn: &mut SqliteConnection,
    busy_timeout: std::time::Duration,
    sql: &str,
    params: Vec<Value>,
    sender: Sender<StreamItem<M>>,
) {
    let param_count = params.len();
    let deadline = tokio::time::Instant::now() + busy_timeout;
    let mut backoff = std::time::Duration::from_millis(2);
    let mut streamed: u64 = 0;
    'attempt: loop {
        let query = match bound_query(sql, params.clone()) {
            Ok(query) => query,
            Err(error) => {
                let _ = sender.send(StreamItem::Row(Err(error))).await;
                return;
            }
        };
        let mut rows = query.fetch(&mut *conn);
        loop {
            let item = tokio::select! {
                biased;
                () = sender.closed() => break 'attempt,
                item = poll_fn(|cx| rows.as_mut().poll_next(cx)) => item,
            };
            let Some(item) = item else {
                break 'attempt;
            };
            let mapped = match item {
                Ok(row) => decode_model::<M>(&row),
                Err(error) => Err(map_error("stream rows", error)),
            };
            if streamed == 0 && matches!(mapped, Err(Error::LockTimeout)) {
                let now = tokio::time::Instant::now();
                if now < deadline {
                    // Nothing delivered yet: wait out the
                    // contention and re-run the query.
                    drop(rows);
                    tokio::select! {
                        biased;
                        () = sender.closed() => break 'attempt,
                        () = tokio::time::sleep(backoff.min(deadline - now)) => {}
                    }
                    backoff = (backoff * 2).min(std::time::Duration::from_millis(25));
                    continue 'attempt;
                }
            }
            let terminal = mapped.is_err();
            if mapped.is_ok() {
                streamed += 1;
            }
            if sender.send(StreamItem::Row(mapped)).await.is_err() || terminal {
                break 'attempt;
            }
        }
    }
    tracing::debug!(
        table = M::TABLE.name,
        params = param_count,
        rows = streamed,
        "streamed models"
    );
}

#[cfg(test)]
mod tests {
    use std::future::poll_fn;

    use super::*;

    async fn next<T>(stream: &mut SpawnedStream<T>) -> Option<Result<T>> {
        poll_fn(|cx| Pin::new(&mut *stream).poll_next(cx)).await
    }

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
}
