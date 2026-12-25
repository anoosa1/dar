//! What an agent shows the user or asks of them, and what it waits for.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::Duration;

use dar_agent_protocol::{Body, Question};
use serde_json::json;
use tokio::sync::oneshot;

use super::{Args, Call, Done};
use crate::state::{fail, failure, uuid};
use crate::thread::{Order, SecretWanted, Wait};

const FIELDS: usize = 8;

pub(super) async fn run(call: &Call) -> Done {
    let args = &call.args;
    match call.name.as_str() {
        "send_to_user" => {
            let text = args.needed("message")?;
            call.order(Order::Show(Body::Text { text }));
            Ok(json!({ "shown": true }).into())
        }
        "background_wait" => {
            let tasks = args.texts("taskIds");
            let (answer, known) = oneshot::channel();
            call.order(Order::Wait(Wait {
                tasks: tasks.clone(),
                waiting: args.maybe("waiting").unwrap_or(true),
                needs_user: args.is("needsUserAction"),
                answer,
            }));
            let matched = known.await.unwrap_or_default();
            let unmatched: Vec<&String> = tasks.iter().filter(|t| !matched.contains(t)).collect();
            Ok(json!({ "matched": matched, "unmatched": unmatched }).into())
        }
        "submit_output" => {
            let turn = call.about().await?.turn;
            let turn = turn.ok_or_else(|| failure("conflict", "No turn goes on."))?;
            match call.host.outputs.submit(&turn, &args.needed("json")?) {
                Ok(()) => Ok(json!({ "accepted": true }).into()),
                Err(wrong) => fail("invalidInput", wrong),
            }
        }
        _ => secret(call).await,
    }
}

async fn secret(call: &Call) -> Done {
    let args = &call.args;
    let (label, reason) = (args.needed("label")?, args.needed("reason")?);
    let note = "Read a file only inside a command, as \"$(cat <file>)\", and never print it. It is \
                gone when your turn ends.";
    if let Some(value) = args.text("value") {
        let (answer, kept) = oneshot::channel();
        call.order(Order::Keep(value, answer));
        return match kept.await {
            Ok(file) => Ok(json!({ "status": "stored", "file": file, "note": note }).into()),
            Err(_) => fail("notWritable", "The value could not be stored."),
        };
    }
    let link = args.text("url").filter(|u| u.starts_with("https://"));
    let question = |name: String, label: String, field: &Args| Question {
        id: name,
        header: label,
        question: match field.text("placeholder") {
            Some(such) => format!("{reason} ({such})"),
            None => reason.clone(),
        },
        options: Vec::new(),
        multiple: false,
        secret: field.maybe("secret").unwrap_or(true),
        link: link.clone(),
    };
    let fields: Vec<Args> = crate::dialect::list(&args.0["fields"])
        .map(|f| Args(f.clone()))
        .collect();
    let mut questions = Vec::new();
    for field in &fields {
        questions.push(question(
            field.needed("name")?,
            field.needed("label")?,
            field,
        ));
    }
    if fields.is_empty() {
        questions.push(question("value".into(), label, args));
    }
    if questions.len() > FIELDS {
        return fail("invalidInput", "Ask for at most 8 values at once.");
    }
    let entry_id = uuid();
    let (answer, given) = oneshot::channel::<BTreeMap<String, PathBuf>>();
    call.order(Order::AskSecret(Box::new(SecretWanted {
        entry_id: entry_id.clone(),
        questions,
        answer,
    })));
    let limit = args
        .within(3_600_000, 3_600_000)
        .max(Duration::from_secs(1));
    let files = match tokio::time::timeout(limit, given).await {
        Ok(Ok(files)) => files,
        Ok(Err(_)) => {
            return fail(
                "denied",
                "The user did not give it. Go on without it, or ask why.",
            );
        }
        Err(_) => {
            call.order(Order::Unask(entry_id));
            return fail("timeout", "The user did not answer in time.");
        }
    };
    let shown = match fields.is_empty() {
        true => json!({ "status": "stored", "file": files.get("value"), "note": note }),
        false => json!({ "status": "stored", "files": files, "note": note }),
    };
    Ok(shown.into())
}
