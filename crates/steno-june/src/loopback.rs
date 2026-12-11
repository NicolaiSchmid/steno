//! The sign-in's redirect target: a one-shot HTTP listener on `127.0.0.1`
//! (RFC 8252, section 7.3). It binds the first free port of
//! [`JuneEndpoints::redirect_ports`](crate::config::JuneEndpoints), takes the
//! browser's `GET /callback?code=…&state=…`, answers with a page that says
//! to go back to Steno, and closes. It listens on loopback only, for one
//! sign-in, and accepts nothing but the callback with the attempt's state.

use std::net::{Ipv4Addr, SocketAddr};
use std::time::Duration;

use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::{TcpListener, TcpStream};
use url::Url;

use crate::auth::AuthError;

/// The listener, bound and waiting.
pub struct Loopback {
    listener: TcpListener,
    port: u16,
}

/// The longest request head the listener reads.
const MAX_REQUEST: usize = 16 * 1024;
/// How long one connection may take to send its request.
const READ_TIMEOUT: Duration = Duration::from_secs(10);

impl Loopback {
    /// Binds `127.0.0.1` on the first of `ports` that is free.
    pub async fn bind(ports: &[u16]) -> Result<Self, AuthError> {
        let mut last = None;
        for &port in ports {
            match TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, port))).await {
                Ok(listener) => {
                    let port = listener
                        .local_addr()
                        .map_err(|error| AuthError::Listener(error.to_string()))?
                        .port();
                    return Ok(Loopback { listener, port });
                }
                Err(error) => last = Some(error),
            }
        }
        Err(AuthError::Listener(last.map_or_else(
            || "no port to listen on".to_owned(),
            |error| format!("every sign-in port is in use ({error})"),
        )))
    }

    /// `http://127.0.0.1:<port>/callback`, as registered on the client.
    #[must_use]
    pub fn redirect_uri(&self) -> String {
        format!("http://127.0.0.1:{}/callback", self.port)
    }

    /// Waits for the callback carrying `state` and returns its code. Other
    /// requests (a favicon, a stray tab) get a 404 and the wait goes on.
    pub async fn code(self, state: &str) -> Result<String, AuthError> {
        loop {
            let (stream, _) = self
                .listener
                .accept()
                .await
                .map_err(|error| AuthError::Listener(error.to_string()))?;
            if let Some(outcome) = answer(stream, state).await {
                return outcome;
            }
        }
    }
}

/// Reads one request and answers it; `None` when it was not the callback.
async fn answer(mut stream: TcpStream, state: &str) -> Option<Result<String, AuthError>> {
    let head = tokio::time::timeout(READ_TIMEOUT, read_head(&mut stream))
        .await
        .ok()?
        .ok()?;
    let outcome = callback_outcome(&head, state);
    let (status, page) = match &outcome {
        None => ("404 Not Found", "Not found."),
        Some(Ok(_)) => (
            "200 OK",
            "Steno is signed in to June. You can close this tab and go back to Steno.",
        ),
        Some(Err(_)) => (
            "400 Bad Request",
            "The sign-in did not finish. Go back to Steno and try again.",
        ),
    };
    let body = format!(
        "<!doctype html><meta charset=\"utf-8\"><title>Steno</title>\
         <p style=\"font:16px system-ui;margin:3em auto;max-width:32em\">{page}</p>"
    );
    let response = format!(
        "HTTP/1.1 {status}\r\ncontent-type: text/html; charset=utf-8\r\n\
         content-length: {}\r\ncache-control: no-store\r\nconnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = stream.write_all(response.as_bytes()).await;
    let _ = stream.shutdown().await;
    outcome
}

async fn read_head(stream: &mut TcpStream) -> std::io::Result<String> {
    let mut buffer = Vec::with_capacity(1024);
    let mut chunk = [0_u8; 1024];
    while !buffer.windows(4).any(|window| window == b"\r\n\r\n") && buffer.len() < MAX_REQUEST {
        let read = stream.read(&mut chunk).await?;
        if read == 0 {
            break;
        }
        buffer.extend_from_slice(&chunk[..read]);
    }
    Ok(String::from_utf8_lossy(&buffer).into_owned())
}

/// The callback's outcome from a request head: `None` when it is not a
/// `GET /callback`, the code when the state matches, else why not.
pub(crate) fn callback_outcome(head: &str, state: &str) -> Option<Result<String, AuthError>> {
    let line = head.lines().next()?;
    let mut parts = line.split_whitespace();
    if parts.next()? != "GET" {
        return None;
    }
    let target = parts.next()?;
    let url = Url::parse(&format!("http://127.0.0.1{target}")).ok()?;
    if url.path() != "/callback" {
        return None;
    }
    let query: std::collections::BTreeMap<String, String> =
        url.query_pairs().into_owned().collect();
    if query.get("state").map(String::as_str) != Some(state) {
        return Some(Err(AuthError::Refused(
            "the answer did not belong to this sign-in".to_owned(),
        )));
    }
    if let Some(error) = query.get("error") {
        let description = query
            .get("error_description")
            .map(|text| format!(": {text}"))
            .unwrap_or_default();
        return Some(Err(if error == "access_denied" {
            AuthError::Cancelled
        } else {
            AuthError::Refused(format!("{error}{description}"))
        }));
    }
    Some(
        query
            .get("code")
            .filter(|code| !code.is_empty())
            .cloned()
            .ok_or_else(|| AuthError::Refused("the answer carried no code".to_owned())),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_callback_with_this_state_counts() {
        assert_eq!(
            callback_outcome("GET /callback?code=abc&state=s1 HTTP/1.1\r\n", "s1"),
            Some(Ok("abc".to_owned()))
        );
        assert_eq!(
            callback_outcome("GET /favicon.ico HTTP/1.1\r\n", "s1"),
            None
        );
        assert_eq!(callback_outcome("POST /callback HTTP/1.1\r\n", "s1"), None);
        assert!(matches!(
            callback_outcome("GET /callback?code=abc&state=other HTTP/1.1\r\n", "s1"),
            Some(Err(AuthError::Refused(_)))
        ));
        assert_eq!(
            callback_outcome(
                "GET /callback?error=access_denied&state=s1 HTTP/1.1\r\n",
                "s1"
            ),
            Some(Err(AuthError::Cancelled))
        );
    }

    #[tokio::test]
    async fn the_listener_takes_the_code_from_the_browser() {
        let loopback = Loopback::bind(&[0]).await.unwrap();
        let uri = loopback.redirect_uri();
        assert!(uri.starts_with("http://127.0.0.1:") && uri.ends_with("/callback"));
        let port: u16 = uri
            .trim_start_matches("http://127.0.0.1:")
            .trim_end_matches("/callback")
            .parse()
            .unwrap();
        let waiting = tokio::spawn(async move { loopback.code("st").await });
        // A stray request first, then the callback.
        for target in ["/favicon.ico", "/callback?code=the-code&state=st"] {
            let mut stream = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
            stream
                .write_all(format!("GET {target} HTTP/1.1\r\nhost: x\r\n\r\n").as_bytes())
                .await
                .unwrap();
            let mut reply = String::new();
            stream.read_to_string(&mut reply).await.unwrap();
            assert!(reply.starts_with("HTTP/1.1 "), "{reply}");
        }
        assert_eq!(waiting.await.unwrap(), Ok("the-code".to_owned()));
    }

    #[tokio::test]
    async fn a_busy_port_moves_on_to_the_next() {
        let taken = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let busy = taken.local_addr().unwrap().port();
        let loopback = Loopback::bind(&[busy, 0]).await.unwrap();
        assert_ne!(loopback.port, busy);
        assert!(matches!(
            Loopback::bind(&[busy]).await,
            Err(AuthError::Listener(_))
        ));
    }
}
