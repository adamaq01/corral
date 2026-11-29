use std::net::Ipv4Addr;

use secrecy::{ExposeSecret, SecretSlice};
use serde_json::json;

use super::Sandboxes;
use crate::domain::{
    FileMode, HomeFile, HomePath, Repository, Sandbox, SandboxId, SandboxName, SandboxStatus,
    SandboxToken, TokenHash, TunnelPhase, User, UserStatus,
};
use crate::ports::{SANDBOX_FILE, TunnelToken};
use crate::{Error, Result};

/// Where a sandbox reaches Corral.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SandboxLinks {
    /// The base URL of the API, as sandboxes reach it.
    pub api: String,
    /// The base URL of the web UI, as people open it.
    pub web: String,
}

impl SandboxLinks {
    /// The file a start writes into the sandbox's home: the links, its name, the token of that
    /// start and the repository its first start clones, readable only by the sandbox user.
    pub(super) fn sandbox_file(
        &self,
        sandbox: &SandboxName,
        repository: Option<&Repository>,
        token: &SandboxToken,
    ) -> (HomePath, HomeFile) {
        let contents = json!({
            "api": self.api,
            "web": self.web,
            "sandbox": sandbox,
            "token": token.expose(),
            "repository": repository,
        });
        let path = HomePath::parse(SANDBOX_FILE).expect("a valid home path");
        let file = HomeFile {
            mode: FileMode::OWNER_ONLY,
            content: SecretSlice::from(format!("{contents:#}\n").into_bytes()),
        };
        (path, file)
    }
}

/// A running sandbox, proven by the token Corral issued it at its start, and its active owner.
#[derive(Clone, Debug)]
pub struct CallingSandbox {
    sandbox: Sandbox,
    owner: User,
}

impl CallingSandbox {
    #[must_use]
    pub fn owner(&self) -> &User {
        &self.owner
    }

    #[must_use]
    pub fn name(&self) -> &SandboxName {
        &self.sandbox.name
    }

    #[must_use]
    pub fn id(&self) -> &SandboxId {
        &self.sandbox.id
    }
}

/// What the connector beside a sandbox runs: the sandbox's tunnel and private address, while its
/// tunnel is not being deleted.
#[derive(Debug)]
pub struct ConnectorState {
    pub token: Option<TunnelToken>,
    pub private_address: Option<Ipv4Addr>,
    /// Raised each time the tunnel's ingress changes.
    pub version: u64,
}

impl Sandboxes {
    pub async fn connector_state(&self, calling: &CallingSandbox) -> Result<ConnectorState> {
        let exposures = &calling.sandbox.exposures;
        let live = exposures
            .tunnel
            .as_ref()
            .filter(|tunnel| tunnel.phase == TunnelPhase::Live);
        let token = match live {
            Some(tunnel) => {
                let kept = self
                    .setup
                    .secret(calling.owner.id, tunnel.token)
                    .await?
                    .ok_or_else(|| Error::internal("tunnel", "a tunnel's token is missing"))?;
                let token = String::from_utf8(kept.expose_secret().to_vec())
                    .map_err(|_| Error::internal("tunnel", "a tunnel's token is not text"))?;
                Some(TunnelToken::new(token))
            }
            None => None,
        };
        Ok(ConnectorState {
            token,
            private_address: live.and(exposures.private_address),
            version: exposures.ingress_version,
        })
    }

    /// The sandbox `presented` is the current token of, while it runs and its owner is active.
    pub async fn authenticate(&self, presented: &str) -> Result<Option<CallingSandbox>> {
        let Some(sandbox) = self.repo.by_token(&TokenHash::of(presented)).await? else {
            return Ok(None);
        };
        // An engine can stop a sandbox without Corral, so a token is only good while it runs.
        if !matches!(
            self.engine.status(&sandbox.id).await,
            Ok(SandboxStatus::Running)
        ) {
            return Ok(None);
        }
        let owner = self.users.get(sandbox.owner).await?;
        Ok(owner
            .filter(|owner| owner.status == UserStatus::Active)
            .map(|owner| CallingSandbox { sandbox, owner }))
    }
}

#[cfg(test)]
mod tests {
    use secrecy::ExposeSecret;
    use serde_json::{Value, json};

    use super::SANDBOX_FILE;
    use crate::app::{ExposeHow, PublicChange};
    use crate::domain::{Audience, HomePath, Origin, Port, SandboxId, UserStatus};
    use crate::fakes::{World, admin_proof, sandbox_name};
    use crate::ports::{SandboxEngine, UserRepo};

    /// The token the sandbox's last boot wrote into its home, and the rest of that file.
    fn issued(w: &World, id: &SandboxId) -> (String, Value) {
        let files = w.engine.files_of(id).unwrap();
        let file = &files[&HomePath::parse(SANDBOX_FILE).unwrap()];
        assert_eq!(file.mode.bits(), 0o600);
        let mut contents: Value = serde_json::from_slice(file.content.expose_secret()).unwrap();
        let token = contents["token"].as_str().unwrap().to_owned();
        contents["token"] = Value::Null;
        (token, contents)
    }

    async fn holder(w: &World, token: &str) -> Option<String> {
        w.sandboxes
            .authenticate(token)
            .await
            .unwrap()
            .map(|calling| format!("{}.{}", calling.name(), calling.owner().handle))
    }

    #[tokio::test]
    async fn each_boot_issues_the_sandbox_a_token_for_itself_alone() {
        let w = World::new();
        let adam = w.member("adam").await;
        let eve = w.member("eve").await;
        let main = w.sandbox(&adam, "main").await;
        let theirs = w.sandbox(&eve, "main").await;

        let (token, rest) = issued(&w, &main.id);
        assert_eq!(
            rest,
            json!({
                "api": "http://corral.internal:8080",
                "web": "https://corral.example.com",
                "sandbox": "main",
                "token": null,
                "repository": null,
            })
        );
        assert_eq!(holder(&w, &token).await.as_deref(), Some("main.adam"));
        let (eves, _) = issued(&w, &theirs.id);
        assert_eq!(holder(&w, &eves).await.as_deref(), Some("main.eve"));
        assert_ne!(token, eves);
        for wrong in ["", "corral_sbx_0", &token[..token.len() - 1]] {
            assert_eq!(holder(&w, wrong).await, None, "{wrong:?}");
        }

        w.sandboxes.wake(&adam, &main.name).await.unwrap();
        assert_eq!(
            holder(&w, &token).await.as_deref(),
            Some("main.adam"),
            "a wake of a running sandbox keeps its token"
        );
        w.sandboxes.restart(&adam, &main.name).await.unwrap();
        let (rotated, _) = issued(&w, &main.id);
        assert_ne!(rotated, token);
        assert_eq!(
            holder(&w, &token).await,
            None,
            "a restart revokes the old one"
        );
        assert_eq!(holder(&w, &rotated).await.as_deref(), Some("main.adam"));
    }

    #[tokio::test]
    async fn a_token_dies_when_its_sandbox_stops_sleeps_or_goes() {
        let w = World::new();
        let adam = w.member("adam").await;
        let main = w.sandbox(&adam, "main").await;
        let (token, _) = issued(&w, &main.id);

        w.sandboxes.stop(&adam, &main.name).await.unwrap();
        assert_eq!(holder(&w, &token).await, None, "a stop revokes it");
        w.sandboxes.wake(&adam, &main.name).await.unwrap();
        assert_eq!(
            holder(&w, &token).await,
            None,
            "a wake does not bring it back"
        );

        let (woken, _) = issued(&w, &main.id);
        w.engine.stop(&main.id).await.unwrap();
        assert_eq!(
            holder(&w, &woken).await,
            None,
            "a sleep the engine did on its own, which only the engine sees, leaves it unusable"
        );
        w.sandboxes.wake(&adam, &main.name).await.unwrap();
        let (current, _) = issued(&w, &main.id);
        assert_eq!(holder(&w, &woken).await, None);
        assert_eq!(holder(&w, &current).await.as_deref(), Some("main.adam"));

        w.users
            .update(&crate::domain::User {
                status: UserStatus::Disabled,
                ..adam.clone()
            })
            .await
            .unwrap();
        assert_eq!(holder(&w, &current).await, None, "a disabled owner's");
        w.users.update(&adam).await.unwrap();
        assert_eq!(holder(&w, &current).await.as_deref(), Some("main.adam"));

        w.sandboxes
            .delete(&adam, &sandbox_name("main"))
            .await
            .unwrap();
        w.sandbox(&adam, "main").await;
        assert_eq!(holder(&w, &current).await, None, "a delete revokes it");
    }

    #[tokio::test]
    async fn the_connector_gets_its_sandboxs_tunnel_while_the_tunnel_lives() {
        let w = World::tunnelled();
        let root = admin_proof(&w.admin("root").await);
        let public = PublicChange {
            enabled: Some(true),
            private_pool: Some("100.64.0.0/24".parse().unwrap()),
            ..PublicChange::default()
        };
        w.settings.set_public(&root, public).await.unwrap();
        let adam = w.member("adam").await;
        let main = w.sandbox(&adam, "main").await;
        let state = async || {
            let (token, _) = issued(&w, &main.id);
            let calling = w.sandboxes.authenticate(&token).await.unwrap().unwrap();
            let state = w.sandboxes.connector_state(&calling).await.unwrap();
            let token = state.token.as_ref().map(|token| token.expose().to_owned());
            (
                token,
                state.private_address.map(|a| a.to_string()),
                state.version,
            )
        };
        assert_eq!(state().await, (None, None, 0));

        let hostname = ExposeHow::Hostname {
            origin: Origin::Http,
            audience: Audience::OnlyMe,
        };
        for (port, how) in [("8080/tcp", hostname), ("5432/tcp", ExposeHow::Private)] {
            let port = Port::parse(port).unwrap();
            w.sandboxes
                .expose(&adam, &main.name, port, how)
                .await
                .unwrap();
        }
        let live = (
            Some("token-of-tunnel-1".to_owned()),
            Some("100.64.0.1".to_owned()),
            1,
        );
        assert_eq!(state().await, live);
        w.sandboxes.restart(&adam, &main.name).await.unwrap();
        assert_eq!(state().await, live, "a start keeps them");

        for port in ["8080/tcp", "5432/tcp"] {
            let port = Port::parse(port).unwrap();
            w.sandboxes.unexpose(&adam, &main.name, port).await.unwrap();
        }
        let (token, address, _) = state().await;
        assert_eq!((token, address), (None, None));
    }
}
