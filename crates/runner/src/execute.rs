//! Shared "apply auth + send" step used by the collection runner and the desktop app.

use apitester_auth::{apply_auth, apply_digest_challenge, AuthConfig, AuthRequestContext};
use apitester_core::models::{AppSettings, Cookie, RequestItem, ResponseData};
use apitester_core::variables::VariableContext;
use apitester_net::{HttpClient, HttpRequestOptions};
use chrono::Utc;
use thiserror::Error;

/// Failure of [`execute_with_auth`].
#[derive(Debug, Error)]
pub enum ExecuteError {
    #[error("auth error: {0}")]
    Auth(String),
    #[error("{0}")]
    Http(String),
}

/// Applies `auth` to `req` and sends it.
///
/// Digest auth without a stored nonce needs a challenge round-trip: the request is first sent
/// without credentials, and when the server answers `401` with a `WWW-Authenticate: Digest`
/// challenge, the request is sent again with the computed `Authorization` header.
pub async fn execute_with_auth(
    client: &HttpClient,
    req: &RequestItem,
    vars: &VariableContext,
    auth: &AuthConfig,
    auth_ctx: &AuthRequestContext,
    cookies: Vec<Cookie>,
    settings: AppSettings,
) -> Result<ResponseData, ExecuteError> {
    if let AuthConfig::Digest(cfg) = auth {
        if cfg.nonce.is_empty() {
            let probe_opts = HttpRequestOptions {
                extra_headers: Vec::new(),
                extra_query: Vec::new(),
                cookies: cookies.clone(),
                settings: settings.clone(),
            };
            let probe = send(client, req, vars, &probe_opts).await?;
            let Some(challenge) = digest_challenge(&probe) else {
                return Ok(probe);
            };
            let auth_app = apply_digest_challenge(cfg, auth_ctx, &challenge)
                .map_err(|e| ExecuteError::Auth(e.to_string()))?;

            let mut retry_cookies = cookies;
            merge_cookies(&mut retry_cookies, &probe.cookies);
            let retry_opts = HttpRequestOptions {
                extra_headers: auth_app.headers,
                extra_query: auth_app.query_params,
                cookies: retry_cookies,
                settings,
            };
            let mut resp = send(client, req, vars, &retry_opts).await?;

            let mut logs = probe.console_logs;
            logs.append(&mut resp.console_logs);
            resp.console_logs = logs;
            let mut set_cookies = probe.cookies;
            merge_cookies(&mut set_cookies, &resp.cookies);
            resp.cookies = set_cookies;
            return Ok(resp);
        }
    }

    let auth_app = apply_auth(auth, auth_ctx).map_err(|e| ExecuteError::Auth(e.to_string()))?;
    let opts = HttpRequestOptions {
        extra_headers: auth_app.headers,
        extra_query: auth_app.query_params,
        cookies,
        settings,
    };
    send(client, req, vars, &opts).await
}

async fn send(
    client: &HttpClient,
    req: &RequestItem,
    vars: &VariableContext,
    opts: &HttpRequestOptions,
) -> Result<ResponseData, ExecuteError> {
    client
        .execute(req, vars, opts)
        .await
        .map_err(|e| ExecuteError::Http(e.to_string()))
}

/// Returns the `WWW-Authenticate: Digest ...` challenge of a `401` response, if any.
fn digest_challenge(resp: &ResponseData) -> Option<String> {
    if resp.status != 401 {
        return None;
    }
    resp.headers
        .iter()
        .filter(|h| h.key.eq_ignore_ascii_case("www-authenticate"))
        .map(|h| h.value.trim())
        .find(|v| v.get(..6).is_some_and(|s| s.eq_ignore_ascii_case("digest")))
        .map(str::to_string)
}

/// Stores `incoming` cookies in `jar`: a cookie replaces the one with the same name, domain and
/// path, and an already expired cookie removes it.
pub fn merge_cookies(jar: &mut Vec<Cookie>, incoming: &[Cookie]) {
    let now = Utc::now();
    for cookie in incoming {
        jar.retain(|c| {
            !(c.name == cookie.name
                && c.domain.eq_ignore_ascii_case(&cookie.domain)
                && c.path == cookie.path)
        });
        if cookie.expires.is_none_or(|exp| exp > now) {
            jar.push(cookie.clone());
        }
    }
}

#[cfg(test)]
mod tests {
    use apitester_auth::DigestConfig;
    use apitester_core::models::HttpMethod;
    use chrono::Duration;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    use super::*;

    /// Serves one canned response per accepted connection and returns the raw requests.
    async fn spawn_mock(responses: Vec<String>) -> (String, tokio::task::JoinHandle<Vec<String>>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = tokio::spawn(async move {
            let mut seen = Vec::new();
            for resp in responses {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut buf = vec![0u8; 8192];
                let n = socket.read(&mut buf).await.unwrap();
                seen.push(String::from_utf8_lossy(&buf[..n]).to_string());
                socket.write_all(resp.as_bytes()).await.unwrap();
                let _ = socket.shutdown().await;
            }
            seen
        });
        (format!("http://{addr}"), handle)
    }

    #[tokio::test]
    async fn digest_auth_answers_the_server_challenge() {
        let challenge = concat!(
            "HTTP/1.1 401 Unauthorized\r\n",
            "WWW-Authenticate: Digest realm=\"test\", qop=\"auth\", nonce=\"abc123\", opaque=\"xyz\"\r\n",
            "Content-Length: 0\r\nConnection: close\r\n\r\n"
        );
        let ok = "HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok";
        let (base, server) = spawn_mock(vec![challenge.into(), ok.into()]).await;

        let req = RequestItem::new("Digest", HttpMethod::Get, format!("{base}/secure?a=1"));
        let auth = AuthConfig::Digest(DigestConfig {
            username: "user".into(),
            password: "pass".into(),
            ..Default::default()
        });
        let ctx = AuthRequestContext {
            method: "GET".into(),
            url: format!("{base}/secure?a=1"),
            headers: Vec::new(),
            body: Vec::new(),
        };

        let resp = execute_with_auth(
            &HttpClient::new(),
            &req,
            &VariableContext::new(),
            &auth,
            &ctx,
            Vec::new(),
            AppSettings::default(),
        )
        .await
        .unwrap();
        let seen = server.await.unwrap();

        assert_eq!(resp.status, 200);
        assert_eq!(seen.len(), 2);
        assert!(!seen[0].to_ascii_lowercase().contains("authorization:"));
        let second = seen[1].to_ascii_lowercase();
        assert!(second.contains("authorization: digest"), "{second}");
        assert!(second.contains("nonce=\"abc123\""));
        assert!(second.contains("uri=\"/secure?a=1\""));
    }

    #[tokio::test]
    async fn digest_auth_returns_response_without_challenge() {
        let ok = "HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok";
        let (base, server) = spawn_mock(vec![ok.into()]).await;
        let req = RequestItem::new("Open", HttpMethod::Get, format!("{base}/open"));
        let auth = AuthConfig::Digest(DigestConfig::default());
        let ctx = AuthRequestContext {
            method: "GET".into(),
            url: format!("{base}/open"),
            ..Default::default()
        };

        let resp = execute_with_auth(
            &HttpClient::new(),
            &req,
            &VariableContext::new(),
            &auth,
            &ctx,
            Vec::new(),
            AppSettings::default(),
        )
        .await
        .unwrap();

        assert_eq!(resp.status, 200);
        assert_eq!(server.await.unwrap().len(), 1);
    }

    #[test]
    fn merge_cookies_replaces_and_expires() {
        let mut jar = vec![Cookie {
            name: "sid".into(),
            value: "old".into(),
            domain: "h".into(),
            path: "/".into(),
            ..Default::default()
        }];
        let fresh = Cookie {
            name: "sid".into(),
            value: "new".into(),
            domain: "h".into(),
            path: "/".into(),
            ..Default::default()
        };
        merge_cookies(&mut jar, &[fresh]);
        assert_eq!(jar.len(), 1);
        assert_eq!(jar[0].value, "new");

        let expired = Cookie {
            name: "sid".into(),
            domain: "h".into(),
            path: "/".into(),
            expires: Some(Utc::now() - Duration::seconds(10)),
            ..Default::default()
        };
        merge_cookies(&mut jar, &[expired]);
        assert!(jar.is_empty());
    }
}
