//! Installed apps (`apps.integration.test.ts`): user/app isolation, revision preconditions,
//! quotas, permissions, backup and restore of private app user data.

use super::photos_books_apps_support::create_user;
use dar_acceptance::prelude::*;

pub const SUITE: Suite = Suite {
    name: "apps",
    cases: &[
        case!(installed_apps_isolation_quotas_and_restore, 60),
        case!(file_workspaces, 100),
    ],
};

async fn file_workspaces(t: &Ctx) -> Result<()> {
    use dar_acceptance::browser::Cookie;
    use std::fs;

    let dir = t.temp("app-drafts")?;
    let mut packages = Vec::new();
    for name in ["editor", "viewer", "second"] {
        let package = dir.join(name);
        fs::create_dir(&package)?;
        fs::write(
            package.join("client.js"),
            "export function mount(){return ()=>{}}",
        )?;
        let permissions = if name == "viewer" {
            json!([])
        } else {
            json!(["files:workspace"])
        };
        fs::write(package.join("dar-app.json"), json!({
            "id":format!("org.test.{name}"), "name":name, "apiVersion":1, "version":"1.0.0",
            "license":"MIT", "client":"client.js", "styles":[], "files":["client.js"], "permissions":permissions
        }).to_string())?;
        packages.push(json!({"path":package}));
    }
    let registry = dir.join("apps.json");
    fs::write(&registry, json!(packages).to_string())?;
    let instance = Instance::isolated(
        &dir,
        "drafts",
        InstanceConfig {
            apps_file: Some(registry),
            ..Default::default()
        },
        true,
    )
    .await?;
    session::setup_admin(&instance.base).await?;
    let admin = login(&instance.base).await?;
    create_user(&admin, "writer", "Other writer", PASSWORD).await?;
    let other = login_as(&instance.base, "writer", PASSWORD).await?;
    let base = "/api/v1/apps/org.test.editor/workspaces";
    admin
        .get("/api/v1/apps/org.test.viewer/workspaces")
        .await?
        .expect(403)?;
    let file_id = session::upload(&admin, "Original.txt", "original")
        .await?
        .file_id;
    let source = format!("/api/v1/files/{file_id}/content");
    let checkout = json!({"fileId":file_id, "expectedRevision":1});
    other.post(base, &checkout).await?.expect(404)?;
    let first = admin.post(base, &checkout).await?.expect(200)?.json()?;
    let id = first["id"].as_str().context("workspace id")?;
    let at = |method: &str, path: &str, revision: u32| {
        admin
            .request(method, &format!("{base}/{id}{path}"))
            .header("if-match", format!("\"{revision}\""))
    };
    let read = || at("GET", "/content", 2).send();
    assert_eq!(
        at("GET", "/content", 1).send().await?.text().await?,
        "original"
    );
    at("PUT", "/content", 1)
        .body("my edit")
        .send()
        .await?
        .error_for_status()?;
    assert_eq!(
        at("PUT", "/content", 1)
            .body("stale")
            .send()
            .await?
            .status()
            .as_u16(),
        409
    );
    assert_eq!(admin.get(&source).await?.text(), "original");
    assert_eq!(other.get_json(base).await?["items"], json!([]));
    assert_eq!(
        admin
            .get_json("/api/v1/apps/org.test.second/workspaces")
            .await?["items"],
        json!([])
    );
    instance.kill_now().await?;
    instance.restart().await?;
    assert_eq!(admin.get_json(base).await?["items"][0]["revision"], 2);
    assert_eq!(read().await?.text().await?, "my edit");

    // A quota change after checkout must leave both versions intact.
    let identity = IdentityAdmin::new(&instance.base).await?;
    let me = admin.get_json("/api/v1/auth/session").await?["user"]["id"]
        .as_str()
        .context("admin ID")?
        .to_owned();
    let quota = format!("/users/{me}/storage");
    identity
        .write(&quota, "PUT", Some(&json!({"quota":8})), None)
        .await?
        .expect(200)?;
    assert_eq!(
        at("POST", "/publish", 2).send().await?.status().as_u16(),
        507
    );
    assert_eq!(admin.get(&source).await?.text(), "original");
    assert_eq!(read().await?.text().await?, "my edit");
    identity
        .write(&quota, "PUT", Some(&json!({"quota":null})), None)
        .await?
        .expect(200)?;

    // A second editor publishes via the actual browser bundle. The losing
    // draft must remain available for recovery after the Files conflict.
    let browser = Browser::shared().await?;
    let context = browser.new_context_sized(1000, 700).await?;
    let (name, value) = admin.cookie.split_once('=').context("cookie")?;
    context
        .add_cookies(vec![Cookie::for_url(name, value, &instance.base)])
        .await?;
    let page = context.new_page().await?;
    page.goto(&instance.base).await?;
    let result = page.evaluate_with(r#"async ({csrfToken, fileId}) => {
        const {fileWorkspaces} = await import('/sdk.js');
        const files = fileWorkspaces({id:'org.test.editor',session:{csrfToken},signal:new AbortController().signal});
        const original = await files.checkout(fileId, 1);
        const saved = await files.write(original, new Blob(['new version']));
        const edited = await files.publish(saved);
        const fresh = await files.create('', 'Result.txt', 'text/plain');
        const abandoned = await files.create('', 'Abandoned.txt', 'text/plain');
        await files.discard(abandoned);
        const output = await files.publish(await files.write(fresh, new Blob(['result'])));
        const [left] = await files.list();
        return {edited,output,remaining:await (await files.read(left)).text()};
    }"#, json!({"csrfToken":admin.csrf_token,"fileId":file_id})).await?;
    context.close().await?;
    assert_eq!(result["edited"], json!({"fileId":file_id,"revision":2}));
    assert_eq!(result["remaining"], "my edit");
    let new_id = result["output"]["fileId"]
        .as_str()
        .context("published file")?;
    assert_eq!(
        admin
            .get(&format!("/api/v1/files/{new_id}/content"))
            .await?
            .text(),
        "result"
    );
    assert_eq!(
        at("POST", "/publish", 2).send().await?.status().as_u16(),
        409
    );
    assert_eq!(admin.get(&source).await?.text(), "new version");
    assert_eq!(read().await?.text().await?, "my edit");
    admin.delete(&format!("{base}/{id}")).await?.expect(428)?;
    at("DELETE", "", 2).send().await?.error_for_status()?;
    assert_eq!(admin.get_json(base).await?["items"], json!([]));
    instance.close().await;
    Ok(())
}

pub async fn installed_apps_isolation_quotas_and_restore(t: &Ctx) -> Result<()> {
    let instance = t.fixture().await?;
    let base = instance.base.clone();
    let admin = login(&base).await?;
    let db = instance.database()?;

    let installed = admin.get_json("/api/v1/apps").await?;
    let items = installed["items"]
        .as_array()
        .context("installed apps items")?;
    assert!(!items.is_empty());
    let app = items[0]["id"]
        .as_str()
        .context("installed app id")?
        .to_owned();
    let endpoint = format!("/api/v1/apps/{app}/userData/");
    let key = format!("test-{}", uuid());

    let user = format!("app-user-{}", &uuid()[..6]);
    create_user(&admin, &user, "App isolation", PASSWORD).await?;
    let other = login_as(&base, &user, PASSWORD).await?;

    let put = |session: &Session, k: &str, revision: u64, value: Value| {
        let session = session.clone();
        let path = format!("{endpoint}{k}");
        async move {
            Reply::from(
                session
                    .request("PUT", &path)
                    .header("if-match", format!("\"{revision}\""))
                    .json(&json!({"schemaVersion": 1, "value": value}))
                    .send()
                    .await?,
            )
            .await
        }
    };

    assert_eq!(
        session::client()
            .get(format!("{base}{endpoint}{key}"))
            .send()
            .await?
            .status()
            .as_u16(),
        401
    );
    assert_eq!(
        put(&admin, &key, 0, json!({"secret": "private"}))
            .await?
            .status,
        200
    );
    assert_eq!(put(&admin, &key, 0, json!({})).await?.status, 409);

    let fetched = admin.get(&format!("{endpoint}{key}")).await?;
    assert_eq!(fetched.header("etag"), Some("\"1\""));
    assert_eq!(
        other.get(&format!("{endpoint}{key}")).await?.json()?,
        Value::Null
    );

    let missing_if_match = admin
        .put(
            &format!("{endpoint}{key}"),
            &json!({"value": {}, "schemaVersion": 1}),
        )
        .await?;
    assert_eq!(missing_if_match.status, 428);

    let missing_csrf = Reply::from(
        session::client()
            .put(format!("{base}{endpoint}{key}"))
            .header("cookie", &admin.cookie)
            .header("origin", &base)
            .header("content-type", "application/json")
            .header("if-match", "\"1\"")
            .body(r#"{"schemaVersion":1,"value":{}}"#)
            .send()
            .await?,
    )
    .await?;
    assert_eq!(missing_csrf.status, 403);

    assert_eq!(other.get("/api/v1/admin/installedApps").await?.status, 403);
    assert_eq!(
        put(&admin, "large", 0, json!("x".repeat(65536)))
            .await?
            .status,
        413
    );

    for i in 0..17 {
        assert_eq!(
            put(&admin, &format!("quota{i}"), 0, json!("x".repeat(60000)))
                .await?
                .status,
            200
        );
    }
    assert_eq!(
        put(&admin, "quota-overflow", 0, json!("x".repeat(60000)))
            .await?
            .status,
        507
    );
    for i in 0..17 {
        let deleted = Reply::from(
            admin
                .request("DELETE", &format!("{endpoint}quota{i}"))
                .header("if-match", "\"1\"")
                .send()
                .await?,
        )
        .await?;
        assert_eq!(deleted.status, 200);
    }

    assert_eq!(
        Reply::from(other.request("POST", "/api/v1/auth/logout").send().await?)
            .await?
            .status,
        200
    );
    assert_eq!(other.get(&format!("{endpoint}{key}")).await?.status, 401);

    let backup_accounts = db.call("service_backup", json!([uuid()])).await?;
    let admin_account = backup_accounts["accounts"]
        .as_array()
        .and_then(|arr| arr.iter().find(|u| u["username"] == "admin"))
        .context("admin account in backup")?;
    let logged_in = admin.get_json("/api/v1/auth/session").await?;
    assert_eq!(logged_in["user"]["id"], admin_account["id"]);

    let cookie_secret = admin
        .cookie
        .split_once('=')
        .map(|(_, v)| v)
        .unwrap_or_default();
    let current_session = db
        .call(
            "service_session",
            json!([support::digest_token(cookie_secret)]),
        )
        .await?;
    let sessions = db
        .call(
            "service_sessions",
            json!([current_session["session"]["id"]]),
        )
        .await?;
    let sid = sessions
        .as_array()
        .and_then(|arr| arr.iter().find(|s| s["current"] == json!(true)))
        .and_then(|s| s["id"].as_str())
        .context("current session id")?
        .to_owned();

    let second = json!({"id": "org.example.other", "permissions": ["ownUserData:read", "ownUserData:write"]});
    let mut with_second = items.clone();
    with_second.push(second.clone());
    db.call(
        "service_installed_apps",
        json!([serde_json::to_string(&with_second)?]),
    )
    .await?;

    let second_check: Result<()> = async {
        assert_eq!(
            db.call(
                "service_app_data",
                json!([sid, "org.example.other", "get", key, 0, 1, ""])
            )
            .await?,
            Value::Null
        );
        let mut read_only = items.clone();
        read_only.push(json!({"id": "org.example.other", "permissions": ["ownUserData:read"]}));
        db.call(
            "service_installed_apps",
            json!([serde_json::to_string(&read_only)?]),
        )
        .await?;
        let denied = db
            .call(
                "service_app_data",
                json!([sid, "org.example.other", "put", key, 0, 1, "{}"]),
            )
            .await;
        assert!(denied.err().is_some_and(|e| e.code == "forbidden"));
        db.call("service_installed_apps", json!(["[]"])).await?;
        assert_eq!(admin.get(&format!("{endpoint}{key}")).await?.status, 404);
        Ok(())
    }
    .await;
    db.call(
        "service_installed_apps",
        json!([serde_json::to_string(items)?]),
    )
    .await?;
    second_check?;

    let pin = uuid();
    let snapshot = db.call("service_backup", json!([pin])).await?;
    db.call("service_release_backup", json!([pin])).await?;
    assert_eq!(snapshot["format"], support::BACKUP_FORMAT);
    assert!(
        snapshot["apps"]["data"]
            .as_array()
            .is_some_and(|rows| rows.iter().any(|r| r["key"] == key.as_str()))
    );

    let restore_name = format!("dar-app-restore-{}", &uuid()[..8]);
    instance::publish_module(&restore_name, &base)?;
    let restored = Database::new(&db.url, &restore_name, &db.token_file)?;
    restored
        .call("service_restore", json!([snapshot.to_string()]))
        .await?;
    let recovered = restored.call("service_backup", json!([uuid()])).await?;
    assert_eq!(recovered["apps"]["data"], snapshot["apps"]["data"]);
    assert_eq!(recovered["apps"]["inventory"], json!([]));

    let final_delete = Reply::from(
        admin
            .request("DELETE", &format!("{endpoint}{key}"))
            .header("if-match", "\"1\"")
            .send()
            .await?,
    )
    .await?;
    assert_eq!(final_delete.status, 200);
    Ok(())
}
