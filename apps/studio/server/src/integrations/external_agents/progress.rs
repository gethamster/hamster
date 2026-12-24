//! Progress of a held call, sent to its client beside the work and never in its way: a client
//! that reads slowly, or no longer, holds nothing up. The work may hold a database connection.
use std::{future::Future, time::Duration};
use tokio::{
    sync::{mpsc, oneshot},
    time::Instant,
};

/// Longest a held ask goes without sending progress. It is well below the 300 s that some
/// clients (Claude Code) wait for a result or progress before they abort the call.
pub(crate) const KEEP_ALIVE: Duration = Duration::from_secs(15);
/// Messages that wait for a slow client. What is said beyond them is dropped: the client
/// already has older news to read, and the result does not depend on it.
const WAITING: usize = 32;
/// Longest the result waits for the last messages to go out before it.
const LAST_MESSAGES: Duration = Duration::from_secs(1);

/// Where a call says its progress. Saying it never waits.
pub(crate) struct Progress<M>(mpsc::Sender<M>);

impl<M> Progress<M> {
    pub(crate) fn say(&self, message: M) {
        // Full: a client that does not read. Closed: the call is over.
        let _ = self.0.try_send(message);
    }
}

/// A call's progress, and its messages in the order they are said, for [`beside`].
pub(crate) fn channel<M>() -> (Progress<M>, mpsc::Receiver<M>) {
    let (sender, said) = mpsc::channel(WAITING);
    (Progress(sender), said)
}

/// Runs `work` to its end and, beside it, sends what was `said` with `send`, one message at a
/// time and in order. `beat` is called every [`KEEP_ALIVE`], so a held ask reports progress
/// through each part that says none of its own: the first send and read, the opening of the
/// live read, and long runs of events from one tool.
///
/// A `send` that never ends keeps back only the messages after it. `work` goes on and its
/// result returns within `LAST_MESSAGES`.
pub(crate) async fn beside<T, M, SF>(
    work: impl Future<Output = T>,
    mut said: mpsc::Receiver<M>,
    mut beat: impl FnMut(),
    mut send: impl FnMut(M) -> SF,
) -> T
where
    SF: Future<Output = ()>,
{
    let (finish, mut finished) = oneshot::channel::<()>();
    let sending = async move {
        loop {
            tokio::select! {
                biased;
                message = said.recv() => match message {
                    Some(message) => send(message).await,
                    None => break,
                },
                _ = &mut finished => break,
            }
        }
    };
    let mut sending = std::pin::pin!(sending);
    let mut sent = false;
    let mut work = std::pin::pin!(work);
    let mut tick = tokio::time::interval_at(Instant::now() + KEEP_ALIVE, KEEP_ALIVE);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let result = loop {
        tokio::select! {
            result = &mut work => break result,
            _ = tick.tick() => beat(),
            () = &mut sending, if !sent => sent = true,
        }
    };
    if !sent {
        let _ = finish.send(());
        let _ = tokio::time::timeout(LAST_MESSAGES, sending).await;
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        cell::{Cell, RefCell},
        future::pending,
    };

    /// Foundry, 23 November 2026: an ask to amend a large accepted document held the call
    /// with no result and no progress, and Claude Code aborted it after 300 s on each try.
    #[tokio::test(start_paused = true)]
    async fn a_hold_with_no_events_still_sends_progress_before_300_s() {
        let started = Instant::now();
        let sent = RefCell::new(Vec::new());
        let (progress, said) = channel();
        beside(
            tokio::time::sleep(Duration::from_secs(300)),
            said,
            || progress.say(()),
            |()| {
                sent.borrow_mut().push(started.elapsed());
                async {}
            },
        )
        .await;
        let sent = sent.into_inner();
        assert_eq!(sent.first(), Some(&KEEP_ALIVE));
        assert!(sent.windows(2).all(|w| w[1] - w[0] <= KEEP_ALIVE));
        assert!(Duration::from_secs(300) - *sent.last().unwrap() <= KEEP_ALIVE);
    }

    /// Foundry, 24 December 2026: a call held the organization's row and a connection while its
    /// client did not read. The work must reach its end, and so save what it does, on time.
    #[tokio::test(start_paused = true)]
    async fn a_client_that_never_reads_does_not_stop_the_work() {
        let started = Instant::now();
        let saved = Cell::new(false);
        let (progress, said) = channel();
        let result = beside(
            async {
                // More than may wait, and past several beats.
                for step in 0..200 {
                    progress.say(step);
                    tokio::time::sleep(Duration::from_secs(1)).await;
                }
                saved.set(true);
                "the answer"
            },
            said,
            || progress.say(-1),
            |_| pending::<()>(),
        )
        .await;
        assert_eq!(result, "the answer");
        assert!(saved.get());
        assert!(started.elapsed() <= Duration::from_secs(200) + LAST_MESSAGES);
    }

    #[tokio::test(start_paused = true)]
    async fn the_work_goes_on_while_a_message_is_being_sent() {
        let started = Instant::now();
        let done = Cell::new(None);
        let (progress, said) = channel();
        beside(
            async {
                progress.say("first");
                tokio::time::sleep(Duration::from_secs(2)).await;
                done.set(Some(started.elapsed()));
            },
            said,
            || {},
            |_| tokio::time::sleep(Duration::from_secs(60)),
        )
        .await;
        assert_eq!(done.get(), Some(Duration::from_secs(2)));
    }

    #[tokio::test(start_paused = true)]
    async fn messages_keep_their_order_and_all_arrive_before_the_result() {
        let sent = RefCell::new(Vec::new());
        let (progress, said) = channel();
        beside(
            async {
                for step in 1..=20 {
                    progress.say(step);
                    tokio::time::sleep(Duration::from_secs(2)).await;
                }
                // Said last, with no pause before the result.
                progress.say(21);
                progress.say(22);
            },
            said,
            || progress.say(0),
            |message| {
                let sent = &sent;
                async move {
                    // A client that takes a while, less than the pause between two messages.
                    tokio::time::sleep(Duration::from_millis(300)).await;
                    sent.borrow_mut().push(message);
                }
            },
        )
        .await;
        let sent = sent.into_inner();
        let steps: Vec<_> = sent.iter().copied().filter(|step| *step != 0).collect();
        assert_eq!(steps, (1..=22).collect::<Vec<_>>());
        assert_eq!(sent.len(), 24, "two beats among them: {sent:?}");
    }
}
