//! Blocking native HTTP adapter for OpenAI-compatible providers.

use crate::chat::{ChatTransport, HttpRequest, HttpResponse, TransportError};

/// Maximum accepted chat response. Model text and tool calls should remain far
/// below this; the cap prevents a broken or hostile endpoint exhausting memory.
pub const MAX_RESPONSE_BYTES: u64 = 8 * 1024 * 1024;

#[derive(Clone, Copy, Debug, Default)]
pub struct NativeTransport;

impl ChatTransport for NativeTransport {
    fn post(&self, request: &HttpRequest) -> Result<HttpResponse, TransportError> {
        let tls = ureq::tls::TlsConfig::builder()
            .disable_verification(!request.tls_verify)
            .build();
        let config = ureq::Agent::config_builder()
            .timeout_global(Some(request.timeout))
            .http_status_as_error(false)
            .tls_config(tls)
            .build();
        let agent = config.new_agent();
        let mut builder = agent.post(&request.url);
        for (name, value) in &request.headers {
            builder = builder.header(*name, value);
        }
        let mut response = builder.send(request.body.as_bytes()).map_err(map_error)?;
        let status = response.status().as_u16();
        let body = response
            .body_mut()
            .with_config()
            .limit(MAX_RESPONSE_BYTES)
            .read_to_string()
            .map_err(map_error)?;
        Ok(HttpResponse { status, body })
    }
}

fn map_error(error: ureq::Error) -> TransportError {
    match error {
        ureq::Error::StatusCode(status) => TransportError::http(status, "request failed"),
        other => TransportError::new(other.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::thread;
    use std::time::Duration;

    use super::*;

    fn serve_once(status: u16, body: &'static str) -> Option<(String, thread::JoinHandle<String>)> {
        let listener = match TcpListener::bind("127.0.0.1:0") {
            Ok(listener) => listener,
            Err(error) if error.kind() == std::io::ErrorKind::PermissionDenied => return None,
            Err(error) => panic!("failed to bind loopback test server: {error}"),
        };
        let address = listener.local_addr().unwrap();
        let handle = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            let mut request = Vec::new();
            let mut chunk = [0_u8; 4096];
            loop {
                let count = stream.read(&mut chunk).unwrap();
                if count == 0 {
                    break;
                }
                request.extend_from_slice(&chunk[..count]);
                if let Some(header_end) = request.windows(4).position(|part| part == b"\r\n\r\n") {
                    let header_end = header_end + 4;
                    let headers = String::from_utf8_lossy(&request[..header_end]);
                    let length = headers
                        .lines()
                        .find_map(|line| {
                            let (name, value) = line.split_once(':')?;
                            name.eq_ignore_ascii_case("content-length")
                                .then(|| value.trim().parse::<usize>().ok())
                                .flatten()
                        })
                        .unwrap_or(0);
                    if request.len() >= header_end + length {
                        break;
                    }
                }
            }
            let reason = if status == 200 {
                "OK"
            } else {
                "Service Unavailable"
            };
            write!(
                stream,
                "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
            String::from_utf8(request).unwrap()
        });
        Some((format!("http://{address}/v1/chat/completions"), handle))
    }

    #[test]
    fn posts_json_headers_and_returns_non_success_bodies() {
        let Some((url, server)) = serve_once(503, r#"{"error":{"message":"busy"}}"#) else {
            return;
        };
        let response = NativeTransport
            .post(&HttpRequest {
                url,
                headers: vec![
                    ("Content-Type", "application/json".to_owned()),
                    ("Authorization", "Bearer secret".to_owned()),
                ],
                body: r#"{"model":"test"}"#.to_owned(),
                timeout: Duration::from_secs(2),
                tls_verify: true,
            })
            .unwrap();
        let request = server.join().unwrap();
        assert_eq!(response.status, 503);
        assert!(response.body.contains("busy"));
        assert!(request.starts_with("POST /v1/chat/completions HTTP/1.1\r\n"));
        assert!(request
            .to_ascii_lowercase()
            .contains("content-type: application/json"));
        assert!(request
            .to_ascii_lowercase()
            .contains("authorization: bearer secret"));
        assert!(request.ends_with(r#"{"model":"test"}"#));
    }

    #[test]
    fn transport_errors_are_retryable_connection_errors() {
        let listener = match TcpListener::bind("127.0.0.1:0") {
            Ok(listener) => listener,
            Err(error) if error.kind() == std::io::ErrorKind::PermissionDenied => return,
            Err(error) => panic!("failed to bind loopback test server: {error}"),
        };
        let address = listener.local_addr().unwrap();
        drop(listener);
        let error = NativeTransport
            .post(&HttpRequest {
                url: format!("http://{address}/v1/chat/completions"),
                headers: Vec::new(),
                body: "{}".to_owned(),
                timeout: Duration::from_millis(200),
                tls_verify: true,
            })
            .unwrap_err();
        assert!(crate::retry::is_retryable(&error));
    }
}
