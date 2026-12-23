//! Videos and Audio: an index of media files in Files, the titles they belong to, each viewer's
//! progress, and lists. Rows never own bytes. The runtime reads the files (`media/` there).

mod edit;
pub mod index;
pub mod place;
mod read;
mod snapshot;
#[cfg(test)]
mod tests;

use serde_json::{Map, Value};
use spacetimedb::{ProcedureContext, ReducerContext};

use crate::app_settings::app_enabled;
use crate::tables::*;
use crate::{Res, fail, from_session, run_json, service};

pub use index::touched;
pub use read::media_search;
pub use snapshot::{delete_media_account, media_snapshot, restore_media};

type Doc = Map<String, Value>;

fn keys(p: &Doc, allowed: &[&str]) -> Res<()> {
    if p.keys().any(|k| !allowed.contains(&k.as_str())) {
        fail("invalidInput")
    } else {
        Ok(())
    }
}

fn opaque(value: Option<&Value>) -> Res<String> {
    match value.and_then(Value::as_str) {
        Some(s) if crate::opaque_id(s).is_ok() => Ok(s.to_owned()),
        _ => fail("invalidInput"),
    }
}

/// 1 to `max` distinct IDs.
fn ids(value: Option<&Value>, max: usize) -> Res<Vec<String>> {
    let Some(list) = value
        .and_then(Value::as_array)
        .filter(|l| !l.is_empty() && l.len() <= max)
    else {
        return fail("invalidInput");
    };
    let mut out = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for v in list {
        let id = opaque(Some(v))?;
        if seen.insert(id.clone()) {
            out.push(id);
        }
    }
    Ok(out)
}

/// Optional text without control characters other than line breaks and tabs.
fn text(value: Option<&Value>, max: usize) -> Res<String> {
    match value {
        None => Ok(String::new()),
        Some(Value::String(s))
            if s.encode_utf16().count() <= max
                && !s.chars().any(|c| c.is_control() && !"\n\t".contains(c)) =>
        {
            Ok(s.trim().to_owned())
        }
        _ => fail("invalidInput"),
    }
}

fn number(value: Option<&Value>, max: f64) -> Res<f64> {
    match value.map(Value::as_f64) {
        None => Ok(0.0),
        Some(Some(f)) if f.is_finite() && (0.0..=max).contains(&f) => Ok(f),
        _ => fail("invalidInput"),
    }
}

fn new_id(ctx: &ReducerContext) -> String {
    loop {
        let id = ctx.new_uuid_v4().expect("randomness").to_string();
        if ctx.db.media_titles().id().find(id.clone()).is_none()
            && ctx.db.media_lists().id().find(id.clone()).is_none()
            && ctx.db.media_list_items().id().find(id.clone()).is_none()
        {
            return id;
        }
    }
}

/// Operations that change nothing: an app password with only read access may use them.
const READS: [&str; 17] = [
    "overview", "titles", "title", "files", "item", "file", "art", "tracks", "artists", "artist",
    "genres", "list", "lists", "queue", "mixes", "tags", "season",
];

/// The apps' operations, for a browser session (or an Audio app password).
#[allow(non_snake_case)]
#[spacetimedb::procedure]
pub fn service_media(
    ctx: &mut ProcedureContext,
    sessionId: String,
    app: String,
    operation: String,
    document: String,
) -> String {
    run_json(ctx, |tx| {
        service(tx)?;
        let user = from_session(tx, &sessionId)?;
        if app != "videos" && app != "audio" {
            return fail("invalidInput");
        }
        let reads = READS.contains(&operation.as_str());
        if let Some(password) = tx.db.app_passwords().session_id().find(sessionId.clone())
            && (password.revoked
                || password.expires_at <= crate::now(tx)
                || app != "audio"
                || !crate::scopes::password_allows(
                    &password.scope,
                    "audio",
                    if reads { "read" } else { "write" },
                ))
        {
            return fail("forbidden");
        }
        if !app_enabled(tx, &app) {
            return fail("notFound");
        }
        if document.len() > 1024 * 1024 {
            return fail("operationTooLarge");
        }
        let p = crate::document(if document.is_empty() { "{}" } else { &document })?;
        let view = read::View::new(tx, &user.id, &app);
        if reads {
            view.read(&operation, &p)
        } else {
            edit::change(&view, &operation, &p)
        }
    })
}

/// Indexing, for the runtime itself.
#[spacetimedb::procedure]
pub fn service_media_worker(
    ctx: &mut ProcedureContext,
    operation: String,
    document: String,
) -> String {
    run_json(ctx, |tx| {
        service(tx)?;
        if document.len() > 1024 * 1024 {
            return fail("operationTooLarge");
        }
        let p = crate::document(&document)?;
        match operation.as_str() {
            "scan" => index::scan(tx, &p),
            "store" => index::store(tx, &p),
            "unchecked" => index::unchecked(tx, &p),
            "enrich" => index::enrich(tx, &p),
            "expire" => index::expire(tx, &p),
            _ => fail("notFound"),
        }
    })
}
