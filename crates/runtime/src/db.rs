//! The service identity's calls into SpacetimeDB (`runtime/database.ts`). The owner
//! credential stays in this process and is never sent to a browser.

use serde_json::Value;

use crate::error::{AppError, Result};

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
    call_prefix: String,
    auth_header: reqwest::header::HeaderValue,
}

impl Database {
    pub fn new(url: &str, name: &str, token: &str) -> Self {
        let client = reqwest::Client::builder()
            .tcp_nodelay(true)
            .timeout(std::time::Duration::from_secs(15))
            .build()
            .expect("HTTP client");
        let base_url: String = url.trim_end_matches('/').into();
        let call_prefix = format!("{base_url}/v1/database/{name}/call/");
        let auth_header = reqwest::header::HeaderValue::from_str(&format!("Bearer {}", token.trim()))
            .expect("database bearer token");
        Self {
            client,
            call_prefix,
            auth_header,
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

    /// SpacetimeDB caps HTTP bodies at 2 MiB. A JSON document passed as a
    /// string can double in size when escaped. Only Git and restore accept
    /// chunk references, which the module consumes in their final transaction.
    pub async fn document<'a>(&self, mut text: &'a str) -> Result<std::borrow::Cow<'a, str>> {
        const CHUNK: usize = 1000 * 1024;
        if text.len() <= CHUNK {
            return Ok(std::borrow::Cow::Borrowed(text));
        }
        let mut ids = Vec::new();
        while !text.is_empty() {
            let (part, rest) = text.split_at(text.floor_char_boundary(CHUNK));
            let id = crate::auth::uuid();
            self.call("service_stage_chunk", serde_json::json!([id, part]))
                .await?;
            ids.push(id);
            text = rest;
        }
        Ok(std::borrow::Cow::Owned(format!("@{}", ids.join(","))))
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
        let mut url = String::with_capacity(self.call_prefix.len() + function.len() + 16);
        url.push_str(&self.call_prefix);
        url.push_str(function);
        if !confirmed {
            url.push_str("?confirmed=false");
        }
        let response = self
            .client
            .post(url)
            .header(reqwest::header::AUTHORIZATION, self.auth_header.clone())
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
