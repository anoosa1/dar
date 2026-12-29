//! Pictures that belong to a chat but are not attachments: link previews, embeds, custom emoji,
//! stickers and GIFs. The server fetches them, so a client only ever talks to Dar, and keeps
//! them in a folder it may empty at any time.

use std::collections::HashMap;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime};

use axum::http::{HeaderMap, Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use base64::Engine;
use base64::engine::general_purpose::STANDARD as B64;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::blobs::send_local_file;
use crate::error::{AppError, Result};
use crate::net::{FetchOptions, safe_fetch};
use crate::news::html::{Token, text_of, tokenize};

use super::outgoing::Work;

const PICTURE_BYTES: u64 = 16 * 1024 * 1024;
const PAGE_BYTES: u64 = 5 * 1024 * 1024;
/// What the folder may hold before the pictures unused for longest go.
const FOLDER_BYTES: u64 = 512 * 1024 * 1024;
const PREVIEW_AGE: Duration = Duration::from_secs(10 * 60);
/// People change their pictures rarely, and say so while Dar is connected.
const PERSON_AGE: Duration = Duration::from_secs(24 * 3600);
const PERSON_RETRY: Duration = Duration::from_secs(5 * 60);
/// WhatsApp puts this picture into the message itself.
const THUMB_BYTES: usize = 24 * 1024;

pub(crate) struct Pictures {
    folder: PathBuf,
    downloads: PathBuf,
    allow_private: bool,
    previews: Mutex<HashMap<String, (Instant, Value)>>,
    /// Until when it is known whether someone has a picture.
    people: Mutex<HashMap<String, (Instant, bool)>>,
    /// WhatsApp minds many questions at once.
    asking: tokio::sync::Semaphore,
}

/// The type a file really has; only pictures and short videos are shown.
fn sniff(bytes: &[u8]) -> Option<&'static str> {
    let brand = bytes.get(4..12).unwrap_or_default();
    match bytes {
        [0x89, b'P', b'N', b'G', ..] => Some("image/png"),
        [0xff, 0xd8, 0xff, ..] => Some("image/jpeg"),
        [b'G', b'I', b'F', b'8', ..] => Some("image/gif"),
        [
            b'R',
            b'I',
            b'F',
            b'F',
            _,
            _,
            _,
            _,
            b'W',
            b'E',
            b'B',
            b'P',
            ..,
        ] => Some("image/webp"),
        [0x1a, 0x45, 0xdf, 0xa3, ..] => Some("video/webm"),
        _ if brand == b"ftypavif" => Some("image/avif"),
        _ if brand.starts_with(b"ftyp") => Some("video/mp4"),
        _ => None,
    }
}

/// Where Discord's search says its GIFs are.
pub(crate) fn gif_host(address: &str) -> bool {
    url::Url::parse(address).is_ok_and(|u| {
        u.scheme() == "https"
            && u.host_str().is_some_and(|host| {
                [
                    "discordapp.net",
                    "discordapp.com",
                    "tenor.com",
                    "tenor.co",
                    "giphy.com",
                    "klipy.com",
                ]
                .iter()
                .any(|known| host == *known || host.ends_with(&format!(".{known}")))
            })
    })
}

fn gone() -> AppError {
    AppError::with("notFound", 404, "This picture is not available.")
}

impl Pictures {
    pub fn open(root: &Path, allow_private: bool) -> std::io::Result<Self> {
        let folder = root.join("chat-pictures");
        std::fs::create_dir_all(&folder)?;
        std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o700))?;
        Ok(Self {
            folder,
            downloads: root.join("chat-downloads"),
            allow_private,
            previews: Mutex::new(HashMap::new()),
            people: Mutex::new(HashMap::new()),
            asking: tokio::sync::Semaphore::new(3),
        })
    }

    /// Keeps bytes under their name and says what they are.
    async fn keep(&self, name: &str, bytes: &[u8]) -> Result<(PathBuf, &'static str)> {
        let kind = sniff(bytes).ok_or_else(gone)?;
        let path = self.folder.join(name);
        let part = self.folder.join(format!("{}.part", crate::auth::uuid()));
        let stored = async {
            tokio::fs::write(&part, bytes).await?;
            tokio::fs::rename(&part, &path).await
        }
        .await;
        if stored.is_err() {
            let _ = tokio::fs::remove_file(&part).await;
            return Err(AppError::internal());
        }
        Ok((path, kind))
    }

    /// A picture from the internet, fetched once.
    async fn remote(&self, address: &str) -> Result<(PathBuf, &'static str)> {
        let name = format!("{:x}", Sha256::digest(address.as_bytes()));
        let path = self.folder.join(&name);
        if let Ok(file) = std::fs::File::open(&path) {
            use std::io::Read;
            let mut head = [0u8; 16];
            let read = (&file).read(&mut head).unwrap_or(0);
            if let Some(kind) = sniff(&head[..read]) {
                // Its age says when it was last used.
                let _ = file.set_modified(SystemTime::now());
                return Ok((path, kind));
            }
        }
        let bytes = self.fetch(address).await?;
        self.keep(&name, &bytes).await
    }

    async fn fetch(&self, address: &str) -> Result<Vec<u8>> {
        let response = safe_fetch(
            address,
            &FetchOptions {
                accept: "image/avif,image/webp,image/png,image/jpeg,image/gif,video/mp4;q=0.9",
                max_bytes: PICTURE_BYTES,
                timeout: Duration::from_secs(20),
                allow_private: self.allow_private,
                ..Default::default()
            },
        )
        .await?;
        if response.status != 200 {
            return Err(gone());
        }
        Ok(response.body.to_vec())
    }

    fn person_file(account_id: &str, id: &str) -> String {
        let key = Sha256::digest(format!("{account_id}/{id}").as_bytes());
        format!("person-{key:x}")
    }

    /// Someone has another picture now.
    pub fn changed(&self, account_id: &str, id: &str) {
        let name = Self::person_file(account_id, id);
        self.people.lock().expect("people").remove(&name);
    }

    /// The picture of a person, a group or a server, or nothing when there is none. `ask` gives
    /// its address, which is empty when there is none.
    pub async fn person(
        &self,
        method: &Method,
        headers: &HeaderMap,
        account_id: &str,
        id: &str,
        ask: impl Future<Output = Result<String>>,
    ) -> Result<Response> {
        let name = Self::person_file(account_id, id);
        let known = || {
            let people = self.people.lock().expect("people");
            let known = people
                .get(&name)
                .filter(|(until, _)| *until > Instant::now());
            known.map(|(_, there)| *there)
        };
        let mut there = known();
        if there.is_none() {
            let _turn = self.asking.acquire().await;
            there = known();
            if there.is_none() {
                let path = self.folder.join(&name);
                let (age, found) = match ask.await {
                    Ok(address) if address.is_empty() => {
                        let _ = tokio::fs::remove_file(&path).await;
                        (PERSON_AGE, false)
                    }
                    Ok(address) => match self.fetch(&address).await {
                        Ok(bytes) => {
                            let kept = self.keep(&name, &bytes).await;
                            (PERSON_AGE, kept.is_ok())
                        }
                        Err(_) => (PERSON_RETRY, path.exists()),
                    },
                    // Without a connection the last picture is better than none.
                    Err(_) => (PERSON_RETRY, path.exists()),
                };
                let mut people = self.people.lock().expect("people");
                if people.len() > 20_000 {
                    people.clear();
                }
                people.insert(name.clone(), (Instant::now() + age, found));
                there = Some(found);
            }
        }
        let path = self.folder.join(&name);
        if there == Some(true)
            && let Ok(bytes) = tokio::fs::read(&path).await
            && let Some(kind) = sniff(&bytes)
        {
            let etag = format!("\"{:x}\"", Sha256::digest(&bytes));
            return send_local_file(method, headers, &path, kind, &etag, "private, max-age=3600")
                .await
                .map_err(|_| gone());
        }
        if there == Some(true) {
            self.changed(account_id, id);
        }
        // Not an error: most pages show many people, and some have no picture.
        let quiet = [(header::CACHE_CONTROL, "private, max-age=600")];
        Ok((StatusCode::NO_CONTENT, quiet).into_response())
    }

    async fn send(
        method: &Method,
        headers: &HeaderMap,
        (path, kind): (PathBuf, &str),
    ) -> Result<Response> {
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        send_local_file(
            method,
            headers,
            &path,
            kind,
            &format!("\"{name}\""),
            "private, max-age=604800",
        )
        .await
        .map_err(|_| gone())
    }

    pub async fn serve(
        &self,
        method: &Method,
        headers: &HeaderMap,
        address: &str,
    ) -> Result<Response> {
        if address.is_empty() {
            return Err(gone());
        }
        Self::send(method, headers, self.remote(address).await?).await
    }

    /// A small picture that came inside a message, in base64.
    pub async fn serve_thumb(
        &self,
        method: &Method,
        headers: &HeaderMap,
        thumb: &str,
    ) -> Result<Response> {
        let bytes = B64.decode(thumb).map_err(|_| gone())?;
        let name = format!("{:x}", Sha256::digest(&bytes));
        Self::send(method, headers, self.keep(&name, &bytes).await?).await
    }

    /// What a page says about itself as a card, or nothing when it says nothing.
    pub async fn preview(&self, address: &str) -> Value {
        {
            let mut known = self.previews.lock().expect("previews");
            known.retain(|_, (at, _)| at.elapsed() < PREVIEW_AGE);
            if let Some((_, card)) = known.get(address) {
                return card.clone();
            }
        }
        let options = FetchOptions {
            accept: "text/html,application/xhtml+xml",
            max_bytes: PAGE_BYTES,
            timeout: Duration::from_secs(10),
            allow_private: self.allow_private,
            ..Default::default()
        };
        let card = match safe_fetch(address, &options).await {
            Ok(page) if page.status == 200 && page.content_type.contains("html") => {
                read_card(address, &page.url, &String::from_utf8_lossy(&page.body))
            }
            _ => Value::Null,
        };
        let mut known = self.previews.lock().expect("previews");
        if known.len() < 500 {
            known.insert(address.to_owned(), (Instant::now(), card.clone()));
        }
        card
    }

    /// The same card for WhatsApp, with its picture inside.
    pub async fn card_to_send(&self, address: &str) -> Option<Value> {
        let mut card = self.preview(address).await;
        if card.is_null() {
            return None;
        }
        if let Some(image) = card["image"].as_str().map(str::to_owned)
            && let Ok((path, kind)) = self.remote(&image).await
            && kind.starts_with("image/")
            && let Ok(work) = Work::new(&self.downloads)
        {
            for (edge, quality) in [(300, 60), (160, 50)] {
                if let Some(small) = work.jpeg(&path, edge, quality, "card.jpg").await
                    && let Ok(bytes) = tokio::fs::read(small).await
                    && bytes.len() <= THUMB_BYTES
                {
                    card["thumb"] = json!(B64.encode(bytes));
                    break;
                }
            }
        }
        Some(card)
    }

    /// Removes the pictures unused for longest when the folder has grown too large.
    pub fn trim(&self) {
        let mut files: Vec<(SystemTime, u64, PathBuf)> = std::fs::read_dir(&self.folder)
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|e| {
                let meta = e.metadata().ok()?;
                Some((meta.modified().ok()?, meta.len(), e.path()))
            })
            .collect();
        let mut total: u64 = files.iter().map(|f| f.1).sum();
        files.sort();
        for (_, size, path) in files {
            if total <= FOLDER_BYTES {
                break;
            }
            if std::fs::remove_file(path).is_ok() {
                total -= size;
            }
        }
    }
}

fn read_card(address: &str, base: &str, html: &str) -> Value {
    let mut said: HashMap<String, String> = HashMap::new();
    let (mut title, mut in_title) = (String::new(), false);
    for token in tokenize(html, 20_000) {
        match token {
            Token::Open { name, attrs, .. } if name == "meta" => {
                let key = attrs.get("property").or(attrs.get("name"));
                if let (Some(key), Some(content)) = (key, attrs.get("content"))
                    && !content.trim().is_empty()
                {
                    said.entry(key.to_ascii_lowercase())
                        .or_insert_with(|| content.clone());
                }
            }
            Token::Open { name, .. } if name == "title" => in_title = title.is_empty(),
            Token::Open { name, .. } if name == "body" => break,
            Token::Text(text) if in_title => title.push_str(&text),
            Token::Close(name) if name == "title" => in_title = false,
            _ => {}
        }
    }
    let first = |keys: &[&str], max: usize| {
        keys.iter()
            .find_map(|k| said.get(*k))
            .map(|v| text_of(v, max))
            .unwrap_or_default()
    };
    let mut name = first(&["og:title", "twitter:title"], 300);
    if name.is_empty() {
        name = text_of(&title, 300);
    }
    if name.is_empty() {
        return Value::Null;
    }
    let host = url::Url::parse(base)
        .ok()
        .and_then(|u| {
            u.host_str()
                .map(|h| h.trim_start_matches("www.").to_owned())
        })
        .unwrap_or_default();
    let site = first(&["og:site_name"], 100);
    let mut card = json!({ "kind": "link", "url": address, "title": name, "site": if site.is_empty() { host } else { site },
        "text": first(&["og:description", "twitter:description", "description"], 500) });
    let picture = ["og:image:secure_url", "og:image", "twitter:image"]
        .iter()
        .find_map(|k| said.get(*k))
        .and_then(|link| url::Url::parse(base).ok()?.join(link.trim()).ok())
        .filter(|u| matches!(u.scheme(), "http" | "https"));
    if let Some(picture) = picture {
        card["image"] = json!(picture.to_string());
    }
    card
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_page_describes_itself() {
        let page = r#"<html><head><title>Plain &amp; simple</title><meta property="og:title" content="A &quot;story&quot;">
            <meta name="description" content="What it is about"><meta property="og:image" content="/p.png"></head><body><title>No</title></body>"#;
        let card = read_card("https://e.example/a", "https://www.e.example/b/", page);
        assert_eq!(card["title"], "A \"story\"");
        assert_eq!(card["text"], "What it is about");
        assert_eq!(card["site"], "e.example");
        assert_eq!(card["url"], "https://e.example/a");
        assert_eq!(card["image"], "https://www.e.example/p.png");
        assert_eq!(
            read_card(
                "u",
                "https://e.example/",
                "<title>Plain &amp; simple</title>"
            )["title"],
            "Plain & simple"
        );
        assert!(read_card("u", "https://e.example/", "<p>Nothing</p>").is_null());
    }

    #[test]
    fn only_pictures_and_videos_are_shown() {
        assert_eq!(sniff(b"\x89PNG\r\n\x1a\n"), Some("image/png"));
        assert_eq!(sniff(b"\0\0\0\x20ftypisom"), Some("video/mp4"));
        assert_eq!(sniff(b"\0\0\0\x20ftypavif"), Some("image/avif"));
        assert_eq!(sniff(b"<svg xmlns="), None);
        assert_eq!(sniff(b""), None);
        assert!(gif_host("https://media.tenor.co/x.mp4"));
        assert!(!gif_host("https://eviltenor.co/x.mp4"));
        assert!(!gif_host("http://media.tenor.co/x.mp4"));
    }
}
