#![cfg(test)]

use std::task::Poll;

#[tokio::test]
async fn stopping_image_preparation_preserves_the_restore_barrier() {
    let (sender, mut receiver) = tokio::sync::oneshot::channel();
    {
        let image_readiness = &mut receiver;
        tokio::pin!(image_readiness);
        assert!(matches!(
            futures::poll!(&mut image_readiness),
            Poll::Pending
        ));
    }
    let frame_readiness = &mut receiver;
    tokio::pin!(frame_readiness);
    assert!(matches!(
        futures::poll!(&mut frame_readiness),
        Poll::Pending
    ));
    assert!(sender.send(()).is_ok());
    frame_readiness.await.unwrap();
}
