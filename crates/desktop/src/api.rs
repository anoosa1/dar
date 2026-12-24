use anyhow::{Context, Result, bail, ensure};
use base64::Engine;
use nix::sys::socket::{ControlMessageOwned, MsgFlags, recvmsg};
use reqwest::blocking::{Client, RequestBuilder, Response};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::io::Write;
use std::os::unix::fs::{FileTypeExt, MetadataExt};
use std::sync::atomic::{AtomicU64, Ordering};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File},
    io::{IoSliceMut, Read},
    os::{
        fd::{AsRawFd, FromRawFd},
        unix::net::UnixStream,
    },
    path::PathBuf,
    time::Duration,
};

#[derive(Serialize, Deserialize, Clone, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Identity {
    pub instance_id: String,
    pub account_id: String,
}

#[derive(Serialize, Deserialize, Clone)]
pub struct Profile {
    pub origin: String,
    pub username: String,
    pub secret: String,
    pub local: Option<PathBuf>,
    pub ca: Option<PathBuf>,
    pub identity: Identity,
}

#[derive(Clone, Serialize, Deserialize, Default, PartialEq, Debug)]
#[serde(rename_all = "camelCase")]
pub struct Entry {
    pub id: String,
    pub parent_id: String,
    pub name: String,
    pub kind: String,
    pub revision: u32,
    pub blob_id: String,
    pub size: u64,
    pub modified_at: u64,
    pub media_type: String,
}

impl Entry {
    pub fn folder(&self) -> bool {
        self.kind == "folder"
    }
    pub fn validate(&self) -> Result<()> {
        ensure!(
            !self.id.is_empty()
                && !matches!(self.name.as_str(), "" | "." | "..")
                && !self.name.contains(['/', '\0'])
                && self.name.len() <= 255
                && (self.folder()
                    || (self.kind == "file"
                        && self.blob_id.len() == 64
                        && self.blob_id.bytes().all(|b| b.is_ascii_hexdigit()))),
            "invalid Files entry"
        );
        Ok(())
    }
}

pub struct Api {
    pub bodies: AtomicU64,
    pub profile: Profile,
    client: Client,
}

impl Api {
    fn socket(path: &std::path::Path) -> Result<UnixStream> {
        let parent = path.parent().context("missing socket directory")?;
        let meta = path.symlink_metadata()?;
        ensure!(
            parent.canonicalize()? == parent
                && parent.metadata()?.mode() & 0o022 == 0
                && meta.file_type().is_socket(),
            "unsafe runtime socket"
        );
        let stream = UnixStream::connect(path)?;
        ensure!(
            nix::sys::socket::getsockopt(&stream, nix::sys::socket::sockopt::PeerCredentials)?
                .uid()
                == meta.uid(),
            "wrong runtime peer"
        );
        stream.set_read_timeout(Some(Duration::from_secs(10)))?;
        stream.set_write_timeout(Some(Duration::from_secs(30)))?;
        Ok(stream)
    }
    pub fn connect(mut profile: Profile) -> Result<Self> {
        let url = url::Url::parse(&profile.origin)?;
        ensure!(
            url.scheme() == "https"
                && url.path() == "/"
                && url.query().is_none()
                && url.fragment().is_none()
                && url.username().is_empty()
                && url.password().is_none()
                && !profile.username.contains(':'),
            "use an HTTPS origin without a path or credentials"
        );
        profile.origin = url.origin().ascii_serialization();
        let mut builder = Client::builder()
            .https_only(true)
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(120))
            .connect_timeout(Duration::from_secs(5));
        if let Some(ca) = &profile.ca {
            ensure!(ca.is_absolute(), "expected an absolute CA path");
            builder = builder.tls_certs_only([reqwest::Certificate::from_pem(&fs::read(ca)?)?]);
        }
        let mut api = Self {
            profile,
            client: builder.build()?,
            bodies: AtomicU64::new(0),
        };
        let remote: Identity = api
            .post("profile")
            .json(&json!({}))
            .send()?
            .error_for_status()?
            .json()?;
        ensure!(
            api.profile.identity.account_id.is_empty() || remote == api.profile.identity,
            "different instance or account"
        );
        api.profile.identity = remote;
        Ok(api)
    }

    fn post(&self, op: &str) -> RequestBuilder {
        let p = &self.profile;
        self.client
            .post(format!("{}/api/v1/files/desktop/{op}", p.origin))
            .basic_auth(&p.username, Some(&p.secret))
    }

    pub fn request(&self, op: &str, mut p: Value) -> RequestBuilder {
        let id = &self.profile.identity;
        p["accountId"] = json!(id.account_id);
        p["instanceId"] = json!(id.instance_id);
        self.post(op).json(&p)
    }

    pub fn call(&self, op: &str, p: Value) -> Result<Value> {
        let result: Value = self.request(op, p).send()?.error_for_status()?.json()?;
        if op == "profile" {
            ensure!(
                serde_json::from_value::<Identity>(result.clone())? == self.profile.identity,
                "different instance or account"
            );
        }
        Ok(result)
    }

    pub fn check(&self, e: &Entry) -> Result<()> {
        self.call(
            "content",
            json!({"id":e.id,"revision":e.revision,"blobId":e.blob_id,"check":true}),
        )?;
        Ok(())
    }

    pub fn write(&self, mut p: Value, source: Option<File>) -> Result<Value> {
        let id = &self.profile.identity;
        p["accountId"] = json!(id.account_id);
        p["instanceId"] = json!(id.instance_id);
        let mut request = self.post("write").timeout(Duration::from_secs(1800));
        let mut local = None;
        if let Some(file) = source {
            if let Some(path) = &self.profile.local {
                let mut socket = Self::socket(path)?;
                let mut nonce = [0; 43];
                socket.read_exact(&mut nonce)?;
                p["local"] = json!(std::str::from_utf8(&nonce)?);
                let proof = crate::random_id();
                p["localProof"] = json!(proof);
                local = Some((socket, file, proof));
            } else {
                request = request.body(file);
            }
        }
        let header =
            base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(serde_json::to_vec(&p)?);
        std::thread::scope(|scope| {
            let cancel = local.as_ref().map(|(s, _, _)| s.try_clone()).transpose()?;
            let sender = local.map(|(mut s, mut file, proof)| {
                scope.spawn(move || -> Result<()> {
                    // Only the authorized HTTPS peer can echo this value. Never
                    // stream the draft just because a socket issued a challenge.
                    let mut received = [0; 36];
                    s.read_exact(&mut received)?;
                    ensure!(received == proof.as_bytes(), "wrong local runtime");
                    std::io::copy(&mut file, &mut s)?;
                    s.flush()?;
                    Ok(s.shutdown(std::net::Shutdown::Write)?)
                })
            });
            let response = request.header("X-Dar-Write", header).send();
            if let Some(s) = cancel {
                let _ = s.shutdown(std::net::Shutdown::Both);
            }
            let result = response?.error_for_status()?.json::<Value>()?;
            if let Some(task) = sender
                && result["replayed"] != true
            {
                task.join().unwrap()?;
            }
            Ok(result)
        })
    }

    pub fn local(&self, e: &Entry) -> Result<Option<File>> {
        let Some(path) = &self.profile.local else {
            return Ok(None);
        };
        self.bodies.fetch_add(1, Ordering::Relaxed);
        let mut stream = Self::socket(path)?;
        let mut challenge = [0; 43];
        stream.read_exact(&mut challenge)?;
        self.call("content",json!({"id":e.id,"revision":e.revision,"blobId":e.blob_id,"local":std::str::from_utf8(&challenge)?}))?;
        let mut buf = nix::cmsg_space!([i32; 1]);
        let mut byte = [0];
        let mut io = [IoSliceMut::new(&mut byte)];
        let message = recvmsg::<()>(
            stream.as_raw_fd(),
            &mut io,
            Some(&mut buf),
            MsgFlags::MSG_CMSG_CLOEXEC,
        )?;
        for c in message.cmsgs()? {
            if let ControlMessageOwned::ScmRights(fds) = c {
                // recvmsg installed fresh descriptors in this process.
                let mut files = fds
                    .into_iter()
                    .map(|fd| unsafe { File::from_raw_fd(fd) })
                    .collect::<Vec<_>>();
                ensure!(
                    files.len() == 1
                        && files[0].metadata()?.is_file()
                        && files[0].metadata()?.len() == e.size,
                    "invalid local content"
                );
                return Ok(files.pop());
            }
        }
        bail!("local file unavailable")
    }

    pub fn body(&self, e: &Entry, range: Option<(u64, u64)>) -> Result<Response> {
        self.bodies.fetch_add(1, Ordering::Relaxed);
        let mut req = self.request(
            "content",
            json!({"id":e.id,"revision":e.revision,"blobId":e.blob_id}),
        );
        if let Some((a, b)) = range {
            req = req.header("Range", format!("bytes={a}-{b}"));
        }
        let reply = req.send()?.error_for_status()?;
        if let Some((a, b)) = range {
            ensure!(
                reply.status() == 206
                    && reply.content_length() == Some(b - a + 1)
                    && reply.headers()["content-range"] == format!("bytes {a}-{b}/{}", e.size),
                "unexpected range"
            );
        } else {
            ensure!(
                reply.status() == 200 && reply.content_length() == Some(e.size),
                "unexpected length"
            );
        }
        Ok(reply)
    }
}

#[derive(Clone, Default, Serialize, Deserialize)]
pub struct Tree {
    pub cursor: String,
    pub entries: BTreeMap<String, Entry>,
    #[serde(skip)]
    pub deleted: BTreeSet<String>,
}

impl Tree {
    pub fn epoch(&self) -> Result<&str> {
        Ok(self.cursor.split_once(':').context("missing epoch")?.0)
    }
    pub fn path(&self, id: &str) -> Result<String> {
        let mut path = Vec::new();
        let mut e = self.entries.get(id).context("unknown item")?;
        loop {
            e.validate()?;
            path.push(e.name.as_str());
            if e.parent_id.is_empty() {
                break;
            }
            ensure!(path.len() <= 128, "invalid depth");
            e = self
                .entries
                .get(&e.parent_id)
                .filter(|p| p.folder())
                .context("incomplete tree")?;
        }
        path.reverse();
        Ok(path.join("/"))
    }

    pub fn find(&self, path: &str) -> Option<&Entry> {
        let mut parent = "";
        for name in path.split('/') {
            parent = &self
                .entries
                .values()
                .find(|e| e.parent_id == parent && e.name == name)?
                .id;
        }
        self.entries.get(parent)
    }
    // Build a candidate off to the side. Never apply a partial scan.
    pub fn refresh(&self, api: &Api) -> Result<Self> {
        let mut next = self.clone();
        for _ in 0..3 {
            if next.replay(api)? {
                return Ok(next);
            }
            next = Self::default();
        }
        bail!("Files changed during scan")
    }

    fn insert(&mut self, v: &Value) -> Result<&Entry> {
        let e: Entry = serde_json::from_value(v.clone())?;
        e.validate()?;
        self.deleted.remove(&e.id);
        Ok(self.entries.entry(e.id.clone()).insert_entry(e).into_mut())
    }

    fn apply_changes(&mut self, changes: &[Value]) -> Result<()> {
        // Build the index only once a deletion needs it. A move can change the
        // parent again later in this page, so recheck membership before removal.
        let mut children: Option<BTreeMap<String, Vec<String>>> = None;
        for change in changes {
            if change["action"] != "trashed" {
                let entry = self.insert(&change["entry"])?;
                if let Some(index) = &mut children {
                    index
                        .entry(entry.parent_id.clone())
                        .or_default()
                        .push(entry.id.clone());
                }
                continue;
            }
            let root = change["id"].as_str().context("missing trash id")?;
            let index = children.get_or_insert_with(|| {
                let mut map = BTreeMap::<_, Vec<_>>::new();
                for entry in self.entries.values() {
                    map.entry(entry.parent_id.clone())
                        .or_default()
                        .push(entry.id.clone());
                }
                map
            });
            let mut pending = vec![root.to_owned()];
            while let Some(id) = pending.pop() {
                if let Some(ids) = index.remove(&id) {
                    pending.extend(ids.into_iter().filter(|child| {
                        self.entries.get(child).is_some_and(|e| e.parent_id == id)
                    }));
                }
                self.entries.remove(&id);
                self.deleted.insert(id);
            }
        }
        Ok(())
    }

    fn replay(&mut self, api: &Api) -> Result<bool> {
        if self.cursor.is_empty() {
            let mut after = String::new();
            loop {
                let page = api.call("manifest", json!({"cursor":self.cursor,"after":after}))?;
                if page["reset"] == true {
                    return Ok(false);
                }
                self.cursor = page["cursor"]
                    .as_str()
                    .context("missing scan cursor")?
                    .into();
                for v in page["items"].as_array().context("missing manifest page")? {
                    self.insert(v)?;
                }
                after = page["next"].as_str().context("missing page key")?.into();
                if after.is_empty() {
                    break;
                }
            }
        }
        loop {
            let page = api.call("changes", json!({"cursor":self.cursor}))?;
            if page["reset"] == true {
                return Ok(false);
            }
            self.apply_changes(page["items"].as_array().context("missing changes")?)?;
            self.cursor = page["cursor"].as_str().context("missing cursor")?.into();
            if !page["more"].as_bool().context("missing feed marker")? {
                return Ok(true);
            }
        }
    }
}

#[test]
fn trash_replay_respects_moves_in_the_same_page() {
    let folder = |id: &str, parent: &str| {
        json!({"action":"updated", "entry": Entry {
            id: id.into(), name: id.into(), parent_id: parent.into(),
            kind: "folder".into(), ..Entry::default()
        }})
    };
    let mut tree = Tree::default();
    tree.apply_changes(&[
        folder("first", ""),
        folder("second", ""),
        folder("moving", "second"),
        folder("nested", "moving"),
        folder("doomed", ""),
        json!({"action":"trashed", "id":"first"}),
        folder("moving", ""),
        folder("doomed", "second"),
        folder("child", "doomed"),
        json!({"action":"trashed", "id":"second"}),
    ])
    .unwrap();
    assert_eq!(tree.path("nested").unwrap(), "moving/nested");
    assert_eq!(
        tree.deleted.into_iter().collect::<Vec<_>>(),
        ["child", "doomed", "first", "second"]
    );
}
