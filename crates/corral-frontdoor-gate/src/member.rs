//! The public API as the member of a login, through a session the server mints for it.

use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use corral_api::session;
use reqwest::header::{CONTENT_TYPE, COOKIE, HeaderValue};
use reqwest::{Method, Response, StatusCode};
use secrecy::{ExposeSecret, SecretString};
use serde::de::{DeserializeOwned, IgnoredAny};
use serde::{Deserialize, Serialize};

use crate::api::ConsoleSessionMinted;
use crate::client::ServerClient;

/// How long a request to the API may take, its answer read in full.
const PATIENCE: Duration = Duration::from_secs(30);

/// Calls `/api` with the member's session, minted again once when the API no longer takes it.
/// Clones share the session.
#[derive(Clone)]
pub(crate) struct MemberClient {
    server: ServerClient,
    username: String,
    cookie: Arc<Mutex<HeaderValue>>,
    /// The web UI's base URL, as people open it.
    pub(crate) web: String,
    patience: Duration,
}

#[derive(Debug)]
pub(crate) enum Error {
    /// The API did not do what was asked, and says why.
    Refused(String),
    /// The API refused a session minted again, or the login has no member any more.
    SessionEnded,
    /// The API did not answer within the client's patience.
    TimedOut,
    /// Corral could not be asked, or its answer could not be read.
    Failed(corral_core::Error),
}

#[derive(Deserialize)]
struct ErrorBody {
    error: String,
}

impl MemberClient {
    /// Refused with why when the login `username` has no member.
    pub(crate) async fn open(server: ServerClient, username: &str) -> Result<Self, Error> {
        match server
            .console_session(username)
            .await
            .map_err(Error::Failed)?
        {
            ConsoleSessionMinted::Minted { cookie, web, .. } => Ok(Self {
                cookie: Arc::new(Mutex::new(header(&cookie)?)),
                server,
                username: username.to_owned(),
                web,
                patience: PATIENCE,
            }),
            ConsoleSessionMinted::Refused { reason } => Err(Error::Refused(reason)),
        }
    }

    pub(crate) async fn get<T: DeserializeOwned>(&self, path: &str) -> Result<T, Error> {
        self.send(Method::GET, path, None).await
    }

    pub(crate) async fn post<T: DeserializeOwned>(
        &self,
        path: &str,
        body: &impl Serialize,
    ) -> Result<T, Error> {
        self.send(Method::POST, path, Some(json(path, body)?)).await
    }

    pub(crate) async fn put<T: DeserializeOwned>(
        &self,
        path: &str,
        body: &impl Serialize,
    ) -> Result<T, Error> {
        self.send(Method::PUT, path, Some(json(path, body)?)).await
    }

    pub(crate) async fn delete(&self, path: &str) -> Result<(), Error> {
        self.send::<IgnoredAny>(Method::DELETE, path, None)
            .await
            .map(drop)
    }

    async fn send<T: DeserializeOwned>(
        &self,
        method: Method,
        path: &str,
        body: Option<String>,
    ) -> Result<T, Error> {
        let mut response = self.once(method.clone(), path, body.clone()).await?;
        if response.status() == StatusCode::UNAUTHORIZED {
            self.mint_again().await?;
            response = self.once(method, path, body).await?;
            if response.status() == StatusCode::UNAUTHORIZED {
                return Err(Error::SessionEnded);
            }
        }
        read(response, path).await
    }

    async fn once(
        &self,
        method: Method,
        path: &str,
        body: Option<String>,
    ) -> Result<Response, Error> {
        let cookie = self
            .cookie
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        let mut request = self
            .server
            .http
            .request(method, format!("{}{path}", self.server.base))
            .timeout(self.patience)
            .header(COOKIE, cookie);
        if let Some(body) = body {
            request = request.header(CONTENT_TYPE, "application/json").body(body);
        }
        request.send().await.map_err(|err| unanswered(path, err))
    }

    async fn mint_again(&self) -> Result<(), Error> {
        match self
            .server
            .console_session(&self.username)
            .await
            .map_err(Error::Failed)?
        {
            ConsoleSessionMinted::Minted { cookie, .. } => {
                *self.cookie.lock().unwrap_or_else(PoisonError::into_inner) = header(&cookie)?;
                Ok(())
            }
            ConsoleSessionMinted::Refused { .. } => Err(Error::SessionEnded),
        }
    }
}

/// The `Cookie` header for a session, kept out of logs.
fn header(cookie: &SecretString) -> Result<HeaderValue, Error> {
    let line = format!("{}={}", session::COOKIE, cookie.expose_secret());
    let mut value = HeaderValue::from_str(&line).map_err(|err| {
        Error::Failed(corral_core::Error::internal(
            "read the session Corral minted",
            err,
        ))
    })?;
    value.set_sensitive(true);
    Ok(value)
}

fn json(path: &str, body: &impl Serialize) -> Result<String, Error> {
    serde_json::to_string(body).map_err(|err| failed(path, err))
}

async fn read<T: DeserializeOwned>(response: Response, path: &str) -> Result<T, Error> {
    let status = response.status();
    let body = response
        .bytes()
        .await
        .map_err(|err| unanswered(path, err))?;
    if !status.is_success() {
        let sentence = serde_json::from_slice::<ErrorBody>(&body)
            .map_or_else(|_| status.to_string(), |body| body.error);
        return Err(Error::Refused(sentence));
    }
    let body: &[u8] = if body.is_empty() { b"null" } else { &body };
    serde_json::from_slice(body).map_err(|err| failed(path, err))
}

fn unanswered(path: &str, err: reqwest::Error) -> Error {
    if err.is_timeout() {
        Error::TimedOut
    } else {
        failed(path, err)
    }
}

fn failed(path: &str, err: impl std::error::Error + Send + Sync + 'static) -> Error {
    Error::Failed(corral_core::Error::internal(
        format!("ask Corral at {path}"),
        err,
    ))
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex, PoisonError};
    use std::time::Duration;

    use axum::extract::State;
    use axum::http::header::{CONTENT_TYPE, COOKIE};
    use axum::http::{HeaderMap, Method, StatusCode};
    use axum::response::{IntoResponse, Response};
    use axum::routing::{any, post};
    use axum::{Json, Router};
    use serde_json::{Value, json};

    use super::{Error, MemberClient};
    use crate::api::CONSOLE_SESSION;
    use crate::{GateSecret, ServerClient};

    /// What the server mints and the API answers.
    struct Mock {
        /// The sessions minted, in turn; past them, the login is refused.
        sessions: &'static [&'static str],
        /// The sessions the API takes.
        accepted: &'static [&'static str],
        /// What the API answers a session it takes.
        answer: fn() -> Response,
    }

    #[derive(Default)]
    struct Seen {
        mints: usize,
        /// Each API request's method, `Cookie` and `Content-Type`.
        requests: Vec<(Method, String, Option<String>)>,
    }

    type Shared = Arc<(Mock, Mutex<Seen>)>;

    /// Where the API never answers.
    const SILENT: &str = "/api/silent";

    fn ok() -> Response {
        Json(json!({ "ok": true })).into_response()
    }

    async fn mint(State(shared): State<Shared>) -> Json<Value> {
        let (mock, seen) = &*shared;
        let mut seen = seen.lock().unwrap_or_else(PoisonError::into_inner);
        let minted = match mock.sessions.get(seen.mints) {
            Some(cookie) => json!({
                "state": "minted",
                "cookie": cookie,
                "expiresInSecs": 60,
                "web": "https://corral.example.com",
            }),
            None => json!({ "state": "refused", "reason": "this account is disabled" }),
        };
        seen.mints += 1;
        Json(minted)
    }

    async fn api(State(shared): State<Shared>, method: Method, headers: HeaderMap) -> Response {
        let (mock, seen) = &*shared;
        let header = |name| {
            headers
                .get(name)
                .map(|value: &axum::http::HeaderValue| value.to_str().unwrap().to_owned())
        };
        let cookie = header(COOKIE).unwrap_or_default();
        seen.lock()
            .unwrap_or_else(PoisonError::into_inner)
            .requests
            .push((method, cookie.clone(), header(CONTENT_TYPE)));
        let taken = mock
            .accepted
            .iter()
            .any(|session| cookie == format!("corral_session={session}"));
        if taken {
            (mock.answer)()
        } else {
            (
                StatusCode::UNAUTHORIZED,
                Json(json!({ "error": "not signed in" })),
            )
                .into_response()
        }
    }

    async fn served(mock: Mock) -> (Result<MemberClient, Error>, Shared) {
        let shared: Shared = Arc::new((mock, Mutex::default()));
        let app = Router::new()
            .route(CONSOLE_SESSION, post(mint))
            .route("/api/{*path}", any(api))
            .route(SILENT, any(std::future::pending::<Response>))
            .with_state(shared.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let secret = GateSecret::new("s".repeat(40).into()).unwrap();
        let server = ServerClient::new(&base, secret, Duration::from_secs(1)).unwrap();
        (MemberClient::open(server, "main.adam").await, shared)
    }

    fn seen(shared: &Shared) -> (usize, Vec<(Method, String, Option<String>)>) {
        let seen = shared.1.lock().unwrap_or_else(PoisonError::into_inner);
        (seen.mints, seen.requests.clone())
    }

    fn cookie(session: &str) -> String {
        format!("corral_session={session}")
    }

    #[tokio::test]
    async fn every_request_carries_the_session_and_posts_and_puts_say_json() {
        let (client, shared) = served(Mock {
            sessions: &["one"],
            accepted: &["one"],
            answer: ok,
        })
        .await;
        let client = client.unwrap();
        assert_eq!(client.web, "https://corral.example.com");
        let got: Value = client.get("/api/sandboxes").await.unwrap();
        assert_eq!(got, json!({ "ok": true }));
        let _: Value = client
            .post("/api/sandboxes/main/wake", &json!({}))
            .await
            .unwrap();
        let _: Value = client
            .put("/api/sandboxes/main/setup/1", &json!({}))
            .await
            .unwrap();
        client.delete("/api/sandboxes/main").await.unwrap();
        let json = Some("application/json".to_owned());
        assert_eq!(
            seen(&shared),
            (
                1,
                vec![
                    (Method::GET, cookie("one"), None),
                    (Method::POST, cookie("one"), json.clone()),
                    (Method::PUT, cookie("one"), json),
                    (Method::DELETE, cookie("one"), None),
                ]
            )
        );
    }

    #[tokio::test]
    async fn a_refused_session_is_minted_again_once_and_the_request_repeated_with_it() {
        let (client, shared) = served(Mock {
            sessions: &["one", "two"],
            accepted: &["two"],
            answer: ok,
        })
        .await;
        let client = client.unwrap();
        let _: Value = client
            .post("/api/sandboxes/main/sleep", &json!({}))
            .await
            .unwrap();
        let _: Value = client.get("/api/sandboxes").await.unwrap();
        let json = Some("application/json".to_owned());
        assert_eq!(
            seen(&shared),
            (
                2,
                vec![
                    (Method::POST, cookie("one"), json.clone()),
                    (Method::POST, cookie("two"), json),
                    (Method::GET, cookie("two"), None),
                ]
            )
        );
    }

    #[tokio::test]
    async fn a_session_refused_again_once_minted_again_ends() {
        let (client, shared) = served(Mock {
            sessions: &["one", "two", "three"],
            accepted: &[],
            answer: ok,
        })
        .await;
        let error = client.unwrap().get::<Value>("/api/sandboxes").await;
        assert!(matches!(error, Err(Error::SessionEnded)), "{error:?}");
        let (mints, requests) = seen(&shared);
        let cookies: Vec<String> = requests.into_iter().map(|(_, cookie, _)| cookie).collect();
        assert_eq!((mints, cookies), (2, vec![cookie("one"), cookie("two")]));
    }

    #[tokio::test]
    async fn a_login_refused_a_new_session_ends_it() {
        let (client, shared) = served(Mock {
            sessions: &["one"],
            accepted: &[],
            answer: ok,
        })
        .await;
        let error = client.unwrap().get::<Value>("/api/sandboxes").await;
        assert!(matches!(error, Err(Error::SessionEnded)), "{error:?}");
        assert_eq!(seen(&shared).1.len(), 1);
    }

    #[tokio::test]
    async fn a_login_refused_its_first_session_says_why() {
        let (client, _) = served(Mock {
            sessions: &[],
            accepted: &[],
            answer: ok,
        })
        .await;
        let Err(Error::Refused(why)) = client else {
            panic!("not refused");
        };
        assert_eq!(why, "this account is disabled");
    }

    #[tokio::test]
    async fn a_refusal_carries_the_apis_sentence_or_else_its_status() {
        fn conflict() -> Response {
            (
                StatusCode::CONFLICT,
                Json(json!({ "error": "sandbox main exists already" })),
            )
                .into_response()
        }
        fn gateway() -> Response {
            (StatusCode::BAD_GATEWAY, "<html>bad gateway</html>").into_response()
        }
        for (answer, said) in [
            (conflict as fn() -> Response, "sandbox main exists already"),
            (gateway, "502 Bad Gateway"),
        ] {
            let (client, _) = served(Mock {
                sessions: &["one"],
                accepted: &["one"],
                answer,
            })
            .await;
            let error = client
                .unwrap()
                .post::<Value>("/api/sandboxes", &json!({ "name": "main" }))
                .await;
            let Err(Error::Refused(sentence)) = error else {
                panic!("not refused: {error:?}");
            };
            assert_eq!(sentence, said);
        }
    }

    #[tokio::test]
    async fn a_request_corral_never_answers_gives_up_at_the_bound() {
        let (client, _) = served(Mock {
            sessions: &["one"],
            accepted: &["one"],
            answer: ok,
        })
        .await;
        let mut client = client.unwrap();
        client.patience = Duration::from_millis(200);
        let began = std::time::Instant::now();
        let error = client.get::<Value>(SILENT).await;
        assert!(matches!(error, Err(Error::TimedOut)), "{error:?}");
        assert!(
            began.elapsed() < Duration::from_secs(5),
            "{:?}",
            began.elapsed()
        );
    }
}
