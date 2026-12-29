// Loopback chat is the single direct reqwest exception: it never uses NetGate,
// because it targets the supervised local server rather than the internet.
#![allow(clippy::disallowed_types)]

use reqwest::{Client, StatusCode, Url};
use serde::Serialize;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LoopbackError {
    InvalidHost(String),
    Http(String),
}

pub struct LoopbackClient {
    base_url: String,
    // Exception: loopback chat traffic is explicitly excluded from NetGate and
    // must bypass proxies. This is the only direct reqwest client in Aangan.
    #[allow(clippy::disallowed_types)]
    client: Client,
}

impl LoopbackClient {
    pub fn new(base_url: &str) -> Result<Self, LoopbackError> {
        let url =
            Url::parse(base_url).map_err(|error| LoopbackError::InvalidHost(error.to_string()))?;
        if url.scheme() != "http"
            || url.host_str() != Some("127.0.0.1")
            || url.port().is_none()
            || url.username() != ""
            || url.password().is_some()
            || url.query().is_some()
            || url.fragment().is_some()
        {
            return Err(LoopbackError::InvalidHost(base_url.to_string()));
        }
        let base = format!(
            "http://127.0.0.1:{}{}",
            url.port().unwrap_or_default(),
            url.path().trim_end_matches('/')
        );
        // Direct loopback-only exception; no proxy and no internet activity.
        #[allow(clippy::disallowed_types)]
        let client = Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|error| LoopbackError::Http(error.to_string()))?;
        Ok(Self {
            base_url: base,
            client,
        })
    }

    pub async fn post_json<T: Serialize>(
        &self,
        path: &str,
        api_key: &str,
        body: &T,
    ) -> Result<reqwest::Response, LoopbackError> {
        let url = format!("{}/{path}", self.base_url.trim_end_matches('/'))
            .trim_end_matches('/')
            .to_string();
        self.client
            .post(&url)
            .bearer_auth(api_key)
            .json(body)
            .send()
            .await
            .map_err(|error| LoopbackError::Http(error.to_string()))
    }

    pub fn base_url(&self) -> &str {
        &self.base_url
    }
}

pub fn context_full_status(status: StatusCode) -> bool {
    status == StatusCode::BAD_REQUEST
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;
    use tokio::time::{timeout, Duration};

    #[test]
    fn accepts_loopback_http_with_port() {
        let client = LoopbackClient::new("http://127.0.0.1:43123/v1");
        assert!(client.is_ok());
        assert_eq!(
            client.map(|value| value.base_url().to_string()).unwrap(),
            "http://127.0.0.1:43123/v1"
        );
    }

    #[test]
    fn rejects_non_loopback_hosts_and_schemes() {
        for value in [
            "not a URL",
            "https://127.0.0.1:43123/v1",
            "http://localhost:43123/v1",
            "http://127.0.0.2:43123/v1",
            "http://127.0.0.1/v1",
            "http://user@127.0.0.1:43123/v1",
            "http://user:pass@127.0.0.1:43123/v1",
            "http://127.0.0.1:43123/v1?redirect=https://example.com",
            "http://127.0.0.1:43123/v1#fragment",
        ] {
            assert!(
                LoopbackClient::new(value).is_err(),
                "expected rejection for {value}"
            );
        }
    }

    #[tokio::test]
    async fn streams_sse_deltas_in_order() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let mock = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = vec![0_u8; 4096];
            let _ = socket.read(&mut request).await.unwrap();
            socket
                .write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\r\n\
                      data: {\"choices\":[{\"delta\":{\"content\":\"A\"}}]}\r\n\r\n\
                      data: {\"choices\":[{\"delta\":{\"content\":\"B\"}}]}\r\n\r\n\
                      data: [DONE]\r\n\r\n",
                )
                .await
                .unwrap();
            socket.shutdown().await.unwrap();
        });

        let client =
            LoopbackClient::new(&format!("http://127.0.0.1:{}/v1", address.port())).unwrap();
        let mut response = client
            .post_json("chat/completions", "test-key", &serde_json::json!({}))
            .await
            .unwrap();
        let mut body = Vec::new();
        while let Some(chunk) = response.chunk().await.unwrap() {
            body.extend_from_slice(&chunk);
        }
        mock.await.unwrap();
        let text = String::from_utf8(body).unwrap();
        assert!(text.find("\"content\":\"A\"").is_some());
        assert!(text.find("\"content\":\"B\"").is_some());
        assert!(text.find("[DONE]").is_some());
    }

    #[tokio::test]
    async fn dropping_response_closes_socket() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let mock = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = vec![0_u8; 4096];
            let _ = socket.read(&mut request).await.unwrap();
            socket
                .write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\r\n\
                      data: {\"choices\":[{\"delta\":{\"content\":\"partial\"}}]}\r\n\r\n",
                )
                .await
                .unwrap();
            let mut eof = [0_u8; 1];
            let result = timeout(Duration::from_secs(2), socket.read(&mut eof)).await;
            assert!(matches!(result, Ok(Ok(0))));
        });

        let client =
            LoopbackClient::new(&format!("http://127.0.0.1:{}/v1", address.port())).unwrap();
        let response = client
            .post_json("chat/completions", "test-key", &serde_json::json!({}))
            .await
            .unwrap();
        drop(response);
        mock.await.unwrap();
    }

    #[tokio::test]
    async fn maps_context_size_http_400_body() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let mock = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = vec![0_u8; 4096];
            let _ = socket.read(&mut request).await.unwrap();
            socket
                .write_all(
                    b"HTTP/1.1 400 Bad Request\r\nConnection: close\r\n\r\n\
                      {\"error\":\"context size exceeds model capacity\"}",
                )
                .await
                .unwrap();
            socket.shutdown().await.unwrap();
        });

        let client =
            LoopbackClient::new(&format!("http://127.0.0.1:{}/v1", address.port())).unwrap();
        let response = client
            .post_json("chat/completions", "test-key", &serde_json::json!({}))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        let body = response.text().await.unwrap();
        assert!(body.to_lowercase().contains("context"));
        mock.await.unwrap();
    }

    #[tokio::test]
    async fn does_not_follow_redirects() {
        let target = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let target_addr = target.local_addr().unwrap();
        let target_task =
            tokio::spawn(async move { timeout(Duration::from_millis(300), target.accept()).await });

        let redirector = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let redirect_addr = redirector.local_addr().unwrap();
        let redirect_task = tokio::spawn(async move {
            let (mut socket, _) = redirector.accept().await.unwrap();
            let mut request = vec![0_u8; 4096];
            let _ = socket.read(&mut request).await.unwrap();
            let response = format!(
                "HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1:{}/target\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                target_addr.port()
            );
            socket.write_all(response.as_bytes()).await.unwrap();
        });

        let client =
            LoopbackClient::new(&format!("http://127.0.0.1:{}/v1", redirect_addr.port())).unwrap();
        let response = client
            .post_json("chat/completions", "test-key", &serde_json::json!({}))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::FOUND);
        redirect_task.await.unwrap();
        assert!(target_task.await.unwrap().is_err());
    }
}
