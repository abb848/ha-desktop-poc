//! Sign-in and tokens.
//!
//! Browser sign-in follows HA's OAuth flow for native apps: the app's `client_id` is
//! `http://127.0.0.1:<port>/` and the redirect is `http://127.0.0.1:<port>/callback` on the same
//! port, with PKCE (S256). HA requires the same `client_id` to refresh tokens later, so it is
//! saved together with the refresh token. Verified against HA 2026.12.1 (docs/decisions.md).

use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tracing::{debug, info};

/// What the engine keeps to stay signed in. Never logged (Debug is redacted).
#[derive(Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Credentials {
    /// From browser sign-in. `auth_client_id` is the OAuth client id used at sign-in.
    Refresh { auth_client_id: String, refresh_token: String },
    /// A pasted long-lived access token.
    LongLived { token: String },
}

impl std::fmt::Debug for Credentials {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Credentials::Refresh { auth_client_id, .. } => write!(f, "Refresh({auth_client_id}, <redacted>)"),
            Credentials::LongLived { .. } => write!(f, "LongLived(<redacted>)"),
        }
    }
}

impl Credentials {
    pub fn method(&self) -> &'static str {
        match self {
            Credentials::Refresh { .. } => "browser",
            Credentials::LongLived { .. } => "token",
        }
    }
}

#[derive(Debug)]
pub enum HttpError {
    /// HA rejected the credentials: the login was revoked or deleted.
    Rejected(String),
    /// Network or server trouble. Try again later.
    Other(String),
}

impl std::fmt::Display for HttpError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            HttpError::Rejected(m) => write!(f, "rejected by Home Assistant: {m}"),
            HttpError::Other(m) => write!(f, "{m}"),
        }
    }
}

fn http() -> reqwest::Client {
    reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(20))
        .build()
        .expect("http client")
}

#[derive(Deserialize)]
struct TokenResponse {
    access_token: String,
    #[serde(default)]
    refresh_token: Option<String>,
}

async fn token_request(base: &str, form: &[(&str, &str)]) -> Result<TokenResponse, HttpError> {
    let body = url::form_urlencoded::Serializer::new(String::new()).extend_pairs(form).finish();
    let resp = http()
        .post(format!("{}/auth/token", base.trim_end_matches('/')))
        .header("Content-Type", "application/x-www-form-urlencoded")
        .body(body)
        .send()
        .await
        .map_err(|e| HttpError::Other(format!("cannot reach Home Assistant: {e}")))?;
    let status = resp.status();
    let text = resp.text().await.map_err(|e| HttpError::Other(e.to_string()))?;
    if status.is_success() {
        return serde_json::from_str(&text).map_err(|e| HttpError::Other(format!("bad token response: {e}")));
    }
    // 400 invalid_grant / invalid_request means the token or code is not valid (any more).
    if status.as_u16() == 400 || status.as_u16() == 403 {
        let err = serde_json::from_str::<serde_json::Value>(&text)
            .ok()
            .and_then(|v| v.get("error").and_then(|e| e.as_str()).map(str::to_string))
            .unwrap_or_else(|| status.to_string());
        return Err(HttpError::Rejected(err));
    }
    Err(HttpError::Other(format!("Home Assistant returned {status}")))
}

/// Returns an access token for a WebSocket connection.
pub async fn access_token(base: &str, creds: &Credentials) -> Result<String, HttpError> {
    match creds {
        Credentials::LongLived { token } => Ok(token.clone()),
        Credentials::Refresh { auth_client_id, refresh_token } => {
            let form = [
                ("grant_type", "refresh_token"),
                ("refresh_token", refresh_token.as_str()),
                ("client_id", auth_client_id.as_str()),
            ];
            Ok(token_request(base, &form).await?.access_token)
        }
    }
}

/// Deletes a refresh token in HA (sign out). Long-lived tokens are left alone: they are
/// managed on the HA profile page.
pub async fn revoke(base: &str, creds: &Credentials) {
    if let Credentials::Refresh { refresh_token, .. } = creds {
        let body = url::form_urlencoded::Serializer::new(String::new())
            .extend_pairs([("token", refresh_token.as_str()), ("action", "revoke")])
            .finish();
        let res = http()
            .post(format!("{}/auth/token", base.trim_end_matches('/')))
            .header("Content-Type", "application/x-www-form-urlencoded")
            .body(body)
            .send()
            .await;
        debug!("revoke refresh token: {:?}", res.map(|r| r.status()));
    }
}

fn random_b64(bytes: usize) -> String {
    let mut b = vec![0u8; bytes];
    getrandom::fill(&mut b).expect("os random");
    URL_SAFE_NO_PAD.encode(b)
}

/// A browser sign-in in progress: a loopback listener waiting for HA's redirect.
pub struct BrowserSignIn {
    listener: TcpListener,
    base: String,
    client_id: String,
    redirect_uri: String,
    state: String,
    verifier: String,
    pub authorize_url: String,
}

impl BrowserSignIn {
    pub async fn start(base: &str) -> std::io::Result<Self> {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await?;
        let port = listener.local_addr()?.port();
        let client_id = format!("http://127.0.0.1:{port}/");
        let redirect_uri = format!("http://127.0.0.1:{port}/callback");
        let state = random_b64(16);
        let verifier = random_b64(32);
        let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
        let base = base.trim_end_matches('/').to_string();
        let mut url = url::Url::parse(&format!("{base}/auth/authorize")).map_err(std::io::Error::other)?;
        url.query_pairs_mut()
            .append_pair("response_type", "code")
            .append_pair("client_id", &client_id)
            .append_pair("redirect_uri", &redirect_uri)
            .append_pair("state", &state)
            .append_pair("code_challenge", &challenge)
            .append_pair("code_challenge_method", "S256");
        info!(port, "browser sign-in listening on loopback");
        Ok(Self { listener, base, client_id, redirect_uri, state, verifier, authorize_url: url.into() })
    }

    /// Waits for the browser to come back, then exchanges the code for tokens.
    pub async fn finish(self, timeout: Duration) -> Result<Credentials, String> {
        let code = tokio::time::timeout(timeout, self.wait_for_code())
            .await
            .map_err(|_| "Sign-in timed out. Try again.".to_string())??;
        let form = [
            ("grant_type", "authorization_code"),
            ("code", code.as_str()),
            ("client_id", self.client_id.as_str()),
            ("code_verifier", self.verifier.as_str()),
        ];
        let tokens = token_request(&self.base, &form).await.map_err(|e| format!("Sign-in failed: {e}"))?;
        let refresh_token = tokens.refresh_token.ok_or("Home Assistant did not return a refresh token")?;
        Ok(Credentials::Refresh { auth_client_id: self.client_id, refresh_token })
    }

    async fn wait_for_code(&self) -> Result<String, String> {
        loop {
            let (mut sock, _) = self.listener.accept().await.map_err(|e| e.to_string())?;
            let mut buf = vec![0u8; 8192];
            let mut n = 0;
            while n < buf.len() {
                let read = tokio::time::timeout(Duration::from_secs(5), sock.read(&mut buf[n..])).await;
                match read {
                    Ok(Ok(0)) | Err(_) => break,
                    Ok(Ok(k)) => n += k,
                    Ok(Err(_)) => break,
                }
                if buf[..n].windows(4).any(|w| w == b"\r\n\r\n") {
                    break;
                }
            }
            let request = String::from_utf8_lossy(&buf[..n]);
            let target = request.lines().next().and_then(|l| l.split(' ').nth(1)).unwrap_or("");
            let parsed = url::Url::parse(&format!("http://127.0.0.1{target}")).ok();
            let Some(parsed) = parsed.filter(|u| u.path() == "/callback") else {
                let _ = respond(&mut sock, 404, "Not found").await;
                continue;
            };
            let q: std::collections::HashMap<_, _> = parsed.query_pairs().into_owned().collect();
            if q.get("state") != Some(&self.state) {
                let _ = respond(&mut sock, 400, "This sign-in link is not valid. Start again from HA Desktop.").await;
                continue;
            }
            if let Some(err) = q.get("error") {
                let _ = respond(&mut sock, 200, "Sign-in was cancelled. You can close this tab.").await;
                return Err(format!("Sign-in was cancelled ({err})."));
            }
            let Some(code) = q.get("code").cloned() else {
                let _ = respond(&mut sock, 400, "Missing code.").await;
                continue;
            };
            let _ = respond(&mut sock, 200, "Signed in to HA Desktop. You can close this tab.").await;
            debug!(redirect_uri = %self.redirect_uri, "received authorization code");
            return Ok(code);
        }
    }
}

async fn respond(sock: &mut tokio::net::TcpStream, status: u16, text: &str) -> std::io::Result<()> {
    let body = format!(
        "<!doctype html><meta charset=utf-8><title>HA Desktop</title>\
         <body style=\"font-family:system-ui,sans-serif;margin:3em\"><p>{text}</p></body>"
    );
    let reason = if status == 200 { "OK" } else { "Error" };
    let head = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\n\
         Connection: close\r\nCache-Control: no-store\r\n\r\n",
        body.len()
    );
    sock.write_all(head.as_bytes()).await?;
    sock.write_all(body.as_bytes()).await?;
    sock.shutdown().await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn debug_redacts() {
        let c = Credentials::Refresh { auth_client_id: "http://127.0.0.1:1/".into(), refresh_token: "SECRET".into() };
        assert!(!format!("{c:?}").contains("SECRET"));
        assert!(!format!("{:?}", Credentials::LongLived { token: "SECRET".into() }).contains("SECRET"));
    }

    #[tokio::test]
    async fn callback_checks_state_and_returns_code() {
        let s = BrowserSignIn::start("http://ha.invalid").await.unwrap();
        assert!(s.authorize_url.contains("code_challenge_method=S256"));
        let port = s.listener.local_addr().unwrap().port();
        let state = s.state.clone();
        let waiter = tokio::spawn(async move { s.wait_for_code().await });
        let get = |path: String| async move {
            let mut c = tokio::net::TcpStream::connect(("127.0.0.1", port)).await.unwrap();
            c.write_all(format!("GET {path} HTTP/1.1\r\nHost: x\r\n\r\n").as_bytes()).await.unwrap();
            let mut out = String::new();
            c.read_to_string(&mut out).await.unwrap();
            out
        };
        assert!(get("/callback?code=x&state=wrong".into()).await.starts_with("HTTP/1.1 400"));
        assert!(get("/favicon.ico".into()).await.starts_with("HTTP/1.1 404"));
        assert!(get(format!("/callback?code=abc&state={state}")).await.starts_with("HTTP/1.1 200"));
        assert_eq!(waiter.await.unwrap().unwrap(), "abc");
    }
}
