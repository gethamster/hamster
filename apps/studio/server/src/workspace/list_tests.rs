use super::{THREAD_PROJECTIONS, project_page};
use crate::error::AppError;
use serde_json::json;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;
use uuid::Uuid;

/// A page projects its threads a few at a time, and lists them in page order however
/// their projections finish, without the threads the actor can no longer read.
#[tokio::test]
async fn a_page_projects_its_threads_a_few_at_a_time_in_page_order() {
    let ids: Vec<Uuid> = (0..12).map(|_| Uuid::new_v4()).collect();
    let (running, most) = (AtomicUsize::new(0), AtomicUsize::new(0));
    let page = project_page(ids.clone(), |id| {
        let (running, most) = (&running, &most);
        let index = ids.iter().position(|value| *value == id).unwrap();
        async move {
            most.fetch_max(running.fetch_add(1, Ordering::SeqCst) + 1, Ordering::SeqCst);
            // Earlier threads finish later, so finishing order is not page order.
            tokio::time::sleep(Duration::from_millis(5 * (12 - index as u64))).await;
            running.fetch_sub(1, Ordering::SeqCst);
            match index {
                3 => Err(AppError::Forbidden),
                7 => Err(AppError::NotFound),
                _ => Ok(json!({"id": id})),
            }
        }
    })
    .await
    .unwrap();
    let expected: Vec<_> = ids
        .iter()
        .enumerate()
        .filter(|(index, _)| ![3, 7].contains(index))
        .map(|(_, id)| json!({"id": id}))
        .collect();
    assert_eq!(page, json!(expected));
    assert_eq!(most.load(Ordering::SeqCst), THREAD_PROJECTIONS);
}

/// Any other failure fails the page, as a single thread's read would.
#[tokio::test]
async fn a_failed_projection_fails_the_page() {
    let ids: Vec<Uuid> = (0..6).map(|_| Uuid::new_v4()).collect();
    let failing = ids[2];
    let page = project_page(ids, |id| async move {
        if id == failing {
            Err(AppError::Unavailable(
                "Connected services are unavailable.".into(),
            ))
        } else {
            Ok(json!({"id": id}))
        }
    })
    .await;
    assert!(matches!(page, Err(AppError::Unavailable(_))), "{page:?}");
}
