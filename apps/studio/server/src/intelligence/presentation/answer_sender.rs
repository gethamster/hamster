//! Who may send an answer to its agent now. A batch of questions is answered by one send, and
//! that send holds a database connection of its own through the call, for up to 75 seconds.
//!
//! So a Studio sends at most [`PLACES`] answers at once, and only a send that has its place
//! opens a connection: a database server without a free one refuses everybody, sign-in
//! included. Answers of the same batch wait here for each other, without a connection. Whoever
//! stops waiting, or stops sending, gives up the connection and the place at once.
use crate::{
    db_lock::Exclusive,
    error::{AppError, AppResult},
};
use std::{
    collections::HashMap,
    sync::{Arc, LazyLock, Mutex, PoisonError, Weak},
    time::Duration,
};
use tokio::{
    sync::{OwnedMutexGuard, Semaphore, SemaphorePermit},
    time::{Instant, sleep, timeout},
};

/// How many answers one Studio sends at the same time.
pub(super) const PLACES: usize = 4;
static SENDING: Semaphore = Semaphore::const_new(PLACES);

/// The batches somebody here sends or waits to send.
static BATCHES: LazyLock<Mutex<HashMap<String, Weak<tokio::sync::Mutex<()>>>>> =
    LazyLock::new(Mutex::default);

/// How long opening the connection may take before the answer is given back.
const CONNECT: Duration = Duration::from_secs(5);
/// How often to look whether another Studio has finished sending the batch.
const LOOK_AGAIN: Duration = Duration::from_secs(1);

const BUSY: &str = "Another answer is still being sent. Try again in a moment.";

/// The answer was not sent, and nothing about it was recorded.
fn busy() -> AppError {
    AppError::TooMany(BUSY.into())
}

/// How long a send waits for its turn.
#[derive(Clone, Copy)]
pub(super) struct Patience {
    /// For the answer of its own batch that is being sent.
    batch: Duration,
    /// For one of the places.
    place: Duration,
}

impl Patience {
    /// A person who gave the answer. A send ends within the agent client's 75 seconds.
    pub(super) const PERSON: Self = Self {
        batch: Duration::from_secs(80),
        place: Duration::from_secs(10),
    };
    /// A page read that sends a saved answer on the way: now or at a later read.
    pub(super) const READ: Self = Self {
        batch: Duration::ZERO,
        place: Duration::ZERO,
    };
}

/// A batch's turn in this Studio. It holds no connection.
pub(super) struct Turn {
    key: String,
    patience: Patience,
    held: OwnedMutexGuard<()>,
}

impl Turn {
    pub(super) async fn wait(key: String, patience: Patience) -> AppResult<Self> {
        let batch = {
            let mut batches = BATCHES.lock().unwrap_or_else(PoisonError::into_inner);
            batches.retain(|_, batch| batch.strong_count() > 0);
            match batches.get(&key).and_then(Weak::upgrade) {
                Some(batch) => batch,
                None => {
                    let batch = Arc::new(tokio::sync::Mutex::new(()));
                    batches.insert(key.clone(), Arc::downgrade(&batch));
                    batch
                }
            }
        };
        let held = timeout(patience.batch, batch.lock_owned())
            .await
            .map_err(|_| busy())?;
        Ok(Self {
            key,
            patience,
            held,
        })
    }

    /// A place, and then the batch's lock in the database, which other Studios respect. An
    /// older Studio takes the same lock for its transaction.
    pub(super) async fn sender(self, pool: &sqlx::PgPool) -> AppResult<Sender> {
        let until = Instant::now() + self.patience.batch;
        loop {
            let place = timeout(self.patience.place, SENDING.acquire())
                .await
                .map_err(|_| busy())?
                .map_err(|error| AppError::Internal(error.into()))?;
            match timeout(CONNECT, Exclusive::try_take(pool, &self.key)).await {
                Ok(Ok(Some(lock))) => {
                    return Ok(Sender {
                        lock,
                        _place: place,
                        _turn: self.held,
                    });
                }
                // Another Studio is sending the batch.
                Ok(Ok(None)) => {}
                Ok(Err(error)) => {
                    tracing::warn!(%error, "no database connection to send an answer from");
                    return Err(busy());
                }
                Err(_) => {
                    tracing::warn!("no database connection to send an answer from in time");
                    return Err(busy());
                }
            }
            // The wait for another Studio takes no place and no connection from anybody.
            drop(place);
            if Instant::now() >= until {
                return Err(busy());
            }
            sleep(LOOK_AGAIN).await;
        }
    }
}

/// The one sender of a batch. Dropped, as when the person closes the page, it closes its
/// connection, which ends the lock, and then frees its place.
pub(super) struct Sender {
    lock: Exclusive,
    _place: SemaphorePermit<'static>,
    _turn: OwnedMutexGuard<()>,
}

impl Sender {
    pub(super) async fn release(self) -> AppResult<()> {
        self.lock.release().await
    }
}

/// An answer's hold on its batch: the turn, or already the right to send.
pub(super) enum Hold {
    Turn(Turn),
    Sender(Sender),
}

impl Hold {
    pub(super) async fn sender(self, pool: &sqlx::PgPool) -> AppResult<Sender> {
        match self {
            Self::Turn(turn) => turn.sender(pool).await,
            Self::Sender(sender) => Ok(sender),
        }
    }
}

/// Takes every place, as answers to slow agents do.
#[cfg(test)]
pub(super) async fn take_every_place() -> Vec<SemaphorePermit<'static>> {
    let mut places = Vec::new();
    for _ in 0..PLACES {
        places.push(SENDING.acquire().await.expect("never closed"));
    }
    places
}

#[cfg(test)]
pub(super) fn free_places() -> usize {
    SENDING.available_permits()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One test, because every send in the process shares the places.
    #[tokio::test]
    async fn a_send_that_cannot_start_gives_everything_back() {
        // A database server that takes no connection.
        let refusing = sqlx::postgres::PgPoolOptions::new()
            .connect_lazy("postgres://studio@127.0.0.1:1/studio")
            .expect("address");
        let patience = Patience {
            batch: Duration::from_millis(200),
            place: Duration::from_millis(50),
        };
        let is_busy = |error: &AppError| matches!(error, AppError::TooMany(text) if text == BUSY);
        let turn = async |batch: &str| Turn::wait(batch.into(), patience).await;

        let refused = turn("first").await.expect("free").sender(&refusing).await;
        assert!(refused.is_err_and(|error| is_busy(&error)));
        assert_eq!(free_places(), PLACES);

        // Its own batch waits for its turn and other batches do not; nobody has a place yet.
        let held = turn("first").await.expect("given back");
        assert!(turn("first").await.is_err_and(|error| is_busy(&error)));
        let other = turn("second").await.expect("another batch");
        assert_eq!(free_places(), PLACES);
        drop(held);
        assert!(turn("first").await.is_ok());

        // With every place taken, the wait ends without a connection.
        let places = take_every_place().await;
        assert!(
            other
                .sender(&refusing)
                .await
                .is_err_and(|error| is_busy(&error))
        );
        drop(places);
        assert_eq!(free_places(), PLACES);
    }
}
