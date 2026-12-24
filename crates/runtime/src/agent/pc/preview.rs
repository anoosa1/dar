//! Previews: a page of Dar sees and uses a browser on a PC. Nothing of it is stored.

use dar_agent_protocol::{LiveEvent, PreviewAct, PreviewEvent, ToRunner};

use super::{Connection, Hub, Page};

/// Whose thread a preview belongs to, and where it runs.
pub(super) struct Preview {
    owner_id: String,
    runner_id: String,
}

fn looks(page: &Page, owner_id: &str, thread_id: &str) -> bool {
    page.preview && page.owner_id == owner_id && page.watching.as_deref() == Some(thread_id)
}

impl Hub {
    /// Notes a preview that its user opened. Pages of this user may use it from now on.
    pub(super) fn preview_opened(&self, owner_id: &str, thread_id: &str, runner_id: &str) {
        let preview = Preview {
            owner_id: owner_id.to_owned(),
            runner_id: runner_id.to_owned(),
        };
        let mut previews = self.0.previews.lock().expect("previews");
        previews.insert(thread_id.to_owned(), preview);
    }

    /// What a page does in the preview of the thread it shows.
    pub(super) fn preview(&self, serial: u64, act: PreviewAct) {
        let mut pages = self.0.pages.lock().expect("pages");
        let Some(page) = pages.get_mut(&serial) else {
            return;
        };
        if matches!(act, PreviewAct::Hide) {
            drop(pages);
            return self.leave_preview(serial);
        }
        let Some(thread_id) = page.watching.clone() else {
            return;
        };
        if !self.is_confirmed(&page.session_id) {
            return;
        }
        let runner_id = {
            let previews = self.0.previews.lock().expect("previews");
            let own = previews.get(&thread_id);
            own.filter(|p| p.owner_id == page.owner_id)
                .map(|p| p.runner_id.clone())
        };
        if matches!(act, PreviewAct::Show { .. }) {
            page.preview = true;
        }
        match runner_id.and_then(|id| self.runner(&id)) {
            Some(runner) if page.preview => runner.send(ToRunner::Preview { thread_id, act }),
            Some(_) => {}
            None => {
                let event = PreviewEvent::Closed;
                page.say(&LiveEvent::Preview { thread_id, event });
            }
        }
    }

    /// The page looks at something else now. Without anyone who looks, no pictures are made.
    pub(super) fn leave_preview(&self, serial: u64) {
        let mut pages = self.0.pages.lock().expect("pages");
        let Some(page) = pages.get_mut(&serial) else {
            return;
        };
        let was = std::mem::take(&mut page.preview);
        let (owner_id, thread_id) = (page.owner_id.clone(), page.watching.clone());
        let Some(thread_id) = thread_id.filter(|_| was) else {
            return;
        };
        if pages.values().any(|p| looks(p, &owner_id, &thread_id)) {
            return;
        }
        drop(pages);
        let runner_id = {
            let previews = self.0.previews.lock().expect("previews");
            previews.get(&thread_id).map(|p| p.runner_id.clone())
        };
        if let Some(runner) = runner_id.and_then(|id| self.runner(&id)) {
            let act = PreviewAct::Hide;
            runner.send(ToRunner::Preview { thread_id, act });
        }
    }

    /// What a runner shows of a thread that it works on.
    pub(super) fn previewed(
        &self,
        connection: &Connection,
        thread_id: String,
        event: PreviewEvent,
    ) {
        let own = {
            let previews = self.0.previews.lock().expect("previews");
            previews.get(&thread_id).is_some_and(|p| {
                p.runner_id == connection.runner_id && p.owner_id == connection.owner_id
            })
        };
        if own {
            let event = LiveEvent::Preview {
                thread_id: thread_id.clone(),
                event,
            };
            self.tell_pages(&event, |page| looks(page, &connection.owner_id, &thread_id));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::{connection, hub, page};
    use super::*;

    #[tokio::test]
    async fn only_pages_that_look_get_pictures() {
        let hub = hub();
        let (runner, mut told) = connection(&hub, "pc", "a");
        let (mut one, mut two, mut other) =
            (page(&hub, 1, "a"), page(&hub, 2, "a"), page(&hub, 3, "b"));
        hub.preview_opened("a", "t", "pc");
        let show = || PreviewAct::Show { screen: None };
        // The password was not confirmed in this session.
        hub.preview(1, show());
        assert!(told.try_recv().is_err());
        for session in ["1", "2", "3"] {
            hub.confirm(session);
        }
        hub.preview(1, PreviewAct::Reload);
        assert!(told.try_recv().is_err());
        hub.preview(1, show());
        assert!(matches!(told.try_recv(), Ok(ToRunner::Preview { .. })));
        // The thread of another account.
        hub.preview(3, show());
        assert!(told.try_recv().is_err());
        assert!(other.try_recv().unwrap().contains("closed"));

        let picture = || PreviewEvent::Picture { data: "x".into() };
        hub.previewed(&runner, "t".into(), picture());
        hub.previewed(&runner, "u".into(), picture());
        assert!(one.try_recv().unwrap().contains("picture"));
        assert!(one.try_recv().is_err() && two.try_recv().is_err() && other.try_recv().is_err());

        hub.preview(2, show());
        assert!(told.try_recv().is_ok());
        hub.preview(1, PreviewAct::Hide);
        assert!(told.try_recv().is_err());
        hub.leave_preview(2);
        let hide = PreviewAct::Hide;
        let thread_id = "t".to_owned();
        assert_eq!(
            told.try_recv().unwrap(),
            ToRunner::Preview {
                thread_id,
                act: hide
            }
        );
    }
}
