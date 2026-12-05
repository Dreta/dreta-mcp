//! WeChat messages, sent by an agent on an Android phone that reads WeChat's own database.
//! Read-only: nothing here sends messages.

pub mod parse;
pub mod query;
pub mod store;

use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use std::sync::Arc;
use std::time::Duration;
use store::{Batch, Store};

/// `POST /wechat/ingest`: one batch of rows from the phone. Behind the same token check as MCP.
pub async fn ingest(State(store): State<Arc<Store>>, Json(batch): Json<Batch>) -> Response {
    let messages = batch.messages.len();
    match tokio::task::spawn_blocking(move || store.ingest(batch, now_ms())).await {
        Ok(Ok(report)) => {
            tracing::debug!(messages, ?report, "WeChat batch stored");
            Json(report).into_response()
        }
        Ok(Err(e)) => {
            tracing::warn!("couldn't store a WeChat batch: {e:#}");
            (StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}\n")).into_response()
        }
        Err(e) => {
            tracing::warn!("storing a WeChat batch stopped: {e}");
            (StatusCode::INTERNAL_SERVER_ERROR, "Storing the batch stopped.\n").into_response()
        }
    }
}

/// Deletes messages past the window, now and then once a day.
pub async fn prune_daily(store: Arc<Store>) {
    loop {
        let s = store.clone();
        match tokio::task::spawn_blocking(move || s.prune(now_ms())).await {
            Ok(Ok(0)) => {}
            Ok(Ok(n)) => tracing::info!("deleted {n} WeChat messages older than {} days", store::WINDOW_DAYS),
            Ok(Err(e)) => tracing::warn!("couldn't delete old WeChat messages: {e:#}"),
            Err(e) => tracing::warn!("deleting old WeChat messages stopped: {e}"),
        }
        tokio::time::sleep(Duration::from_secs(24 * 60 * 60)).await;
    }
}

pub fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64)
}
