use std::time::Duration;

use corral_core::{Error, Result};
use reqwest::header::{HeaderMap, RETRY_AFTER};
use reqwest::{Method, StatusCode};
use secrecy::{ExposeSecret, SecretString};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::Value;
use url::Url;

const TIMEOUT: Duration = Duration::from_secs(30);
const LONGEST_WAIT: Duration = Duration::from_secs(10);

/// Cloudflare's v4 API, called with one API token.
pub(crate) struct Api {
    http: reqwest::Client,
    base: String,
    token: SecretString,
}

/// What every answer of the API is wrapped in.
#[derive(Default, Deserialize)]
struct Envelope {
    #[serde(default)]
    success: bool,
    #[serde(default)]
    errors: Vec<Problem>,
    #[serde(default)]
    result: Value,
}

#[derive(Deserialize)]
struct Problem {
    code: i64,
    message: String,
}

impl Api {
    pub(crate) fn new(base: &Url, token: SecretString) -> Result<Self> {
        let http = reqwest::Client::builder()
            .timeout(TIMEOUT)
            .build()
            .map_err(|err| Error::internal("make the Cloudflare API's HTTP client", err))?;
        Ok(Self {
            http,
            base: base.as_str().trim_end_matches('/').to_owned(),
            token,
        })
    }

    pub(crate) async fn get<T: DeserializeOwned>(
        &self,
        path: &str,
        query: &[(&str, &str)],
    ) -> Result<T> {
        self.call(Method::GET, path, query, None).await
    }

    pub(crate) async fn send<T: DeserializeOwned>(
        &self,
        method: Method,
        path: &str,
        body: &Value,
    ) -> Result<T> {
        self.call(method, path, &[], Some(body)).await
    }

    /// Deletes what is at `path`, and succeeds when nothing is.
    pub(crate) async fn delete(&self, path: &str) -> Result<()> {
        self.unless_missing(Method::DELETE, path, None).await
    }

    /// Puts `body` at `path`, and succeeds when nothing is there.
    pub(crate) async fn put_unless_missing(&self, path: &str, body: &Value) -> Result<()> {
        self.unless_missing(Method::PUT, path, Some(body)).await
    }

    async fn unless_missing(&self, method: Method, path: &str, body: Option<&Value>) -> Result<()> {
        let (status, envelope) = self.exchange(method, path, &[], body).await?;
        if status == StatusCode::NOT_FOUND {
            return Ok(());
        }
        check(status, &envelope)
    }

    async fn call<T: DeserializeOwned>(
        &self,
        method: Method,
        path: &str,
        query: &[(&str, &str)],
        body: Option<&Value>,
    ) -> Result<T> {
        let (status, envelope) = self.exchange(method, path, query, body).await?;
        check(status, &envelope)?;
        serde_json::from_value(envelope.result).map_err(|err| {
            Error::internal(
                "cloudflare",
                format!("{} an unexpected result: {err}", status.as_u16()),
            )
        })
    }

    /// Sends the request, once more after the wait Cloudflare asks for when it is rate limited.
    async fn exchange(
        &self,
        method: Method,
        path: &str,
        query: &[(&str, &str)],
        body: Option<&Value>,
    ) -> Result<(StatusCode, Envelope)> {
        let request = || {
            let request = self
                .http
                .request(method.clone(), format!("{}{path}", self.base))
                .bearer_auth(self.token.expose_secret())
                .query(query);
            match body {
                Some(body) => request.json(body),
                None => request,
            }
        };
        let mut response = request().send().await.map_err(unreachable)?;
        if response.status() == StatusCode::TOO_MANY_REQUESTS {
            tokio::time::sleep(wait(response.headers())).await;
            response = request().send().await.map_err(unreachable)?;
        }
        let status = response.status();
        let body = response.bytes().await.map_err(unreachable)?;
        Ok((status, serde_json::from_slice(&body).unwrap_or_default()))
    }
}

fn unreachable(err: reqwest::Error) -> Error {
    Error::internal("cloudflare", err)
}

fn check(status: StatusCode, envelope: &Envelope) -> Result<()> {
    if status.is_success() && envelope.success {
        return Ok(());
    }
    let problems: Vec<String> = envelope
        .errors
        .iter()
        .map(|problem| format!("{} {}", problem.code, problem.message))
        .collect();
    let mut message = status.as_u16().to_string();
    if !problems.is_empty() {
        message = format!("{message} {}", problems.join("; "));
    }
    Err(Error::internal("cloudflare", message))
}

/// The `Retry-After` seconds of a rate-limited answer, at most `LONGEST_WAIT`, which is also the
/// wait when the answer gives none.
fn wait(headers: &HeaderMap) -> Duration {
    headers
        .get(RETRY_AFTER)
        .and_then(|value| value.to_str().ok()?.trim().parse().ok())
        .map_or(LONGEST_WAIT, |seconds| {
            Duration::from_secs(seconds).min(LONGEST_WAIT)
        })
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use reqwest::header::{HeaderMap, HeaderValue, RETRY_AFTER};

    use super::wait;

    fn retry_after(value: &'static str) -> HeaderMap {
        HeaderMap::from_iter([(RETRY_AFTER, HeaderValue::from_static(value))])
    }

    #[test]
    fn a_rate_limit_is_waited_out_for_at_most_ten_seconds() {
        assert_eq!(wait(&retry_after("2")), Duration::from_secs(2));
        assert_eq!(wait(&retry_after("3600")), Duration::from_secs(10));
        assert_eq!(
            wait(&retry_after("Wed, 21 Oct 2026 07:28:00 GMT")),
            Duration::from_secs(10)
        );
        assert_eq!(wait(&HeaderMap::new()), Duration::from_secs(10));
    }
}
