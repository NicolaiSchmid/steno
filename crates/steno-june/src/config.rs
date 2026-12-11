//! Where June lives: the Convex deployment and the `WorkOS` sign-in client.
//! Both are public values (the June iPhone app ships the same ones); no
//! secret is compiled in. The one home of the production values is
//! [`JuneEndpoints::production`]; `STENO_JUNE_CONVEX_URL` and
//! `STENO_JUNE_CLIENT_ID` override them for a development deployment, and
//! a signed-in computer keeps the values it signed in with
//! (`steno_core::JuneSettings`).

use steno_core::JuneSettings;

/// June's endpoints for one sign-in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JuneEndpoints {
    /// The Convex deployment, `https://…`; the client speaks its sync
    /// protocol over a WebSocket at `/api/sync`.
    pub convex_url: String,
    /// The `WorkOS` client the June apps sign in with.
    pub client_id: String,
    /// `WorkOS`'s API, where `/user_management/authorize` and
    /// `/user_management/authenticate` live.
    pub workos_api: String,
    /// The loopback ports the sign-in listens on, tried in order. Each
    /// `http://127.0.0.1:<port>/callback` is registered on the `WorkOS`
    /// client (the plan's operator step): `WorkOS` allows `http://127.0.0.1`
    /// in production for native clients, and fixed ports work whether or
    /// not the dashboard accepts a port wildcard there.
    pub redirect_ports: Vec<u16>,
}

impl JuneEndpoints {
    /// The ports [`JuneEndpoints::redirect_ports`] defaults to.
    pub const REDIRECT_PORTS: [u16; 3] = [47_821, 47_822, 47_823];

    /// June's production deployment and its `WorkOS` client.
    #[must_use]
    pub fn production() -> Self {
        JuneEndpoints {
            convex_url: "https://june-prod.convex.modusservice.com".to_owned(),
            client_id: "client_01KWQ1RZJ6KT81AF7FN8PNJRKG".to_owned(),
            workos_api: "https://api.workos.com".to_owned(),
            redirect_ports: Self::REDIRECT_PORTS.to_vec(),
        }
    }

    /// [`JuneEndpoints::production`] with the environment's overrides,
    /// for a new sign-in.
    #[must_use]
    pub fn for_new_sign_in() -> Self {
        Self::with_overrides(
            std::env::var("STENO_JUNE_CONVEX_URL").ok(),
            std::env::var("STENO_JUNE_CLIENT_ID").ok(),
        )
    }

    fn with_overrides(convex_url: Option<String>, client_id: Option<String>) -> Self {
        let mut endpoints = Self::production();
        if let Some(url) = convex_url.filter(|url| !url.trim().is_empty()) {
            url.trim()
                .trim_end_matches('/')
                .clone_into(&mut endpoints.convex_url);
        }
        if let Some(id) = client_id.filter(|id| !id.trim().is_empty()) {
            id.trim().clone_into(&mut endpoints.client_id);
        }
        endpoints
    }

    /// The endpoints a signed-in computer recorded.
    #[must_use]
    pub fn from_settings(settings: &JuneSettings) -> Self {
        JuneEndpoints {
            convex_url: settings.convex_url.clone(),
            client_id: settings.client_id.clone(),
            ..Self::production()
        }
    }

    /// What the settings record at sign-in.
    #[must_use]
    pub fn to_settings(&self) -> JuneSettings {
        JuneSettings {
            convex_url: self.convex_url.clone(),
            client_id: self.client_id.clone(),
            extra: serde_json::Map::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overrides_replace_only_what_they_name() {
        let endpoints =
            JuneEndpoints::with_overrides(Some("http://127.0.0.1:3210/".to_owned()), None);
        assert_eq!(endpoints.convex_url, "http://127.0.0.1:3210");
        assert_eq!(endpoints.client_id, JuneEndpoints::production().client_id);
        let blank = JuneEndpoints::with_overrides(Some("  ".to_owned()), Some(String::new()));
        assert_eq!(blank, JuneEndpoints::production());
    }

    #[test]
    fn settings_round_trip_the_deployment_and_client() {
        let endpoints = JuneEndpoints {
            convex_url: "https://june.example".to_owned(),
            client_id: "client_x".to_owned(),
            ..JuneEndpoints::production()
        };
        assert_eq!(
            JuneEndpoints::from_settings(&endpoints.to_settings()),
            endpoints
        );
    }
}
