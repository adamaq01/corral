use axum::extract::State;
use axum::http::StatusCode;
use axum::routing::{delete, get, post, put};
use axum::{Json, Router};
use corral_core::app::{Allowance, Registry};
use corral_core::domain::{EntryId, Handle, HostnameTemplates, SandboxName, User, UserId};
use uuid::Uuid;

use crate::auth::CurrentAdmin;
use crate::dto::{
    AllowanceChange, CatalogChangeDto, CatalogSettings, HostnamePreviewRequest,
    HostnamePreviewsDto, HostnameTemplatesChange, LimitsChangeDto, LimitsSettings, OwnedSandbox,
    PublicSettingsChangeDto, PublicSettingsDto, ReachSettingsChangeDto, ReachSettingsDto,
    RegistriesSettings, RegistryChangeDto, SandboxDetailsDto, UserDto,
};
use crate::error::ApiError;
use crate::extract::{JsonBody, PathParam};
use crate::setup_dto::{NewSharedEntryDto, SharedEntryChangeDto, SharedEntryDto};
use crate::state::AppState;

pub(crate) fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/admin/users", get(users))
        .route("/api/admin/users/{id}", delete(delete_user))
        .route("/api/admin/users/{id}/enable", post(enable))
        .route("/api/admin/users/{id}/disable", post(disable))
        .route("/api/admin/users/{id}/allowance", put(set_allowance))
        .route(
            "/api/admin/users/{id}/hostname-templates",
            put(set_hostname_templates),
        )
        .route("/api/admin/public/preview", post(preview_hostnames))
        .route("/api/admin/sandboxes", get(sandboxes))
        .route(
            "/api/admin/sandboxes/{handle}/{name}",
            get(sandbox).delete(delete_sandbox),
        )
        .route("/api/admin/sandboxes/{handle}/{name}/wake", post(wake))
        .route("/api/admin/sandboxes/{handle}/{name}/sleep", post(sleep))
        .route("/api/admin/sandboxes/{handle}/{name}/stop", post(sleep))
        .route(
            "/api/admin/sandboxes/{handle}/{name}/restart",
            post(restart),
        )
        .route(
            "/api/admin/settings/catalog",
            get(catalog_settings).put(set_catalog),
        )
        .route(
            "/api/admin/settings/limits",
            get(limits_settings).put(set_limits),
        )
        .route(
            "/api/admin/settings/reach",
            get(reach_settings).put(set_reach),
        )
        .route(
            "/api/admin/settings/public",
            get(public_settings).put(set_public),
        )
        .route(
            "/api/admin/settings/registries",
            get(registry_settings).put(set_registries),
        )
        .route(
            "/api/admin/settings/shared-setup",
            get(shared_setup).post(create_shared),
        )
        .route(
            "/api/admin/settings/shared-setup/{id}",
            get(shared_entry).put(change_shared).delete(delete_shared),
        )
}

async fn users(
    CurrentAdmin(admin): CurrentAdmin,
    State(state): State<AppState>,
) -> Result<Json<Vec<UserDto>>, ApiError> {
    let mut users = Vec::new();
    for user in state.accounts.list(&admin).await? {
        users.push(with_allowance(&state, user).await?);
    }
    Ok(Json(users))
}

async fn enable(
    CurrentAdmin(admin): CurrentAdmin,
    State(state): State<AppState>,
    PathParam(id): PathParam<Uuid>,
) -> Result<Json<UserDto>, ApiError> {
    let user = state.accounts.set_enabled(&admin, UserId(id), true).await?;
    Ok(Json(with_allowance(&state, user).await?))
}

async fn disable(
    CurrentAdmin(admin): CurrentAdmin,
    State(state): State<AppState>,
    PathParam(id): PathParam<Uuid>,
) -> Result<Json<UserDto>, ApiError> {
    let user = state
        .accounts
        .set_enabled(&admin, UserId(id), false)
        .await?;
    Ok(Json(with_allowance(&state, user).await?))
}

async fn set_allowance(
    CurrentAdmin(admin): CurrentAdmin,
    State(state): State<AppState>,
    PathParam(id): PathParam<Uuid>,
    JsonBody(change): JsonBody<AllowanceChange>,
) -> Result<Json<UserDto>, ApiError> {
    let allowance = Option::<Allowance>::from(change);
    let user = state
        .settings
        .set_allowance(&admin, UserId(id), allowance)
        .await?;
    Ok(Json(UserDto::new(user, allowance)))
}

async fn set_hostname_templates(
    CurrentAdmin(admin): CurrentAdmin,
    State(state): State<AppState>,
    PathParam(id): PathParam<Uuid>,
    JsonBody(change): JsonBody<HostnameTemplatesChange>,
) -> Result<Json<UserDto>, ApiError> {
    let templates = Option::<HostnameTemplates>::try_from(change)?;
    let user = state
        .settings
        .set_hostname_templates(&admin, UserId(id), templates)
        .await?;
    Ok(Json(with_allowance(&state, user).await?))
}

async fn preview_hostnames(
    CurrentAdmin(admin): CurrentAdmin,
    State(state): State<AppState>,
    JsonBody(request): JsonBody<HostnamePreviewRequest>,
) -> Result<Json<HostnamePreviewsDto>, ApiError> {
    let user = request.user.unwrap_or_else(|| admin.handle().clone());
    let previews = state
        .sandboxes
        .preview_hostnames(&admin, user, &request.templates)?;
    Ok(Json(previews.into()))
}

async fn with_allowance(state: &AppState, user: User) -> Result<UserDto, ApiError> {
    let allowance = state.settings.allowance(user.id).await?;
    Ok(UserDto::new(user, allowance))
}

async fn delete_user(
    CurrentAdmin(admin): CurrentAdmin,
    State(state): State<AppState>,
    PathParam(id): PathParam<Uuid>,
) -> Result<StatusCode, ApiError> {
    state.accounts.delete_user(&admin, UserId(id)).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn sandboxes(
    CurrentAdmin(admin): CurrentAdmin,
    State(state): State<AppState>,
) -> Result<Json<Vec<OwnedSandbox>>, ApiError> {
    let views = state.sandboxes.list_all(&admin).await?;
    Ok(Json(
        views
            .into_iter()
            .map(|view| OwnedSandbox::new(view, &state.ssh))
            .collect(),
    ))
}

async fn sandbox(
    CurrentAdmin(admin): CurrentAdmin,
    State(state): State<AppState>,
    PathParam((handle, name)): PathParam<(Handle, SandboxName)>,
) -> Result<Json<SandboxDetailsDto>, ApiError> {
    let details = state.sandboxes.inspect(&admin, &handle, &name).await?;
    Ok(Json(SandboxDetailsDto::new(details, &state.ssh)))
}

async fn wake(
    CurrentAdmin(admin): CurrentAdmin,
    State(state): State<AppState>,
    PathParam((handle, name)): PathParam<(Handle, SandboxName)>,
) -> Result<Json<OwnedSandbox>, ApiError> {
    let owner = state.sandboxes.owner(&admin, &handle).await?;
    state.sandboxes.wake(&owner, &name).await?;
    let view = state.sandboxes.get(&owner, &name).await?;
    Ok(Json(OwnedSandbox::new(view, &state.ssh)))
}

async fn sleep(
    CurrentAdmin(admin): CurrentAdmin,
    State(state): State<AppState>,
    PathParam((handle, name)): PathParam<(Handle, SandboxName)>,
) -> Result<StatusCode, ApiError> {
    let owner = state.sandboxes.owner(&admin, &handle).await?;
    state.sandboxes.stop(&owner, &name).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn restart(
    CurrentAdmin(admin): CurrentAdmin,
    State(state): State<AppState>,
    PathParam((handle, name)): PathParam<(Handle, SandboxName)>,
) -> Result<StatusCode, ApiError> {
    let owner = state.sandboxes.owner(&admin, &handle).await?;
    state.sandboxes.restart(&owner, &name).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn delete_sandbox(
    CurrentAdmin(admin): CurrentAdmin,
    State(state): State<AppState>,
    PathParam((handle, name)): PathParam<(Handle, SandboxName)>,
) -> Result<StatusCode, ApiError> {
    let owner = state.sandboxes.owner(&admin, &handle).await?;
    state.sandboxes.delete(&owner, &name).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn catalog_settings(
    CurrentAdmin(_): CurrentAdmin,
    State(state): State<AppState>,
) -> Result<Json<CatalogSettings>, ApiError> {
    let view = state.settings.catalog_view().await?;
    Ok(Json(CatalogSettings::from(view)))
}

async fn set_catalog(
    CurrentAdmin(admin): CurrentAdmin,
    State(state): State<AppState>,
    JsonBody(change): JsonBody<CatalogChangeDto>,
) -> Result<StatusCode, ApiError> {
    state
        .settings
        .set_catalog(&admin, change.try_into()?)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn limits_settings(
    CurrentAdmin(_): CurrentAdmin,
    State(state): State<AppState>,
) -> Result<Json<LimitsSettings>, ApiError> {
    let view = state.settings.limits_view().await?;
    Ok(Json(LimitsSettings::from(view)))
}

async fn set_limits(
    CurrentAdmin(admin): CurrentAdmin,
    State(state): State<AppState>,
    JsonBody(change): JsonBody<LimitsChangeDto>,
) -> Result<StatusCode, ApiError> {
    state.settings.set_limits(&admin, change.into()).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn reach_settings(
    CurrentAdmin(_): CurrentAdmin,
    State(state): State<AppState>,
) -> Result<Json<ReachSettingsDto>, ApiError> {
    let view = state.settings.reach_view().await?;
    Ok(Json(ReachSettingsDto::from(view)))
}

async fn set_reach(
    CurrentAdmin(admin): CurrentAdmin,
    State(state): State<AppState>,
    JsonBody(change): JsonBody<ReachSettingsChangeDto>,
) -> Result<StatusCode, ApiError> {
    state.settings.set_reach(&admin, change.try_into()?).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn public_settings(
    CurrentAdmin(_): CurrentAdmin,
    State(state): State<AppState>,
) -> Result<Json<PublicSettingsDto>, ApiError> {
    let view = state.settings.public_view().await?;
    Ok(Json(PublicSettingsDto::from(view)))
}

async fn set_public(
    CurrentAdmin(admin): CurrentAdmin,
    State(state): State<AppState>,
    JsonBody(change): JsonBody<PublicSettingsChangeDto>,
) -> Result<StatusCode, ApiError> {
    state
        .settings
        .set_public(&admin, change.try_into()?)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn registry_settings(
    CurrentAdmin(_): CurrentAdmin,
    State(state): State<AppState>,
) -> Result<Json<RegistriesSettings>, ApiError> {
    let view = state.settings.registries_view().await?;
    Ok(Json(RegistriesSettings::new(
        view,
        &*state.password_present,
    )))
}

async fn set_registries(
    CurrentAdmin(admin): CurrentAdmin,
    State(state): State<AppState>,
    JsonBody(rows): JsonBody<Vec<RegistryChangeDto>>,
) -> Result<StatusCode, ApiError> {
    let registries = rows.into_iter().map(Registry::from).collect();
    state.settings.set_registries(&admin, registries).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn shared_setup(
    CurrentAdmin(admin): CurrentAdmin,
    State(state): State<AppState>,
) -> Result<Json<Vec<SharedEntryDto>>, ApiError> {
    let views = state.setup.list_shared(&admin).await?;
    Ok(Json(views.into_iter().map(SharedEntryDto::from).collect()))
}

async fn create_shared(
    CurrentAdmin(admin): CurrentAdmin,
    State(state): State<AppState>,
    JsonBody(body): JsonBody<NewSharedEntryDto>,
) -> Result<(StatusCode, Json<SharedEntryDto>), ApiError> {
    let view = state.setup.create_shared(&admin, body.parse()?).await?;
    Ok((StatusCode::CREATED, Json(SharedEntryDto::from(view))))
}

async fn shared_entry(
    CurrentAdmin(admin): CurrentAdmin,
    State(state): State<AppState>,
    PathParam(id): PathParam<Uuid>,
) -> Result<Json<SharedEntryDto>, ApiError> {
    let view = state.setup.get_shared(&admin, EntryId(id)).await?;
    Ok(Json(SharedEntryDto::from(view)))
}

async fn change_shared(
    CurrentAdmin(admin): CurrentAdmin,
    State(state): State<AppState>,
    PathParam(id): PathParam<Uuid>,
    JsonBody(body): JsonBody<SharedEntryChangeDto>,
) -> Result<Json<SharedEntryDto>, ApiError> {
    let view = state
        .setup
        .change_shared(&admin, EntryId(id), body.parse()?)
        .await?;
    Ok(Json(SharedEntryDto::from(view)))
}

/// Detaches the entry from every sandbox, which loses it at its next start, and forgets their
/// overrides.
async fn delete_shared(
    CurrentAdmin(admin): CurrentAdmin,
    State(state): State<AppState>,
    PathParam(id): PathParam<Uuid>,
) -> Result<StatusCode, ApiError> {
    state.setup.delete_shared(&admin, EntryId(id)).await?;
    Ok(StatusCode::NO_CONTENT)
}
