use axum::extract::State;
use axum::http::StatusCode;
use axum::routing::{delete, get, post, put};
use axum::{Json, Router};
use corral_core::app::CreateSandbox;
use corral_core::domain::{ReachRequest, SandboxName};
use corral_core::ports::Readiness;

use crate::auth::CurrentUser;
use crate::dto::{AudienceChange, ExposeChange, PathPort, SandboxDto, Wake};
use crate::error::ApiError;
use crate::extract::{JsonBody, PathParam};
use crate::state::AppState;

pub(crate) fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/sandboxes", get(list).post(create))
        .route("/api/sandboxes/{name}", get(show).delete(remove))
        .route("/api/sandboxes/{name}/wake", post(wake))
        .route("/api/sandboxes/{name}/sleep", post(sleep))
        .route("/api/sandboxes/{name}/stop", post(sleep))
        .route("/api/sandboxes/{name}/restart", post(restart))
        .route("/api/sandboxes/{name}/default", post(make_default))
        .route("/api/sandboxes/{name}/deletion", delete(cancel_deletion))
        .route(
            "/api/sandboxes/{name}/reach",
            put(set_reach).delete(clear_reach),
        )
        .route("/api/sandboxes/{name}/exposures", put(expose))
        .route("/api/sandboxes/{name}/exposures/{port}", delete(unexpose))
        .route(
            "/api/sandboxes/{name}/exposures/{port}/audience",
            put(set_audience),
        )
}

async fn list(
    CurrentUser(user): CurrentUser,
    State(state): State<AppState>,
) -> Result<Json<Vec<SandboxDto>>, ApiError> {
    let views = state.sandboxes.list(&user).await?;
    Ok(Json(
        views
            .into_iter()
            .map(|view| SandboxDto::new(view, &state.ssh))
            .collect(),
    ))
}

async fn create(
    CurrentUser(user): CurrentUser,
    State(state): State<AppState>,
    JsonBody(request): JsonBody<CreateSandbox>,
) -> Result<(StatusCode, Json<SandboxDto>), ApiError> {
    let view = state.sandboxes.create(&user, request).await?;
    Ok((StatusCode::CREATED, Json(SandboxDto::new(view, &state.ssh))))
}

async fn show(
    CurrentUser(user): CurrentUser,
    State(state): State<AppState>,
    PathParam(name): PathParam<SandboxName>,
) -> Result<Json<SandboxDto>, ApiError> {
    let view = state.sandboxes.get(&user, &name).await?;
    Ok(Json(SandboxDto::new(view, &state.ssh)))
}

async fn remove(
    CurrentUser(user): CurrentUser,
    State(state): State<AppState>,
    PathParam(name): PathParam<SandboxName>,
) -> Result<StatusCode, ApiError> {
    state.sandboxes.delete(&user, &name).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn wake(
    CurrentUser(user): CurrentUser,
    State(state): State<AppState>,
    PathParam(name): PathParam<SandboxName>,
) -> Result<Json<Wake>, ApiError> {
    let readiness = state.sandboxes.wake(&user, &name).await?;
    Ok(Json(Wake {
        ready: readiness == Readiness::Ready,
    }))
}

async fn sleep(
    CurrentUser(user): CurrentUser,
    State(state): State<AppState>,
    PathParam(name): PathParam<SandboxName>,
) -> Result<StatusCode, ApiError> {
    state.sandboxes.stop(&user, &name).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn restart(
    CurrentUser(user): CurrentUser,
    State(state): State<AppState>,
    PathParam(name): PathParam<SandboxName>,
) -> Result<StatusCode, ApiError> {
    state.sandboxes.restart(&user, &name).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Cancels a deletion `corral delete` scheduled; the sandbox stays stopped.
async fn cancel_deletion(
    CurrentUser(user): CurrentUser,
    State(state): State<AppState>,
    PathParam(name): PathParam<SandboxName>,
) -> Result<StatusCode, ApiError> {
    state.sandboxes.cancel_deletion(&user, &name).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn make_default(
    CurrentUser(user): CurrentUser,
    State(state): State<AppState>,
    PathParam(name): PathParam<SandboxName>,
) -> Result<StatusCode, ApiError> {
    state.sandboxes.set_default(&user, &name).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Applied at the sandbox's next start.
async fn set_reach(
    CurrentUser(user): CurrentUser,
    State(state): State<AppState>,
    PathParam(name): PathParam<SandboxName>,
    JsonBody(request): JsonBody<ReachRequest>,
) -> Result<Json<SandboxDto>, ApiError> {
    let view = state.sandboxes.set_reach(&user, &name, request).await?;
    Ok(Json(SandboxDto::new(view, &state.ssh)))
}

/// The reach goes at the sandbox's next start.
async fn clear_reach(
    CurrentUser(user): CurrentUser,
    State(state): State<AppState>,
    PathParam(name): PathParam<SandboxName>,
) -> Result<Json<SandboxDto>, ApiError> {
    let view = state.sandboxes.clear_reach(&user, &name).await?;
    Ok(Json(SandboxDto::new(view, &state.ssh)))
}

async fn expose(
    CurrentUser(user): CurrentUser,
    State(state): State<AppState>,
    PathParam(name): PathParam<SandboxName>,
    JsonBody(change): JsonBody<ExposeChange>,
) -> Result<Json<SandboxDto>, ApiError> {
    let (port, how) = change.parse()?;
    let view = state.sandboxes.expose(&user, &name, port, how).await?;
    Ok(Json(SandboxDto::new(view, &state.ssh)))
}

async fn unexpose(
    CurrentUser(user): CurrentUser,
    State(state): State<AppState>,
    PathParam((name, PathPort(port))): PathParam<(SandboxName, PathPort)>,
) -> Result<Json<SandboxDto>, ApiError> {
    let view = state.sandboxes.unexpose(&user, &name, port).await?;
    Ok(Json(SandboxDto::new(view, &state.ssh)))
}

async fn set_audience(
    CurrentUser(user): CurrentUser,
    State(state): State<AppState>,
    PathParam((name, PathPort(port))): PathParam<(SandboxName, PathPort)>,
    JsonBody(change): JsonBody<AudienceChange>,
) -> Result<Json<SandboxDto>, ApiError> {
    let audience = change.parse()?;
    let view = state
        .sandboxes
        .set_audience(&user, &name, port, audience)
        .await?;
    Ok(Json(SandboxDto::new(view, &state.ssh)))
}
