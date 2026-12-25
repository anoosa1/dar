//! Programs on a PC that use its threads through its runner. To the hub each is a page that
//! hears only of that PC.

use std::sync::Arc;

use dar_agent_protocol::{AppRequest, Failure, LiveEvent, ToRunner};
use serde_json::{Value, json};
use tokio::sync::mpsc;

use super::{Connection, Hub, PAGE_EVENTS, Page, Who};
use crate::error::Result;

/// One runner may have this many of them at a time.
const APPS: usize = 32;

impl Hub {
    /// Answers a program, without holding up what else its runner says.
    pub(super) fn app_asked(
        &self,
        connection: &Arc<Connection>,
        id: u64,
        app: u64,
        request: AppRequest,
    ) {
        let page = self.app_page(connection, app);
        let (hub, connection) = (self.clone(), connection.clone());
        tokio::spawn(async move {
            let (result, error) = match hub.app_answer(&connection, page, request).await {
                Ok(result) => (result, None),
                Err(e) => (
                    Value::Null,
                    Some(Failure {
                        code: e.code,
                        message: e.message,
                    }),
                ),
            };
            connection.send(ToRunner::Answer { id, result, error });
        });
    }

    /// The page of a program, made when it asks for the first time.
    fn app_page(&self, connection: &Arc<Connection>, app: u64) -> Option<u64> {
        let mut apps = connection.apps.lock().expect("apps");
        if let Some(serial) = apps.get(&app) {
            return Some(*serial);
        }
        if apps.len() >= APPS || connection.end.is_cancelled() {
            return None;
        }
        let serial = self.serial();
        let (out, mut events) = mpsc::channel::<Arc<str>>(PAGE_EVENTS);
        self.0.pages.lock().expect("pages").insert(
            serial,
            Page {
                owner_id: connection.owner_id.clone(),
                session_id: String::new(),
                runner_id: Some(connection.runner_id.clone()),
                watching: None,
                preview: false,
                out,
            },
        );
        apps.insert(app, serial);
        let connection = Arc::downgrade(connection);
        tokio::spawn(async move {
            while let Some(text) = events.recv().await {
                let Some(connection) = connection.upgrade() else {
                    return;
                };
                if let Ok(event) = serde_json::from_str::<LiveEvent>(&text) {
                    let event = Box::new(event);
                    connection.send(ToRunner::Live { app, event });
                }
            }
            // It fell behind, or left.
            if let Some(connection) = connection.upgrade() {
                connection.apps.lock().expect("apps").remove(&app);
                connection.send(ToRunner::LiveEnd { app });
            }
        });
        Some(serial)
    }

    pub(super) fn app_left(&self, connection: &Connection, app: u64) {
        let serial = connection.apps.lock().expect("apps").remove(&app);
        if let Some(serial) = serial {
            self.0.pages.lock().expect("pages").remove(&serial);
        }
    }

    /// The runner is gone, and with it its programs.
    pub(super) fn apps_left(&self, connection: &Connection) {
        let apps = std::mem::take(&mut *connection.apps.lock().expect("apps"));
        let mut pages = self.0.pages.lock().expect("pages");
        for serial in apps.values() {
            pages.remove(serial);
        }
    }

    async fn app_answer(
        &self,
        connection: &Connection,
        page: Option<u64>,
        request: AppRequest,
    ) -> Result<Value> {
        let who = Who::App(&connection.runner_id);
        let document = |request: &AppRequest| json!(request)["params"].take();
        let same = document(&request);
        let done = |change: super::Change| json!({ "threadId": change.thread_id });
        Ok(match request {
            AppRequest::Threads {} => self.page(who, "threads", same).await?,
            AppRequest::Watch { thread_id } => {
                if let Some(id) = &thread_id {
                    self.open(who, id).await?;
                }
                if let Some(page) = page {
                    self.watch(page, thread_id);
                }
                Value::Null
            }
            AppRequest::Entries { thread_id, before } => {
                self.entries(who, &thread_id, before).await?
            }
            AppRequest::NewThread { id, .. } => {
                done(self.change(who, &id, "newThread", same).await?)
            }
            AppRequest::Send { thread_id, .. } => {
                // What it could attach is on the PC already, where the agent reads it.
                let mut document = same;
                document["attachments"] = json!([]);
                done(self.change(who, &thread_id, "send", document).await?)
            }
            AppRequest::Queue { thread_id, .. } => {
                done(self.change(who, &thread_id, "queue", same).await?)
            }
            AppRequest::Configure { thread_id, .. } => {
                done(self.change(who, &thread_id, "configure", same).await?)
            }
            AppRequest::Rename { thread_id, .. } => {
                done(self.change(who, &thread_id, "rename", same).await?)
            }
            AppRequest::Reply {
                thread_id,
                entry_id,
                reply,
            } => {
                let document = json!({ "threadId": thread_id, "entryId": entry_id });
                self.page(who, "waiting", document).await?;
                connection.send(ToRunner::Reply {
                    thread_id,
                    entry_id,
                    reply,
                });
                Value::Null
            }
            AppRequest::Stop { thread_id } => {
                self.open(who, &thread_id).await?;
                connection.send(ToRunner::Stop { thread_id });
                Value::Null
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::{connection, hub, page};
    use super::*;

    #[tokio::test]
    async fn a_program_hears_only_of_its_pc() {
        let hub = hub();
        let (runner, mut heard) = connection(&hub, "desk", "anas");
        let serial = hub.app_page(&runner, 1).unwrap();
        assert_eq!(hub.app_page(&runner, 1), Some(serial));
        let mut browser = page(&hub, 1000, "anas");
        let state = |thread: &str| LiveEvent::State {
            thread_id: thread.into(),
            revision: 1,
            title: "T".into(),
            modified_at: 1.0,
            state: Box::default(),
        };
        hub.tell_state("anas", "laptop", &state("a"));
        hub.tell_state("anas", "desk", &state("b"));
        hub.tell("anas", None, &LiveEvent::RunnerRemoved { id: "x".into() });
        for _ in 0..3 {
            assert!(browser.try_recv().is_ok());
        }
        let Some(ToRunner::Live { app: 1, event }) = heard.recv().await else {
            panic!("nothing was heard");
        };
        assert_eq!(*event, state("b"));
        hub.app_left(&runner, 1);
        assert!(!hub.0.pages.lock().unwrap().contains_key(&serial));
        assert_eq!(heard.recv().await, Some(ToRunner::LiveEnd { app: 1 }));
    }
}
