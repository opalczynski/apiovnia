//! End-to-end checks for the streaming body paths:
//!   - `execute` caps the buffered body (H1: a huge/bomb response can't OOM us);
//!   - `execute_to_file` streams the *whole* body to disk, uncapped.
//!
//! Uses throwaway `tokio` TCP servers that speak just enough HTTP/1.1.

use apiovnia_core::ids::{CollectionId, RequestId};
use apiovnia_core::model::{HttpMethod, Request};
use apiovnia_http::{Executor, ExecutorConfig, BODY_LIMIT_BYTES};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

async fn read_head(stream: &mut TcpStream) -> String {
    let mut buf = Vec::new();
    let mut tmp = [0u8; 1024];
    loop {
        let n = stream.read(&mut tmp).await.unwrap_or(0);
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&tmp[..n]);
        if buf.windows(4).any(|w| w == b"\r\n\r\n") {
            break;
        }
    }
    String::from_utf8_lossy(&buf).into_owned()
}

/// Accept one connection, read the request head, reply 200 with `body`.
async fn serve_body(listener: TcpListener, body: Vec<u8>, content_type: &'static str) {
    if let Ok((mut s, _)) = listener.accept().await {
        let _ = read_head(&mut s).await;
        let header = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        );
        let _ = s.write_all(header.as_bytes()).await;
        let _ = s.write_all(&body).await;
        let _ = s.shutdown().await;
    }
}

fn get_request(url: String) -> Request {
    let mut req = Request::new_blank(
        RequestId::from_trusted("r"),
        CollectionId::from_trusted("c"),
        "t".into(),
        0,
        0,
    );
    req.url = url;
    req.method = HttpMethod::Get;
    req
}

#[tokio::test]
async fn oversize_response_is_capped_not_buffered_whole() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let big = vec![b'a'; BODY_LIMIT_BYTES + 500_000];
    tokio::spawn(serve_body(listener, big, "text/plain"));

    let exec = Executor::new(&ExecutorConfig::default()).unwrap();
    let res = exec
        .execute(&get_request(format!("http://127.0.0.1:{port}/")))
        .await
        .unwrap();

    assert_eq!(res.status, 200);
    assert!(res.body_truncated, "an over-cap response must be flagged truncated");
    assert_eq!(
        usize::try_from(res.size_bytes).unwrap(),
        BODY_LIMIT_BYTES,
        "buffered exactly the cap"
    );
    assert_eq!(res.body.len(), BODY_LIMIT_BYTES);
}

#[tokio::test]
async fn small_response_round_trips_whole() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(serve_body(listener, b"hello world".to_vec(), "text/plain"));

    let exec = Executor::new(&ExecutorConfig::default()).unwrap();
    let res = exec
        .execute(&get_request(format!("http://127.0.0.1:{port}/")))
        .await
        .unwrap();

    assert!(!res.body_truncated);
    assert_eq!(res.body, "hello world");
    assert_eq!(res.size_bytes, 11);
}

#[tokio::test]
async fn download_streams_full_body_to_disk_uncapped() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    // Deliberately larger than the in-memory cap to prove the download path
    // is NOT subject to it.
    let payload = vec![b'z'; BODY_LIMIT_BYTES + 700_000];
    tokio::spawn(serve_body(listener, payload.clone(), "application/octet-stream"));

    let exec = Executor::new(&ExecutorConfig::default()).unwrap();
    let dest = std::env::temp_dir().join(format!("apiovnia-dl-{port}.bin"));
    let res = exec
        .execute_to_file(
            &get_request(format!("http://127.0.0.1:{port}/")),
            &dest,
        )
        .await
        .unwrap();

    assert_eq!(res.status, 200);
    assert_eq!(
        usize::try_from(res.bytes_written).unwrap(),
        payload.len(),
        "wrote the whole body"
    );

    let on_disk = tokio::fs::read(&dest).await.unwrap();
    assert_eq!(on_disk.len(), payload.len());
    assert_eq!(on_disk, payload, "file contents match the response byte-for-byte");

    let _ = tokio::fs::remove_file(&dest).await;
}
