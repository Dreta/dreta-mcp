//! The MCP tools. Each service has its own file and router; [`Tools`] joins them.

mod calendar;
mod contacts;
mod drive;
mod mail;
mod notes;
mod reminders;
mod status;
pub mod time;
mod wechat;

use crate::server::AppState;
use rmcp::handler::server::router::tool::ToolRouter;
use rmcp::model::{Implementation, ServerCapabilities, ServerConfig};
use rmcp::{tool_handler, ServerHandler};
use serde::Serialize;
use std::sync::Arc;

/// What every tool returns: JSON text on success, a sentence on failure.
pub type Out = Result<String, String>;

pub fn json<T: Serialize>(v: &T) -> Out {
    serde_json::to_string_pretty(v).map_err(|e| e.to_string())
}

pub fn anyhow_text(e: anyhow::Error) -> String {
    format!("{e:#}")
}

#[derive(Clone)]
pub struct Tools {
    pub state: Arc<AppState>,
    tool_router: ToolRouter<Self>,
}

impl Tools {
    pub fn new(state: Arc<AppState>) -> Self {
        Self {
            state,
            tool_router: Self::status_router()
                + Self::notes_router()
                + Self::reminders_router()
                + Self::calendar_router()
                + Self::contacts_router()
                + Self::drive_router()
                + Self::mail_router()
                + Self::wechat_router(),
        }
    }
}

const INSTRUCTIONS: &str = "Tools for one person's iCloud Notes, Reminders, Calendar, Contacts \
and iCloud Drive, and their mail. Reads come from a copy of iCloud kept on the server and synced \
in the background. Changes to notes, reminders, events and contacts are saved at once and sent \
to iCloud shortly after; icloud_list_pending shows any Apple turned down. Times are ISO 8601. \
A time without an offset is read in the server's time zone, which icloud_status reports. Look \
up ids with a search or list tool before changing anything. Deleting notes, reminders and files \
moves them to Recently Deleted where iCloud has one. Sending mail can't be undone, so prefer \
mail_save_draft unless the person asked to send. WeChat tools are read-only and cover the last \
90 days of messages, sent by the person's phone; media appear only as short descriptions.";

#[tool_handler(router = self.tool_router)]
impl ServerHandler for Tools {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new("icloud-mcp", env!("CARGO_PKG_VERSION")))
            .with_instructions(INSTRUCTIONS)
    }
}
