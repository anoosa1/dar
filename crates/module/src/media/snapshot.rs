//! Backups, restores and removed accounts.

use serde_json::{Value, json};
use spacetimedb::{ReducerContext, Table};

use super::index::{forget, mark, put_mark};
use crate::Res;
use crate::identity::snapshot_rows;
use crate::tables::*;

fn rows<T: serde::Serialize>(list: impl Iterator<Item = T>) -> Value {
    Value::Array(list.map(|r| crate::row(&r)).collect())
}

/// Facts are read from the files again after a restore; only corrections are kept from details.
pub fn media_snapshot(ctx: &ReducerContext) -> Value {
    json!({
        "items": rows(ctx.db.media_items().iter()),
        "corrections": ctx.db.media_details().iter().filter(|d| d.overrides != "{}")
            .map(|d| json!({ "fileId": d.file_id, "overrides": d.overrides })).collect::<Vec<_>>(),
        "titles": rows(ctx.db.media_titles().iter()),
        "states": rows(ctx.db.media_states().iter()),
        "lists": rows(ctx.db.media_lists().iter()),
        "listItems": rows(ctx.db.media_list_items().iter()),
    })
}

pub fn restore_media(ctx: &ReducerContext, value: Option<&Value>) -> Res<()> {
    put_mark(ctx, "dirty", "1");
    let Some(value) = value.filter(|v| !v.is_null()) else {
        return Ok(());
    };
    for row in snapshot_rows::<MediaItem>(value, "items")? {
        ctx.db.media_details().insert(MediaDetail {
            file_id: row.file_id.clone(),
            facts: "{}".into(),
            identity: "{}".into(),
            overrides: "{}".into(),
        });
        // Version 0: the next scan reads the file again.
        ctx.db.media_items().insert(MediaItem {
            index_version: 0,
            ..row
        });
    }
    for row in snapshot_rows::<Value>(value, "corrections")? {
        let (Some(id), Some(overrides)) = (row["fileId"].as_str(), row["overrides"].as_str())
        else {
            return crate::fail("invalidInput");
        };
        if let Some(d) = ctx.db.media_details().file_id().find(id.to_owned()) {
            ctx.db.media_details().file_id().update(MediaDetail {
                overrides: overrides.into(),
                ..d
            });
        }
    }
    for row in snapshot_rows::<MediaTitle>(value, "titles")? {
        ctx.db.media_titles().insert(row);
    }
    for row in snapshot_rows::<MediaState>(value, "states")? {
        ctx.db.media_states().insert(row);
    }
    for row in snapshot_rows::<MediaList>(value, "lists")? {
        ctx.db.media_lists().insert(row);
    }
    for row in snapshot_rows::<MediaListItem>(value, "listItems")? {
        ctx.db.media_list_items().insert(row);
    }
    Ok(())
}

pub fn delete_media_account(ctx: &ReducerContext, user_id: &str) {
    for list in ctx
        .db
        .media_lists()
        .owner_id()
        .filter(user_id)
        .collect::<Vec<_>>()
    {
        for item in ctx
            .db
            .media_list_items()
            .list_id()
            .filter(list.id.as_str())
            .collect::<Vec<_>>()
        {
            ctx.db.media_list_items().id().delete(item.id);
        }
        ctx.db.media_lists().id().delete(list.id);
    }
    for state in ctx
        .db
        .media_states()
        .user_id()
        .filter(user_id)
        .collect::<Vec<_>>()
    {
        ctx.db.media_states().id().delete(state.id);
    }
    for item in ctx
        .db
        .media_items()
        .owner_id()
        .filter(user_id)
        .collect::<Vec<_>>()
    {
        forget(ctx, &item);
    }
    for title in ctx
        .db
        .media_titles()
        .owner_id()
        .filter(user_id)
        .collect::<Vec<_>>()
    {
        ctx.db.media_titles().id().delete(title.id);
    }
    if mark(ctx, "sweep").contains(user_id) {
        put_mark(ctx, "sweep", "");
    }
}
