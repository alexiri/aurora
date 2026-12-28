//! Minimal listener sanity tests.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

#[tokio::test]
async fn listener_survives_probe_and_second_connect() {
    let l = tokio::net::TcpListener::bind(("127.0.0.1", 0))
        .await
        .unwrap();
    let port = l.local_addr().unwrap().port();
    let (stop_tx, stop_rx) = tokio::sync::watch::channel(false);
    tokio::spawn(async move {
        aurora_relay::edge::serve_listener(
            l,
            aurora_relay::state::State::new(
                std::sync::Arc::new(
                    aurora_relay::api::RelayApi::new("http://127.0.0.1:1", "aul_x").unwrap(),
                ),
                "previews.example.org".into(),
                "https://aurora.example.org".into(),
                45,
            ),
            aurora_relay::stream::Streams::new(),
            64,
            1 << 20,
            stop_rx,
        )
        .await;
    });
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    // Two probe connects (like the rig wait), then a real one after a beat.
    drop(
        tokio::net::TcpStream::connect(("127.0.0.1", port))
            .await
            .unwrap(),
    );
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    drop(
        tokio::net::TcpStream::connect(("127.0.0.1", port))
            .await
            .unwrap(),
    );
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    let t = tokio::net::TcpStream::connect(("127.0.0.1", port)).await;
    assert!(t.is_ok(), "third connect failed: {t:?}");
    let _ = stop_tx.send(true);
}
