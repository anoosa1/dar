//! The text of stored notes and text files, for search (`text-index.ts`). It belongs to the
//! blob, the runtime fills it, and it goes when the blob does; not backed up.

use serde_json::{Value, json};
use spacetimedb::{ReducerContext, Table};

use crate::blobs::is_blob_id;
use crate::tables::*;
use crate::{Res, fail};

pub const TEXT_INDEX_BYTES: f64 = 2.0 * 1024.0 * 1024.0;
pub const TEXT_INDEX_CHARS: usize = 256 * 1024;

const TEXT_EXTENSIONS: [&str; 34] = [
    "md", "markdown", "txt", "text", "csv", "tsv", "json", "yml", "yaml", "toml", "ini", "cfg",
    "conf", "log", "xml", "htm", "html", "css", "js", "ts", "tsx", "jsx", "py", "go", "rs", "sh",
    "sql", "tex", "org", "rst", "adoc", "vcf", "ics", "markdown",
];

/// `isTextFile` (shared/search.ts).
pub fn is_text_file(name: &str, media_type: &str) -> bool {
    let typed = [
        "json",
        "xml",
        "x-yaml",
        "yaml",
        "toml",
        "javascript",
        "x-sh",
        "sql",
    ]
    .iter()
    .any(|t| media_type == format!("application/{t}"));
    let extension = name.rsplit_once('.').map(|(_, e)| e.to_lowercase());
    media_type.starts_with("text/")
        || typed
        || extension.is_some_and(|e| TEXT_EXTENSIONS.contains(&e.as_str()))
}

/// The most blobs one answer lists. Each call reads every file entry, so the worker asks for
/// many at once.
const PENDING_LIMIT: u32 = 10_000;

/// Stored text content without a row in `blob_texts`, by blob ID after `after`.
pub fn blobs_without_text(ctx: &ReducerContext, after: &str, limit: u32) -> Res<Value> {
    if !(1..=PENDING_LIMIT).contains(&limit) {
        return fail("invalidInput");
    }
    let mut ids: std::collections::BTreeMap<String, f64> = std::collections::BTreeMap::new();
    for entry in ctx.db.file_entries().iter() {
        if entry.kind != "file"
            || entry.trashed
            || !is_blob_id(&entry.blob_id)
            || entry.blob_id.as_str() <= after
            || entry.size > TEXT_INDEX_BYTES
            || !is_text_file(&entry.name, &entry.media_type)
        {
            continue;
        }
        ids.insert(entry.blob_id, entry.size);
    }
    Ok(Value::Array(
        // Looking for a text reads all of it: once per blob, and only until the answer is full.
        ids.into_iter()
            .filter(|(id, _)| ctx.db.blob_texts().id().find(id.clone()).is_none())
            .take(limit as usize)
            .map(|(id, size)| json!({ "id": id, "size": size }))
            .collect(),
    ))
}

pub fn record_texts(ctx: &ReducerContext, items: &Value) -> Res<()> {
    let Some(items) = items.as_array().filter(|a| a.len() <= 200) else {
        return fail("invalidInput");
    };
    for item in items {
        let (Some(id), Some(text)) = (item["id"].as_str(), item["text"].as_str()) else {
            return fail("invalidInput");
        };
        if !is_blob_id(id) || text.encode_utf16().count() > TEXT_INDEX_CHARS {
            return fail("invalidInput");
        }
        // Content collected while it was read gets no row.
        if ctx.db.file_blobs().id().find(id.to_owned()).is_some()
            && ctx.db.blob_texts().id().find(id.to_owned()).is_none()
        {
            ctx.db.blob_texts().insert(BlobText {
                id: id.into(),
                text: text.into(),
            });
        }
    }
    Ok(())
}

/// A short excerpt around the first match, for a search result's detail line. Offsets are
/// UTF-16 units, as JavaScript counts them.
pub fn excerpt(text: &str, q: &str) -> String {
    let normalized: String = unicode_normalization::UnicodeNormalization::nfc(text)
        .collect::<String>()
        .to_lowercase();
    let units: Vec<u16> = normalized.encode_utf16().collect();
    let needle: Vec<u16> = q.encode_utf16().collect();
    let Some(at) = (if needle.is_empty() {
        Some(0)
    } else {
        units
            .windows(needle.len())
            .position(|w| w == needle.as_slice())
    }) else {
        return String::new();
    };
    let source: Vec<u16> = text.encode_utf16().collect();
    let start = at.saturating_sub(50);
    let end = (at + needle.len() + 70).min(source.len());
    let slice = String::from_utf16_lossy(&source[start.min(source.len())..end]);
    let collapsed = slice.split_whitespace().collect::<Vec<_>>().join(" ");
    format!(
        "{}{}{}",
        if start > 0 { "…" } else { "" },
        collapsed,
        if end < source.len() { "…" } else { "" }
    )
}

#[spacetimedb::procedure]
pub fn service_blobs_without_text(
    ctx: &mut spacetimedb::ProcedureContext,
    after: String,
    limit: u32,
) -> String {
    crate::run_json(ctx, |tx| {
        crate::service(tx)?;
        blobs_without_text(tx, &after, limit)
    })
}

#[spacetimedb::reducer]
pub fn service_record_texts(ctx: &ReducerContext, items: String) -> Res<()> {
    crate::service(ctx)?;
    record_texts(
        ctx,
        &serde_json::from_str(&items).map_err(|_| "invalidInput".to_owned())?,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::{setup, tx};

    #[test]
    fn pending_texts_are_listed_in_pages() {
        let test = setup();
        let blob = |n: usize| format!("{n:064x}");
        let entry = |n: usize, name: String, blob_id: String| FileEntry {
            id: format!("file-{n}"),
            owner_id: "owner".into(),
            parent_id: String::new(),
            list_key: format!("owner//{name}"),
            name,
            kind: "file".into(),
            blob_id,
            size: 4.0,
            media_type: "application/octet-stream".into(),
            revision: 1,
            modified_at: 0.0,
            trashed: false,
            favorite: false,
        };
        tx(&test, |ctx| {
            for n in 0..300 {
                ctx.db
                    .file_entries()
                    .insert(entry(n, format!("{n}.md"), blob(n)));
            }
            // Repeated content is listed once, and only for a text name.
            let entries = ctx.db.file_entries();
            entries.insert(entry(300, "copy.txt".into(), blob(7)));
            entries.insert(entry(301, "same.bin".into(), blob(8)));
            entries.insert(entry(302, "image.png".into(), blob(999)));
            for n in [0, 5] {
                ctx.db.blob_texts().insert(BlobText {
                    id: blob(n),
                    text: String::new(),
                });
            }
            Ok(())
        })
        .unwrap();
        let pending = |after: &str, limit: u32| {
            tx(&test, |ctx| blobs_without_text(ctx, after, limit)).map(|found| {
                found
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|i| i["id"].as_str().unwrap().to_owned())
                    .collect::<Vec<_>>()
            })
        };
        let all: Vec<String> = (0..300).filter(|n| ![0, 5].contains(n)).map(blob).collect();
        assert_eq!(pending("", PENDING_LIMIT).unwrap(), all, "one read for all");
        // The recorded texts do not count towards a page.
        assert_eq!(pending("", 5).unwrap(), all[..5]);
        assert_eq!(pending(&all[4], 5).unwrap(), all[5..10]);
        assert!(pending(&all[297], 5).unwrap().is_empty());
        assert_eq!(pending("", 0), Err("invalidInput".into()));
        assert_eq!(pending("", PENDING_LIMIT + 1), Err("invalidInput".into()));
    }
}
