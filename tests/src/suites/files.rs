//! Files on real storage (`files.integration.test.ts`): immutable uploads, ranges, revisions,
//! versions, copies, cycles, trash and restore; isolation between people, grants, live
//! revocation and public links; storage limits; emptying the trash and what the overview counts;
//! in the browser, where queued uploads go and what emptying Deleted files covers.

use dar_acceptance::prelude::*;
use dar_acceptance::session::Upload;
use futures_util::future::join_all;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::Semaphore;

pub const SUITE: Suite = Suite {
    name: "files",
    cases: &[
        case!(immutable_upload_and_trash, 40),
        case!(isolation_grants_and_public_links, 40),
        case!(storage_limits, 40),
        case!(empty_trash_and_overview, 90),
        case!(queued_uploads_keep_their_folder, 90),
        case!(empty_trash_covers_what_was_confirmed, 90),
    ],
};

async fn status(session: &Session, url: &str) -> Result<u16> {
    Ok(session.get(url).await?.status)
}

async fn text(session: &Session, url: &str) -> Result<String> {
    Ok(session.get(url).await?.text())
}

pub async fn immutable_upload_and_trash(t: &Ctx) -> Result<()> {
    let base = t.fixture().await?.base.clone();
    let session = login(&base).await?;
    let db = session.connect().await?;
    let name = format!("proof-{}.txt", uuid());
    let first = upload(&session, &name, "hello 🌍 from immutable storage").await?;
    let content_url = format!("/api/v1/files/{}/content", first.file_id);
    let content = session.get(&content_url).await?;
    assert_eq!(content.text(), "hello 🌍 from immutable storage");
    assert!(
        content
            .header("content-disposition")
            .unwrap_or_default()
            .contains("attachment")
    );
    let partial = Reply::from(
        session
            .request("GET", &content_url)
            .header("range", "bytes=0-4")
            .send()
            .await?,
    )
    .await?;
    assert_eq!(partial.status, 206);
    assert_eq!(partial.text(), "hello");
    let head = Reply::from(session.request("HEAD", &content_url).send().await?).await?;
    assert_eq!(
        head.header("content-length"),
        Some("hello 🌍 from immutable storage".len().to_string().as_str())
    );
    let revision = || {
        db.db
            .my_files()
            .iter()
            .find(|row| row.id == first.file_id)
            .map(|row| row.revision)
    };
    assert_eq!(revision(), Some(1));
    reducer(|done| {
        db.reducers
            .rename_entry_then(first.file_id.clone(), format!("renamed-{name}"), 1, done)
    })
    .await?;
    assert!(
        reducer(|done| db.reducers.rename_entry_then(
            first.file_id.clone(),
            "stale".into(),
            1,
            done
        ))
        .await
        .is_err()
    );
    let second = upload_with(
        &session,
        &name,
        "replacement",
        Upload {
            file_id: Some(&first.file_id),
            expected_revision: Some(2),
            ..Upload::default()
        },
    )
    .await?;
    assert_eq!(text(&session, &content_url).await?, "replacement");
    reducer(|done| {
        db.reducers
            .restore_version_then(first.file_id.clone(), first.id.clone(), 3, done)
    })
    .await?;
    assert_eq!(
        text(&session, &content_url).await?,
        "hello 🌍 from immutable storage"
    );
    assert_eq!(
        text(&session, &format!("{content_url}?version={}", second.id)).await?,
        "replacement"
    );
    let folder_id = uuid();
    reducer(|done| {
        db.reducers.create_folder_then(
            folder_id.clone(),
            String::new(),
            format!("folder-{}", uuid()),
            done,
        )
    })
    .await?;
    assert!(
        reducer(|done| db.reducers.move_entry_then(
            folder_id.clone(),
            folder_id.clone(),
            1,
            None,
            done
        ))
        .await
        .is_err()
    );
    reducer(|done| {
        db.reducers.copy_entry_then(
            first.file_id.clone(),
            uuid(),
            folder_id.clone(),
            format!("copy-{name}"),
            4,
            done,
        )
    })
    .await?;
    reducer(|done| db.reducers.trash_entry_then(first.file_id.clone(), 4, done)).await?;
    assert_eq!(status(&session, &content_url).await?, 404);
    reducer(|done| {
        db.reducers.browse_then(
            String::new(),
            "trash".into(),
            String::new(),
            String::new(),
            done,
        )
    })
    .await?;
    assert_eq!(
        db.db
            .my_files()
            .iter()
            .find(|row| row.id == first.file_id)
            .map(|row| row.trashed),
        Some(true)
    );
    reducer(|done| {
        db.reducers
            .restore_entry_then(first.file_id.clone(), 5, done)
    })
    .await?;
    assert_eq!(
        text(&session, &content_url).await?,
        "hello 🌍 from immutable storage"
    );
    reducer(|done| db.reducers.trash_entry_then(first.file_id.clone(), 6, done)).await?;
    reducer(|done| {
        db.reducers
            .delete_entry_then(first.file_id.clone(), 7, done)
    })
    .await?;
    assert_eq!(status(&session, &content_url).await?, 404);
    let empty = upload(&session, &format!("empty-{}.txt", uuid()), "").await?;
    assert_eq!(
        session
            .get(&format!("/api/v1/files/{}/content", empty.file_id))
            .await?
            .header("content-length"),
        Some("0")
    );
    let unicode = upload(
        &session,
        &format!("🌿 café-{}.txt", uuid()),
        "Unicode filenames stay visible.",
    )
    .await?;
    reducer(|done| {
        db.reducers.browse_then(
            String::new(),
            "files".into(),
            "🌿".into(),
            String::new(),
            done,
        )
    })
    .await?;
    assert!(db.db.my_files().iter().any(|row| row.id == unicode.file_id));
    Ok(())
}

pub async fn isolation_grants_and_public_links(t: &Ctx) -> Result<()> {
    let base = t.fixture().await?.base.clone();
    let owner = login(&base).await?;
    let db = owner.connect().await?;
    let username = format!("user-{}", &uuid()[..8]);
    owner.post("/api/v1/auth/users", &json!({"username": username, "displayName": "Sharing recipient", "password": "a separate recipient password"})).await?.expect(201)?;
    let session = login_as(&base, &username, "a separate recipient password").await?;
    let recipient = session.connect().await?;
    let file = upload(
        &owner,
        &format!("sharing-{}.txt", uuid()),
        "private content",
    )
    .await?;
    let url = format!("/api/v1/files/{}/content", file.file_id);
    assert_eq!(status(&session, &url).await?, 404);
    let grant_id = uuid();
    reducer(|done| {
        db.reducers.grant_access_then(
            grant_id.clone(),
            file.file_id.clone(),
            username.clone(),
            "read".into(),
            1,
            done,
        )
    })
    .await?;
    reducer(|done| {
        recipient.reducers.browse_then(
            String::new(),
            "shared".into(),
            String::new(),
            String::new(),
            done,
        )
    })
    .await?;
    assert!(
        recipient
            .db
            .my_files()
            .iter()
            .any(|row| row.id == file.file_id)
    );
    assert_eq!(text(&session, &url).await?, "private content");
    assert!(
        reducer(|done| recipient.reducers.rename_entry_then(
            file.file_id.clone(),
            "not permitted".into(),
            2,
            done
        ))
        .await
        .is_err()
    );
    let (removed, gone) = tokio::sync::oneshot::channel();
    let removed = std::sync::Mutex::new(Some(removed));
    let watched = file.file_id.clone();
    recipient.db.my_files().on_delete(move |_, row| {
        if row.id == watched
            && let Some(sender) = removed.lock().unwrap().take()
        {
            let _ = sender.send(());
        }
    });
    reducer(|done| db.reducers.revoke_grant_then(grant_id.clone(), done)).await?;
    tokio::time::timeout(Duration::from_secs(10), gone)
        .await
        .context("the revoked file was not removed live")?
        .ok();
    let denied = procedure(|done| {
        recipient
            .procedures
            .file_details_then(file.file_id.clone(), done)
    })
    .await;
    assert!(
        denied
            .err()
            .is_some_and(|e| e.to_string().ends_with(": notFound"))
    );
    assert_eq!(status(&session, &url).await?, 404);
    let (secret, digest) = support::create_opaque_token();
    let share_id = uuid();
    let expires = (std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis()
        + 60_000) as f64;
    reducer(|done| {
        db.reducers.create_public_share_then(
            share_id.clone(),
            file.file_id.clone(),
            digest.clone(),
            expires,
            2,
            done,
        )
    })
    .await?;
    let public_url = format!("{base}/public/files/{secret}");
    assert_eq!(
        session::client()
            .get(&public_url)
            .send()
            .await?
            .text()
            .await?,
        "private content"
    );
    reducer(|done| db.reducers.revoke_public_share_then(share_id.clone(), done)).await?;
    assert_eq!(
        session::client()
            .get(&public_url)
            .send()
            .await?
            .status()
            .as_u16(),
        404
    );
    for parent_id in [String::new(), uuid()] {
        if !parent_id.is_empty() {
            reducer(|done| {
                db.reducers.create_folder_then(
                    parent_id.clone(),
                    String::new(),
                    format!("private-parent-{}", uuid()),
                    done,
                )
            })
            .await?;
        }
        let direct = upload_with(
            &owner,
            &format!("write-{}.txt", uuid()),
            "original",
            Upload {
                parent_id: &parent_id,
                ..Upload::default()
            },
        )
        .await?;
        let grant = uuid();
        reducer(|done| {
            db.reducers.grant_access_then(
                grant.clone(),
                direct.file_id.clone(),
                username.clone(),
                "write".into(),
                1,
                done,
            )
        })
        .await?;
        upload_with(
            &session,
            "ignored.txt",
            "edited",
            Upload {
                parent_id: &parent_id,
                file_id: Some(&direct.file_id),
                expected_revision: Some(2),
                ..Upload::default()
            },
        )
        .await?;
        assert_eq!(
            text(&owner, &format!("/api/v1/files/{}/content", direct.file_id)).await?,
            "edited"
        );
        let reservation = session.post("/api/v1/files/uploads", &json!({"fileId": direct.file_id, "expectedRevision": 3, "parentId": parent_id, "name": "ignored.txt", "size": 6, "mediaType": "text/plain"})).await?.expect(201)?;
        let pending = reservation.json()?["id"]
            .as_str()
            .unwrap_or_default()
            .to_owned();
        reducer(|done| db.reducers.revoke_grant_then(grant.clone(), done)).await?;
        let put = Reply::from(
            session
                .request("PUT", &format!("/api/v1/files/uploads/{pending}"))
                .body("denied")
                .send()
                .await?,
        )
        .await?;
        assert_eq!(put.status, 403);
        assert!(
            upload_with(
                &session,
                "ignored.txt",
                "denied",
                Upload {
                    parent_id: &parent_id,
                    file_id: Some(&direct.file_id),
                    expected_revision: Some(3),
                    ..Upload::default()
                }
            )
            .await
            .is_err()
        );
    }
    let forged = session::client()
        .post(format!("{base}/api/v1/files/uploads"))
        .header("cookie", &owner.cookie)
        .header("origin", "https://attacker.example")
        .header("content-type", "application/json")
        .body("{}")
        .send()
        .await?;
    assert_eq!(forged.status().as_u16(), 403);
    Ok(())
}

pub async fn storage_limits(t: &Ctx) -> Result<()> {
    let base = t.fixture().await?.base.clone();
    let admin = IdentityAdmin::new(&base).await?;
    let users = admin.get("/users").await?;
    let id = users["items"]
        .as_array()
        .and_then(|items| items.iter().find(|u| u["userName"] == "admin"))
        .and_then(|u| u["id"].as_str())
        .context("admin user")?
        .to_owned();
    let path = format!("/users/{id}/storage");
    let meter = || async {
        let storage = admin.get("/storage").await?;
        storage["items"]
            .as_array()
            .and_then(|items| {
                items
                    .iter()
                    .find(|row| row["userId"] == id.as_str())
                    .cloned()
            })
            .context("storage row")
    };
    let reserve = |size: u64| {
        let body = json!({"name": format!("quota-{}.txt", uuid()), "size": size, "mediaType": "text/plain", "parentId": ""});
        let session = admin.session.clone();
        async move { session.post("/api/v1/files/uploads", &body).await }
    };
    assert_eq!(meter().await?["quota"], 0);
    assert_eq!(
        admin
            .api(&path, "PUT", Some(&json!({"quota": 1024})))
            .await?
            .status,
        403
    );
    assert_eq!(
        admin
            .write(&path, "PUT", Some(&json!({"quota": -1})), None)
            .await?
            .status,
        400
    );
    let used = meter().await?["used"].as_u64().unwrap_or_default();
    admin
        .write(&path, "PUT", Some(&json!({"quota": used + 10})), None)
        .await?
        .expect(200)?;
    assert_eq!(meter().await?["quota"], used + 10);
    assert_eq!(reserve(100).await?.status, 507);
    assert_eq!(
        admin
            .write(&path, "PUT", Some(&json!({"quota": null})), None)
            .await?
            .status,
        200
    );
    assert_eq!(meter().await?["quota"], 0);
    upload(
        &admin.session,
        &format!("unlimited-{}.txt", uuid()),
        "x".repeat(100),
    )
    .await?;
    Ok(())
}

const PERSON_PASSWORD: &str = "a separate person password";

/// A new person, so what others keep in their trash does not count.
async fn person(base: &str) -> Result<(String, Session)> {
    let username = format!("files-{}", &uuid()[..8]);
    login(base)
        .await?
        .post(
            "/api/v1/auth/users",
            &json!({"username": username, "displayName": "Files person", "password": PERSON_PASSWORD}),
        )
        .await?
        .expect(201)?;
    let session = login_as(base, &username, PERSON_PASSWORD).await?;
    Ok((username, session))
}

async fn folder(db: &Live, parent: &str, name: &str) -> Result<String> {
    let id = uuid();
    reducer(|done| {
        db.reducers
            .create_folder_then(id.clone(), parent.into(), name.into(), done)
    })
    .await?;
    Ok(id)
}

/// Moves an entry to the trash at its current revision.
async fn trash(db: &Live, id: &str) -> Result<()> {
    let details = procedure(|done| db.procedures.file_details_then(id.into(), done)).await?;
    let revision = details["entry"]["revision"].as_u64().context("revision")? as u32;
    reducer(|done| db.reducers.trash_entry_then(id.into(), revision, done)).await
}

async fn trash_folders(db: &Live, count: usize) -> Result<()> {
    for batch in (0..count).collect::<Vec<_>>().chunks(25) {
        join_all(batch.iter().map(|n| async move {
            let id = folder(db, "", &format!("Trashed {n:03}")).await?;
            trash(db, &id).await
        }))
        .await
        .into_iter()
        .collect::<Result<Vec<_>>>()?;
    }
    Ok(())
}

async fn overview(db: &Live) -> Result<Value> {
    procedure(|done| db.procedures.files_overview_then(done)).await
}

pub async fn empty_trash_and_overview(t: &Ctx) -> Result<()> {
    let base = t.fixture().await?.base.clone();
    let (_, session) = person(&base).await?;
    let db = session.connect().await?;
    let outer = folder(&db, "", "Outer").await?;
    let inner = folder(&db, &outer, "Inner").await?;
    let file = upload_with(
        &session,
        "nested.bin",
        vec![7u8; 4096],
        Upload {
            parent_id: &inner,
            ..Upload::default()
        },
    )
    .await?
    .file_id;
    reducer(|done| db.reducers.favorite_entry_then(file.clone(), true, 1, done)).await?;
    let before = overview(&db).await?;
    assert_eq!(before["counts"]["favorites"], 1);
    assert_eq!(before["storage"]["activeBytes"].as_f64(), Some(4096.0));

    trash(&db, &outer).await?;
    let trashed = overview(&db).await?;
    assert_eq!(trashed["counts"]["favorites"], 0);
    assert_eq!(trashed["counts"]["trash"], 1);
    assert_eq!(trashed["storage"]["activeBytes"].as_f64(), Some(0.0));
    assert_eq!(trashed["storage"]["trashBytes"].as_f64(), Some(4096.0));
    let revision = trashed["trashItems"][0][1].as_u64().context("revision")? as u32;
    reducer(|done| {
        db.reducers
            .restore_entry_then(outer.clone(), revision, done)
    })
    .await?;
    let restored = overview(&db).await?;
    assert_eq!(restored["counts"], before["counts"]);
    assert_eq!(restored["storage"], before["storage"]);

    trash_folders(&db, 501).await?;
    assert_eq!(overview(&db).await?["counts"]["trash"], 501);
    reducer(|done| db.reducers.empty_trash_then(done)).await?;
    let emptied = overview(&db).await?;
    assert_eq!(emptied["counts"]["trash"], 0);
    assert_eq!(emptied["counts"]["favorites"], 1, "active files stay");
    Ok(())
}

/// Five files are chosen in All files; the person opens another folder while the first four
/// wait. All five land where they were chosen.
pub async fn queued_uploads_keep_their_folder(t: &Ctx) -> Result<()> {
    let base = t.fixture().await?.base.clone();
    let (username, session) = person(&base).await?;
    let db = session.connect().await?;
    let other = folder(&db, "", "Other").await?;
    let context = Browser::shared()
        .await?
        .new_context(ContextOptions::sized(1440, 950))
        .await?;
    let page = context.new_page().await?;
    ui::sign_in(&page, &base, &username, PERSON_PASSWORD).await?;
    page.get_by_role("button", "Other").wait_for().await?;

    let (gate, held) = (Arc::new(Semaphore::new(0)), Arc::new(Semaphore::new(0)));
    let (route_gate, route_held) = (gate.clone(), held.clone());
    page.route("**/api/v1/files/uploads", Some(4), move |route| {
        let (gate, held) = (route_gate.clone(), route_held.clone());
        async move {
            held.add_permits(1);
            gate.acquire().await?.forget();
            route.continue_().await
        }
    })
    .await?;
    page.get_by_label("Choose files to upload")
        .set_input_files(
            (1..=5)
                .map(|n| FilePayload::new(&format!("Queued {n}.txt"), "text/plain", format!("{n}")))
                .collect(),
        )
        .await?;
    tokio::time::timeout(Duration::from_secs(20), held.acquire_many(4))
        .await
        .context("four reservations were not sent")??
        .forget();
    page.get_by_role("button", "Other").click().await?;
    page.get_by_role("heading", "Other").wait_for().await?;
    gate.add_permits(4);

    let names = |parent: String| {
        let session = &session;
        async move {
            let found = session
                .get_json(&format!("/api/v1/files/picker?parentId={parent}&kind=file"))
                .await?;
            Ok::<_, Error>(
                found["items"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|i| i["name"].as_str())
                    .filter(|n| n.starts_with("Queued"))
                    .count(),
            )
        }
    };
    eventually(Duration::from_secs(20), "all five in All files", || async {
        Ok((names(String::new()).await? == 5).then_some(()))
    })
    .await?;
    assert_eq!(names(other).await?, 0);
    assert_eq!(
        page.get_by_role("region", "Uploads")
            .get_by_text("To All files")
            .count()
            .await?,
        5,
        "each transfer names its destination"
    );
    page.screenshot(t.screenshot("files-upload-destination.png"), true)
        .await?;
    context.close().await?;
    Ok(())
}

/// The confirmation covers the items in the trash when it opened, over more than one listing
/// page and folders trashed inside each other; an item trashed after that stays.
pub async fn empty_trash_covers_what_was_confirmed(t: &Ctx) -> Result<()> {
    let base = t.fixture().await?.base.clone();
    let (username, session) = person(&base).await?;
    let db = session.connect().await?;
    let outer = folder(&db, "", "Outer").await?;
    let inner = folder(&db, &outer, "Inner").await?;
    trash(&db, &inner).await?;
    trash(&db, &outer).await?;
    trash_folders(&db, 210).await?;
    let late = folder(&db, "", "Trashed later").await?;

    let context = Browser::shared()
        .await?
        .new_context(ContextOptions::sized(1440, 950))
        .await?;
    let page = context.new_page().await?;
    ui::sign_in(&page, &base, &username, PERSON_PASSWORD).await?;
    page.get_by_role("button", "Deleted files").click().await?;
    page.get_by_role("button", "Empty deleted files")
        .click()
        .await?;
    let dialog = page.get_by_role("dialog", "Empty deleted files?");
    dialog
        .get_by_text(contains("This permanently removes 212 items"))
        .wait_for()
        .await?;
    trash(&db, &late).await?;
    dialog
        .get_by_role("button", "Empty deleted files")
        .click()
        .await?;
    // 212 of them take a while when other suites run too.
    page.get_by_text("Deleted files emptied.")
        .timeout(std::time::Duration::from_secs(120))
        .wait_for()
        .await?;
    page.get_by_role("button", "Trashed later")
        .wait_for()
        .await?;
    let left = overview(&db).await?;
    assert_eq!(left["counts"]["trash"], 1);
    assert_eq!(left["trashItems"][0][0], late.as_str());
    context.close().await?;
    Ok(())
}
