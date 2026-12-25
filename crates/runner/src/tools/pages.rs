//! The browser that the agent shares with the user, and pages it shows in the conversation.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use base64::Engine;
use base64::engine::general_purpose::STANDARD as B64;
use dar_agent_protocol::{ApprovalKind, Body, MAX_PAGE_BYTES, Permission, Screen};
use serde_json::{Value, json};
use tokio::time::Instant;

use super::{Answer, Args, Call, Done};
use crate::files::media_type;
use crate::preview::{Tab, address, outside, sheet};
use crate::state::{Result, fail, failure, uuid, write_private};
use crate::thread::Order;

/// Put into every page that is shown: colors, a script that tells its height, and no more.
const HEAD: &str = include_str!("page.html");
const MAX_HTML: u64 = 512 * 1000;

const PRESETS: [(&str, u32, u32); 17] = [
    ("iphone-se", 375, 667),
    ("iphone-xr", 414, 896),
    ("iphone-12-pro", 390, 844),
    ("iphone-14-pro-max", 430, 932),
    ("pixel-7", 412, 915),
    ("samsung-galaxy-s8-plus", 360, 740),
    ("samsung-galaxy-s20-ultra", 412, 915),
    ("ipad-mini", 768, 1024),
    ("ipad-air", 820, 1180),
    ("ipad-pro", 1024, 1366),
    ("surface-pro-7", 912, 1368),
    ("surface-duo", 540, 720),
    ("galaxy-z-fold-5", 344, 882),
    ("asus-zenbook-fold", 853, 1280),
    ("samsung-galaxy-a51-71", 412, 914),
    ("nest-hub", 1024, 600),
    ("nest-hub-max", 1280, 800),
];

pub(super) async fn run(call: &Call) -> Done {
    match call.name.as_str() {
        "html_preview" => check(call).await,
        "html_render" => render(call).await,
        "preview_status" => {
            let tab = call.host.previews.tab(&call.thread_id);
            Ok(tab
                .map_or_else(|| json!({ "tabId": null }), |tab| status(&tab))
                .into())
        }
        "preview_open" => open(call).await,
        "preview_close" => {
            let was = call.host.previews.tab(&call.thread_id).is_some();
            call.host.previews.close(&call.thread_id);
            Ok(json!({ "closed": was }).into())
        }
        _ => {
            let Some(tab) = call.host.previews.tab(&call.thread_id) else {
                return fail("notFound", "No tab is open. Use preview_open.");
            };
            // The user, or a link, may have led to another site.
            visit(call, &tab.state().url).await?;
            let answer = with(call, &tab).await?;
            visit(call, &tab.state().url).await?;
            Ok(answer)
        }
    }
}

async fn with(call: &Call, tab: &Arc<Tab>) -> Done {
    let args = &call.args;
    let host = &call.host;
    if call.name == "preview_dialog" {
        tab.answer(args.is("accept"), args.text("promptText"))
            .await?;
        return Ok(status(tab).into());
    }
    if call.name == "preview_snapshot" && tab.dialog().is_some() {
        return Ok(status(tab).into());
    }
    tab.free()?;
    let limit = args.within(15_000, 60_000);
    match call.name.as_str() {
        "preview_navigate" => {
            let Some(url) = wanted(args)? else {
                return fail("invalidInput", "Give url or target.");
            };
            go(call, tab, &url).await?;
            if args.text("readiness").as_deref() != Some("none") {
                loaded(tab, limit).await;
            }
        }
        "preview_resize" => {
            let now = tab.state().screen;
            let (width, height) = match args.needed("mode")?.as_str() {
                "fill" => (Screen::default().width, Screen::default().height),
                "preset" => {
                    let name = args.needed("preset")?;
                    let Some((_, w, h)) = PRESETS.iter().find(|(n, ..)| *n == name) else {
                        return fail("invalidInput", format!("There is no preset {name}."));
                    };
                    let turned = match args.text("orientation").as_deref() {
                        Some("landscape") => w < h,
                        Some("portrait") => w > h,
                        _ => false,
                    };
                    if turned { (*h, *w) } else { (*w, *h) }
                }
                _ => (
                    args.count("width").unwrap_or(now.width),
                    args.count("height").unwrap_or(now.height),
                ),
            };
            let screen = Screen {
                width,
                height,
                ..now
            };
            tab.resize(host, Some(screen));
        }
        "preview_set_appearance" => {
            let screen = Screen {
                dark: args.needed("colorScheme")? == "dark",
                ..tab.state().screen
            };
            tab.resize(host, Some(screen));
        }
        "preview_snapshot" => return snapshot(call, tab).await,
        "preview_act" => {
            let mut files = Vec::new();
            for path in args.texts("paths") {
                files.push(readable(call, &path).await?);
            }
            let act = tab.until_dialog(tab.agent_act(&args.0, &files));
            match tokio::time::timeout(limit, act).await {
                Ok(done) => done?,
                Err(_) => return fail("timeout", "The page took too long."),
            };
            tab.settle().await;
        }
        "preview_evaluate" => {
            let expression = args.needed("expression")?;
            let wait = args.maybe("awaitPromise").unwrap_or(true);
            let value = tab.until_dialog(tab.evaluate(&expression, wait)).await?;
            return Ok(value.unwrap_or_else(|| status(tab)).into());
        }
        "preview_wait_for" => {
            tab.until_dialog(tab.wait_for(&args.0, limit)).await?;
        }
        "preview_recording_start" => tab.record(host).await?,
        "preview_recording_stop" => {
            let file = capture(call, "webm");
            let size = tab.recorded(&file).await?;
            return Ok(json!({ "path": file, "sizeBytes": size, "mimeType": "video/webm" }).into());
        }
        _ => return call.unknown(),
    }
    Ok(status(tab).into())
}

fn status(tab: &Tab) -> Value {
    let state = tab.state();
    let dialog = tab
        .dialog()
        .map(|d| json!({ "type": d.kind, "message": d.message }));
    json!({
        "tabId": "main", "url": state.url, "title": state.title, "loading": state.loading,
        "error": state.error,
        "viewport": {
            "width": state.screen.width, "height": state.screen.height,
            "mobile": state.screen.mobile,
        },
        "colorScheme": if state.screen.dark { "dark" } else { "light" },
        "dialog": dialog, "recording": tab.records(),
    })
}

/// The address in `url` or `target`.
fn wanted(args: &Args) -> Result<Option<String>> {
    let target = args.inside("target");
    let port = target.as_ref().and_then(|t| t.count("port"));
    let url = match (args.text("url"), target) {
        (Some(url), _) => url,
        (None, None) => return Ok(None),
        (None, Some(target)) => match (target.text("url"), port) {
            (Some(url), _) => url,
            (None, Some(port)) => {
                let protocol = match target.text("protocol").as_deref() {
                    Some("https") => "https",
                    _ => "http",
                };
                let path = target.text("path").unwrap_or_default();
                format!(
                    "{protocol}://localhost:{port}/{}",
                    path.trim_start_matches('/')
                )
            }
            _ => return fail("invalidInput", "target needs port."),
        },
    };
    Ok(Some(address(&url)?.to_string()))
}

async fn open(call: &Call) -> Done {
    let url = wanted(&call.args)?;
    if let Some(url) = &url {
        visit(call, url).await?;
    }
    let tab = call.host.previews.open(&call.host, &call.thread_id).await?;
    tab.free()?;
    if let Some(url) = url {
        go(call, &tab, &url).await?;
        loaded(&tab, Duration::from_secs(15)).await;
        visit(call, &tab.state().url).await?;
    }
    Ok(status(&tab).into())
}

async fn go(call: &Call, tab: &Tab, url: &str) -> Result<()> {
    visit(call, url).await?;
    tab.until_dialog(tab.go(&call.host, url)).await.map(|_| ())
}

async fn loaded(tab: &Tab, limit: Duration) {
    let until = Instant::now() + limit;
    tokio::time::sleep(Duration::from_millis(100)).await;
    while tab.state().loading && tab.dialog().is_none() && Instant::now() < until {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// Servers of the thread's folder are open to its agent; the user decides about other pages.
async fn visit(call: &Call, url: &str) -> Result<()> {
    let work = call.about().await?.work;
    let Some(name) = outside(
        url,
        Some(&work)
            .filter(|w| !w.as_os_str().is_empty())
            .map(PathBuf::as_path),
    ) else {
        return Ok(());
    };
    let title = format!("Open {name} in the preview");
    call.leave(ApprovalKind::Network, title, url.to_owned(), name)
        .await
}

/// A new file for something the agent keeps of a page. It goes with the thread.
fn capture(call: &Call, kind: &str) -> PathBuf {
    let folder = call.host.paths.captures(&call.thread_id);
    folder.join(format!("{}.{kind}", &uuid()[..8]))
}

async fn snapshot(call: &Call, tab: &Tab) -> Done {
    let args = &call.args;
    let Some(text) = tab.until_dialog(tab.look()).await? else {
        return Ok(status(tab).into());
    };
    let mut answer = status(tab);
    answer["accessibilityTree"] = json!(text);
    if args.is("save") {
        let picture = tab.picture("png").await?;
        let file = capture(call, "png");
        let bytes = B64.decode(picture).unwrap_or_default();
        write_private(&file, &bytes).map_err(|e| failure("notWritable", e.to_string()))?;
        answer["screenshotPath"] = json!(file);
    }
    let picture = match args.is("includeImage") {
        true => Some((tab.picture("jpeg").await?, "image/jpeg")),
        false => None,
    };
    Ok(Answer {
        value: answer,
        picture,
    })
}

/// A file the agent names, if it may have it: in its workspace, among what it captured, or in
/// the folder for temporary files.
async fn readable(call: &Call, path: &str) -> Result<PathBuf> {
    let about = call.about().await?;
    let missing = || failure("notFound", format!("There is no file {path}."));
    let real = std::fs::canonicalize(about.work.join(path)).map_err(|_| missing())?;
    let real_of = |p: &Path| std::fs::canonicalize(p).ok();
    let paths = &call.host.paths;
    let own = [
        real_of(&about.work),
        real_of(&paths.captures(&call.thread_id)),
        real_of(&std::env::temp_dir()),
        real_of(Path::new("/tmp")),
    ];
    let inside = own.iter().flatten().any(|folder| real.starts_with(folder));
    let private = real_of(&paths.state).is_some_and(|state| real.starts_with(state));
    let full = about.settings.permission == Permission::Full && !private;
    match (real.is_file(), inside || full) {
        (false, _) => Err(missing()),
        (true, true) => Ok(real),
        (true, false) => fail(
            "denied",
            format!("{path} is outside of this thread's workspace. Copy it there first."),
        ),
    }
}

/// The page of the arguments, complete and with its pictures inside.
async fn page(call: &Call) -> Result<String> {
    let args = &call.args;
    let html = match (args.text("html"), args.text("path")) {
        (Some(html), None) => html,
        (None, Some(path)) => {
            let file = readable(call, &path).await?;
            if std::fs::metadata(&file).map_or(0, |m| m.len()) > MAX_HTML {
                return fail("tooLarge", "The page is larger than 512 KB.");
            }
            std::fs::read_to_string(&file).map_err(|e| failure("notFound", e.to_string()))?
        }
        _ => return fail("invalidInput", "Give either html or path."),
    };
    if grows(&html) {
        return fail(
            "invalidInput",
            "The page has a height in vh, which grows with its frame. Let the content set the height.",
        );
    }
    let mut whole = String::with_capacity(html.len());
    let mut rest = html.as_str();
    while let Some((at, path)) = picture(rest) {
        let file = readable(call, path).await?;
        let kind = media_type(path);
        let bytes = std::fs::read(&file).map_err(|e| failure("notFound", e.to_string()))?;
        if !kind.starts_with("image/") || bytes.len() > MAX_PAGE_BYTES {
            return fail(
                "tooLarge",
                format!("{path} is no picture, or too large to be shown."),
            );
        }
        whole.push_str(&rest[..at]);
        whole.push_str(&format!("data:{kind};base64,{}", B64.encode(bytes)));
        rest = &rest[at + rest[at..].find(path).unwrap_or(0) + path.len()..];
    }
    whole.push_str(rest);
    let whole = complete(&whole);
    if whole.len() > MAX_PAGE_BYTES {
        let (is, most) = (whole.len() / 1024, MAX_PAGE_BYTES / 1024);
        return fail(
            "tooLarge",
            format!("The page has {is} KiB with its pictures; {most} KiB can be shown."),
        );
    }
    Ok(whole)
}

/// With Dar's part at the start of the head, where the page's own rules win over it.
fn complete(html: &str) -> String {
    let lower = html.to_ascii_lowercase();
    let after = |tag: &str| {
        let start = lower.find(tag)?;
        lower[start..].find('>').map(|end| start + end + 1)
    };
    let end = ["<head>", "<head ", "<html"]
        .iter()
        .find_map(|tag| after(tag));
    match end.or_else(|| after("<!doctype")) {
        Some(at) => format!("{}{HEAD}{}", &html[..at], &html[at..]),
        None => format!("<!doctype html>{HEAD}{html}"),
    }
}

/// Whether a size is given as a part of the window's height.
fn grows(html: &str) -> bool {
    let lower = html.to_ascii_lowercase();
    lower.match_indices("vh").any(|(at, _)| {
        let before = lower[..at].trim_end_matches(['s', 'l', 'd']);
        let after = lower[at + 2..].chars().next();
        before.ends_with(|c: char| c.is_ascii_digit())
            && !after.is_some_and(|c| c.is_ascii_alphanumeric())
    })
}

/// The first picture that a page takes from a file: where its address starts, and the path.
fn picture(html: &str) -> Option<(usize, &str)> {
    let starts = ["src=\"", "src='", "url(\"", "url('", "url("];
    let found = starts.iter().filter_map(|start| {
        html.match_indices(start).find_map(|(at, _)| {
            let from = at + start.len();
            let rest = &html[from..];
            let plain = rest.strip_prefix("file://").unwrap_or(rest);
            if !plain.starts_with('/') || plain.starts_with("//") {
                return None;
            }
            let end = plain.find(['"', '\'', ')', '\n', '<'])?;
            Some((from, &plain[..end]))
        })
    });
    found.min_by_key(|(at, _)| *at)
}

async fn check(call: &Call) -> Done {
    let html = page(call).await?;
    let width = call.args.count("width").unwrap_or(728).clamp(240, 1600);
    let dark = match call.args.text("appearance") {
        Some(appearance) => appearance == "dark",
        None => false,
    };
    let looked = sheet::look(&call.host, &html, width, dark).await?;
    Ok(Answer {
        value: json!({
            "contentHeight": looked.height, "width": width, "console": looked.log,
            "next": "When it looks right, call html_render with contentHeight as height.",
        }),
        picture: Some((looked.picture, "image/png")),
    })
}

async fn render(call: &Call) -> Done {
    let title = call.args.needed("title")?;
    let html = page(call).await?;
    let height = call.args.count("height").unwrap_or(400).clamp(80, 2000);
    let title: String = title
        .chars()
        .filter(|c| !c.is_control())
        .take(200)
        .collect();
    call.order(Order::Show(Body::Page {
        title,
        html,
        height,
    }));
    Ok(json!({ "shown": true }).into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pages_get_their_colors_before_their_own_rules() {
        let whole = complete("<!DOCTYPE html><html lang=en><HEAD><title>x</title></HEAD>");
        let (head, title) = (
            whole.find("--chart-1").unwrap(),
            whole.find("<title>").unwrap(),
        );
        assert!(whole.starts_with("<!DOCTYPE html><html lang=en><HEAD>") && head < title);
        assert!(complete("<p>x</p>").starts_with("<!doctype html><meta"));
        assert!(complete("<html><body>x").starts_with("<html><meta"));
        assert!(HEAD.len() < 12_000);
    }

    #[test]
    fn heights_that_grow_are_found() {
        for wrong in ["height:100vh", "min-height: 50.5dvh;", "calc(100svh - 1px)"] {
            assert!(grows(wrong), "{wrong}");
        }
        for right in ["height:100px", "vh", "x1vhs", "a vh b"] {
            assert!(!grows(right), "{right}");
        }
    }

    #[test]
    fn pictures_from_files_are_found() {
        let page = r#"<img src="https://x/a.png"><i style="background:url(/b c.png)"></i><img src="file:///d.png">"#;
        let (at, path) = picture(page).unwrap();
        assert_eq!((path, &page[at..at + 2]), ("/b c.png", "/b"));
        let rest = &page[at + path.len()..];
        assert_eq!(picture(rest).unwrap().1, "/d.png");
        assert_eq!(picture("<img src='data:x'><img src='//host/x'>"), None);
    }
}
