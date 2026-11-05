//! One native handler cadence: flush durable channel work, then poll email.
use std::future::Future;

/// Channel flushes are independent of the email poll; each failure retries next tick without
/// starving the poll, and the first one still fails the tick so operator-required states surface.
async fn poll_despite_flushes<W>(
    flushes: impl IntoIterator<Item = (&'static str, anyhow::Result<()>)>,
    poll: W,
) -> anyhow::Result<()>
where
    W: Future<Output = anyhow::Result<()>>,
{
    let mut first = None;
    for (channel, result) in flushes {
        if let Err(error) = result {
            tracing::warn!(channel, error=%error, "Channel flush will retry; continuing the email poll");
            first.get_or_insert(error);
        }
    }
    poll.await?;
    first.map_or(Ok(()), Err)
}

pub async fn dispatch(args: Box<dyn adam::ScheduleHandlerArgs>) -> anyhow::Result<()> {
    let flushes = [
        ("observations", crate::channels::observations::flush().await),
        ("ingress", crate::channels::ingress::flush().await),
        ("deliveries", crate::channels::deliveries::flush().await),
        ("outreach", crate::channels::outreach::flush().await),
    ];
    poll_despite_flushes(flushes, super::channels::email::poll(&*args)).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    #[tokio::test]
    async fn failing_channel_flush_still_polls_and_returns_first_error() {
        let polled = RefCell::new(false);
        let result = poll_despite_flushes(
            [
                (
                    "observations",
                    Err(anyhow::anyhow!("operator reconciliation required")),
                ),
                ("ingress", Ok(())),
                ("deliveries", Err(anyhow::anyhow!("delivery unavailable"))),
            ],
            async {
                *polled.borrow_mut() = true;
                Ok(())
            },
        )
        .await;
        assert!(polled.into_inner());
        assert_eq!(
            result.unwrap_err().to_string(),
            "operator reconciliation required"
        );
    }

    #[tokio::test]
    async fn poll_failure_is_returned_when_every_flush_succeeds() {
        let result =
            poll_despite_flushes([("observations", Ok(())), ("outreach", Ok(()))], async {
                Err(anyhow::anyhow!("email unavailable"))
            })
            .await;
        assert_eq!(result.unwrap_err().to_string(), "email unavailable");
    }
}
