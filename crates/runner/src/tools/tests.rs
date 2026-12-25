use super::*;
use crate::thread::tests::setup;

const THREAD: &str = "00000000-0000-4000-8000-0000000000cc";

fn call(host: &Arc<Host>, name: &str, arguments: Value) -> Call {
    let params = json!({ "name": name, "arguments": arguments });
    Call::new(host.clone(), THREAD.into(), &params)
}

#[tokio::test]
async fn every_tool_of_the_list_exists() {
    let setup = setup();
    let names = names();
    assert!(names.len() > 70);
    for name in &names {
        let answer = call(&setup.host, name, json!({})).run().await;
        if let Err(e) = answer {
            assert!(!e.message.contains("no tool"), "{name}: {}", e.message);
        }
    }
    let mut once = names.clone();
    once.sort();
    once.dedup();
    assert_eq!(once.len(), names.len());
    let no = call(&setup.host, "anything", json!({})).run().await;
    assert!(no.err().unwrap().message.contains("no tool"));
}

#[test]
fn a_repeated_request_makes_the_same_thing() {
    let setup = setup();
    let id = |key: Value| call(&setup.host, "thread_launch", key).id("thread");
    let key = json!({ "clientRequestId": "one" });
    assert_eq!(id(key.clone()), id(key.clone()));
    assert!(is_id(&id(key.clone())));
    assert_ne!(id(key), id(json!({ "clientRequestId": "two" })));
    assert_ne!(id(json!({})), id(json!({})));
}

#[test]
fn agents_see_times_and_links() {
    let mut value = json!({ "threads": [{
        "threadId": "t", "projectId": "p", "title": "Fix [it]", "updatedAt": 1_798_707_600_000.0,
        "completedAt": null,
    }] });
    see(&mut value, "https://dar.example");
    let thread = &value["threads"][0];
    assert_eq!(
        thread["link"],
        "[Fix it](https://dar.example/agent?project=p&thread=t)"
    );
    assert!(
        thread["updatedAt"]
            .as_str()
            .unwrap()
            .starts_with("2026-12-31T")
    );
    assert!(thread["completedAt"].is_null());
}

#[test]
fn arguments_are_taken_as_they_come() {
    let args = Args(json!({
        "a": " x ", "empty": " ", "n": 3, "list": ["a", 1, "b"], "text": "{\"model\":\"m\"}",
    }));
    assert_eq!(args.text("a").as_deref(), Some("x"));
    assert_eq!(args.text("empty"), None);
    assert!(args.needed("nothing").is_err());
    assert_eq!((args.count("n"), args.count("a")), (Some(3), None));
    assert_eq!(args.texts("list"), ["a", "b"]);
    assert_eq!(
        args.inside("text").unwrap().text("model").as_deref(),
        Some("m")
    );
    assert!(args.inside("a").is_none());
}
