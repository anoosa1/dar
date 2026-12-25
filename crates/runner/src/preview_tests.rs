use super::*;
use crate::thread::tests::{Setup, setup};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const THREAD: &str = "00000000-0000-4000-8000-0000000000bb";

const PAGE: &str = r#"<!doctype html><title>Shop</title><meta name="viewport" content="width=device-width">
<style>body { margin: 0; font: 16px sans-serif } #cover { position: absolute; inset: 200px 0 auto; height: 60px }</style>
<h1>Shop</h1><p>Two <b>things</b></p>
<label>Name <input id="name" value="old"></label>
<select aria-label="Size"><option>Small</option><option>Large</option></select>
<button id="add" onclick="add()">Add</button>
<a href="/next" target="_blank">Next</a>
<p id="said"></p>
<button style="position:absolute;top:210px">Under</button><div id="cover">On top</div>
<iframe srcdoc="<button onclick='parent.said.textContent = `framed`'>Inner</button>" style="position:absolute;top:300px;left:20px"></iframe>
<div id="from" draggable="true" style="position:absolute;top:500px">Thing</div>
<div id="to" style="position:absolute;top:560px;width:90px;height:40px" ondragover="event.preventDefault()" ondrop="said.textContent = 'dropped'">Here</div>
<input id="file" type="file" style="position:absolute;top:620px" onchange="said.textContent = files[0].name">
<button style="position:absolute;top:660px" onclick="said.textContent = confirm('Really?')">Delete</button>
<div style="height: 3000px"></div>
<script>
const said = document.getElementById("said");
function add() {
  said.textContent = `${document.getElementById("name").value} ${document.querySelector("select").value}`;
  console.log("added", { count: 1 });
}
addEventListener("keydown", (e) => { if (e.key === "k") said.textContent = "entered"; });
</script>"#;

/// A site of two pages.
async fn site() -> u16 {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            tokio::spawn(async move {
                let mut asked = vec![0; 8192];
                let n = stream.read(&mut asked).await.unwrap_or_default();
                let asked = String::from_utf8_lossy(&asked[..n]).into_owned();
                let (status, body) = match asked.split(' ').nth(1).unwrap_or_default() {
                    "/" => ("200 OK", PAGE),
                    "/next" => ("200 OK", "<title>Next</title><h2>Next page</h2>"),
                    _ => ("404 Not Found", "missing"),
                };
                let answer = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(answer.as_bytes()).await;
            });
        }
    });
    port
}

/// Nothing without a browser, such as where packages are built.
fn with_browser() -> Option<Setup> {
    let setup = setup();
    browser(&setup.host.git.environment)?;
    Some(setup)
}

fn heard(setup: &Setup) -> mpsc::UnboundedReceiver<FromRunner> {
    let (send, heard) = mpsc::unbounded_channel();
    *setup.host.link.lock().unwrap() = Some(send);
    heard
}

async fn until<T>(
    heard: &mut mpsc::UnboundedReceiver<FromRunner>,
    wanted: impl Fn(PreviewEvent) -> Option<T>,
) -> T {
    let wait = async {
        loop {
            if let Some(FromRunner::Preview { event, .. }) = heard.recv().await
                && let Some(found) = wanted(event)
            {
                return found;
            }
        }
    };
    let found = tokio::time::timeout(Duration::from_secs(20), wait).await;
    found.expect("the preview says it")
}

/// The number of an element in what the agent reads.
fn number(page: &str, name: &str) -> u64 {
    let line = page
        .lines()
        .find(|l| l.starts_with('[') && l.contains(name));
    let line = line.unwrap_or_else(|| panic!("no {name} in {page}"));
    line[1..line.find(']').unwrap()].parse().unwrap()
}

#[tokio::test]
async fn an_agent_uses_a_page() {
    let Some(setup) = with_browser() else { return };
    let host = &setup.host;
    let port = site().await;
    let tab = host.previews.open(host, THREAD).await.unwrap();
    tab.go(host, &format!("localhost:{port}")).await.unwrap();
    let page = tab.look().await.unwrap();
    for part in [
        "Shop\n",
        "# Shop",
        "Two things",
        "textbox \"Name\" = \"old\"",
        "= \"Small\" of \"Small\", \"Large\"",
        "Window 1280x800",
    ] {
        assert!(page.contains(part), "{part} in {page}");
    }
    let act = async |args: Value| {
        tab.free()?;
        tab.agent_act(&args, &[]).await?;
        tab.look().await
    };
    let by = |name: &str| format!("aria-ref={}", number(&page, name));
    act(json!({ "action": "type", "locator": by("Name"), "text": "new", "clear": true }))
        .await
        .unwrap();
    act(json!({ "action": "type", "selector": "#name", "text": "er" }))
        .await
        .unwrap();
    act(json!({ "action": "select", "locator": by("Size"), "values": ["Large"] }))
        .await
        .unwrap();
    let add = r#"role=button[name="Add"]"#;
    let page = act(json!({ "action": "click", "locator": add }))
        .await
        .unwrap();
    assert!(page.contains("\nnewer Large"), "{page}");
    assert!(page.contains("log: added {count: 1}"), "{page}");
    let page = act(json!({ "action": "press", "key": "k" })).await.unwrap();
    assert!(page.contains("\nentered"), "{page}");
    assert!(!page.contains("console"), "{page}");
    let page = act(json!({ "action": "click", "locator": "text=Inner" }))
        .await
        .unwrap();
    assert!(page.contains("\nframed"), "{page}");
    let covered = act(json!({ "action": "click", "locator": "text=Under" })).await;
    assert!(covered.unwrap_err().message.contains("covered by <div>"));
    let page = act(json!({ "action": "drag", "source": "css=#from", "target": "css=#to" }))
        .await
        .unwrap();
    assert!(page.contains("\ndropped"), "{page}");
    let file = setup.work.join("made.txt");
    std::fs::write(&file, "x").unwrap();
    let upload = json!({ "action": "upload", "locator": "css=#file" });
    tab.agent_act(&upload, &[file]).await.unwrap();
    let limit = Duration::from_secs(5);
    let told = json!({ "text": "made.txt", "locator": "css=#file", "urlIncludes": "localhost" });
    tab.wait_for(&told, limit).await.unwrap();
    let never = tab
        .wait_for(&json!({ "text": "never" }), Duration::from_millis(200))
        .await;
    assert_eq!(never.unwrap_err().code, "timeout");

    // A dialog waits for the agent, and nothing else goes on before.
    let delete = json!({ "action": "click", "locator": "text=Delete" });
    let held = tab.until_dialog(tab.agent_act(&delete, &[])).await.unwrap();
    assert!(held.is_none());
    assert_eq!(tab.dialog().unwrap().message, "Really?");
    assert!(tab.free().unwrap_err().message.contains("preview_dialog"));
    tab.answer(false, None).await.unwrap();
    tab.wait_for(&json!({ "text": "false" }), limit)
        .await
        .unwrap();

    let sum = tab
        .evaluate("Promise.resolve([document.title, 1 + 1])", true)
        .await;
    assert_eq!(sum.unwrap(), json!({ "value": ["Shop", 2] }));
    assert!(tab.evaluate("nothing.at.all", true).await.is_err());
    tab.evaluate("scrollTo(0, 0)", true).await.unwrap();
    let page = act(json!({ "action": "scroll", "deltaY": 500 }))
        .await
        .unwrap();
    assert!(page.contains("scrolled to 500 of"), "{page}");
    // A link for a new tab stays in this one.
    let page = act(json!({ "action": "click", "locator": "text=Next" }))
        .await
        .unwrap();
    assert!(
        page.contains("/next") && page.contains("## Next page"),
        "{page}"
    );
    tab.back(-1).await.unwrap();
    let page = tab.look().await.unwrap();
    assert!(page.contains("# Shop"), "{page}");
    let small = Screen {
        width: 400,
        height: 700,
        mobile: true,
        ..Screen::default()
    };
    tab.resize(host, Some(small));
    assert!(tab.look().await.unwrap().contains("Window 400x700"));
    let old = act(json!({ "action": "click", "locator": "aria-ref=9999" })).await;
    assert!(old.unwrap_err().message.contains("preview_snapshot"));
    let picture = tab.picture("jpeg").await.unwrap();
    assert!(picture.starts_with("/9j/"));
    let free = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let nobody = format!("localhost:{}", free.local_addr().unwrap().port());
    drop(free);
    let refused = tab.go(host, &nobody).await.unwrap_err();
    assert!(
        refused.message.contains("Is the server running?"),
        "{}",
        refused.message
    );
    host.previews.end().await;
}

#[tokio::test]
async fn a_tab_is_recorded_and_pages_are_checked() {
    let Some(setup) = with_browser() else { return };
    let host = &setup.host;
    let port = site().await;
    let tab = host.previews.open(host, THREAD).await.unwrap();
    tab.go(host, &format!("localhost:{port}")).await.unwrap();
    let file = setup.work.join("page.webm");
    assert!(tab.recorded(&file).await.is_err());
    tab.record(host).await.unwrap();
    assert!(tab.record(host).await.is_err());
    for y in [300, 0, 600] {
        tab.evaluate(&format!("scrollTo(0, {y})"), true)
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(400)).await;
    }
    let size = tab.recorded(&file).await.unwrap();
    let video = std::fs::read(&file).unwrap();
    assert_eq!(video.len() as u64, size);
    // The start of every WebM.
    assert!(
        size > 3000 && video.starts_with(&[0x1a, 0x45, 0xdf, 0xa3]),
        "{size}"
    );
    assert!(!tab.records());

    let html = r#"<!doctype html><style>html{margin:0} div{height:300px}</style><div></div>
        <script>console.log("wide", innerWidth); fetch("http://localhost:PORT/").catch(() => console.log("no network"))</script>"#;
    let html = html.replace("PORT", &port.to_string());
    let looked = sheet::look(host, &html, 500, true).await.unwrap();
    assert!((300..400).contains(&looked.height), "{}", looked.height);
    assert!(looked.picture.starts_with("iVBOR"));
    assert!(
        looked.log.contains(&"log: wide 500".to_owned()),
        "{:?}",
        looked.log
    );
    assert!(
        looked.log.contains(&"log: no network".to_owned()),
        "{:?}",
        looked.log
    );
    host.previews.end().await;
}

#[tokio::test]
async fn a_page_of_dar_sees_and_uses_it() {
    let Some(setup) = with_browser() else { return };
    let host = &setup.host;
    let port = site().await;
    let mut heard = heard(&setup);
    let act = |act: PreviewAct| host.previews.act(host, THREAD, act);
    act(PreviewAct::Show { screen: None });
    until(&mut heard, |e| (e == PreviewEvent::Closed).then_some(())).await;

    // It waits for a preview that an agent opens.
    host.previews.open(host, THREAD).await.unwrap();
    until(&mut heard, |e| {
        matches!(e, PreviewEvent::State { .. }).then_some(())
    })
    .await;
    let screen = Screen {
        width: 500,
        height: 400,
        scale: 2.0,
        ..Screen::default()
    };
    act(PreviewAct::Show {
        screen: Some(screen),
    });
    act(PreviewAct::Open {
        url: format!(":{port}"),
    });
    let state = until(&mut heard, |e| match e {
        PreviewEvent::State { state } if state.title == "Shop" && !state.loading => Some(state),
        _ => None,
    })
    .await;
    assert_eq!(state.screen, screen);
    assert!(
        !state.back && state.url.ends_with(&format!(":{port}/")),
        "{state:?}"
    );
    // Without an answer no more than two pictures come.
    let mut pictures = 0;
    tokio::time::sleep(Duration::from_millis(500)).await;
    while heard.try_recv().is_ok() {}
    act(PreviewAct::Seen);
    act(PreviewAct::Seen);
    act(PreviewAct::Wheel {
        x: 100.0,
        y: 100.0,
        dx: 0.0,
        dy: 40.0,
        modifiers: 0,
    });
    tokio::time::sleep(Duration::from_millis(500)).await;
    let mut size = (0, 0);
    while let Ok(message) = heard.try_recv() {
        if let FromRunner::Preview {
            event: PreviewEvent::Picture { data },
            ..
        } = message
        {
            pictures += 1;
            size = jpeg_size(&data);
        }
    }
    assert!(pictures <= UNSEEN, "{pictures}");
    assert_eq!(size, (1000, 800));
    act(PreviewAct::Wheel {
        x: 100.0,
        y: 100.0,
        dx: 0.0,
        dy: -200.0,
        modifiers: 0,
    });
    act(PreviewAct::Seen);
    until(&mut heard, |e| {
        matches!(e, PreviewEvent::Picture { .. }).then_some(())
    })
    .await;

    tokio::time::sleep(Duration::from_millis(300)).await;
    let tab = host.previews.tab(THREAD).unwrap();
    let page = tab.look().await.unwrap();
    let n = number(&page, "Name");
    let at = tab.script(&format!("dar.at({n})")).await.unwrap();
    let (x, y) = (at["x"].as_f64().unwrap(), at["y"].as_f64().unwrap());
    act(PreviewAct::Pick { x, y });
    let element = until(&mut heard, |e| match e {
        PreviewEvent::Picked { element } => Some(element),
        _ => None,
    })
    .await
    .unwrap();
    assert_eq!(element.selector, "#name");
    assert!(element.html.starts_with("<input"), "{}", element.html);
    for clicks in 1..=3 {
        for down in [true, false] {
            act(PreviewAct::Press {
                x,
                y,
                button: Button::Left,
                down,
                clicks,
                modifiers: 0,
            });
        }
    }
    let key = |key: &str, code: &str, key_code, text: &str, modifiers| {
        for down in [true, false] {
            let (key, code, text) = (key.to_owned(), code.to_owned(), text.to_owned());
            act(PreviewAct::Key {
                down,
                key,
                code,
                key_code,
                text,
                modifiers,
            });
        }
    };
    key("h", "KeyH", 72, "h", 0);
    act(PreviewAct::Text {
        text: "ello".into(),
    });
    key("a", "KeyA", 65, "a", CTRL);
    act(PreviewAct::Copy);
    let copied = until(&mut heard, |e| match e {
        PreviewEvent::Copied { text } => Some(text),
        _ => None,
    })
    .await;
    assert_eq!(copied, "hello");

    act(PreviewAct::Open {
        url: format!("localhost:{port}/next"),
    });
    until(&mut heard, |e| match e {
        PreviewEvent::State { state } if state.title == "Next" && state.back => Some(()),
        _ => None,
    })
    .await;
    host.previews.end().await;
    until(&mut heard, |e| (e == PreviewEvent::Closed).then_some(())).await;
}

fn jpeg_size(data: &str) -> (u16, u16) {
    use base64::Engine;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(data)
        .unwrap();
    let mut at = 2;
    loop {
        let two = |i: usize| u16::from_be_bytes([bytes[i], bytes[i + 1]]);
        if (0xc0..=0xc2).contains(&bytes[at + 1]) {
            return (two(at + 7), two(at + 5));
        }
        at += 2 + usize::from(two(at + 2));
    }
}

#[test]
fn addresses_people_type_are_understood() {
    let of = |typed: &str| address(typed).map(|u| u.to_string()).ok();
    for (typed, meant) in [
        ("localhost:5173", "http://localhost:5173/"),
        (":3000/a", "http://localhost:3000/a"),
        ("192.168.1.4:80", "http://192.168.1.4/"),
        ("example.com/x", "https://example.com/x"),
        ("https://example.com", "https://example.com/"),
    ] {
        assert_eq!(of(typed).as_deref(), Some(meant));
    }
    for wrong in [
        "",
        "file:///etc/passwd",
        "javascript:alert(1)",
        "chrome://version",
    ] {
        assert_eq!(of(wrong), None, "{wrong}");
    }
    for here in [
        "http://localhost:9",
        "http://a.localhost:9",
        "http://127.0.0.9:9/",
        "http://[::1]:8/",
        "about:blank",
        "",
    ] {
        assert_eq!(outside(here, None), None);
    }
    assert_eq!(
        outside("https://example.com/a", None).as_deref(),
        Some("example.com")
    );
    assert_eq!(
        outside("http://localhost.example.com", None).as_deref(),
        Some("localhost.example.com")
    );
}

#[test]
fn keys_have_names() {
    let of = |chord: &str| chord_of(chord).map(|(m, key, code, ..)| (m, key, code));
    let said = |m: u8, key: &str, code: &str| Some((m, key.to_owned(), code.to_owned()));
    assert_eq!(of("enter"), said(0, "Enter", "Enter"));
    assert_eq!(of("Control+Shift+k"), said(CTRL | SHIFT, "K", "KeyK"));
    assert_eq!(of("Control++"), said(CTRL, "+", ""));
    assert_eq!(of("F5"), said(0, "F5", "F5"));
    assert_eq!(of("Nothing"), None);
}

#[test]
fn a_server_is_found_by_its_folder() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let here = std::env::current_dir().unwrap();
    assert!(servers(&here).iter().any(|s| s.port == port));
    let other = here.join("src");
    assert!(!servers(&other).iter().any(|s| s.port == port));
    let url = format!("http://localhost:{port}/");
    assert_eq!(outside(&url, Some(&here)), None);
    let asked = Some(format!("localhost:{port}"));
    assert_eq!(
        (outside(&url, Some(&other)), outside(&url, None)),
        (asked.clone(), asked)
    );
}
