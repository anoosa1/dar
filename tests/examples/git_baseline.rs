//! One disposable Dar server for tests/git_baseline.py. The parent holds stdin open
//! for the duration of a sample and owns the private temporary working directory.

use dar_acceptance::prelude::*;
use dar_acceptance::stack;
use std::path::Path;

#[tokio::main(worker_threads = 2)]
async fn main() -> Result<()> {
    let root = std::env::current_dir()?.join("lab");
    std::fs::create_dir(&root)?;
    stack::start(root.clone()).await?;
    let result = serve(&root).await;
    stack::shutdown();
    result
}

async fn serve(root: &Path) -> Result<()> {
    let native = std::env::args().any(|arg| arg == "--native");
    let mut config = InstanceConfig::default();
    if native {
        config
            .env
            .push(("DAR_TEST_NATIVE_GIT_USER".into(), "admin".into()));
    }
    let instance = Instance::isolated(root, "dar-baseline", config, true).await?;
    session::setup_admin(&instance.base).await?;
    let admin = login(&instance.base).await?;
    let id = if native {
        admin
            .post("/api/v1/git/repositories", &json!({"name":"Project"}))
            .await?
            .expect(201)?
            .json()?["id"]
            .as_str()
            .context("native id")?
            .to_owned()
    } else {
        let db = admin.connect().await?;
        let id = uuid();
        reducer(|done| {
            db.reducers
                .create_folder_then(id.clone(), String::new(), "Project".into(), done)
        })
        .await?;
        drop(db);
        admin
            .post(
                &format!("/api/v1/files/history/{id}"),
                &json!({"action": "track"}),
            )
            .await?
            .expect(200)?;
        id
    };
    let password = admin
        .post(
            "/api/v1/auth/app-passwords",
            &json!({"label": "Benchmark", "scope": "write"}),
        )
        .await?
        .expect(201)?
        .json()?;
    let config = json!({
        "base": instance.base, "id": id, "secret": password["secret"],
        "cookie": admin.cookie, "csrf": admin.csrf_token,
        "pids": [instance.pid(), stack::stack().database.pid()]
    });
    stack::write_private(&root.join("session"), config.to_string().as_bytes())?;
    println!("ready");
    std::io::stdin().read_line(&mut String::new())?;
    instance.close().await;
    Ok(())
}
