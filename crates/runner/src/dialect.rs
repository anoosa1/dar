//! What every agent program has in common: it talks in JSON lines, and a dialect turns those
//! into entries. Dialects do no input or output themselves.

use std::path::Path;

use dar_agent_protocol::{
    Body, Change, Context, EntryStatus, FileEdit, MAX_TEXT_BYTES, Outcome, Reply, Settings, Usage,
    head,
};
use serde_json::Value;

pub struct Image {
    pub path: String,
    pub media_type: String,
    /// Base64.
    pub data: String,
}

/// A user message for the agent.
pub struct Say {
    pub id: String,
    pub text: String,
    pub images: Vec<Image>,
    pub settings: Settings,
}

#[derive(Debug, PartialEq)]
pub enum Event {
    /// A new entry, or a new version of one.
    Entry {
        id: String,
        parent: Option<String>,
        status: EntryStatus,
        body: Body,
    },
    /// The agent took up a message, or works again on its own.
    Began {
        message: Option<String>,
    },
    Ended {
        outcome: Outcome,
        error: String,
        usage: Option<Usage>,
    },
    /// The provider's name for this conversation; `None` when it does not know it any more.
    Session(Option<String>),
    Context(Context),
    /// Usage windows, in the form `limits` answers.
    Limits(Vec<Value>),
}

/// What a dialect wants done.
#[derive(Default)]
pub struct Out {
    /// For the program's input.
    pub lines: Vec<Value>,
    pub events: Vec<Event>,
}

impl Out {
    pub fn line(&mut self, line: Value) {
        self.lines.push(line);
    }

    pub fn event(&mut self, event: Event) {
        self.events.push(event);
    }

    pub fn entry(&mut self, id: &str, parent: Option<&str>, status: EntryStatus, body: Body) {
        self.event(Event::Entry {
            id: id.to_owned(),
            parent: parent.map(str::to_owned),
            status,
            body,
        });
    }
}

pub trait Dialect: Send + Sync {
    /// The first lines after the program started.
    fn start(&mut self, out: &mut Out);
    /// Starts a turn, or joins the running one.
    fn say(&mut self, say: Say, out: &mut Out);
    /// The user's answer to a waiting entry.
    fn reply(&mut self, entry_id: &str, reply: Reply, out: &mut Out);
    /// Asks the agent to end the turn.
    fn stop(&mut self, out: &mut Out);
    fn line(&mut self, line: Value, out: &mut Out);
    /// Work goes on although no turn runs, so the program must stay.
    fn busy(&self) -> bool {
        false
    }
    /// The agent's names of its commands that run in the background.
    fn tasks(&self) -> Vec<String> {
        Vec::new()
    }
}

pub fn text(value: &Value, name: &str) -> String {
    value[name].as_str().unwrap_or_default().to_owned()
}

/// The items of an array; none when it is something else.
pub fn list(value: &Value) -> impl Iterator<Item = &Value> {
    value.as_array().into_iter().flatten()
}

pub fn some_text(value: &Value, name: &str) -> Option<String> {
    value[name]
        .as_str()
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

/// A path relative to the workspace, when it is inside.
pub fn relative(work: &Path, path: &str) -> String {
    match Path::new(path).strip_prefix(work) {
        Ok(rest) if !rest.as_os_str().is_empty() => rest.to_string_lossy().into_owned(),
        _ => path.to_owned(),
    }
}

/// The first line of a text, short enough for a heading.
pub fn one_line(text: &str) -> String {
    let line = text.lines().find(|l| !l.trim().is_empty()).unwrap_or("");
    let short = head(line.trim(), 300);
    if short.len() < line.trim().len() {
        format!("{short}…")
    } else {
        short.to_owned()
    }
}

pub fn pretty(value: &Value) -> String {
    match value {
        Value::Null => String::new(),
        Value::String(s) => s.clone(),
        Value::Object(o) if o.is_empty() => String::new(),
        other => serde_json::to_string_pretty(other).unwrap_or_default(),
    }
}

/// An edit with its lines counted.
pub fn file_edit(path: String, change: Change, diff: String) -> FileEdit {
    let count = |sign: char| {
        diff.lines()
            .filter(|l| l.starts_with(sign))
            .count()
            .try_into()
            .unwrap_or(u32::MAX)
    };
    FileEdit {
        path,
        change,
        added: count('+'),
        removed: count('-'),
        diff,
    }
}

fn signed(sign: char, lines: &[&str]) -> String {
    lines.iter().map(|l| format!("{sign}{l}\n")).collect()
}

/// The hunk of a whole file that was added or deleted.
pub fn whole(change: Change, text: &str) -> String {
    let lines: Vec<&str> = text.lines().collect();
    let n = lines.len();
    match change {
        _ if n == 0 => String::new(),
        Change::Deleted => format!("@@ -1,{n} +0,0 @@\n{}", signed('-', &lines)),
        _ => format!("@@ -0,0 +1,{n} @@\n{}", signed('+', &lines)),
    }
}

/// The hunk of a text put in place of another, somewhere in a file: it has no line numbers.
pub fn replaced(old: &str, new: &str) -> String {
    let (old, new): (Vec<&str>, Vec<&str>) = (old.lines().collect(), new.lines().collect());
    let same = |(a, b): &(&&str, &&str)| a == b;
    let before = old.iter().zip(&new).take_while(same).count();
    let (old_rest, new_rest) = (&old[before..], &new[before..]);
    let after = old_rest
        .iter()
        .rev()
        .zip(new_rest.iter().rev())
        .take_while(same)
        .count();
    let (gone, kept) = old_rest.split_at(old_rest.len() - after);
    format!(
        "@@ @@\n{}{}{}{}",
        signed(' ', &old[..before]),
        signed('-', gone),
        signed('+', &new_rest[..new_rest.len() - after]),
        signed(' ', kept),
    )
}

/// Keeps the diffs of one entry within its limit; the counts stay those of the whole change.
pub fn limit_diffs(files: &mut [FileEdit]) {
    let mut left = MAX_TEXT_BYTES;
    for file in files {
        if file.diff.len() > left {
            let kept = head(&file.diff, left);
            let end = kept.rfind('\n').map_or(0, |i| i + 1);
            file.diff.truncate(end);
        }
        left = left.saturating_sub(file.diff.len());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_replaced_text_shows_only_what_differs() {
        assert_eq!(
            replaced("a\nb\nc\n", "a\nx\ny\nc\n"),
            "@@ @@\n a\n-b\n+x\n+y\n c\n"
        );
        assert_eq!(replaced("one\n", "one\ntwo\n"), "@@ @@\n one\n+two\n");
        assert_eq!(replaced("a\na\n", "a\n"), "@@ @@\n a\n-a\n");
        assert_eq!(replaced("", "new"), "@@ @@\n+new\n");
        assert_eq!(whole(Change::Deleted, "a\nb"), "@@ -1,2 +0,0 @@\n-a\n-b\n");
        assert_eq!(whole(Change::Added, ""), "");
    }

    #[test]
    fn long_diffs_end_at_a_line_and_keep_their_counts() {
        let long = whole(Change::Added, &"word\n".repeat(MAX_TEXT_BYTES / 4));
        let mut files = [
            file_edit("a".into(), Change::Added, long),
            file_edit("b".into(), Change::Added, "+x\n".into()),
        ];
        let added = files[0].added;
        limit_diffs(&mut files);
        assert!(files[0].diff.len() <= MAX_TEXT_BYTES);
        assert!(files[0].diff.ends_with("+word\n"));
        assert_eq!(files[0].added, added);
    }
}
