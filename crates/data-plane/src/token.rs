use std::time::Duration;

use anyhow::{anyhow, Context};
use bytes::Bytes;
use gateway_config::CompiledSnapshot;
use pingora_http::ResponseHeader;
use pingora_proxy::Session;

use crate::limits::RateLimiter;

/// Largest body the token proxy will buffer. Token requests are form posts with
/// a handful of short fields; anything larger is a mistake or an attempt to
/// exhaust memory.
const MAX_TOKEN_BODY: usize = 1024 * 1024;

/// Reverse proxy for Keycloak's token endpoint.
///
/// The data plane does not authenticate token requests itself; Keycloak still
/// verifies the client credentials. The proxy exists so clients can reach the
/// token endpoint through the gateway without direct Keycloak access.
pub struct TokenProxy {
    client: reqwest::Client,
    cors_origins: Vec<String>,
    rps: u64,
}

impl TokenProxy {
    pub fn new(ca_file: Option<&str>, cors_origins: Vec<String>, rps: u64) -> anyhow::Result<Self> {
        let mut builder = reqwest::Client::builder()
            .timeout(Duration::from_secs(15))
            .redirect(reqwest::redirect::Policy::none());
        if let Some(ca_file) = ca_file {
            let pem = std::fs::read(ca_file)
                .with_context(|| format!("reading token endpoint CA {ca_file}"))?;
            for cert in
                reqwest::Certificate::from_pem_bundle(&pem).context("parsing token endpoint CA")?
            {
                builder = builder.add_root_certificate(cert);
            }
        }
        Ok(Self {
            client: builder.build().context("building token endpoint client")?,
            cors_origins,
            rps,
        })
    }

    /// Handle `/token` if this request targets it. Returns true when a response
    /// was written.
    pub async fn handle(
        &self,
        session: &mut Session,
        limiter: &RateLimiter,
        snapshot: &CompiledSnapshot,
    ) -> anyhow::Result<bool> {
        let path = session.req_header().uri.path();
        if path != "/token" && path != "/token/" {
            return Ok(false);
        }

        let method = session.req_header().method.as_str().to_owned();
        let origin = allowed_origin(session, &self.cors_origins);

        if method == "OPTIONS" {
            let mut header = ResponseHeader::build(204, Some(4))?;
            header.insert_header("allow", "POST, OPTIONS")?;
            header.insert_header("access-control-allow-methods", "POST, OPTIONS")?;
            let requested = header_value(session, "access-control-request-headers")
                .unwrap_or_else(|| "authorization, content-type".to_string());
            header.insert_header("access-control-allow-headers", requested)?;
            header.insert_header("access-control-max-age", "600")?;
            if let Some(origin) = origin {
                header.insert_header("access-control-allow-origin", origin)?;
                header.insert_header("vary", "Origin")?;
            }
            session
                .write_response_header(Box::new(header), true)
                .await?;
            return Ok(true);
        }

        if method != "POST" {
            return self
                .error(
                    session,
                    origin.as_deref(),
                    405,
                    "method_not_allowed",
                    "use POST /token",
                )
                .await;
        }

        let Some(endpoint) = snapshot
            .oauth
            .as_ref()
            .and_then(|oauth| oauth.token_endpoint.as_deref())
        else {
            return self
                .error(
                    session,
                    origin.as_deref(),
                    503,
                    "token_endpoint_unavailable",
                    "the snapshot has no Keycloak token endpoint",
                )
                .await;
        };

        let client_ip = session
            .client_addr()
            .and_then(|addr| addr.as_inet().map(|addr| addr.ip().to_string()))
            .unwrap_or_else(|| "unknown".to_string());
        if !limiter.allow(&format!("token:{client_ip}"), self.rps) {
            return self
                .error(
                    session,
                    origin.as_deref(),
                    429,
                    "rate_limited",
                    "too many token requests",
                )
                .await;
        }

        // Pingora reads the whole request body into memory, so a missing
        // length (HTTP/1.1 chunked) has no bound. Token forms are small and
        // clients send a length; require one instead of buffering blindly.
        let Some(length) = header_value(session, "content-length") else {
            return self
                .error(
                    session,
                    origin.as_deref(),
                    411,
                    "length_required",
                    "token requests must include content-length",
                )
                .await;
        };
        match length.parse::<usize>() {
            Ok(length) if length <= MAX_TOKEN_BODY => {}
            _ => {
                return self
                    .error(
                        session,
                        origin.as_deref(),
                        413,
                        "payload_too_large",
                        "token request body is too large",
                    )
                    .await;
            }
        }

        let body = session.read_request_body().await?.unwrap_or_default();
        if body.len() > MAX_TOKEN_BODY {
            return self
                .error(
                    session,
                    origin.as_deref(),
                    413,
                    "payload_too_large",
                    "token request body is too large",
                )
                .await;
        }
        let mut request = self.client.post(endpoint).body(body.to_vec());
        for name in ["content-type", "authorization", "accept"] {
            if let Some(value) = header_value(session, name) {
                request = request.header(name, value);
            }
        }
        request = request.header("x-forwarded-for", client_ip);

        let response = match request.send().await {
            Ok(response) => response,
            Err(err) => {
                log::warn!("token endpoint request failed: {err:#}");
                return self
                    .error(
                        session,
                        origin.as_deref(),
                        502,
                        "token_endpoint_error",
                        "token endpoint request failed",
                    )
                    .await;
            }
        };

        let status = response.status().as_u16();
        let content_type = response
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned);
        let body = response.bytes().await?;

        let mut header = ResponseHeader::build(status, Some(5))?;
        if let Some(content_type) = content_type {
            header.insert_header("content-type", content_type)?;
        }
        header.insert_header("content-length", body.len().to_string())?;
        header.insert_header("cache-control", "no-store")?;
        header.insert_header("pragma", "no-cache")?;
        if let Some(origin) = origin {
            header.insert_header("access-control-allow-origin", origin)?;
            header.insert_header("vary", "Origin")?;
        }

        let end = body.is_empty();
        session.write_response_header(Box::new(header), end).await?;
        if !end {
            session.write_response_body(Some(body), true).await?;
        }
        Ok(true)
    }

    async fn error(
        &self,
        session: &mut Session,
        origin: Option<&str>,
        status: u16,
        code: &str,
        message: &str,
    ) -> anyhow::Result<bool> {
        let body = Bytes::from(
            serde_json::to_vec(&serde_json::json!({
                "error": code,
                "error_description": message,
            }))
            .map_err(|err| anyhow!("serializing token proxy error: {err}"))?,
        );
        let mut header = ResponseHeader::build(status, Some(5))?;
        header.insert_header("content-type", "application/json")?;
        header.insert_header("content-length", body.len().to_string())?;
        header.insert_header("cache-control", "no-store")?;
        header.insert_header("pragma", "no-cache")?;
        if let Some(origin) = origin {
            header.insert_header("access-control-allow-origin", origin)?;
            header.insert_header("vary", "Origin")?;
        }
        session
            .write_response_header(Box::new(header), false)
            .await?;
        session.write_response_body(Some(body), true).await?;
        Ok(true)
    }
}

fn header_value(session: &Session, name: &str) -> Option<String> {
    session
        .req_header()
        .headers
        .get(name)
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned)
}

fn allowed_origin(session: &Session, configured: &[String]) -> Option<String> {
    let origin = header_value(session, "origin")?;
    if configured.iter().any(|allowed| allowed == "*") {
        return Some("*".to_string());
    }
    configured
        .iter()
        .find(|allowed| *allowed == &origin)
        .map(|_| origin)
}
