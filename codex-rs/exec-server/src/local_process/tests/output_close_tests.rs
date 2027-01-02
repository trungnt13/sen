#![cfg(test)]

use super::*;
use pretty_assertions::assert_eq;
use tokio::time::Instant;

#[tokio::test(start_paused = true)]
async fn exit_does_not_wait_when_output_already_closed() {
    let backend = LocalProcess::default();
    let process = spawn_test_process(&backend, "closed-before-exit").await;
    drop(process.stdout_tx);
    drop(process.stderr_tx);

    // With paused time both stream readers run to completion before the read times out.
    let read = read_process_until_change(&backend, &process.process_id, /*after_seq*/ None);
    assert!(timeout(Duration::from_millis(10), read).await.is_err());

    let start = Instant::now();
    process
        .exit_tx
        .expect("exit sender")
        .send(0)
        .expect("send exit");
    let response = read_process_until_closed(&backend, &process.process_id).await;
    assert_eq!(
        (response.exit_code, start.elapsed()),
        (Some(0), Duration::ZERO)
    );
}

#[tokio::test(start_paused = true)]
async fn last_stream_closing_wakes_exit() {
    let backend = LocalProcess::default();
    let mut process = spawn_test_process(&backend, "closed-after-exit").await;
    process
        .stderr_tx
        .send(b"Permission denied".to_vec())
        .await
        .expect("send stderr");
    let output = read_process_until_change(&backend, &process.process_id, /*after_seq*/ None).await;

    process.exit(/*exit_code*/ 1);
    drop(process.stdout_tx);
    let exit =
        read_process_until_change(&backend, &process.process_id, Some(output.next_seq - 1)).await;
    assert_eq!((exit.exit_code, exit.closed), (Some(1), false));
    let read = read_process_until_change(&backend, &process.process_id, Some(exit.next_seq - 1));
    assert!(timeout(Duration::from_millis(10), read).await.is_err());

    let start = Instant::now();
    drop(process.stderr_tx);
    let response = read_process_until_closed(&backend, &process.process_id).await;
    assert_eq!(
        (response.exit_code, start.elapsed()),
        (Some(1), Duration::ZERO)
    );
}

#[tokio::test(start_paused = true)]
async fn first_stream_closing_still_allows_late_output_on_the_other() {
    let backend = LocalProcess::default();
    let mut process = spawn_test_process(&backend, "late-output").await;
    process.exit(/*exit_code*/ 1);
    let exit = read_process_until_change(&backend, &process.process_id, /*after_seq*/ None).await;
    assert_eq!((exit.exit_code, exit.closed), (Some(1), false));

    drop(process.stdout_tx);
    let read = read_process_until_change(&backend, &process.process_id, Some(exit.next_seq - 1));
    assert!(timeout(Duration::from_millis(5), read).await.is_err());

    process
        .stderr_tx
        .send(b"Permission denied".to_vec())
        .await
        .expect("send stderr");
    drop(process.stderr_tx);
    let response = read_process_until_closed(&backend, &process.process_id).await;
    assert_eq!(response.exit_code, Some(1));
    assert_eq!(response.chunks[0].chunk.0.as_slice(), b"Permission denied");
}
