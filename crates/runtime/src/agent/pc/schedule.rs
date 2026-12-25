//! Prompts that start by themselves, and what agents ask of Dar.

use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, Datelike, Days, NaiveTime, TimeZone, Utc};
use chrono_tz::Tz;
use dar_agent_protocol::{Ask, Failure, LiveEvent, Schedule, ScheduleItem, ToRunner, When};
use serde::Deserialize;
use serde_json::{Value, json};

use super::{Change, Connection, Hub, typed};
use crate::error::{AppError, Result};

const LOOK: Duration = Duration::from_secs(15);

fn now_ms() -> f64 {
    Utc::now().timestamp_millis() as f64
}

/// When a schedule starts next after a moment. Its time of the day may not exist, or exist
/// twice, on days when clocks change: it then starts an hour later, or the first time.
fn next(when: &When, zone: &str, after: f64) -> Option<f64> {
    match when {
        When::Never => None,
        When::Once { at } => Some(*at).filter(|at| *at > after),
        When::Every { minutes } => Some(after + f64::from(*minutes) * 60_000.0),
        When::Daily { minute, days } => {
            let zone: Tz = zone.parse().ok()?;
            let from = DateTime::<Utc>::from_timestamp_millis(after as i64)?.with_timezone(&zone);
            let time = NaiveTime::from_num_seconds_from_midnight_opt(u32::from(*minute) * 60, 0)?;
            (0..=8)
                .filter_map(|n| from.date_naive().checked_add_days(Days::new(n)))
                .filter(|date| {
                    let day = date.weekday().num_days_from_monday() as u8;
                    days.is_empty() || days.contains(&day)
                })
                .filter_map(|date| {
                    let local = date.and_time(time);
                    zone.from_local_datetime(&local).earliest().or_else(|| {
                        zone.from_local_datetime(&(local + chrono::Duration::hours(1)))
                            .earliest()
                    })
                })
                .map(|at| at.timestamp_millis() as f64)
                .find(|at| *at > after)
        }
    }
}

/// The first start of a new or changed schedule, which must have one when it is on.
pub(super) fn first(schedule: &Schedule) -> Result<Option<f64>> {
    if matches!(schedule.when, When::Daily { .. }) && schedule.zone.parse::<Tz>().is_err() {
        return Err(AppError::with(
            "invalidInput",
            400,
            "Choose a valid time zone.",
        ));
    }
    if !schedule.enabled {
        return Ok(None);
    }
    let next = next(&schedule.when, &schedule.zone, now_ms());
    if next.is_none() && matches!(schedule.when, When::Once { .. }) {
        return Err(AppError::with("invalidInput", 400, "This time has passed."));
    }
    Ok(next)
}

#[derive(Deserialize)]
struct Answer {
    result: Value,
    changes: Vec<Change>,
    /// Threads whose turn ends before they hear anything new.
    stop: Vec<String>,
    /// The user's preferences or projects are different now.
    organized: bool,
}

impl Hub {
    /// Starts what is due, until Dar stops.
    pub fn run_schedules(&self) {
        let hub = self.clone();
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = hub.0.stop.cancelled() => return,
                    _ = tokio::time::sleep(LOOK) => {}
                }
                // The database may be away for a moment; the next round tries again.
                let _ = hub.start_due().await;
            }
        });
    }

    async fn start_due(&self) -> Result<()> {
        #[derive(Deserialize)]
        struct Due {
            items: Vec<ScheduleItem>,
        }
        let due: Due = typed(self.runner_call("due", json!({})).await?)?;
        for item in due.items {
            let next = next(&item.schedule.when, &item.schedule.zone, now_ms());
            let document = json!({ "id": item.id, "due": item.next_at, "nextAt": next });
            // One that does not work must not hold up the others.
            let Ok(started) = self.runner_call("startSchedule", document).await else {
                continue;
            };
            if !started.is_null() {
                self.announce(&typed(started)?, &|_| true);
            }
        }
        Ok(())
    }

    /// Answers an agent, without holding up what else its runner says.
    pub(super) fn asked(&self, connection: &Arc<Connection>, id: u64, thread_id: String, ask: Ask) {
        let (hub, connection) = (self.clone(), connection.clone());
        tokio::spawn(async move {
            let (result, error) = match hub.answer(&connection, &thread_id, ask).await {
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

    async fn answer(&self, connection: &Connection, thread_id: &str, ask: Ask) -> Result<Value> {
        let mut document = json!({ "runnerId": connection.runner_id, "threadId": thread_id });
        if let Ask::AddSchedule { schedule, .. } = &ask {
            document["nextAt"] = json!(first(schedule)?);
        }
        let about = ask.about().unwrap_or(thread_id).to_owned();
        if ask.looks() {
            self.flush(&about).await;
        }
        document["ask"] = json!(ask);
        let _turn = self.lock(&about).await;
        let answer: Answer = typed(self.runner_call("ask", document).await?)?;
        for thread_id in answer.stop {
            connection.send(ToRunner::Stop { thread_id });
        }
        for change in &answer.changes {
            self.announce(change, &|_| true);
        }
        if answer.organized {
            self.tell(&connection.owner_id, None, &LiveEvent::Organized {});
        }
        Ok(answer.result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(text: &str) -> f64 {
        DateTime::parse_from_rfc3339(text)
            .unwrap()
            .timestamp_millis() as f64
    }

    #[test]
    fn times_of_the_day_follow_the_zone() {
        let daily = |hour: u16, days: &[u8]| When::Daily {
            minute: hour * 60,
            days: days.to_vec(),
        };
        let berlin = |when: &When, after: &str| next(when, "Europe/Berlin", at(after)).unwrap();
        // Thursday, nine in the morning in winter.
        let nine = daily(9, &[]);
        let from = "2026-12-24T07:00:00Z";
        assert_eq!(berlin(&nine, from), at("2026-12-24T08:00:00Z"));
        assert_eq!(
            berlin(&nine, "2026-12-24T08:00:00Z"),
            at("2026-12-25T08:00:00Z")
        );
        assert_eq!(berlin(&daily(9, &[0]), from), at("2026-12-28T08:00:00Z"));
        // The same time tomorrow, in summer.
        assert_eq!(
            berlin(&nine, "2026-03-28T09:00:00Z"),
            at("2026-03-29T07:00:00Z")
        );
        // Two in the morning does not exist that day.
        assert_eq!(
            berlin(&daily(2, &[]), "2026-03-28T09:00:00Z"),
            at("2026-03-29T01:00:00Z")
        );
        assert_eq!(next(&nine, "Nowhere", at(from)), None);
    }

    #[test]
    fn a_single_time_must_be_ahead() {
        let mut schedule = Schedule {
            enabled: true,
            when: When::Once { at: 5.0 },
            ..Schedule::default()
        };
        assert!(first(&schedule).is_err());
        schedule.enabled = false;
        assert_eq!(first(&schedule).unwrap(), None);
    }
}
