//! 429 handling on `POST /api/v0/searches`, against a scripted mock slskd.
//!
//! Never the live slskd: every real search spends ban budget.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use coda_slskd::{RetryPolicy, SearchError, SearchRequest, SlskdClient};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

/// Serves one scripted status per connection and records each request's
/// method line and body.  Success bodies echo the request's search id.
async fn mock_slskd(statuses: Vec<u16>) -> (String, Arc<Mutex<Vec<(String, String)>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = seen.clone();
    tokio::spawn(async move {
        for status in statuses {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut buf = Vec::new();
            let mut chunk = [0u8; 4096];
            let (head, body) = loop {
                let n = sock.read(&mut chunk).await.unwrap();
                buf.extend_from_slice(&chunk[..n]);
                let text = String::from_utf8_lossy(&buf).to_string();
                if let Some((head, body)) = text.split_once("\r\n\r\n") {
                    let len: usize = head
                        .lines()
                        .find_map(|l| {
                            l.to_ascii_lowercase()
                                .strip_prefix("content-length:")
                                .map(|v| v.trim().parse().unwrap())
                        })
                        .unwrap_or(0);
                    if body.len() >= len {
                        break (head.to_string(), body.to_string());
                    }
                }
            };
            let request_line = head.lines().next().unwrap().to_string();
            let reply = if status == 200 {
                let id = serde_json::from_str::<serde_json::Value>(&body).unwrap()["id"].clone();
                serde_json::json!({
                    "id": id, "searchText": "x", "state": "InProgress",
                    "startedAt": "2026-10-25T05:23:40.3612474Z", "endedAt": null,
                    "isComplete": false, "token": 7, "fileCount": 0,
                    "lockedFileCount": 0, "responseCount": 0, "responses": []
                })
                .to_string()
            } else {
                String::new()
            };
            log.lock().unwrap().push((request_line, body));
            let resp = format!(
                "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{reply}",
                reply.len()
            );
            sock.write_all(resp.as_bytes()).await.unwrap();
        }
    });
    (url, seen)
}

fn fast() -> RetryPolicy {
    RetryPolicy {
        attempts: 3,
        min_jitter: Duration::from_millis(1),
        max_jitter: Duration::from_millis(5),
    }
}

#[tokio::test]
async fn retries_429_until_success() {
    let (url, seen) = mock_slskd(vec![429, 429, 200]).await;
    let client = SlskdClient::new(url, "test-key");
    let req = SearchRequest::new("Pepo Galán Rumbo");

    let id = client.start_search_with_retry(&req, fast()).await.unwrap();

    assert_eq!(id, req.id);
    let seen = seen.lock().unwrap();
    let lines: Vec<&str> = seen.iter().map(|(l, _)| l.as_str()).collect();
    assert_eq!(
        lines,
        vec!["POST /api/v0/searches HTTP/1.1"; 3],
        "each attempt is a POST to /searches"
    );
    // Every attempt resends the same minted id, so a retry cannot fork a
    // second search.
    for (_, body) in seen.iter() {
        let sent: SearchRequest = serde_json::from_str(body).unwrap();
        assert_eq!(sent, req);
    }
}

#[tokio::test]
async fn gives_up_after_three_429s() {
    // A fourth scripted status would be served if the client over-retried.
    let (url, seen) = mock_slskd(vec![429, 429, 429, 200]).await;
    let client = SlskdClient::new(url, "test-key");

    let err = client
        .start_search_with_retry(&SearchRequest::new("x"), fast())
        .await
        .unwrap_err();

    assert!(matches!(err, SearchError::RateLimited), "got {err:?}");
    assert_eq!(seen.lock().unwrap().len(), 3);
}

#[tokio::test]
async fn other_errors_are_not_retried() {
    // slskd answers 409 when it is not logged in to Soulseek.
    let (url, seen) = mock_slskd(vec![409, 200]).await;
    let client = SlskdClient::new(url, "test-key");

    let err = client
        .start_search_with_retry(&SearchRequest::new("x"), fast())
        .await
        .unwrap_err();

    assert!(matches!(err, SearchError::Other(_)), "got {err:?}");
    assert_eq!(seen.lock().unwrap().len(), 1);
}

#[test]
fn request_carries_plan_defaults_in_camel_case() {
    let req = SearchRequest::new("Faye Wong");
    let json = serde_json::to_value(&req).unwrap();
    assert_eq!(
        json,
        serde_json::json!({
            "id": req.id.to_string(),
            "searchText": "Faye Wong",
            "searchTimeout": 20000,
            "filterResponses": true,
            "minimumResponseFileCount": 1,
            "minimumPeerUploadSpeed": 30000,
            "maximumPeerQueueLength": 500,
            "responseLimit": 250,
            "fileLimit": 10000,
        })
    );
}
