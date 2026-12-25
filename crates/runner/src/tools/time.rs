//! Prompts that start by themselves, and times in words.

use chrono::{DateTime, Local, NaiveDateTime, SecondsFormat, TimeZone};
use dar_agent_protocol::{Ask, Schedule, Settings, When};
use serde_json::{Value, json};

use super::{Args, Call, Done};
use crate::state::{Result, fail};

pub fn words(at: f64) -> Option<String> {
    let at = DateTime::from_timestamp_millis(at as i64)?.with_timezone(&Local);
    Some(at.to_rfc3339_opts(SecondsFormat::Secs, true))
}

/// A time as agents write it: local, unless it names a zone.
pub fn read(text: &str) -> Result<f64> {
    let at = match DateTime::parse_from_rfc3339(text) {
        Ok(at) => Some(at.timestamp_millis()),
        Err(_) => ["%Y-%m-%dT%H:%M", "%Y-%m-%dT%H:%M:%S", "%Y-%m-%d %H:%M"]
            .iter()
            .find_map(|f| NaiveDateTime::parse_from_str(text, f).ok())
            .and_then(|at| Local.from_local_datetime(&at).earliest())
            .map(|at| at.timestamp_millis()),
    };
    match at {
        Some(at) => Ok(at as f64),
        None => fail("invalidInput", "Write a time such as 2026-12-31T09:00."),
    }
}

pub(super) async fn run(call: &Call) -> Done {
    let args = &call.args;
    match call.name.as_str() {
        "schedule_task" => save(call).await,
        "list_scheduled_tasks" => {
            let own = async || call.ask(Ask::Projects {}).await;
            let project = match args.text("projectId") {
                Some(project) => Some(project),
                // One task is found in any project.
                None if args.text("scheduledTaskId").is_some() => None,
                None => own().await?["currentProjectId"].as_str().map(str::to_owned),
            };
            let all = call
                .ask(Ask::Schedules {
                    project_id: project,
                })
                .await?;
            let only = args.text("scheduledTaskId");
            let tasks: Vec<Value> = crate::dialect::list(&all["items"])
                .filter(|s| only.as_ref().is_none_or(|id| s["id"] == **id))
                .map(shown)
                .collect();
            Ok(call.seen(json!({ "scheduledTasks": tasks })).into())
        }
        "delete_scheduled_task" => {
            call.changes().await?;
            let id = args.needed("scheduledTaskId")?.to_lowercase();
            call.ask(Ask::RemoveSchedule { id: id.clone() }).await?;
            Ok(json!({ "scheduledTaskId": id, "deleted": true }).into())
        }
        _ => {
            call.changes().await?;
            let id = args.needed("taskId")?.to_lowercase();
            let run = call.ask(Ask::RunSchedule { id }).await?;
            Ok(json!({ "threadId": run["threadId"], "title": run["title"] }).into())
        }
    }
}

async fn save(call: &Call) -> Done {
    call.changes().await?;
    let args = &call.args;
    let known = match args.text("scheduledTaskId") {
        None => None,
        Some(id) => {
            let all = call.ask(Ask::Schedules { project_id: None }).await?;
            let found = crate::dialect::list(&all["items"]).find(|s| s["id"] == *id);
            match found {
                Some(found) => Some(found.clone()),
                None => return fail("notFound", "There is no such scheduled task on this PC."),
            }
        }
    };
    let id = match &known {
        Some(known) => known["id"].as_str().unwrap_or_default().to_owned(),
        None => call.id("schedule"),
    };
    let project = args.text("projectId").or_else(|| {
        let known = known.as_ref()?["projectId"].as_str();
        known.map(str::to_owned)
    });
    let schedule = match &known {
        None => Schedule {
            title: args.text("title").unwrap_or_else(|| {
                let prompt = args.text("prompt").unwrap_or_default();
                crate::dialect::one_line(&prompt).chars().take(80).collect()
            }),
            prompt: args.needed("prompt")?,
            // Dar puts in those of this thread.
            settings: Settings::default(),
            when: match args.inside("schedule") {
                Some(when) => trigger(&when)?,
                None => return fail("invalidInput", "schedule is missing."),
            },
            zone: iana_time_zone::get_timezone().unwrap_or_else(|_| "UTC".into()),
            enabled: args.maybe("enabled").unwrap_or(true),
            thread_id: args
                .maybe("bindToCurrentThread")
                .unwrap_or(project.is_none() && !args.is("worktree"))
                .then(|| call.thread_id.clone()),
            worktree: args.is("worktree"),
            ..Schedule::default()
        },
        Some(known) => {
            let old: Schedule = serde_json::from_value(known.clone()).unwrap_or_default();
            Schedule {
                title: args.text("title").unwrap_or(old.title),
                prompt: args.text("prompt").unwrap_or(old.prompt),
                when: match args.inside("schedule") {
                    Some(when) => trigger(&when)?,
                    None => old.when,
                },
                enabled: args.maybe("enabled").unwrap_or(old.enabled),
                thread_id: match args.maybe("bindToCurrentThread") {
                    Some(bind) => bind.then(|| call.thread_id.clone()),
                    None => old.thread_id,
                },
                worktree: args.maybe("worktree").unwrap_or(old.worktree),
                ..old
            }
        }
    };
    let added = Ask::AddSchedule {
        id,
        project_id: project,
        schedule,
    };
    Ok(call.seen(shown(&call.ask(added).await?)).into())
}

fn trigger(args: &Args) -> Result<When> {
    let wrong = |what: &str| fail("invalidInput", what);
    match args.needed("type")?.as_str() {
        "interval" => match args.number("everyMs") {
            Some(ms) if ms >= 300_000.0 => Ok(When::Every {
                minutes: (ms / 60_000.0).round() as u32,
            }),
            _ => wrong("everyMs is at least 300000, which is 5 minutes."),
        },
        "once" => Ok(When::Once {
            at: read(&args.needed("runAt")?)?,
        }),
        "fixed_time" => {
            let time = args.needed("timeOfDay")?;
            let part = |text: &str, most: u16| text.parse::<u16>().ok().filter(|n| *n < most);
            let minute = time
                .split_once(':')
                .and_then(|(h, m)| Some(part(h, 24)? * 60 + part(m, 60)?));
            let Some(minute) = minute else {
                return wrong("timeOfDay is a time such as 09:00.");
            };
            // Sunday is 0 here, and Monday in Dar.
            let days: Option<Vec<u8>> = crate::dialect::list(&args.0["weekdays"])
                .map(|d| d.as_u64().filter(|d| *d < 7).map(|d| ((d + 6) % 7) as u8))
                .collect();
            match days {
                Some(days) => Ok(When::Daily { minute, days }),
                None => wrong("weekdays are numbers from 0 (Sunday) to 6."),
            }
        }
        _ => wrong("schedule.type is interval, fixed_time or once."),
    }
}

/// A schedule in the words of the tool that makes one.
fn shown(item: &Value) -> Value {
    let when = match serde_json::from_value::<When>(item["when"].clone()) {
        Ok(When::Every { minutes }) => {
            json!({ "type": "interval", "everyMs": u64::from(minutes) * 60_000 })
        }
        Ok(When::Once { at }) => json!({ "type": "once", "runAt": words(at) }),
        Ok(When::Daily { minute, days }) => json!({
            "type": "fixed_time", "timeOfDay": format!("{:02}:{:02}", minute / 60, minute % 60),
            "timeZone": item["zone"],
            "weekdays": days.iter().map(|d| (d + 1) % 7).collect::<Vec<_>>(),
        }),
        _ => Value::Null,
    };
    json!({
        "scheduledTaskId": item["id"], "projectId": item["projectId"], "name": item["title"],
        "prompt": item["prompt"], "enabled": item["enabled"], "schedule": when,
        "boundThreadId": item["threadId"], "worktree": item["worktree"],
        "model": item["settings"]["model"],
        "nextRunAt": item["nextAt"], "lastRunAt": item["lastAt"], "lastThreadId": item["lastThread"],
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times_are_understood_or_refused() {
        let of = |args: Value| trigger(&Args(args)).ok();
        let every = json!({ "type": "interval", "everyMs": 1_800_000 });
        assert_eq!(of(every), Some(When::Every { minutes: 30 }));
        let days = json!({ "type": "fixed_time", "timeOfDay": "09:05", "weekdays": [1, 0] });
        let daily = When::Daily {
            minute: 545,
            days: vec![0, 6],
        };
        assert_eq!(of(days.clone()), Some(daily.clone()));
        let again = shown(&json!({ "when": daily }));
        assert_eq!(again["schedule"]["weekdays"], days["weekdays"]);
        assert_eq!(again["schedule"]["timeOfDay"], "09:05");
        let once = json!({ "type": "once", "runAt": "2026-12-31T09:00:00Z" });
        let at = 1_798_707_600_000.0;
        assert_eq!(of(once), Some(When::Once { at }));
        assert_eq!(read(&words(at).unwrap()).unwrap(), at);
        assert!(of(json!({ "type": "once", "runAt": "2026-12-31T09:00" })).is_some());
        for wrong in [
            json!({}),
            json!({ "type": "once", "runAt": "tomorrow" }),
            json!({ "type": "interval", "everyMs": 1000 }),
            json!({ "type": "fixed_time", "timeOfDay": "25:00" }),
            json!({ "type": "fixed_time", "timeOfDay": "09:00", "weekdays": [7] }),
        ] {
            assert_eq!(of(wrong), None);
        }
    }
}
