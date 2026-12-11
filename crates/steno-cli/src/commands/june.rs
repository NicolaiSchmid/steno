//! `steno june`: drives June mode's sync against a Convex deployment with
//! a given access token, for end-to-end tests against a local June backend
//! (plan `.plans/2026-12-11-june-sync.md`). The app signs in through the
//! browser instead; this command never stores a token and never touches
//! the app's sign-in.

use std::path::PathBuf;
use std::sync::Arc;

use clap::{Args, Subcommand};
use serde_json::json;
use steno_june::JuneDestination;
use steno_june::engine::Link;
use steno_june::local::StoreLibrary;
use steno_june::session::StaticToken;
use steno_june::state::{FileStateStore, SharedState};
use steno_june::transport::{ConvexTransport, DeviceInfo, JuneApi};
use steno_june::wire::{ConsentKind, id_string};
use uuid::Uuid;

use crate::wiring::{DatabaseOptions, Failure, Outcome, parse_uuid, paths};

#[derive(Debug, Args)]
pub struct June {
    #[command(subcommand)]
    pub command: JuneCommand,
}

#[derive(Debug, Subcommand)]
pub enum JuneCommand {
    /// Print the account the token belongs to.
    Whoami(Connection),
    /// One sync pass: register this device, apply June's deletions, send
    /// the deletions and consented voice profiles, deliver the meetings.
    Sync(Sync),
}

#[derive(Debug, Clone, Args)]
pub struct Connection {
    /// June's Convex deployment, `http://127.0.0.1:3210` for a local backend.
    #[arg(long = "convex-url", value_name = "URL")]
    pub convex_url: String,
    /// An access token the deployment trusts; defaults to
    /// `STENO_JUNE_ACCESS_TOKEN`, which keeps it out of the shell history.
    #[arg(long = "access-token", value_name = "JWT")]
    pub access_token: Option<String>,
}

impl Connection {
    async fn api(&self, device_id: Uuid) -> Result<JuneApi, Failure> {
        let token = match &self.access_token {
            Some(token) => token.clone(),
            None => std::env::var("STENO_JUNE_ACCESS_TOKEN").map_err(|_| {
                Failure::usage("Pass --access-token or set STENO_JUNE_ACCESS_TOKEN.")
            })?,
        };
        let transport = ConvexTransport::connect(&self.convex_url, Arc::new(StaticToken(token)))
            .await
            .map_err(Failure::runtime)?;
        Ok(JuneApi::new(Arc::new(transport), device_id))
    }
}

#[derive(Debug, Args)]
pub struct Sync {
    #[command(flatten)]
    pub connection: Connection,
    /// A meeting to deliver; repeat for more. Without one, only the
    /// meetings whose June delivery is owed go.
    #[arg(long = "meeting", value_parser = parse_uuid)]
    pub meetings: Vec<Uuid>,
    /// Record consent for a person's voice profile (`<person-id>` for
    /// someone who agreed, `self:<person-id>` for your own voice) before the
    /// pass; repeat for more.
    #[arg(long = "consent", value_name = "PERSON")]
    pub consents: Vec<String>,
    /// The sync's state file: device id, deletions owed, consents.
    /// Defaults to `june-cli-sync.json` in the support directory, apart
    /// from the app's.
    #[arg(long = "state", value_name = "PATH")]
    pub state: Option<PathBuf>,
    #[command(flatten)]
    pub database: DatabaseOptions,
}

fn consent(argument: &str) -> Result<(Uuid, ConsentKind), Failure> {
    let (kind, id) = match argument.strip_prefix("self:") {
        Some(id) => (ConsentKind::Own, id),
        None => (ConsentKind::Confirmed, argument),
    };
    Ok((parse_uuid(id).map_err(Failure::usage)?, kind))
}

impl June {
    pub async fn run(self) -> Outcome {
        match self.command {
            JuneCommand::Whoami(connection) => {
                let account = connection
                    .api(Uuid::new_v4())
                    .await?
                    .whoami()
                    .await
                    .map_err(Failure::runtime)?;
                println!(
                    "{}",
                    json!({"userId": account.user_id, "email": account.email, "name": account.name})
                );
                Ok(())
            }
            JuneCommand::Sync(sync) => sync.run().await,
        }
    }
}

impl Sync {
    async fn run(self) -> Outcome {
        let consents = self
            .consents
            .iter()
            .map(|argument| consent(argument))
            .collect::<Result<Vec<_>, _>>()?;
        let store = self.database.open()?;
        let state_file = match self.state {
            Some(path) => path,
            None => paths()?.support_directory.join("june-cli-sync.json"),
        };
        let state_store = FileStateStore::at(state_file);
        let state = Arc::new(SharedState::new(Box::new(state_store)));
        let link = Link::new(
            self.connection.convex_url.clone(),
            state,
            Arc::new(StoreLibrary::new(store)),
        );
        let api = self.connection.api(link.device_id()).await?;
        link.connected(api);
        for (person_id, kind) in consents {
            link.set_consent(person_id, Some(kind));
        }
        let destination = JuneDestination::new(link.clone());
        let device = DeviceInfo {
            name: "steno june sync".to_owned(),
            platform: std::env::consts::OS.to_owned(),
            app_version: env!("CARGO_PKG_VERSION").to_owned(),
        };
        let report = link
            .sync_once(&device, &destination, &self.meetings)
            .await
            .map_err(Failure::runtime)?;
        let delivered: Vec<_> = report
            .delivered
            .iter()
            .map(|(id, error)| json!({"meetingId": id_string(*id), "error": error}))
            .collect();
        println!(
            "{}",
            json!({
                "deviceId": id_string(report.state.device_id),
                "userId": report.account.user_id,
                "delivered": delivered,
                "meetingsDeletedInJune": report.changes.meetings.iter()
                    .filter(|change| change.state == steno_june::wire::ItemState::Deleted)
                    .map(|change| id_string(change.id)).collect::<Vec<_>>(),
                "deletionsStillOwed": report.state.deleted_here.iter().copied().map(id_string).collect::<Vec<_>>(),
            })
        );
        let failed = report
            .delivered
            .iter()
            .filter(|(_, error)| error.is_some())
            .count();
        if failed > 0 {
            return Err(Failure::runtime(format!(
                "{failed} meeting(s) did not reach June."
            )));
        }
        Ok(())
    }
}
