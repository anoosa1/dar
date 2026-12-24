//! What browsers use directly in Files (`next/module/src/index.ts`): the `my_files` and
//! `my_usage` views and `browse`, favorites, sharing, public links, version restore and
//! `file_details`, plus the runtime's picker, Locked folder, search, preferences and
//! appearance procedures.

use serde_json::json;
use spacetimedb::{ProcedureContext, ReducerContext, ScheduleAt, Table, TimeDuration, ViewContext};
use unicode_normalization::UnicodeNormalization;

use crate::auth::caller;
use crate::files::{
    Unlock, access, check_revision, entry_json, event, find_key, fits_quota, is_locked_root,
    locked_root, meter, touch_folder, writable,
};
use crate::tables::*;
use crate::{
    Res, fail, from_session, now, opaque_id, run, service, unused_uuid, user_for_view, window_of,
};

/// How long one password confirmation keeps a browser session's Locked folder open.
pub const LOCKED_UNLOCK_MINUTES: f64 = 10.0;
const LOCKED_FOLDER_NAME: &str = "Locked folder";

fn range<'a>(
    lower: &'a std::ops::Bound<String>,
    upper: &'a std::ops::Bound<String>,
) -> (std::ops::Bound<&'a str>, std::ops::Bound<&'a str>) {
    (
        lower.as_ref().map(String::as_str),
        upper.as_ref().map(String::as_str),
    )
}

fn preferences_of(value: Option<PimPreference>) -> serde_json::Value {
    value
        .and_then(|p| serde_json::from_str(&p.value).ok())
        .unwrap_or_else(|| json!({}))
}

// ---------- Views ----------

fn view_unlocked(ctx: &ViewContext, user_id: &str) -> bool {
    ctx.db
        .principals()
        .identity()
        .find(ctx.sender())
        .map(|p| p.session_id)
        .and_then(|s| ctx.db.file_unlocks().session_id().find(s))
        .is_some_and(|u| u.user_id == user_id)
}

/// `access` for views, which have no clock: a Locked folder unlock counts while its row
/// exists (scheduled expiry removes it).
fn view_access(ctx: &ViewContext, entry: &FileEntry, user_id: &str) -> bool {
    let mut owner = entry.owner_id == user_id;
    let mut unlocked: Option<bool> = None;
    let mut node = Some(entry.clone());
    for _ in 0..128 {
        let Some(n) = node else { return false };
        if n.trashed {
            return false;
        }
        if is_locked_root(&n) {
            let open = *unlocked.get_or_insert_with(|| view_unlocked(ctx, user_id));
            if n.owner_id != user_id || !open {
                return false;
            }
        }
        if !owner
            && ctx
                .db
                .grants()
                .file_id()
                .filter(n.id.as_str())
                .any(|g| g.user_id == user_id)
        {
            owner = true;
        }
        if n.parent_id.is_empty() {
            return owner;
        }
        node = ctx.db.file_entries().id().find(n.parent_id);
    }
    false
}

/// The folder, section page or prefix search the tab last browsed (at most 201 rows, so the
/// client can tell a next page exists).
#[spacetimedb::view(accessor = my_files, public)]
pub fn my_files(ctx: &ViewContext) -> Vec<FileEntry> {
    let Some(user) = user_for_view(ctx) else {
        return Vec::new();
    };
    let preferences = preferences_of(ctx.db.pim_preferences().user_id().find(user.id.clone()));
    let show_hidden = preferences["filesShowHidden"] == json!(true);
    let visible = |e: &FileEntry| show_hidden || !e.name.starts_with('.');
    let nav = ctx
        .db
        .navigation()
        .session_id()
        .find(ctx.sender().to_hex().to_string());
    let (parent_id, section, query, cursor) = match &nav {
        Some(n) => (
            n.parent_id.clone(),
            n.section.clone(),
            n.query.clone(),
            n.cursor.clone(),
        ),
        None => (
            String::new(),
            "files".to_owned(),
            String::new(),
            String::new(),
        ),
    };
    let mut result = Vec::new();
    if section == "recent" {
        let mut recent: Vec<FileEntry> = ctx
            .db
            .file_entries()
            .owner_id()
            .filter(user.id.as_str())
            .filter(|e| {
                e.kind == "file"
                    && !e.trashed
                    && visible(e)
                    && view_access(ctx, e, &user.id)
                    && (query.is_empty() || e.name.to_lowercase().contains(&query))
            })
            .collect();
        recent.sort_by(|a, b| {
            b.modified_at
                .total_cmp(&a.modified_at)
                .then_with(|| a.id.cmp(&b.id))
        });
        recent.truncate(100);
        return recent;
    }
    if section == "shared_by_me" || section == "public_links" {
        let listed = |id: &str| {
            if section == "shared_by_me" {
                ctx.db.grants().file_id().filter(id).next().is_some()
            } else {
                ctx.db.public_shares().file_id().filter(id).next().is_some()
            }
        };
        // Listed by name, then ID, like Favorites: the key a row carries is its place in this
        // list, so the last one shown is the cursor of the next page.
        let after = if cursor.starts_with(&format!("{}/", user.id)) {
            cursor.as_str()
        } else {
            ""
        };
        let mut items: Vec<FileEntry> = ctx
            .db
            .file_entries()
            .owner_id()
            .filter(user.id.as_str())
            .filter(|e| {
                !e.trashed
                    && visible(e)
                    && (query.is_empty() || e.name.to_lowercase().contains(&query))
            })
            .map(|e| FileEntry {
                list_key: favorite_key(&e),
                ..e
            })
            .filter(|e| {
                e.list_key.as_str() > after && listed(&e.id) && view_access(ctx, e, &user.id)
            })
            .collect();
        items.sort_by(|a, b| a.list_key.cmp(&b.list_key));
        items.truncate(201);
        return items;
    }
    if section == "favorites" || section == "shared" {
        let prefix = format!("{}/{query}", user.id);
        let (lower, upper) = window_of(
            &prefix,
            cursor
                .starts_with(&prefix)
                .then_some(cursor.as_str())
                .filter(|c| !c.is_empty()),
        );
        let rows: Vec<(String, String)> = if section == "favorites" {
            ctx.db
                .favorites()
                .list_key()
                .filter(range(&lower, &upper))
                .map(|f| (f.file_id, f.list_key))
                .collect()
        } else {
            ctx.db
                .grants()
                .list_key()
                .filter(range(&lower, &upper))
                .map(|g| (g.file_id, g.list_key))
                .collect()
        };
        for (file_id, list_key) in rows {
            if let Some(entry) = ctx.db.file_entries().id().find(file_id)
                && visible(&entry)
                && view_access(ctx, &entry, &user.id)
            {
                let favorite = section == "favorites" && entry.favorite;
                result.push(FileEntry {
                    list_key,
                    favorite,
                    ..entry
                });
            }
            if result.len() >= 201 {
                break;
            }
        }
        return result;
    }
    let owner_id = if parent_id.is_empty() {
        Some(user.id.clone())
    } else {
        ctx.db
            .file_entries()
            .id()
            .find(parent_id.clone())
            .filter(|p| section == "trash" || view_access(ctx, p, &user.id))
            .map(|p| p.owner_id)
    };
    let Some(owner_id) = owner_id else {
        return result;
    };
    let prefix = if section == "trash" {
        format!("{}/trash/{query}", user.id)
    } else {
        format!("{owner_id}/{parent_id}/{query}")
    };
    let (lower, upper) = window_of(
        &prefix,
        (!cursor.is_empty() && cursor.starts_with(&prefix)).then_some(cursor.as_str()),
    );
    let mut unlocked: Option<bool> = None;
    for entry in ctx
        .db
        .file_entries()
        .list_key()
        .filter(range(&lower, &upper))
    {
        if !visible(&entry) {
            continue;
        }
        if section != "trash" {
            if entry.trashed {
                continue;
            }
            if is_locked_root(&entry)
                && (entry.owner_id != user.id
                    || !*unlocked.get_or_insert_with(|| view_unlocked(ctx, &user.id)))
            {
                continue;
            }
        }
        if !query.is_empty() && !entry.name.to_lowercase().contains(&query) {
            continue;
        }
        result.push(entry);
        if result.len() >= 201 {
            break;
        }
    }
    result
}

#[spacetimedb::view(accessor = my_usage, public)]
pub fn my_usage(ctx: &ViewContext) -> Option<Usage> {
    let user = user_for_view(ctx)?;
    ctx.db.usage().user_id().find(user.id)
}

// ---------- Reducers browsers call ----------

#[spacetimedb::reducer]
pub fn browse(
    ctx: &ReducerContext,
    parentId: String,
    section: String,
    query: String,
    cursor: String,
) -> Res<()> {
    let parent_id = parentId;
    let user = caller(ctx)?;
    if ![
        "files",
        "recent",
        "favorites",
        "shared",
        "shared_by_me",
        "public_links",
        "trash",
    ]
    .contains(&section.as_str())
        || query.chars().count() > 100
        || cursor.len() > 1024
    {
        return fail("invalidInput");
    }
    if !parent_id.is_empty() {
        let parent = ctx.db.file_entries().id().find(parent_id.clone());
        if !parent.is_some_and(|p| {
            p.kind == "folder" && access(ctx, &p, &user.id, Unlock::Caller).is_some()
        }) {
            return fail("notFound");
        }
    }
    let session_id = ctx.sender().to_hex().to_string();
    let row = Navigation {
        session_id: session_id.clone(),
        parent_id,
        section,
        query: query.nfc().collect::<String>().to_lowercase(),
        cursor,
    };
    if ctx.db.navigation().session_id().find(session_id).is_some() {
        ctx.db.navigation().session_id().update(row);
    } else {
        ctx.db.navigation().insert(row);
    }
    Ok(())
}

/// An entry's place in a list by name across folders (Favorites, Shared by you, Public links).
fn favorite_key(entry: &FileEntry) -> String {
    format!(
        "{}/{}/{}",
        entry.owner_id,
        entry.name.to_lowercase(),
        entry.id
    )
}

#[spacetimedb::reducer]
pub fn favorite_entry(
    ctx: &ReducerContext,
    id: String,
    favorite: bool,
    expectedRevision: u32,
) -> Res<()> {
    let expected_revision = expectedRevision;
    let user = caller(ctx)?;
    let entry = writable(ctx, &id, &user.id, Unlock::Caller)?;
    if entry.owner_id != user.id || is_locked_root(&entry) {
        return fail("forbidden");
    }
    check_revision(&entry, expected_revision)?;
    ctx.db.file_entries().id().update(FileEntry {
        favorite,
        revision: entry.revision + 1,
        ..entry.clone()
    });
    if favorite && ctx.db.favorites().id().find(entry.id.clone()).is_none() {
        ctx.db.favorites().insert(Favorite {
            id: entry.id.clone(),
            file_id: entry.id.clone(),
            list_key: favorite_key(&entry),
        });
    }
    if !favorite {
        ctx.db.favorites().id().delete(entry.id.clone());
    }
    touch_folder(ctx, &entry.owner_id, &entry.parent_id);
    crate::desktop::changed(ctx, &entry.owner_id, &entry.id, "updated");
    Ok(())
}

#[spacetimedb::reducer]
pub fn grant_access(
    ctx: &ReducerContext,
    id: String,
    fileId: String,
    username: String,
    role: String,
    expectedRevision: u32,
) -> Res<()> {
    let (file_id, expected_revision) = (fileId, expectedRevision);
    opaque_id(&id)?;
    let user = caller(ctx)?;
    let entry = writable(ctx, &file_id, &user.id, Unlock::Caller)?;
    if entry.owner_id != user.id {
        return fail("forbidden");
    }
    if locked_root(ctx, &entry).is_some() {
        return fail("lockedFolder");
    }
    check_revision(&entry, expected_revision)?;
    let recipient = ctx.db.accounts().username().find(username.to_lowercase());
    let Some(recipient) =
        recipient.filter(|r| r.enabled && r.id != user.id && (role == "read" || role == "write"))
    else {
        return fail("invalidInput");
    };
    for grant in ctx
        .db
        .grants()
        .file_id()
        .filter(entry.id.as_str())
        .filter(|g| g.user_id == recipient.id)
        .collect::<Vec<_>>()
    {
        ctx.db.grants().id().delete(grant.id);
    }
    let list_key = format!("{}/{}/{}", recipient.id, entry.name.to_lowercase(), id);
    crate::desktop::reset(ctx, &user.id);
    crate::desktop::reset(ctx, &recipient.id);
    ctx.db.grants().insert(GrantRow {
        id,
        file_id: entry.id.clone(),
        user_id: recipient.id,
        role,
        list_key,
    });
    ctx.db.file_entries().id().update(FileEntry {
        revision: entry.revision + 1,
        ..entry
    });
    Ok(())
}

#[spacetimedb::reducer]
pub fn revoke_grant(ctx: &ReducerContext, id: String) -> Res<()> {
    let user = caller(ctx)?;
    let grant = ctx.db.grants().id().find(id.clone()).ok_or("notFound")?;
    crate::native_git::idle(ctx, &grant.file_id)?;
    crate::conversion::writable(ctx, &grant.file_id)?;
    if ctx
        .db
        .file_entries()
        .id()
        .find(grant.file_id)
        .map(|e| e.owner_id)
        != Some(user.id.clone())
    {
        return fail("forbidden");
    }
    ctx.db.grants().id().delete(id);
    crate::desktop::reset(ctx, &user.id);
    crate::desktop::reset(ctx, &grant.user_id);
    Ok(())
}

#[spacetimedb::reducer]
pub fn restore_version(
    ctx: &ReducerContext,
    id: String,
    versionId: String,
    expectedRevision: u32,
) -> Res<()> {
    let (version_id, expected_revision) = (versionId, expectedRevision);
    let user = caller(ctx)?;
    let entry = writable(ctx, &id, &user.id, Unlock::Caller)?;
    check_revision(&entry, expected_revision)?;
    let version = ctx
        .db
        .versions()
        .id()
        .find(version_id)
        .filter(|v| v.file_id == entry.id)
        .ok_or("notFound")?;
    let usage = meter(ctx, &entry.owner_id);
    if !fits_quota(&usage, version.size) {
        return fail("quotaExceeded");
    }
    ctx.db.usage().user_id().update(Usage {
        used: usage.used + version.size,
        ..usage
    });
    let copy = Version {
        id: unused_uuid(ctx),
        file_id: version.file_id.clone(),
        blob_id: version.blob_id.clone(),
        size: version.size,
        media_type: version.media_type.clone(),
        created_at: now(ctx),
    };
    ctx.db.versions().insert(copy);
    ctx.db.file_entries().id().update(FileEntry {
        blob_id: version.blob_id,
        size: version.size,
        media_type: version.media_type,
        revision: entry.revision + 1,
        modified_at: now(ctx),
        ..entry.clone()
    });
    event(ctx, &entry.owner_id, &entry.id, "versionRestored", None);
    Ok(())
}

#[spacetimedb::reducer]
pub fn create_public_share(
    ctx: &ReducerContext,
    id: String,
    fileId: String,
    digest: String,
    expiresAt: f64,
    expectedRevision: u32,
) -> Res<()> {
    let (file_id, expires_at, expected_revision) = (fileId, expiresAt, expectedRevision);
    opaque_id(&id)?;
    let user = caller(ctx)?;
    let entry = writable(ctx, &file_id, &user.id, Unlock::Caller)?;
    if entry.owner_id != user.id || entry.kind != "file" {
        return fail("forbidden");
    }
    if locked_root(ctx, &entry).is_some() {
        return fail("lockedFolder");
    }
    check_revision(&entry, expected_revision)?;
    let at = now(ctx);
    if !crate::blobs::is_blob_id(&digest)
        || !expires_at.is_finite()
        || expires_at <= at
        || expires_at > at + 30.0 * 86_400_000.0
    {
        return fail("invalidInput");
    }
    ctx.db.public_shares().insert(PublicShare {
        id,
        file_id,
        digest,
        expires_at,
    });
    Ok(())
}

#[spacetimedb::reducer]
pub fn revoke_public_share(ctx: &ReducerContext, id: String) -> Res<()> {
    let user = caller(ctx)?;
    let share = ctx
        .db
        .public_shares()
        .id()
        .find(id.clone())
        .ok_or("forbidden")?;
    crate::conversion::writable(ctx, &share.file_id)?;
    if ctx
        .db
        .file_entries()
        .id()
        .find(share.file_id)
        .map(|e| e.owner_id)
        != Some(user.id)
    {
        return fail("forbidden");
    }
    ctx.db.public_shares().id().delete(id);
    Ok(())
}

// ---------- Procedures ----------

/// An entry with its role, ancestors, versions, grants and public links.
#[spacetimedb::procedure]
pub fn file_details(ctx: &mut ProcedureContext, id: String) -> String {
    crate::read_result(ctx, |tx| {
        let user = caller(tx)?;
        let entry = tx
            .db
            .file_entries()
            .id()
            .find(id.clone())
            .ok_or("notFound")?;
        let role = if entry.owner_id == user.id {
            Some(crate::files::Role::Owner)
        } else {
            access(tx, &entry, &user.id, Unlock::Caller)
        };
        if !(entry.owner_id == user.id && entry.trashed)
            && access(tx, &entry, &user.id, Unlock::Caller).is_none()
        {
            return fail("notFound");
        }
        let role = match role {
            Some(crate::files::Role::Owner) => "owner",
            Some(crate::files::Role::Write) => "write",
            _ => "read",
        };
        let mut versions: Vec<Version> = tx.db.versions().file_id().filter(id.as_str()).collect();
        versions.sort_by(|a, b| b.created_at.total_cmp(&a.created_at));
        let versions: Vec<_> = versions.iter().map(|v| json!({ "id": v.id, "fileId": v.file_id, "blobId": v.blob_id, "size": v.size, "mediaType": v.media_type, "createdAt": v.created_at })).collect();
        let owner = role == "owner";
        let grants: Vec<_> = if owner {
            tx.db.grants().file_id().filter(id.as_str()).map(|g| json!({ "id": g.id, "username": tx.db.accounts().id().find(g.user_id.clone()).map(|a| a.username), "role": g.role })).collect()
        } else {
            Vec::new()
        };
        let mut ancestors = Vec::new();
        let mut parent_id = entry.parent_id.clone();
        for _ in 0..128 {
            if parent_id.is_empty() {
                break;
            }
            let Some(parent) = tx
                .db
                .file_entries()
                .id()
                .find(parent_id.clone())
                .filter(|p| access(tx, p, &user.id, Unlock::Caller).is_some())
            else {
                break;
            };
            ancestors.insert(0, json!({ "id": parent.id, "name": parent.name }));
            parent_id = parent.parent_id;
        }
        let shares: Vec<_> = if owner {
            tx.db
                .public_shares()
                .file_id()
                .filter(id.as_str())
                .map(|s| json!({ "id": s.id, "expiresAt": s.expires_at }))
                .collect()
        } else {
            Vec::new()
        };
        let mut entry_value = entry_json(&entry);
        entry_value["listKey"] = json!(entry.list_key);
        Ok(json!({ "entry": entry_value, "role": role, "ancestors": ancestors, "versions": versions, "grants": grants, "publicShares": shares }).to_string())
    })
}

/// Where an entry really is: a trashed folder takes everything in it along, and so does the
/// Locked folder, though only the folder's own row says so.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Place {
    Active,
    Trashed,
    Locked,
}

/// Each entry's parent, as an index into `entries` (none at the top or when it is gone).
fn parents_of(entries: &[FileEntry]) -> Vec<Option<usize>> {
    let folders: std::collections::HashMap<&str, usize> = entries
        .iter()
        .enumerate()
        .filter(|(_, e)| e.kind == "folder")
        .map(|(i, e)| (e.id.as_str(), i))
        .collect();
    entries
        .iter()
        .map(|e| {
            (!e.parent_id.is_empty())
                .then(|| folders.get(e.parent_id.as_str()).copied())
                .flatten()
        })
        .collect()
}

/// The place of every entry, following each chain of folders once.
fn places_of(entries: &[FileEntry], parents: &[Option<usize>]) -> Vec<Place> {
    let mut places: Vec<Option<Place>> = vec![None; entries.len()];
    let mut path = Vec::new();
    for start in 0..entries.len() {
        let mut at = start;
        let place = loop {
            if let Some(known) = places[at] {
                break known;
            }
            path.push(at);
            if entries[at].trashed {
                break Place::Trashed;
            }
            if is_locked_root(&entries[at]) {
                break Place::Locked;
            }
            match parents[at] {
                // Longer than every entry means a cycle, which no operation makes.
                Some(parent) if path.len() <= entries.len() => at = parent,
                _ => break Place::Active,
            }
        };
        for i in path.drain(..) {
            places[i] = Some(place);
        }
    }
    places
        .into_iter()
        .map(|p| p.unwrap_or(Place::Active))
        .collect()
}

/// How many folders directly above a trashed entry were themselves moved to the trash.
fn trash_level(entries: &[FileEntry], parents: &[Option<usize>], entry: usize) -> usize {
    std::iter::successors(parents[entry], |p| parents[*p])
        .take(128)
        .take_while(|p| entries[*p].trashed)
        .count()
}

/// Sidebar folder tree, counts, folder metadata, Git-tracked folders, and trash metadata.
///
/// Reads the account's entries once and joins everything else in memory: a lookup per entry
/// dominated the time in large accounts.
#[spacetimedb::procedure]
pub fn files_overview(ctx: &mut ProcedureContext) -> String {
    crate::read_result(ctx, |tx| {
        use std::collections::{HashMap, HashSet};
        let user = caller(tx)?;
        let preferences = preferences_of(tx.db.pim_preferences().user_id().find(user.id.clone()));
        let show_hidden = preferences["filesShowHidden"] == json!(true);
        let visible = |e: &FileEntry| show_hidden || !e.name.starts_with('.');
        let owned: Vec<FileEntry> = tx
            .db
            .file_entries()
            .owner_id()
            .filter(user.id.as_str())
            .collect();
        let parents = parents_of(&owned);
        let places = places_of(&owned, &parents);
        let current_time = now(tx);

        // Grants and links have no owner index: read the whole table, unless this account has
        // fewer entries than the instance has shares.
        let entries = owned.len() as u64;
        let granted: HashSet<String> = if tx.db.grants().count() <= entries {
            tx.db.grants().iter().map(|g| g.file_id).collect()
        } else {
            owned
                .iter()
                .filter(|e| {
                    let mut grants = tx.db.grants().file_id().filter(e.id.as_str());
                    grants.next().is_some()
                })
                .map(|e| e.id.clone())
                .collect()
        };
        let linked: HashSet<String> = if tx.db.public_shares().count() <= entries {
            tx.db
                .public_shares()
                .iter()
                .filter(|s| s.expires_at > current_time)
                .map(|s| s.file_id)
                .collect()
        } else {
            owned
                .iter()
                .filter(|e| {
                    let mut links = tx.db.public_shares().file_id().filter(e.id.as_str());
                    links.any(|s| s.expires_at > current_time)
                })
                .map(|e| e.id.clone())
                .collect()
        };
        let repos: HashSet<String> = tx
            .db
            .file_repos()
            .owner_id()
            .filter(user.id.as_str())
            .map(|r| r.id)
            .collect();
        let received: HashSet<String> = tx
            .db
            .grants()
            .user_id()
            .filter(user.id.as_str())
            .map(|g| g.file_id)
            .collect();

        let (mut active_bytes, mut trash_bytes) = (0.0f64, 0.0f64);
        let mut native_ids = Vec::new();
        if tx.db.native_repos().count() > 0 {
            let index: HashMap<&str, usize> = owned
                .iter()
                .enumerate()
                .filter(|(_, e)| e.kind == "folder")
                .map(|(i, e)| (e.id.as_str(), i))
                .collect();
            let unlocked = crate::files::unlocked(tx, &user.id, Unlock::Caller);
            for repo in tx.db.native_repos().iter() {
                let readable = if let Some(&i) = index.get(repo.id.as_str()) {
                    if places[i] == Place::Trashed {
                        trash_bytes += repo.used;
                    } else {
                        active_bytes += repo.used;
                    }
                    places[i] == Place::Active || places[i] == Place::Locked && unlocked
                } else {
                    !received.is_empty()
                        && tx
                            .db
                            .file_entries()
                            .id()
                            .find(repo.id.clone())
                            .is_some_and(|e| access(tx, &e, &user.id, Unlock::Caller).is_some())
                };
                if readable {
                    native_ids.push(repo.id);
                }
            }
        }

        let mut child_counts = vec![0usize; owned.len()];
        let mut tracked_ids: Vec<&str> = Vec::new();
        let mut shared_ids: Vec<&str> = Vec::new();
        let mut trash_parents: HashMap<&str, &str> = HashMap::new();
        let mut trash_items = Vec::new();
        let mut root_folders: Vec<usize> = Vec::new();
        let (mut favorites, mut shared_by_you, mut public_links, mut trash_count) =
            (0usize, 0usize, 0usize, 0usize);
        for (i, entry) in owned.iter().enumerate() {
            let place = places[i];
            // The Locked folder's contents are not counted anywhere.
            if place == Place::Locked {
                continue;
            }
            if entry.kind == "file" {
                if place == Place::Trashed {
                    trash_bytes += entry.size;
                } else {
                    active_bytes += entry.size;
                }
            }
            if entry.trashed {
                trash_items.push(json!([
                    entry.id,
                    entry.revision,
                    trash_level(&owned, &parents, i)
                ]));
                if visible(entry) {
                    trash_count += 1;
                    // Restoring returns to the parent, or to All files when it is not usable.
                    let parent_name = parents[i]
                        .filter(|p| places[*p] == Place::Active)
                        .map_or("All files", |p| owned[p].name.as_str());
                    trash_parents.insert(&entry.id, parent_name);
                }
                continue;
            }
            if !visible(entry) {
                continue;
            }
            if let Some(parent) = parents[i] {
                child_counts[parent] += 1;
            }
            // Inside a trashed folder: not listed, and its shares pause.
            if place == Place::Trashed {
                continue;
            }
            if entry.favorite {
                favorites += 1;
            }
            if entry.kind == "folder" && repos.contains(&entry.id) {
                tracked_ids.push(&entry.id);
            }
            let (has_grant, has_link) = (granted.contains(&entry.id), linked.contains(&entry.id));
            if has_grant {
                shared_by_you += 1;
            }
            if has_link {
                public_links += 1;
            }
            if has_grant || has_link {
                shared_ids.push(&entry.id);
            }
            if entry.kind == "folder" && entry.parent_id.is_empty() {
                root_folders.push(i);
            }
        }
        root_folders.sort_by_cached_key(|i| owned[*i].name.to_lowercase());
        let root_folders_json: Vec<_> = root_folders
            .iter()
            .take(40)
            .map(|&i| {
                let f = &owned[i];
                json!({
                    "id": f.id,
                    "name": f.name,
                    "itemCount": child_counts[i],
                    "gitTracked": repos.contains(&f.id),
                    "favorite": f.favorite,
                    "shared": granted.contains(&f.id) || linked.contains(&f.id),
                })
            })
            .collect();
        let folder_counts: HashMap<&str, usize> = child_counts
            .iter()
            .enumerate()
            .filter(|(_, count)| **count > 0)
            .map(|(i, count)| (owned[i].id.as_str(), *count))
            .collect();
        let shared_with_you = received
            .into_iter()
            .filter(|id| {
                tx.db.file_entries().id().find(id.clone()).is_some_and(|e| {
                    visible(&e) && access(tx, &e, &user.id, Unlock::Caller).is_some()
                })
            })
            .count();

        Ok(json!({
            "rootFolders": root_folders_json,
            "folderCounts": folder_counts,
            "trackedFolderIds": tracked_ids,
            "nativeFolderIds": native_ids,
            "sharedIds": shared_ids,
            "trashParents": trash_parents,
            // [id, revision, level] of everything in the trash, hidden items too: what a person
            // confirms when emptying it. Deleting an item revises its parent, so the lowest
            // levels go first.
            "trashItems": trash_items,
            "counts": {
                "favorites": favorites,
                "sharedWithYou": shared_with_you,
                "sharedByYou": shared_by_you,
                "publicLinks": public_links,
                "trash": trash_count,
            },
            "storage": {
                "activeBytes": active_bytes,
                "trashBytes": trash_bytes,
            }
        })
        .to_string())
    })
}

/// Resolves a list of selected files/folders into archive entries for ZIP download.
#[spacetimedb::procedure]
pub fn service_archive_manifest(
    ctx: &mut ProcedureContext,
    sessionId: String,
    idsJson: String,
) -> String {
    let (session_id, ids_json) = (sessionId, idsJson);
    run(ctx, |tx| {
        use std::collections::HashSet;
        let user = browser_user(tx, &session_id)?;
        let ids: Vec<String> = serde_json::from_str(&ids_json).map_err(|_| "invalidInput")?;
        if ids.is_empty() || ids.len() > 200 {
            return fail("invalidInput");
        }
        let mut pending: Vec<(FileEntry, String)> = Vec::new();
        let mut first_name = String::new();
        for id in &ids {
            opaque_id(id)?;
            let entry = tx
                .db
                .file_entries()
                .id()
                .find(id.clone())
                .filter(|e| access(tx, e, &user.id, Unlock::Session(&session_id)).is_some())
                .ok_or("notFound")?;
            if is_locked_root(&entry) {
                return fail("forbidden");
            }
            if first_name.is_empty() {
                first_name = entry.name.clone();
            }
            let name = entry.name.clone();
            pending.push((entry, name));
        }
        let mut items = Vec::new();
        let mut seen_paths = HashSet::new();
        let mut total_bytes = 0.0f64;
        const MAX_ARCHIVE_FILES: usize = 500;
        const MAX_ARCHIVE_BYTES: f64 = 512.0 * 1024.0 * 1024.0;
        let unlocked_session = crate::files::unlocked(tx, &user.id, Unlock::Session(&session_id));
        while let Some((entry, rel_path)) = pending.pop() {
            if entry.kind == "folder" {
                let mut kids = crate::files::children(tx, &entry.owner_id, &entry.id);
                kids.sort_by(|a, b| b.name.cmp(&a.name));
                for kid in kids {
                    if kid.trashed
                        || (is_locked_root(&kid) && (kid.owner_id != user.id || !unlocked_session))
                    {
                        continue;
                    }
                    let next_path = format!("{rel_path}/{}", kid.name);
                    pending.push((kid, next_path));
                }
            } else {
                if items.len() >= MAX_ARCHIVE_FILES {
                    return fail("operationTooLarge");
                }
                total_bytes += entry.size;
                if total_bytes > MAX_ARCHIVE_BYTES {
                    return fail("operationTooLarge");
                }
                let mut unique = rel_path.clone();
                let mut suffix = 2u32;
                while !seen_paths.insert(unique.to_lowercase()) {
                    unique = format!("{rel_path} ({suffix})");
                    suffix += 1;
                }
                items.push(json!({
                    "path": unique,
                    "blobId": entry.blob_id,
                    "size": entry.size,
                }));
            }
        }
        let archive_name = if ids.len() == 1 && !first_name.is_empty() {
            first_name
        } else {
            "dar-files".to_owned()
        };
        Ok(json!({ "name": archive_name, "items": items }).to_string())
    })
}

/// Rejects app passwords: these operations are for browser sessions only.
fn browser_user(tx: &ReducerContext, session_id: &str) -> Res<Account> {
    service(tx)?;
    let user = from_session(tx, session_id)?;
    if tx
        .db
        .app_passwords()
        .session_id()
        .find(session_id.to_owned())
        .is_some()
    {
        return fail("forbidden");
    }
    Ok(user)
}

/// Bounded browsing for the shared file and folder picker (`file-picker.ts`).
#[spacetimedb::procedure]
pub fn service_file_picker(
    ctx: &mut ProcedureContext,
    sessionId: String,
    parentId: String,
    cursor: String,
    kind: String,
) -> String {
    let (session_id, parent_id) = (sessionId, parentId);
    run(ctx, |tx| {
        let user = browser_user(tx, &session_id)?;
        let can_read =
            |row: &FileEntry| access(tx, row, &user.id, Unlock::Session(&session_id)).is_some();
        if !["file", "folder"].contains(&kind.as_str())
            || cursor.len() > 2048
            || !parent_id.is_empty() && opaque_id(&parent_id).is_err()
        {
            return fail("invalidInput");
        }
        let parent = if parent_id.is_empty() {
            None
        } else {
            tx.db.file_entries().id().find(parent_id.clone())
        };
        if !parent_id.is_empty()
            && !parent
                .as_ref()
                .is_some_and(|p| p.kind == "folder" && can_read(p))
        {
            return fail("notFound");
        }
        let prefix = format!(
            "{}/{parent_id}/",
            parent
                .as_ref()
                .map(|p| p.owner_id.clone())
                .unwrap_or_else(|| user.id.clone())
        );
        if !cursor.is_empty() && !cursor.starts_with(&prefix) {
            return fail("invalidInput");
        }
        let (lower, upper) = window_of(&prefix, (!cursor.is_empty()).then_some(cursor.as_str()));
        let unlocked_session = crate::files::unlocked(tx, &user.id, Unlock::Session(&session_id));
        let (mut items, mut scanned, mut next_cursor) = (Vec::new(), 0, None);
        for row in tx
            .db
            .file_entries()
            .list_key()
            .filter(range(&lower, &upper))
        {
            if (row.kind == "folder" || kind == "file")
                && !row.trashed
                && !(is_locked_root(&row) && (row.owner_id != user.id || !unlocked_session))
            {
                items.push(json!({ "id": row.id, "name": row.name, "kind": row.kind }));
            }
            scanned += 1;
            if scanned >= 200 {
                next_cursor = Some(row.list_key);
                break;
            }
        }
        let mut ancestors = Vec::new();
        let mut id = parent
            .as_ref()
            .map(|p| p.parent_id.clone())
            .unwrap_or_default();
        for _ in 0..128 {
            if id.is_empty() {
                break;
            }
            let Some(row) = tx
                .db
                .file_entries()
                .id()
                .find(id.clone())
                .filter(|r| can_read(r))
            else {
                break;
            };
            ancestors.insert(0, json!({ "id": row.id, "name": row.name }));
            id = row.parent_id;
        }
        let folder = parent.map(
            |p| json!({ "id": p.id, "name": p.name, "kind": "folder", "parentId": p.parent_id }),
        );
        Ok(json!({ "folder": folder, "ancestors": ancestors, "items": items, "nextCursor": next_cursor }).to_string())
    })
}

/// The account's Locked folder, created on first use outside the folder tree.
fn locked_folder_for(tx: &ReducerContext, user_id: &str) -> String {
    if let Some(existing) = find_key(tx, &format!("{user_id}/locked")) {
        return existing.id;
    }
    let id = unused_uuid(tx);
    tx.db.file_entries().insert(FileEntry {
        id: id.clone(),
        owner_id: user_id.into(),
        parent_id: String::new(),
        name: LOCKED_FOLDER_NAME.into(),
        kind: "folder".into(),
        blob_id: String::new(),
        size: 0.0,
        media_type: crate::files::LOCKED_FOLDER_TYPE.into(),
        revision: 1,
        modified_at: now(tx),
        trashed: false,
        favorite: false,
        list_key: format!("{user_id}/locked"),
    });
    id
}

#[spacetimedb::reducer]
pub fn expire_file_unlock(ctx: &ReducerContext, expiry: FileUnlockExpiry) -> Res<()> {
    if !ctx.sender_auth().is_internal() {
        return fail("forbidden");
    }
    if let Some(row) = ctx.db.file_unlocks().session_id().find(expiry.session_id)
        && row.expires_at <= now(ctx)
    {
        ctx.db.file_unlocks().session_id().delete(row.session_id);
    }
    Ok(())
}

/// Locked folder state for a browser session. The runtime verifies the password and passes
/// the verifier it checked, so a password changed meanwhile is rejected.
#[spacetimedb::procedure]
pub fn service_locked_folder(
    ctx: &mut ProcedureContext,
    sessionId: String,
    operation: String,
    verifier: String,
) -> String {
    let session_id = sessionId;
    run(ctx, |tx| {
        let user = browser_user(tx, &session_id)?;
        let current = tx.db.file_unlocks().session_id().find(session_id.clone());
        match operation.as_str() {
            "unlock" => {
                if verifier.is_empty() || user.verifier != verifier {
                    return fail("conflict");
                }
                locked_folder_for(tx, &user.id);
                let row = FileUnlock {
                    session_id: session_id.clone(),
                    user_id: user.id.clone(),
                    expires_at: now(tx) + LOCKED_UNLOCK_MINUTES * 60_000.0,
                };
                if current.is_some() {
                    tx.db.file_unlocks().session_id().update(row);
                } else {
                    tx.db.file_unlocks().insert(row);
                }
                let at = tx.timestamp
                    + TimeDuration::from_micros((LOCKED_UNLOCK_MINUTES * 60_000_000.0) as i64);
                tx.db.file_unlock_expiry().insert(FileUnlockExpiry {
                    scheduled_id: 0,
                    scheduled_at: ScheduleAt::Time(at),
                    session_id: session_id.clone(),
                });
            }
            "lock" => {
                if current.is_some() {
                    tx.db.file_unlocks().session_id().delete(session_id.clone());
                }
            }
            "state" => {}
            _ => return fail("invalidInput"),
        }
        let row = tx.db.file_unlocks().session_id().find(session_id.clone());
        let folder_id = find_key(tx, &format!("{}/locked", user.id))
            .map(|e| e.id)
            .unwrap_or_default();
        let until = row
            .filter(|r| r.user_id == user.id && r.expires_at > now(tx))
            .map(|r| r.expires_at)
            .unwrap_or(0.0);
        Ok(json!({ "folderId": folder_id, "unlockedUntil": until }).to_string())
    })
}

/// The instance logo; administrators change it with `value` at `revision`.
#[spacetimedb::procedure]
pub fn service_appearance(
    ctx: &mut ProcedureContext,
    sessionId: String,
    revision: u32,
    value: String,
) -> String {
    let session_id = sessionId;
    run(ctx, |tx| {
        service(tx)?;
        let key = "instance:appearance".to_owned();
        let old = tx.db.pim_preferences().user_id().find(key.clone());
        if !value.is_empty() {
            let user = from_session(tx, &session_id)?;
            if !user.administrator
                || tx
                    .db
                    .app_passwords()
                    .session_id()
                    .find(session_id.clone())
                    .is_some()
            {
                return fail("forbidden");
            }
            if old.as_ref().map(|o| o.revision).unwrap_or(0) != revision {
                return fail("conflict");
            }
            let parsed: serde_json::Value =
                serde_json::from_str(&value).map_err(|_| "invalidInput")?;
            let (logo, media) = (
                parsed["logo"].as_str().unwrap_or_default(),
                parsed["mediaType"].as_str().unwrap_or("?"),
            );
            if logo.len() > 350_000 || !["", "image/png", "image/webp"].contains(&media) {
                return fail("invalidInput");
            }
            let row = PimPreference {
                user_id: key.clone(),
                revision: revision + 1,
                value: json!({ "logo": logo, "mediaType": media }).to_string(),
            };
            if old.is_some() {
                tx.db.pim_preferences().user_id().update(row);
            } else {
                tx.db.pim_preferences().insert(row);
            }
        }
        let row = tx.db.pim_preferences().user_id().find(key.clone());
        Ok(match row {
            Some(r) => json!({ "userId": r.user_id, "revision": r.revision, "value": r.value }),
            None => json!({ "userId": key, "revision": 0, "value": "{\"logo\":\"\",\"mediaType\":\"\"}" }),
        }
        .to_string())
    })
}

/// The file behind a public link's digest, while the link and its owner are valid.
#[spacetimedb::procedure]
pub fn service_public_download(ctx: &mut ProcedureContext, digest: String) -> String {
    run(ctx, |tx| {
        service(tx)?;
        let share = tx
            .db
            .public_shares()
            .digest()
            .find(digest.clone())
            .filter(|s| s.expires_at > now(tx))
            .ok_or("notFound")?;
        let entry = tx
            .db
            .file_entries()
            .id()
            .find(share.file_id)
            .ok_or("notFound")?;
        let owner_enabled = tx
            .db
            .accounts()
            .id()
            .find(entry.owner_id.clone())
            .is_some_and(|a| a.enabled);
        if access(tx, &entry, &entry.owner_id, Unlock::Nobody).is_none() || !owner_enabled {
            return fail("notFound");
        }
        let mut value = entry_json(&entry);
        value["locked"] = json!(false);
        Ok(value.to_string())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::{service_create_account, service_create_session};
    use crate::tests::{setup, tx};
    use spacetimedb::test_utils::{TestAuth, TestContext};

    const OWNER: &str = "11111111-1111-4111-8111-111111111111";
    const OTHER: &str = "33333333-3333-4333-8333-333333333333";
    const SESSION: &str = "22222222-2222-4222-8222-222222222222";

    fn id(n: usize) -> String {
        format!("aaaaaaaa-aaaa-4aaa-8aaa-{n:012}")
    }

    fn auth() -> TestAuth {
        TestAuth::Authenticated {
            jwt_payload: "{}".into(),
            connection_id: spacetimedb::ConnectionId::ZERO,
            sender: spacetimedb::Identity::from_byte_array([7; 32]),
        }
    }

    /// Two accounts; `auth` is a browser tab of the first.
    fn accounts() -> TestContext {
        let test = setup();
        tx(&test, |ctx| {
            for (id, name) in [(OWNER, "amina"), (OTHER, "bilal")] {
                service_create_account(
                    ctx,
                    id.into(),
                    name.into(),
                    name.into(),
                    "verifier".into(),
                    id == OWNER,
                )?;
            }
            service_create_session(
                ctx,
                SESSION.into(),
                OWNER.into(),
                "digest".into(),
                "csrf".into(),
                now(ctx) + 3_600_000.0,
                "verifier".into(),
            )?;
            ctx.db.principals().insert(PrincipalRow {
                identity: spacetimedb::Identity::from_byte_array([7; 32]),
                session_id: SESSION.into(),
            });
            Ok(())
        })
        .unwrap();
        test
    }

    fn row(n: usize, parent: &str, name: &str, kind: &str, size: f64) -> FileEntry {
        FileEntry {
            id: id(n),
            owner_id: OWNER.into(),
            parent_id: parent.into(),
            name: name.into(),
            kind: kind.into(),
            blob_id: String::new(),
            size,
            media_type: "text/plain".into(),
            revision: 1,
            modified_at: 0.0,
            trashed: false,
            favorite: false,
            list_key: crate::files::key(OWNER, parent, name),
        }
    }

    fn overview(test: &TestContext) -> serde_json::Value {
        let mut ctx = test.procedure_context(auth());
        serde_json::from_str(&files_overview(&mut ctx)).unwrap()
    }

    fn page(test: &TestContext, section: &str, cursor: &str) -> Vec<FileEntry> {
        test.with_reducer_tx(auth(), |ctx| {
            browse(
                ctx,
                String::new(),
                section.into(),
                String::new(),
                cursor.into(),
            )
        })
        .unwrap();
        my_files(&test.view_context(auth()))
    }

    #[test]
    fn trashed_folders_take_their_contents_out_of_the_counts() {
        let test = accounts();
        tx(&test, |ctx| {
            let files = ctx.db.file_entries();
            files.insert(row(1, "", "Work", "folder", 0.0));
            files.insert(row(2, &id(1), "Deep", "folder", 0.0));
            files.insert(FileEntry {
                favorite: true,
                ..row(3, &id(2), "a.txt", "file", 4096.0)
            });
            files.insert(row(4, "", "b.txt", "file", 10.0));
            for (n, file) in [(50, 3), (51, 4)] {
                ctx.db.grants().insert(GrantRow {
                    id: id(n),
                    file_id: id(file),
                    user_id: OTHER.into(),
                    role: "read".into(),
                    list_key: String::new(),
                });
            }
            for (n, expires_at) in [(60, now(ctx) + 1000.0), (61, now(ctx) - 1000.0)] {
                ctx.db.public_shares().insert(PublicShare {
                    id: id(n),
                    file_id: id(if n == 60 { 3 } else { 4 }),
                    digest: format!("digest-{n}"),
                    expires_at,
                });
            }
            Ok(())
        })
        .unwrap();
        let before = overview(&test);
        assert_eq!(
            before["counts"],
            json!({ "favorites": 1, "sharedWithYou": 0, "sharedByYou": 2, "publicLinks": 1, "trash": 0 })
        );
        assert_eq!(
            before["storage"],
            json!({ "activeBytes": 4106.0, "trashBytes": 0.0 })
        );
        assert_eq!(before["rootFolders"][0]["itemCount"], 1);

        // The nested folder is trashed first, then the one around it.
        test.with_reducer_tx(auth(), |ctx| {
            crate::files::trash_entry(ctx, id(2), 1)?;
            let revision = ctx.db.file_entries().id().find(id(1)).unwrap().revision;
            crate::files::trash_entry(ctx, id(1), revision)
        })
        .unwrap();
        let after = overview(&test);
        assert_eq!(
            after["counts"],
            json!({ "favorites": 0, "sharedWithYou": 0, "sharedByYou": 1, "publicLinks": 0, "trash": 2 })
        );
        assert_eq!(
            after["storage"],
            json!({ "activeBytes": 10.0, "trashBytes": 4096.0 })
        );
        assert_eq!(after["sharedIds"], json!([id(4)]));
        assert_eq!(after["rootFolders"], json!([]));
        assert_eq!(
            after["trashParents"][id(2)],
            "All files",
            "a trashed parent is not where it returns to"
        );
        let mut items: Vec<(String, u32, u32)> =
            serde_json::from_value(after["trashItems"].clone()).unwrap();
        items.sort_by_key(|i| i.2);
        assert_eq!(
            items.iter().map(|i| (i.0.clone(), i.2)).collect::<Vec<_>>(),
            [(id(1), 0), (id(2), 1)]
        );
        // In that order every confirmed revision still holds.
        for (item, revision, _) in items {
            test.with_reducer_tx(auth(), |ctx| {
                crate::files::delete_entry(ctx, item.clone(), revision)
            })
            .unwrap();
        }
        assert_eq!(overview(&test)["counts"]["trash"], 0);
    }

    #[test]
    fn the_locked_folder_stays_out_of_the_counts() {
        let test = accounts();
        tx(&test, |ctx| {
            let locked = locked_folder_for(ctx, OWNER);
            let files = ctx.db.file_entries();
            files.insert(row(1, &locked, "Private", "folder", 0.0));
            files.insert(FileEntry {
                favorite: true,
                ..row(2, &id(1), "secret.txt", "file", 7.0)
            });
            Ok(())
        })
        .unwrap();
        let found = overview(&test);
        assert_eq!(found["counts"]["favorites"], 0);
        assert_eq!(found["storage"]["activeBytes"], 0.0);
        assert_eq!(found["rootFolders"], json!([]));
        assert_eq!(found["folderCounts"], json!({}));
    }

    #[test]
    fn shared_and_linked_pages_follow_one_order() {
        let test = accounts();
        tx(&test, |ctx| {
            // Two folders hold the same names, so only the ID separates the pairs.
            for (n, name) in [(1, "One"), (2, "Two")] {
                ctx.db
                    .file_entries()
                    .insert(row(n, "", name, "folder", 0.0));
            }
            for n in 0..205 {
                let mut entry = row(
                    1000 + n,
                    &id(1 + n % 2),
                    &format!("Item {:03}", n / 2),
                    "file",
                    1.0,
                );
                // Newest first is the opposite order.
                entry.modified_at = n as f64;
                ctx.db.grants().insert(GrantRow {
                    id: id(5000 + n),
                    file_id: entry.id.clone(),
                    user_id: OTHER.into(),
                    role: "read".into(),
                    list_key: String::new(),
                });
                ctx.db.public_shares().insert(PublicShare {
                    id: id(6000 + n),
                    file_id: entry.id.clone(),
                    digest: format!("digest-{n}"),
                    expires_at: now(ctx) + 1000.0,
                });
                ctx.db.file_entries().insert(entry);
            }
            Ok(())
        })
        .unwrap();
        for section in ["shared_by_me", "public_links"] {
            let first = page(&test, section, "");
            assert_eq!(first.len(), 201, "{section}: one more than a page");
            assert!(first.is_sorted_by(|a, b| a.list_key < b.list_key));
            let second = page(&test, section, &first[199].list_key);
            assert_eq!(second.len(), 5, "{section}: the rest");
            let ids: std::collections::HashSet<_> = first[..200]
                .iter()
                .chain(&second)
                .map(|e| e.id.clone())
                .collect();
            assert_eq!(ids.len(), 205, "{section}: every item once");
        }
    }

    #[test]
    fn emptying_the_trash_leaves_nothing() {
        let test = accounts();
        tx(&test, |ctx| {
            for n in 0..501 {
                let name = format!("Item {n}");
                ctx.db.file_entries().insert(FileEntry {
                    trashed: true,
                    list_key: format!("{OWNER}/trash/{}/{}", name.to_lowercase(), id(n)),
                    ..row(n, "", &name, "folder", 0.0)
                });
            }
            Ok(())
        })
        .unwrap();
        assert_eq!(
            overview(&test)["trashItems"].as_array().map(Vec::len),
            Some(501)
        );
        test.with_reducer_tx(auth(), crate::files::empty_trash)
            .unwrap();
        assert_eq!(overview(&test)["counts"]["trash"], 0);
    }
}
