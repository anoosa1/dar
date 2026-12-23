//! What a media file is, from its sidecar `.nfo`, folder and file names, and embedded tags.
//! An uncertain name is still shown, with `matched` left empty so it is listed as unmatched.

use std::sync::LazyLock;

use regex::Regex;
use serde_json::{Map, Value, json};

use super::job::{Job, Sidecar};

fn re(pattern: &str) -> Regex {
    Regex::new(pattern).expect("pattern")
}

static YEAR: LazyLock<Regex> =
    LazyLock::new(|| re(r"(?:^|[\s(\[{])((?:19|20)\d{2})(?:$|[\s)\]}])"));
static BRACKETED_YEAR: LazyLock<Regex> = LazyLock::new(|| re(r"[(\[{]((?:19|20)\d{2})[)\]}]"));
/// Where a release name stops being a title.
static RELEASE: LazyLock<Regex> = LazyLock::new(|| {
    re(
        r"(?i)(?:^|[\s\[(])(?:\d{3,4}[pi]|4k|uhd|blu-?ray|bdrip|brrip|bdremux|remux|web-?dl|web-?rip|web|hdtv|hdrip|dvdrip|dvd|xvid|divx|x26[45]|h\.? ?26[45]|hevc|avc|av1|10bit|hdr(?:10)?|dolby|dv|ddp?\d|aac|ac3|eac3|dts|truehd|atmos|proper|repack|multi|dual|subbed|dubbed|complete)(?:$|[\s\])\-.])",
    )
});
static EDITION: LazyLock<Regex> = LazyLock::new(|| {
    re(
        r"(?i)\b(director'?s cut|extended(?: cut| edition)?|theatrical(?: cut)?|final cut|unrated|uncut|remastered|imax|special edition|criterion)\b",
    )
});
static PROVIDER_ID: LazyLock<Regex> = LazyLock::new(|| {
    re(r"(?i)[\[{(](tmdb|tmdbid|imdb|imdbid|tvdb|tvdbid)[-=\s]?(tt\d{5,10}|\d{1,10})[\]})]")
});
static EPISODE: LazyLock<Regex> = LazyLock::new(|| {
    re(r"(?i)(?:^|[\s\[(\-])s(\d{1,4})[\s.]?e(\d{1,4})(?:[\s-]*(?:e|-)\s?(\d{1,4})(?:\D|$))?")
});
static EPISODE_X: LazyLock<Regex> =
    LazyLock::new(|| re(r"(?i)(?:^|[\s\[(])(\d{1,2})x(\d{1,3})(?:-(\d{1,3}))?(?:$|[\s\])\-])"));
static EPISODE_WORDS: LazyLock<Regex> =
    LazyLock::new(|| re(r"(?i)season\s*(\d{1,3})[\s,\-]*(?:episode|ep)\s*(\d{1,4})"));
static EPISODE_ONLY: LazyLock<Regex> =
    LazyLock::new(|| re(r"(?i)^(?:(?:episode|ep|e)\s*)?(\d{1,4})(?:$|[\s.\-_])"));
static DATE: LazyLock<Regex> =
    LazyLock::new(|| re(r"((?:19|20)\d{2})[\s.\-](\d{2})[\s.\-](\d{2})"));
static SEASON: LazyLock<Regex> =
    LazyLock::new(|| re(r"(?i)^(?:season|series|staffel|saison|s)\s*(\d{1,4})\b"));
static DISC: LazyLock<Regex> = LazyLock::new(|| re(r"(?i)^(?:cd|disc|disk)\s*(\d{1,2})\b"));
static TRACK: LazyLock<Regex> =
    LazyLock::new(|| re(r"^(?:(\d{1,2})-)?(\d{1,3})(?:\s*[.\-_)]\s*|\s+)(\S.*)$"));
static FEATURING: LazyLock<Regex> =
    LazyLock::new(|| re(r"(?i)\s*[(\[]?\b(?:feat\.?|ft\.?|featuring)\s.*$"));

/// The name without its extension, with the dots and underscores of release names as spaces.
fn words(name: &str) -> String {
    let spaced = if name.contains(' ') {
        name.replace('_', " ")
    } else {
        name.replace(['.', '_'], " ")
    };
    spaced.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn stem(name: &str) -> &str {
    match name.rfind('.') {
        Some(dot) if dot > 0 => &name[..dot],
        _ => name,
    }
}

fn trim(value: &str) -> String {
    value
        .trim_matches(|c: char| c.is_whitespace() || "-_.,([{".contains(c))
        .to_owned()
}

/// A title and year from a folder or file name.
#[derive(Debug, Default, PartialEq)]
pub struct Named {
    pub name: String,
    pub year: u32,
    pub edition: String,
    pub ids: Map<String, Value>,
}

pub fn named(raw: &str) -> Named {
    let mut out = Named::default();
    let mut text = words(raw);
    for c in PROVIDER_ID.captures_iter(raw) {
        let provider = c[1].to_lowercase().trim_end_matches("id").to_owned();
        out.ids.insert(provider, json!(c[2].to_lowercase()));
    }
    text = PROVIDER_ID.replace_all(&text, " ").into_owned();
    if let Some(e) = EDITION.find(&text)
        && e.start() > 0
    {
        out.edition = e.as_str().to_owned();
    }
    // A year in brackets is certain. Otherwise the last one counts, unless the name is only that.
    let year = BRACKETED_YEAR
        .captures_iter(&text)
        .last()
        .or_else(|| {
            let mut at = 0;
            let mut last = None;
            while let Some(c) = YEAR.captures_at(&text, at) {
                at = c.get(1).map_or(text.len(), |m| m.end());
                last = Some(c);
            }
            last
        })
        .and_then(|c| c.get(1))
        .filter(|m| trim(&text[..m.start()]).chars().any(char::is_alphanumeric));
    let end = match year {
        Some(m) => {
            out.year = m.as_str().parse().unwrap_or(0);
            m.start()
        }
        None => text.len(),
    };
    let head = &text[..end];
    let head = match RELEASE.find(head) {
        Some(m) if !trim(&head[..m.start()]).is_empty() => &head[..m.start()],
        _ => head,
    };
    let head = match EDITION.find(head) {
        Some(m) if year.is_none() && !trim(&head[..m.start()]).is_empty() => &head[..m.start()],
        _ => head,
    };
    out.name = trim(head);
    if out.name.is_empty() {
        out.name = trim(&words(raw));
    }
    out
}

fn movie(job: &Job) -> Value {
    let file = named(stem(&job.name));
    let folder = job.folders.last().map(|f| named(f));
    let (chosen, certain) = match folder {
        _ if file.year > 0 => (file, true),
        Some(folder) if folder.year > 0 || !folder.ids.is_empty() => {
            let edition = file.edition;
            (Named { edition, ..folder }, true)
        }
        _ => {
            let certain = !file.ids.is_empty();
            (file, certain)
        }
    };
    let mut ids = chosen.ids;
    if ids.is_empty()
        && let Some(f) = job.folders.last()
    {
        ids = named(f).ids;
    }
    json!({
        "title": chosen.name, "year": chosen.year, "edition": chosen.edition,
        "matched": if certain { "name" } else { "" },
        "group": { "kind": "movie", "name": chosen.name, "artist": "", "year": chosen.year },
        "info": { "ids": ids },
    })
}

fn n(m: Option<regex::Match>) -> u32 {
    m.and_then(|m| m.as_str().parse().ok()).unwrap_or(0)
}

/// Season, first and last episode, and where in the name they stand.
fn episode_numbers(text: &str) -> Option<(u32, u32, u32, std::ops::Range<usize>)> {
    for pattern in [&*EPISODE, &*EPISODE_X, &*EPISODE_WORDS] {
        if let Some(c) = pattern.captures(text) {
            let last = n(c.get(3));
            let mut range = c.get(0).map(|m| m.range()).unwrap_or(0..0);
            if let Some(end) = c.get(3).or(c.get(2)) {
                range.end = end.end();
            }
            let first = n(c.get(2));
            return Some((
                n(c.get(1)),
                first,
                if last > first { last } else { 0 },
                range,
            ));
        }
    }
    None
}

fn episode(job: &Job) -> Value {
    let text = words(stem(&job.name));
    let season_folder = job.folders.iter().skip(1).rev().find_map(|f| {
        let f = words(f);
        if ["specials", "special", "extras"].contains(&f.to_lowercase().as_str()) {
            return Some(0);
        }
        SEASON
            .captures(&f)
            .map(|c| n(c.get(1)))
            .or_else(|| f.parse().ok().filter(|s| *s < 100))
    });
    let numbers = episode_numbers(&text);
    let date = DATE.captures(&text).filter(|c| {
        let (m, d) = (n(c.get(2)), n(c.get(3)));
        (1..=12).contains(&m) && (1..=31).contains(&d)
    });
    let (mut season, mut number, mut last, mut range, mut released) =
        (season_folder.unwrap_or(1), 0, 0, 0..0, String::new());
    let mut certain = true;
    if let Some((s, first, end, at)) = numbers {
        (season, number, last, range) = (s, first, end, at);
    } else if let Some(c) = date {
        released = format!("{}-{}-{}", &c[1], &c[2], &c[3]);
        season = n(c.get(1));
        number = n(c.get(2)) * 100 + n(c.get(3));
        range = c.get(0).map(|m| m.range()).unwrap_or(0..0);
    } else if let Some(c) = EPISODE_ONLY.captures(&text) {
        number = n(c.get(1));
        range = 0..c.get(1).map_or(0, |m| m.end());
        // "02 - Name" is only an episode inside a series folder.
        certain = !job.folders.is_empty();
    } else {
        certain = false;
    }
    let folder = job.folders.first().map(|f| named(f));
    let before = named(&text[..range.start]);
    let series = match folder {
        Some(f) if !f.name.is_empty() => f,
        _ => before,
    };
    if series.name.is_empty() {
        certain = false;
    }
    let tail = &text[range.end..];
    let tail = match RELEASE.find(tail) {
        Some(m) => &tail[..m.start()],
        None => tail,
    };
    let title = trim(tail.trim_start_matches([')', ']', '}']));
    let title = match (title.is_empty(), number) {
        (false, _) => title,
        (true, 0) => named(&text).name,
        (true, _) if !released.is_empty() => released.clone(),
        (true, number) => format!("Episode {number}"),
    };
    let name = if series.name.is_empty() {
        named(&text).name
    } else {
        series.name
    };
    json!({
        "title": title, "season": season, "number": number, "numberEnd": last, "released": released,
        "matched": if certain { "name" } else { "" },
        "group": { "kind": "series", "name": name, "artist": "", "year": series.year },
        "info": { "ids": series.ids },
    })
}

// ---------- .nfo ----------

/// The fields Kodi and Jellyfin write that Dar shows. `None` if it is not one of their files.
pub fn read_nfo(text: &str) -> Option<Map<String, Value>> {
    use quick_xml::events::Event;
    let mut reader = quick_xml::Reader::from_str(text);
    let mut path: Vec<String> = Vec::new();
    let mut out: Map<String, Value> = Map::new();
    let mut ids: Map<String, Value> = Map::new();
    let (mut genres, mut directors, mut cast): (Vec<Value>, Vec<String>, Vec<Value>) =
        (Vec::new(), Vec::new(), Vec::new());
    let mut actor = (String::new(), String::new());
    let mut id_type = String::new();
    let mut content = String::new();
    let mut root = String::new();
    for _ in 0..200_000 {
        match reader.read_event() {
            Ok(Event::Start(e)) => {
                let name = e.name().as_ref().to_lowercase();
                if path.is_empty() {
                    root.clone_from(&name);
                }
                if name == "uniqueid" {
                    id_type = e
                        .attributes()
                        .flatten()
                        .find(|a| a.key.as_ref() == "type")
                        .map(|a| a.value.to_lowercase())
                        .unwrap_or_default();
                }
                path.push(name);
                content.clear();
            }
            Ok(Event::Text(t)) => content.push_str(t.as_ref()),
            Ok(Event::CData(t)) => content.push_str(t.as_ref()),
            Ok(Event::GeneralRef(r)) => {
                let name = r.as_ref().to_owned();
                content.push_str(&entity(&name));
            }
            Ok(Event::End(_)) => {
                let name = path.pop().unwrap_or_default();
                let value: String = content.trim().chars().take(10_000).collect();
                content.clear();
                let parent = path.last().map(String::as_str).unwrap_or_default();
                if name == "actor" {
                    let (person, role) = std::mem::take(&mut actor);
                    if !person.is_empty() && cast.len() < 40 {
                        cast.push(json!({ "name": person, "role": role }));
                    }
                    continue;
                }
                if value.is_empty() {
                    continue;
                }
                match (parent, name.as_str()) {
                    ("actor", "name") => actor.0 = value,
                    ("actor", "role") => actor.1 = value,
                    (p, field) if p == root && path.len() == 1 => match field {
                        "title" | "originaltitle" | "plot" | "outline" | "tagline" | "studio"
                        | "mpaa" | "premiered" | "aired" | "year" | "season" | "episode"
                        | "rating" | "userrating" => {
                            out.entry(field.to_owned()).or_insert(json!(value));
                        }
                        "genre" => genres.extend(value.split('/').map(|g| json!(g.trim()))),
                        "director" => directors.push(value),
                        "uniqueid" if !id_type.is_empty() => {
                            ids.insert(std::mem::take(&mut id_type), json!(value));
                        }
                        "tmdbid" | "imdbid" | "tvdbid" => {
                            ids.insert(field.trim_end_matches("id").into(), json!(value));
                        }
                        _ => {}
                    },
                    _ => {}
                }
            }
            Ok(Event::Eof) => break,
            // Files that hold a link after the XML still count.
            Err(_) => break,
            Ok(_) => {}
        }
    }
    if !["movie", "tvshow", "episodedetails", "season"].contains(&root.as_str()) {
        return None;
    }
    out.insert("root".into(), json!(root));
    out.insert("genres".into(), json!(genres));
    out.insert("directors".into(), json!(directors.join(", ")));
    out.insert("cast".into(), json!(cast));
    out.insert("ids".into(), Value::Object(ids));
    Some(out)
}

fn entity(name: &str) -> String {
    let code = name
        .strip_prefix('#')
        .and_then(|n| match n.strip_prefix(['x', 'X']) {
            Some(hex) => u32::from_str_radix(hex, 16).ok(),
            None => n.parse().ok(),
        });
    match name {
        "amp" => "&".into(),
        "lt" => "<".into(),
        "gt" => ">".into(),
        "quot" => "\"".into(),
        "apos" => "'".into(),
        _ => code
            .and_then(char::from_u32)
            .map(String::from)
            .unwrap_or_default(),
    }
}

fn nfo_info(nfo: &Map<String, Value>) -> Value {
    let get = |k: &str| nfo.get(k).cloned().unwrap_or(json!(""));
    let first = |a: &str, b: &str| {
        let v = get(a);
        if v == json!("") { get(b) } else { v }
    };
    json!({
        "overview": first("plot", "outline"), "tagline": get("tagline"), "genres": get("genres"),
        "cast": get("cast"), "director": get("directors"), "studio": get("studio"),
        "certification": get("mpaa"), "released": first("premiered", "aired"), "ids": get("ids"),
        "originalName": get("originaltitle"),
        "rating": get("rating").as_str().and_then(|r| r.parse::<f64>().ok()).unwrap_or(0.0),
    })
}

fn number_in(nfo: &Map<String, Value>, field: &str) -> Option<u32> {
    nfo.get(field)?
        .as_str()?
        .trim()
        .get(..4.min(nfo.get(field)?.as_str()?.trim().len()))?
        .parse()
        .ok()
}

/// Puts what the `.nfo` files say over what the names said.
fn apply_nfo(
    identity: &mut Value,
    own: Option<&Map<String, Value>>,
    show: Option<&Map<String, Value>>,
) {
    let year = |nfo: &Map<String, Value>| {
        number_in(nfo, "year")
            .or_else(|| number_in(nfo, "premiered"))
            .unwrap_or(0)
    };
    if let Some(nfo) = own.filter(|n| n["root"] == "movie") {
        let title = nfo
            .get("title")
            .cloned()
            .unwrap_or(identity["title"].clone());
        identity["title"] = title.clone();
        let year = year(nfo);
        identity["group"]["name"] = title;
        if year > 0 {
            identity["year"] = json!(year);
            identity["group"]["year"] = json!(year);
        }
        identity["info"] = nfo_info(nfo);
        identity["matched"] = json!("nfo");
    }
    if let Some(nfo) = own.filter(|n| n["root"] == "episodedetails") {
        if let Some(title) = nfo.get("title") {
            identity["title"] = title.clone();
        }
        for (field, key) in [("season", "season"), ("episode", "number")] {
            if let Some(v) = number_in(nfo, field) {
                identity[key] = json!(v);
            }
        }
        let info = nfo_info(nfo);
        identity["overview"] = info["overview"].clone();
        if info["released"] != json!("") {
            identity["released"] = info["released"].clone();
        }
        identity["matched"] = json!("nfo");
    }
    if let Some(nfo) = show.filter(|n| n["root"] == "tvshow") {
        if let Some(title) = nfo.get("title") {
            identity["group"]["name"] = title.clone();
        }
        // The year is part of what tells two shows apart, so every episode must agree on it.
        let year = year(nfo);
        if year > 0 {
            identity["group"]["year"] = json!(year);
        }
        identity["info"] = nfo_info(nfo);
        if identity["number"] != json!(0) {
            identity["matched"] = json!("nfo");
        }
    }
}

// ---------- Audio ----------

fn primary(artist: &str) -> String {
    let main = FEATURING.replace(artist, "").trim().to_owned();
    if main.is_empty() {
        artist.to_owned()
    } else {
        main
    }
}

fn count(value: &str) -> u32 {
    value
        .split('/')
        .next()
        .and_then(|v| v.trim().parse().ok())
        .unwrap_or(0)
}

fn year_of(value: &str) -> u32 {
    value
        .get(..4)
        .and_then(|y| y.parse().ok())
        .filter(|y| (1000..=2999).contains(y))
        .unwrap_or(0)
}

fn audio(job: &Job, tags: &Map<String, Value>) -> Value {
    let tag = |names: &[&str]| -> String {
        names
            .iter()
            .find_map(|n| tags.get(*n).and_then(Value::as_str))
            .map(|v| v.trim().to_owned())
            .unwrap_or_default()
    };
    let text = words(stem(&job.name));
    let (mut disc, mut number, mut title) = (0, 0, text.clone());
    if let Some(c) = TRACK.captures(&text) {
        (disc, number, title) = (n(c.get(1)), n(c.get(2)), c[3].to_owned());
    }
    // Folders below the artist that only name a disc say nothing about the album.
    let mut folders: Vec<String> = job.folders.iter().map(|f| words(f)).collect();
    if folders.len() > 1
        && let Some(c) = folders.last().and_then(|f| DISC.captures(f))
    {
        disc = n(c.get(1));
        folders.pop();
    }
    let (mut folder_artist, mut folder_album) = (
        String::new(),
        named(folders.last().map_or("", String::as_str)),
    );
    if folders.len() >= 2 {
        folder_artist = folders[folders.len() - 2].clone();
    } else if let Some((a, b)) = folder_album.name.clone().split_once(" - ") {
        folder_artist = trim(a);
        folder_album.name = trim(b);
    }
    let mut artist = tag(&["artist", "performer"]);
    let tagged = !tag(&["title"]).is_empty() || !artist.is_empty();
    if tag(&["title"]).is_empty() {
        if job.section == "music"
            && let Some((a, b)) = title.clone().split_once(" - ")
        {
            if artist.is_empty() {
                artist = trim(a);
            }
            title = trim(b);
        }
    } else {
        title = tag(&["title"]);
    }
    let number = match count(&tag(&["track", "tracknumber"])) {
        0 => number,
        n => n,
    };
    let disc = match count(&tag(&["disc", "discnumber"])) {
        0 => disc,
        n => n,
    };
    let year = match year_of(&tag(&["originalyear", "originaldate", "date", "year"])) {
        0 => folder_album.year,
        y => y,
    };
    let genre = tag(&["genre"])
        .split([';', '/', ','])
        .next()
        .unwrap_or_default()
        .trim()
        .to_owned();
    let album = match tag(&["album"]) {
        a if a.is_empty() => folder_album.name.clone(),
        a => a,
    };
    let album_artist = {
        let own = tag(&["album_artist", "albumartist", "album artist"]);
        if !own.is_empty() {
            own
        } else if tag(&["compilation", "tcmp", "cpil"]) == "1" {
            "Various Artists".into()
        } else if !artist.is_empty() {
            primary(&artist)
        } else {
            folder_artist.clone()
        }
    };
    if artist.is_empty() {
        artist.clone_from(&album_artist);
    }
    let matched = if tagged && !tag(&["album"]).is_empty() {
        "tags"
    } else if !album.is_empty() && !album_artist.is_empty() {
        "name"
    } else {
        ""
    };
    let kind = match job.section.as_str() {
        "music" => "album",
        "audiobooks" => "audiobook",
        "podcasts" => "podcast",
        _ => "",
    };
    let (group, title) = match kind {
        "" => (Value::Null, title),
        // A song without an album stands alone; a book or show is named by what there is.
        "album" if album.is_empty() => (Value::Null, title),
        "album" => (
            json!({ "kind": kind, "name": album, "artist": album_artist, "year": year }),
            title,
        ),
        _ => {
            let name = if album.is_empty() {
                title.clone()
            } else {
                album
            };
            let artist = if kind == "podcast" {
                String::new()
            } else {
                album_artist
            };
            (
                json!({ "kind": kind, "name": name, "artist": artist, "year": year }),
                title,
            )
        }
    };
    let genres: Vec<&str> = if genre.is_empty() {
        vec![]
    } else {
        vec![&genre]
    };
    let mut info = json!({ "genres": genres });
    if kind == "audiobook" || kind == "podcast" {
        info["overview"] = json!(
            tag(&["description", "synopsis", "comment"])
                .chars()
                .take(5000)
                .collect::<String>()
        );
        info["narrator"] = json!(tag(&["narrator", "composer"]));
        info["publisher"] = json!(tag(&["publisher"]));
    }
    json!({
        "title": title, "artist": artist, "genre": genre, "year": year, "season": disc,
        "number": number, "released": tag(&["date"]).chars().take(10).collect::<String>(),
        "matched": matched, "group": group, "info": info,
    })
}

// ---------- Sidecars ----------

/// Names for the language codes seen most in subtitle files; others show their code.
pub fn language_name(code: &str) -> String {
    let code = code.to_lowercase();
    let found = [
        (["en", "eng", "english"], "English"),
        (["ar", "ara", "arabic"], "Arabic"),
        (["fr", "fre", "fra"], "French"),
        (["de", "ger", "deu"], "German"),
        (["es", "spa", "spanish"], "Spanish"),
        (["it", "ita", "italian"], "Italian"),
        (["pt", "por", "pt-br"], "Portuguese"),
        (["nl", "dut", "nld"], "Dutch"),
        (["ru", "rus", "russian"], "Russian"),
        (["ja", "jpn", "japanese"], "Japanese"),
        (["ko", "kor", "korean"], "Korean"),
        (["zh", "chi", "zho"], "Chinese"),
        (["tr", "tur", "turkish"], "Turkish"),
        (["fa", "per", "fas"], "Persian"),
        (["ur", "urd", "urdu"], "Urdu"),
        (["hi", "hin", "hindi"], "Hindi"),
        (["id", "ind", "indonesian"], "Indonesian"),
        (["ms", "may", "msa"], "Malay"),
        (["sv", "swe", "swedish"], "Swedish"),
        (["no", "nor", "nob"], "Norwegian"),
        (["da", "dan", "danish"], "Danish"),
        (["fi", "fin", "finnish"], "Finnish"),
        (["pl", "pol", "polish"], "Polish"),
        (["cs", "cze", "ces"], "Czech"),
        (["hu", "hun", "hungarian"], "Hungarian"),
        (["el", "gre", "ell"], "Greek"),
        (["he", "heb", "hebrew"], "Hebrew"),
        (["ro", "rum", "ron"], "Romanian"),
        (["uk", "ukr", "ukrainian"], "Ukrainian"),
        (["vi", "vie", "vietnamese"], "Vietnamese"),
        (["th", "tha", "thai"], "Thai"),
    ]
    .iter()
    .find(|(codes, _)| codes.contains(&code.as_str()))
    .map(|(_, name)| (*name).to_owned());
    found.unwrap_or_else(|| if code == "und" { String::new() } else { code })
}

fn subtitle(job: &Job, side: &Sidecar) -> Option<Value> {
    let (base, ext) = side.name.rsplit_once('.')?;
    let ext = ext.to_lowercase();
    if !["srt", "vtt", "ass", "ssa"].contains(&ext.as_str()) {
        return None;
    }
    let own = stem(&job.name);
    let rest = if base.to_lowercase().starts_with(&own.to_lowercase()) {
        base.get(own.len()..).unwrap_or_default()
    } else {
        base
    };
    let (mut language, mut label, mut forced, mut sdh) =
        (String::new(), String::new(), false, false);
    for part in rest
        .split(['.', '_', ' ', '[', ']', '(', ')'])
        .filter(|p| !p.is_empty())
    {
        let lower = part.to_lowercase();
        match lower.as_str() {
            "forced" => forced = true,
            "sdh" | "cc" | "hi" if !language.is_empty() || lower != "hi" => sdh = true,
            _ => {
                let name = language_name(&lower);
                if language.is_empty() && !name.is_empty() && name != lower {
                    language = lower;
                    label = name;
                }
            }
        }
    }
    if label.is_empty() {
        label = "Subtitles".into();
    }
    if sdh {
        label.push_str(" (SDH)");
    }
    if forced {
        label.push_str(" (forced)");
    }
    Some(
        json!({ "fileId": side.id, "name": side.name, "format": ext, "language": language, "label": label, "forced": forced }),
    )
}

/// Adds the pictures, subtitles and lyrics found beside the file.
fn attach(job: &Job, identity: &mut Value) {
    let own = stem(&job.name).to_lowercase();
    let mut subtitles: Vec<Value> = Vec::new();
    let mut lyrics: Vec<Value> = Vec::new();
    let mut seasons: Map<String, Value> = Map::new();
    // The title's own folder: the series folder for episodes, the album folder above "CD 1".
    let top = match job.section.as_str() {
        "series" => job.folders.len().saturating_sub(1) as i32,
        "music" | "audiobooks" if job.folders.last().is_some_and(|f| DISC.is_match(f)) => 1,
        _ => 0,
    };
    let mut poster: (u8, String) = (0, String::new());
    let mut backdrop = String::new();
    for side in &job.sidecars {
        if let Some(s) = subtitle(job, side) {
            subtitles.push(s);
            continue;
        }
        let base = stem(&side.name).to_lowercase();
        let ext = side
            .name
            .rsplit('.')
            .next()
            .unwrap_or_default()
            .to_lowercase();
        let file = format!("file:{}", side.id);
        if ext == "lrc" {
            lyrics.push(json!({ "fileId": side.id }));
            continue;
        }
        if !["jpg", "jpeg", "png", "webp"].contains(&ext.as_str()) {
            continue;
        }
        if side.at == 0 && base.starts_with(&own) {
            match base[own.len()..].trim_start_matches(['-', '.', '_', ' ']) {
                "poster" | "cover" => {
                    if job.section == "series" {
                        identity["thumb"] = json!(file);
                    } else {
                        poster = (9, file);
                    }
                }
                "fanart" | "backdrop" | "landscape" => backdrop = file,
                _ => identity["thumb"] = json!(file),
            }
            continue;
        }
        if let Some(rest) = base.strip_prefix("season") {
            let digits: String = rest.chars().filter(char::is_ascii_digit).collect();
            if let Ok(season) = digits.parse::<u32>() {
                seasons.insert(season.to_string(), json!({ "poster": file }));
            } else if rest.contains("special") {
                seasons.insert("0".into(), json!({ "poster": file }));
            }
            continue;
        }
        let order = match base.as_str() {
            "poster" => 8,
            "cover" => 7,
            "folder" => 6,
            "front" => 5,
            "fanart" | "backdrop" | "background" | "landscape" => {
                if side.at == top && backdrop.is_empty() {
                    backdrop = file;
                }
                continue;
            }
            _ => continue,
        };
        if side.at == top {
            if order > poster.0 {
                poster = (order, file);
            }
        } else if job.section == "series" && side.at == 0 {
            let season = identity["season"].as_u64().unwrap_or(0).to_string();
            seasons.entry(season).or_insert(json!({ "poster": file }));
        }
    }
    if !poster.1.is_empty() {
        identity["poster"] = json!(poster.1);
    }
    if !backdrop.is_empty() {
        identity["backdrop"] = json!(backdrop);
    }
    if !seasons.is_empty() {
        identity["info"]["seasons"] = Value::Object(seasons);
    }
    identity["subtitles"] = json!(subtitles);
    identity["lyrics"] = json!(lyrics);
}

/// The identity of a file. `nfo` reads a sidecar's text by its name and distance.
pub fn identify(
    job: &Job,
    tags: &Map<String, Value>,
    own_nfo: Option<&Map<String, Value>>,
    show_nfo: Option<&Map<String, Value>>,
) -> Value {
    let mut identity = match job.section.as_str() {
        "movies" => movie(job),
        "series" => episode(job),
        "home" => {
            let title = words(stem(&job.name));
            json!({ "title": title, "matched": "name", "group": null, "info": {} })
        }
        _ => audio(job, tags),
    };
    if job.app == "videos" && job.section != "home" {
        apply_nfo(&mut identity, own_nfo, show_nfo);
    }
    attach(job, &mut identity);
    identity
}

#[cfg(test)]
mod tests {
    use super::*;

    fn job(section: &str, path: &str, sidecars: &[(&str, i32)]) -> Job {
        let mut folders: Vec<String> = path.split('/').map(str::to_owned).collect();
        let name = folders.pop().unwrap();
        Job {
            file_id: "f".into(),
            blob_id: "b".into(),
            name,
            app: if ["movies", "series", "home"].contains(&section) {
                "videos"
            } else {
                "audio"
            }
            .into(),
            section: section.into(),
            folders,
            signature: "s".into(),
            sidecars: sidecars
                .iter()
                .map(|(name, at)| Sidecar {
                    id: format!("id-{name}"),
                    name: (*name).into(),
                    blob_id: "x".into(),
                    size: 1.0,
                    at: *at,
                })
                .collect(),
        }
    }

    fn tags(pairs: &[(&str, &str)]) -> Map<String, Value> {
        pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), json!(v)))
            .collect()
    }

    fn id(section: &str, path: &str) -> Value {
        identify(&job(section, path, &[]), &Map::new(), None, None)
    }

    #[test]
    fn movies() {
        for (path, name, year, matched) in [
            ("Sintel (2010)/Sintel.mkv", "Sintel", 2010, "name"),
            (
                "Tears.of.Steel.2012.1080p.BluRay.x264-GRP.mkv",
                "Tears of Steel",
                2012,
                "name",
            ),
            (
                "2001 A Space Odyssey (1968).mkv",
                "2001 A Space Odyssey",
                1968,
                "name",
            ),
            (
                "Blade Runner 2049 (2017)/movie.mkv",
                "Blade Runner 2049",
                2017,
                "name",
            ),
            (
                "Blade.Runner.2049.2017.2160p.mkv",
                "Blade Runner 2049",
                2017,
                "name",
            ),
            ("1917.mkv", "1917", 0, ""),
            ("Holiday.1080p.mkv", "Holiday", 0, ""),
            ("Amélie [2001]/Amelie.avi", "Amélie", 2001, "name"),
        ] {
            let v = id("movies", path);
            assert_eq!(
                (&v["group"]["name"], &v["group"]["year"], &v["matched"]),
                (&json!(name), &json!(year), &json!(matched)),
                "{path}"
            );
        }
        let v = id(
            "movies",
            "Alien (1979) {tmdb-348}/Alien (1979) - Director's Cut.mkv",
        );
        assert_eq!(
            (&v["group"]["name"], &v["edition"]),
            (&json!("Alien"), &json!("Director's Cut"))
        );
        assert_eq!(
            id("movies", "Alien (1979) {tmdb-348}/movie.mkv")["info"]["ids"]["tmdb"],
            "348"
        );
    }

    #[test]
    fn episodes() {
        for (path, series, season, number, end, title, matched) in [
            (
                "Station Nine/Season 2/Station Nine S02E03 Dead Reckoning.mkv",
                "Station Nine",
                2,
                3,
                0,
                "Dead Reckoning",
                "name",
            ),
            (
                "Station Nine (2024)/S01E01-E02.mkv",
                "Station Nine",
                1,
                1,
                2,
                "Episode 1",
                "name",
            ),
            (
                "Harbor.Lines.S01E02.1080p.WEB-DL.x264.mkv",
                "Harbor Lines",
                1,
                2,
                0,
                "Episode 2",
                "name",
            ),
            (
                "Harbor Lines/1x04 - Fog.mkv",
                "Harbor Lines",
                1,
                4,
                0,
                "Fog",
                "name",
            ),
            (
                "Harbor Lines/Season 3/05 - The Lamp.mkv",
                "Harbor Lines",
                3,
                5,
                0,
                "The Lamp",
                "name",
            ),
            (
                "Harbor Lines/Specials/01.mkv",
                "Harbor Lines",
                0,
                1,
                0,
                "Episode 1",
                "name",
            ),
            (
                "Daily/Daily 2024-01-31 Guest.mkv",
                "Daily",
                2024,
                131,
                0,
                "Guest",
                "name",
            ),
            (
                "Harbor Lines/behind it all.mkv",
                "Harbor Lines",
                1,
                0,
                0,
                "behind it all",
                "",
            ),
        ] {
            let v = id("series", path);
            assert_eq!(
                (
                    &v["group"]["name"],
                    &v["season"],
                    &v["number"],
                    &v["numberEnd"],
                    &v["title"],
                    &v["matched"]
                ),
                (
                    &json!(series),
                    &json!(season),
                    &json!(number),
                    &json!(end),
                    &json!(title),
                    &json!(matched)
                ),
                "{path}"
            );
        }
    }

    #[test]
    fn nfo_files_win_over_names() {
        let movie = read_nfo("<?xml version=\"1.0\"?><movie><title>Tom &amp; Jo</title><year>1999</year><plot><![CDATA[Two <b>.]]></plot><genre>Drama</genre><genre>Noir</genre><director>A</director><director>B</director><uniqueid type=\"tmdb\">42</uniqueid><actor><name>Ann</name><role>Jo</role></actor><fileinfo><streamdetails><video><title>x</title></video></streamdetails></fileinfo></movie>\nhttps://example.org/movie").unwrap();
        let v = identify(
            &job("movies", "wrong/thing.mkv", &[]),
            &Map::new(),
            Some(&movie),
            None,
        );
        assert_eq!(
            (&v["group"]["name"], &v["group"]["year"], &v["matched"]),
            (&json!("Tom & Jo"), &json!(1999), &json!("nfo"))
        );
        assert_eq!(v["info"]["overview"], "Two <b>.");
        assert_eq!(v["info"]["director"], "A, B");
        assert_eq!(
            (&v["info"]["ids"]["tmdb"], &v["info"]["cast"][0]["role"]),
            (&json!("42"), &json!("Jo"))
        );
        let show = read_nfo(
            "<tvshow><title>Station Nine</title><premiered>2024-02-01</premiered></tvshow>",
        )
        .unwrap();
        let own = read_nfo("<episodedetails><title>Low Tide</title><season>1</season><episode>2</episode><plot>P</plot></episodedetails>").unwrap();
        let v = identify(
            &job("series", "s9/Season 1/whatever.mkv", &[]),
            &Map::new(),
            Some(&own),
            Some(&show),
        );
        assert_eq!(
            (
                &v["title"],
                &v["number"],
                &v["group"]["name"],
                &v["group"]["year"]
            ),
            (
                &json!("Low Tide"),
                &json!(2),
                &json!("Station Nine"),
                &json!(2024)
            )
        );
        assert!(read_nfo("https://www.imdb.com/title/tt0000001/").is_none());
        assert!(read_nfo("<html><title>x</title></html>").is_none());
    }

    #[test]
    fn music_tags_and_folders() {
        let t = tags(&[
            ("title", "Copper Rain"),
            ("artist", "Nadia ft. Omar"),
            ("album", "Still Water"),
            ("track", "3/12"),
            ("disc", "1/2"),
            ("date", "2024-05-01"),
            ("genre", "Folk; Chamber"),
        ]);
        let v = identify(&job("music", "x/03.flac", &[]), &t, None, None);
        assert_eq!(
            (&v["group"]["name"], &v["group"]["artist"], &v["artist"]),
            (
                &json!("Still Water"),
                &json!("Nadia"),
                &json!("Nadia ft. Omar")
            )
        );
        assert_eq!(
            (
                &v["number"],
                &v["season"],
                &v["year"],
                &v["genre"],
                &v["matched"]
            ),
            (
                &json!(3),
                &json!(1),
                &json!(2024),
                &json!("Folk"),
                &json!("tags")
            )
        );
        let v = identify(
            &job(
                "music",
                "Nadia/Still Water (2024)/CD 2/04 - Slow Current.flac",
                &[],
            ),
            &Map::new(),
            None,
            None,
        );
        assert_eq!(
            (
                &v["group"]["name"],
                &v["group"]["artist"],
                &v["group"]["year"]
            ),
            (&json!("Still Water"), &json!("Nadia"), &json!(2024))
        );
        assert_eq!(
            (&v["season"], &v["number"], &v["title"], &v["matched"]),
            (&json!(2), &json!(4), &json!("Slow Current"), &json!("name"))
        );
        let various = tags(&[
            ("title", "A"),
            ("artist", "B"),
            ("album", "Hits"),
            ("compilation", "1"),
        ]);
        assert_eq!(
            identify(&job("music", "a.mp3", &[]), &various, None, None)["group"]["artist"],
            "Various Artists"
        );
        let alone = identify(
            &job("music", "Tariq - Blue Lamp.mp3", &[]),
            &Map::new(),
            None,
            None,
        );
        assert_eq!(
            (
                &alone["title"],
                &alone["artist"],
                &alone["group"],
                &alone["matched"]
            ),
            (
                &json!("Blue Lamp"),
                &json!("Tariq"),
                &Value::Null,
                &json!("")
            )
        );
        let book = identify(
            &job("audiobooks", "Ada Quill/The Almanac/02 Soundings.mp3", &[]),
            &Map::new(),
            None,
            None,
        );
        assert_eq!(
            (
                &book["group"]["kind"],
                &book["group"]["name"],
                &book["group"]["artist"],
                &book["number"]
            ),
            (
                &json!("audiobook"),
                &json!("The Almanac"),
                &json!("Ada Quill"),
                &json!(2)
            )
        );
        let note = identify(
            &job("recordings", "Studio sketch 04.opus", &[]),
            &Map::new(),
            None,
            None,
        );
        assert_eq!(
            (&note["title"], &note["group"]),
            (&json!("Studio sketch 04"), &Value::Null)
        );
    }

    #[test]
    fn pictures_and_subtitles_beside_the_file() {
        let v = identify(
            &job(
                "series",
                "Station/Season 1/Station S01E01.mkv",
                &[
                    ("Station S01E01.en.srt", 0),
                    ("Station S01E01.ar.forced.ass", 0),
                    ("Station S01E01-thumb.jpg", 0),
                    ("folder.jpg", 0),
                    ("poster.jpg", 1),
                    ("fanart.jpg", 1),
                    ("season02-poster.jpg", 1),
                ],
            ),
            &Map::new(),
            None,
            None,
        );
        assert_eq!(
            (&v["poster"], &v["backdrop"], &v["thumb"]),
            (
                &json!("file:id-poster.jpg"),
                &json!("file:id-fanart.jpg"),
                &json!("file:id-Station S01E01-thumb.jpg")
            )
        );
        assert_eq!(
            v["info"]["seasons"],
            json!({ "1": { "poster": "file:id-folder.jpg" }, "2": { "poster": "file:id-season02-poster.jpg" } })
        );
        let subs = v["subtitles"].as_array().unwrap();
        assert_eq!(
            (&subs[0]["label"], &subs[1]["label"], &subs[1]["forced"]),
            (&json!("English"), &json!("Arabic (forced)"), &json!(true))
        );
    }
}
