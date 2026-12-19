//! The service identity's calls into SpacetimeDB (`runtime/database.ts`). The owner
//! credential stays in this process and is never sent to a browser.

use std::sync::Arc;
use std::time::Duration;

use dar_bindings::{DbConnection, service_git, service_restore};
use serde_json::{Value, json};
use spacetimedb_sdk::DbContext as _;
use tokio::sync::oneshot;

use crate::error::{AppError, Result};

// A JSON document can double in size when escaped as a procedure argument.
const INLINE_BYTES: usize = 1000 * 1024;

/// Error codes the module reports and the HTTP status each maps to.
const CODES: [(&str, u16); 13] = [
    ("lockedFolder", 423),
    ("nothingToCommit", 409),
    ("uncommittedChanges", 409),
    ("conflict", 409),
    ("alreadyExists", 409),
    ("notFound", 404),
    ("forbidden", 403),
    ("unauthenticated", 401),
    ("invalidInput", 400),
    ("invalidName", 400),
    ("quotaExceeded", 507),
    ("operationTooLarge", 413),
    ("contentUnavailable", 503),
];

fn coded(detail: &str) -> AppError {
    for (code, status) in CODES {
        if detail.contains(code) {
            let message = if code == "lockedFolder" {
                "Unlock the Locked folder with your password to continue."
            } else {
                code
            };
            return AppError::with(code, status, message);
        }
    }
    AppError::with(
        "databaseUnavailable",
        503,
        "The database request could not be completed.",
    )
}

#[derive(Clone)]
pub struct Database {
    client: reqwest::Client,
    base_url: String,
    name: String,
    token: Arc<str>,
}

impl Database {
    pub fn new(url: &str, name: &str, token: &str) -> Self {
        let client = reqwest::Client::builder()
            .tcp_nodelay(true)
            .timeout(std::time::Duration::from_secs(15))
            .build()
            .expect("HTTP client");
        Self {
            client,
            base_url: url.trim_end_matches('/').into(),
            name: name.into(),
            token: token.trim().into(),
        }
    }

    /// Runs a procedure or reducer and answers once its changes are durable.
    pub async fn call(&self, function: &str, args: Value) -> Result<Value> {
        self.invoke(function, args, true).await
    }

    /// Runs a procedure that only reads, without waiting for a flush.
    pub async fn read(&self, function: &str, args: Value) -> Result<Value> {
        self.invoke(function, args, false).await
    }

    /// SpacetimeDB's HTTP endpoint limits the entire escaped request to
    /// 2 MiB. Send large documents once over a private binary connection.
    /// Dispatch only after authentication, with no subscriptions or retries.
    async fn sdk_call<T: Send + 'static>(
        &self,
        confirmed: bool,
        invoke: impl FnOnce(&DbConnection, oneshot::Sender<Result<T>>) + Send + 'static,
    ) -> Result<T> {
        let (send, reply) = oneshot::channel();
        let builder = DbConnection::builder()
            .with_uri(self.base_url.clone())
            .with_database_name(self.name.clone())
            .with_token(Some(self.token.to_string()))
            .with_confirmed_reads(confirmed)
            .on_connect(move |db, _, _| invoke(db, send));
        let connection = tokio::time::timeout(
            Duration::from_secs(15),
            tokio::task::spawn_blocking(move || builder.build()),
        )
        .await
        .map_err(|_| coded(""))?
        .map_err(|_| coded(""))?
        .map_err(|_| coded(""))?;
        let result = tokio::select! {
            result = reply => result.unwrap_or_else(|_| Err(coded(""))),
            _ = connection.run_async() => Err(coded("")),
            _ = tokio::time::sleep(Duration::from_secs(120)) => Err(coded("")),
        };
        // The SDK queues the disconnect. Drive it with the async pump before
        // dropping the connection, even when the caller timed out.
        if connection.disconnect().is_ok() {
            let _ = connection.advance_one_message_async().await;
        }
        result
    }

    pub async fn git(
        &self,
        session: &str,
        operation: &str,
        document: String,
        confirmed: bool,
    ) -> Result<Value> {
        if document.len() <= INLINE_BYTES {
            return self
                .invoke(
                    "service_git",
                    json!([session, operation, document]),
                    confirmed,
                )
                .await;
        }
        let (session, operation) = (session.to_owned(), operation.to_owned());
        self.sdk_call(confirmed, move |db, send| {
            db.procedures
                .service_git_then(session, operation, document, move |_, result| {
                    let value = result
                        .map_err(|e| coded(&e.to_string()))
                        .and_then(|text| serde_json::from_str(&text).map_err(|_| coded("")));
                    let _ = send.send(value);
                });
        })
        .await
    }

    pub async fn restore(&self, snapshot: &str) -> Result<()> {
        if snapshot.len() <= INLINE_BYTES {
            return self
                .call("service_restore", json!([snapshot]))
                .await
                .map(|_| ());
        }
        let snapshot = snapshot.to_owned();
        self.sdk_call(true, move |db, send| {
            // A failure to enqueue drops the callback and closes the reply channel.
            let _ = db
                .reducers
                .service_restore_then(snapshot, move |_, result| {
                    let result = result
                        .map_err(|e| coded(&e.to_string()))
                        .and_then(|result| result.map_err(|e| coded(&e)));
                    let _ = send.send(result);
                });
        })
        .await
    }

    /// `read` for operations in `reads`, otherwise `call` (`database.ts` `operation`).
    pub async fn operation(
        &self,
        function: &str,
        operation: &str,
        reads: &[&str],
        args: Value,
    ) -> Result<Value> {
        self.invoke(function, args, !reads.contains(&operation))
            .await
    }

    async fn invoke(&self, function: &str, args: Value, confirmed: bool) -> Result<Value> {
        let mut url = format!(
            "{}/v1/database/{}/call/{function}",
            self.base_url, self.name
        );
        if !confirmed {
            url.push_str("?confirmed=false");
        }
        let response = self
            .client
            .post(url)
            .bearer_auth(&*self.token)
            .json(&args)
            .send()
            .await
            .map_err(|_| coded(""))?;
        if response.status() == reqwest::StatusCode::PAYLOAD_TOO_LARGE {
            return Err(coded("operationTooLarge"));
        }
        let ok = response.status().is_success();
        let body = response.bytes().await.map_err(|_| coded(""))?;
        if !ok {
            let text = String::from_utf8_lossy(&body);
            return Err(coded(&text));
        }
        if body.is_empty() {
            return Ok(Value::Null);
        }
        let value: Value = serde_json::from_slice(&body).map_err(|_| coded(""))?;
        let value = match value {
            Value::String(inner) => serde_json::from_str(&inner).map_err(|_| coded(""))?,
            other => other,
        };
        Ok(value)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codes_map_to_statuses() {
        assert_eq!(coded("lockedFolder").status, 423);
        assert_eq!(coded("SenderError: conflict").code, "conflict");
        assert_eq!(coded("trap").code, "databaseUnavailable");
    }
}
