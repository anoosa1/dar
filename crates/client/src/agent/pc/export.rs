//! A thread as a Markdown document.

use dar_agent_protocol::{Body, Entry};

use super::entries::from_words;
use crate::agent::workspace::locale_string;

/// Longer than any fence inside the text.
fn fenced(text: &str) -> String {
    let mut fence = "```".to_owned();
    while text.contains(&fence) {
        fence.push('`');
    }
    format!("{fence}\n{}\n{fence}", text.trim_end())
}

/// What a step did, without its output.
fn step(body: &Body) -> Option<String> {
    Some(match body {
        Body::Command { command, .. } => format!("Ran:\n\n{}", fenced(command)),
        Body::Edit { files } => {
            let list = files.iter().map(|f| format!("- `{}`", f.path));
            format!("Edited:\n\n{}", list.collect::<Vec<_>>().join("\n"))
        }
        Body::Tool { name, summary, .. } => format!("Used {name}: {summary}"),
        Body::Page { title, .. } => format!("Showed a page: {title}"),
        _ => return None,
    })
}

pub fn markdown(title: &str, project: &str, entries: &[Entry]) -> String {
    let mut parts = vec![format!("# {title}"), format!("Project: {project}")];
    let mut agent = false;
    for entry in entries.iter().filter(|e| e.parent.is_none()) {
        if let Body::User { text, origin, .. } = &entry.body {
            let who = origin.as_ref().map_or("You".into(), from_words);
            parts.push(format!(
                "## {who} \u{b7} {}\n\n{text}",
                locale_string(entry.created_at)
            ));
            agent = false;
            continue;
        }
        let text = match &entry.body {
            Body::Text { text } => Some(text.clone()),
            Body::Plan { text } => Some(format!("Plan:\n\n{text}")),
            Body::Notice { text } => Some(format!("_{text}_")),
            body => step(body),
        };
        let Some(text) = text else { continue };
        if !agent {
            parts.push(format!(
                "## Agent \u{b7} {}",
                locale_string(entry.created_at)
            ));
            agent = true;
        }
        parts.push(text);
    }
    parts.join("\n\n") + "\n"
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_fence_is_longer_than_those_inside() {
        assert_eq!(fenced("a\n"), "```\na\n```");
        assert_eq!(fenced("```x```"), "````\n```x```\n````");
    }
}
