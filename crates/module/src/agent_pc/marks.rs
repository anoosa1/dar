//! What the user, or an agent for them, noted about threads: pinned, settled, snoozed and
//! archived ones. Pages keep that in the user's preferences.

use dar_agent_protocol::Organize;
use serde_json::Map;

use super::*;

const PINNED: &str = "agentPinnedThreads";
const ARCHIVED: &str = "agentArchivedThreads";
const SETTLED: &str = "agentSettledThreads";
const SNOOZED: &str = "agentSnoozed";
/// Pages keep as many.
const KEPT: usize = 128;
const BYTES: usize = 16_384;

pub(super) struct Marks {
    revision: u32,
    value: Map<String, Value>,
}

impl Marks {
    pub fn of(ctx: &ReducerContext, user_id: &str) -> Self {
        let row = ctx.db.pim_preferences().user_id().find(user_id.to_owned());
        Self {
            revision: row.as_ref().map_or(0, |r| r.revision),
            value: row
                .and_then(|r| serde_json::from_str(&r.value).ok())
                .unwrap_or_default(),
        }
    }

    fn list(&self, key: &str) -> &[Value] {
        self.value
            .get(key)
            .and_then(Value::as_array)
            .map_or(&[], Vec::as_slice)
    }

    pub fn pinned(&self, id: &str) -> bool {
        self.list(PINNED).iter().any(|v| v == id)
    }

    pub fn archived(&self, id: &str) -> bool {
        self.list(ARCHIVED).iter().any(|v| v == id)
    }

    /// A thread is settled until something new happens in it.
    pub fn settled(&self, id: &str, revision: u32) -> bool {
        self.list(SETTLED)
            .iter()
            .any(|v| v["id"] == id && v["revision"] == revision)
    }

    pub fn snoozed(&self, id: &str, at: f64) -> Option<f64> {
        let mark = self.list(SNOOZED).iter().find(|v| v["id"] == id)?;
        mark["until"].as_f64().filter(|until| *until > at)
    }

    fn set(&mut self, key: &str, id: &str, mark: Option<Value>) {
        let mut list: Vec<Value> = self.list(key).to_vec();
        list.retain(|v| v != id && v["id"] != id);
        list.extend(mark);
        let over = list.len().saturating_sub(KEPT);
        list.drain(..over);
        self.value.insert(key.into(), Value::Array(list));
    }

    fn save(self, ctx: &ReducerContext, user_id: &str) -> Res<()> {
        let value = crate::stringify(&Value::Object(self.value));
        if value.len() > BYTES {
            return fail("quotaExceeded");
        }
        let row = PimPreference {
            user_id: user_id.into(),
            value,
            revision: self.revision + 1,
        };
        if self.revision == 0 {
            ctx.db
                .pim_preferences()
                .user_id()
                .delete(user_id.to_owned());
            ctx.db.pim_preferences().insert(row);
        } else {
            ctx.db.pim_preferences().user_id().update(row);
        }
        crate::pim::bump(ctx, user_id);
        Ok(())
    }
}

impl Open {
    pub(super) fn organize(
        &mut self,
        ctx: &ReducerContext,
        action: Organize,
        until: Option<f64>,
    ) -> Res<()> {
        let id = self.row.thread_id.clone();
        let mut marks = Marks::of(ctx, &self.row.owner_id);
        match action {
            Organize::Pin => marks.set(PINNED, &id, Some(json!(id))),
            Organize::Unpin => marks.set(PINNED, &id, None),
            Organize::Archive => {
                marks.set(ARCHIVED, &id, Some(json!(id)));
                marks.set(PINNED, &id, None);
            }
            Organize::Unarchive => marks.set(ARCHIVED, &id, None),
            Organize::Snooze => {
                let until = until.filter(|u| u.is_finite() && *u > now(ctx));
                let until = until.ok_or("invalidInput")?.trunc();
                marks.set(SNOOZED, &id, Some(json!({ "id": id, "until": until })));
            }
            Organize::Unsnooze => marks.set(SNOOZED, &id, None),
            // Later, when the turn that goes on has ended well.
            Organize::Settle if self.state.status.active() => {
                self.state.settles = true;
                self.save(ctx);
                return Ok(());
            }
            Organize::Settle => {
                let mark = json!({ "id": id, "revision": self.thread.revision });
                marks.set(SETTLED, &id, Some(mark));
            }
            Organize::Unsettle => {
                self.state.settles = false;
                self.save(ctx);
                marks.set(SETTLED, &id, None);
            }
            Organize::MarkUnread => {
                self.thread.revision += 1;
                ctx.db.agent_threads().id().update(self.thread.clone());
                return Ok(());
            }
        }
        marks.save(ctx, &self.row.owner_id)
    }
}
