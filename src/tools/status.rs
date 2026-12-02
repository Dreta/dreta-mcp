//! icloud_status, icloud_sync, icloud_list_pending, icloud_resolve_pending.

use super::{json, time, Out, Tools};
use rmcp::handler::server::wrapper::Parameters;
use rmcp::{tool, tool_router};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

#[derive(Deserialize, JsonSchema)]
pub struct ResolveArgs {
    /// The change's id from icloud_list_pending.
    pub id: i64,
    /// retry sends it again; discard drops it for good.
    pub action: ResolveAction,
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum ResolveAction {
    Retry,
    Discard,
}

#[derive(Serialize)]
struct Status {
    #[serde(flatten)]
    sync: crate::icloud::SyncStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    last_sync_at: Option<String>,
    time_zone: String,
    now: String,
    unsent_changes: Option<u32>,
    mail_accounts: Vec<String>,
}

#[derive(Serialize)]
struct Refused {
    id: i64,
    service: String,
    kind: String,
    what: String,
    reason: String,
    made_at: String,
}

#[tool_router(router = status_router, vis = "pub(super)")]
impl Tools {
    #[tool(
        description = "Shows whether iCloud is signed in and syncing, when it last synced, \
        whether Advanced Data Protection is holding anything back, how many changes wait to \
        be sent, the time zone used for times, and which mail accounts are set up.",
        annotations(read_only_hint = true)
    )]
    async fn icloud_status(&self) -> Out {
        let tz = &self.state.tz;
        let sync = self.state.icloud.status();
        let unsent = self
            .state
            .icloud
            .call(|a| a.unsent_changes())
            .await
            .ok();
        let mail = crate::mail::config::load(&self.state.paths)
            .map(|c| c.accounts.into_iter().map(|a| a.login).collect())
            .unwrap_or_default();
        json(&Status {
            last_sync_at: sync.last_sync.map(|s| time::iso(s, tz)),
            sync,
            time_zone: time::zone_name(tz),
            now: time::iso(crate::paths::now(), tz),
            unsent_changes: unsent,
            mail_accounts: mail,
        })
    }

    #[tool(
        description = "Syncs with iCloud now instead of waiting for the next background sync. \
        Sends waiting changes and brings in changes made on other devices. Returns at once; \
        check icloud_status a little later.",
        annotations(read_only_hint = false, destructive_hint = false, idempotent_hint = true)
    )]
    async fn icloud_sync(&self) -> Out {
        self.state.icloud.kick();
        Ok("A sync has started.".into())
    }

    #[tool(
        description = "Lists changes Apple turned down, each with its reason, so they can be \
        retried or discarded with icloud_resolve_pending.",
        annotations(read_only_hint = true)
    )]
    async fn icloud_list_pending(&self) -> Out {
        let tz = self.state.tz.clone();
        let list = self.state.icloud.call(|a| a.outbox_refused()).await?;
        let out: Vec<Refused> = list
            .into_iter()
            .map(|r| Refused {
                id: r.id,
                service: r.service,
                kind: r.kind,
                what: r.what,
                reason: r.reason,
                made_at: time::iso(r.made_at, &tz),
            })
            .collect();
        json(&out)
    }

    #[tool(
        description = "Retries or discards a change Apple turned down. Discarding drops the \
        change for good; iCloud keeps whatever it already had.",
        annotations(read_only_hint = false, destructive_hint = true)
    )]
    async fn icloud_resolve_pending(&self, Parameters(args): Parameters<ResolveArgs>) -> Out {
        let id = args.id;
        match args.action {
            ResolveAction::Retry => {
                let service = self.state.icloud.call(move |a| a.outbox_resend(id)).await?;
                self.state.icloud.kick();
                match service {
                    Some(s) => Ok(format!("The {s} change will be sent again.")),
                    None => Err(format!("No turned-down change has the id {id}.")),
                }
            }
            ResolveAction::Discard => {
                self.state.icloud.call(move |a| a.outbox_discard(id)).await?;
                Ok("Discarded.".into())
            }
        }
    }
}
