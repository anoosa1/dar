//! Notifications while no page is open (Web Push): a browser that asked for them gives an
//! address at its maker's service and a key. Dar sends a short, encrypted message there, such as
//! when an agent finishes or a chat message arrives; only that browser can read it. A browser has
//! one address for all of Dar's apps and says which of them it wants to hear.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use aes_gcm::aead::{Aead, KeyInit};
use aes_gcm::{Aes128Gcm, Key, Nonce};
use axum::http::{Method, header};
use axum::response::{IntoResponse, Response};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64;
use hmac::{Hmac, Mac};
use p256::ecdsa::signature::Signer;
use p256::ecdsa::{Signature, SigningKey};
use p256::elliptic_curve::sec1::ToEncodedPoint;
use p256::{PublicKey, SecretKey};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::error::{AppError, Result};

/// How long a service keeps a message for a device that is off, unless it is soon worth nothing.
pub(crate) const KEEP: Duration = Duration::from_secs(12 * 3600);
const PER_USER: usize = 20;
const TIMEOUT: Duration = Duration::from_secs(20);

/// What `PushSubscription.toJSON()` says.
#[derive(Clone, Debug, Deserialize)]
struct Subscription {
    endpoint: String,
    keys: Keys,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Keys {
    p256dh: String,
    auth: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Device {
    owner_id: String,
    /// It hears nothing more once this session has ended.
    session_id: String,
    endpoint: String,
    keys: Keys,
    /// Agent was the only one at first.
    #[serde(default = "agent")]
    apps: Vec<String>,
}

fn agent() -> Vec<String> {
    vec!["agent".into()]
}

#[derive(Default, Serialize, Deserialize)]
struct Stored {
    /// Dar's own key, which the services know it by.
    key: String,
    devices: Vec<Device>,
}

/// The devices that asked for notifications, in one private file.
#[derive(Clone)]
pub(crate) struct Push {
    file: PathBuf,
    stored: Arc<Mutex<Stored>>,
    /// Tests run a service of their own on this machine.
    allow_private: bool,
}

impl Push {
    pub(crate) fn open(file: PathBuf, allow_private: bool) -> std::io::Result<Self> {
        let stored = match std::fs::read(&file) {
            Ok(bytes) => serde_json::from_slice(&bytes).map_err(std::io::Error::other)?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Stored::default(),
            Err(e) => return Err(e),
        };
        Ok(Self {
            file,
            stored: Arc::new(Mutex::new(stored)),
            allow_private,
        })
    }

    fn change<T>(&self, act: impl FnOnce(&mut Stored) -> T) -> Result<T> {
        let mut stored = self.stored.lock().expect("devices");
        let answer = act(&mut stored);
        let text = serde_json::to_vec(&*stored).expect("devices");
        crate::root::write_durable_file(&self.file, &text).map_err(|_| AppError::internal())?;
        Ok(answer)
    }

    fn signer(&self) -> Result<SigningKey> {
        let read = |stored: &Stored| {
            let bytes = B64.decode(&stored.key).ok()?;
            SigningKey::from_slice(&bytes).ok()
        };
        if let Some(key) = read(&self.stored.lock().expect("devices")) {
            return Ok(key);
        }
        let key = loop {
            if let Ok(key) = SigningKey::from_slice(&crate::auth::random_bytes::<32>()) {
                break key;
            }
        };
        let text = B64.encode(key.to_bytes());
        self.change(|stored| {
            stored.key = text;
            // Another key: no service would take a message for them.
            stored.devices.clear();
        })?;
        Ok(key)
    }

    /// The public key a browser asks its service with.
    fn key(&self) -> Result<String> {
        Ok(public(&self.signer()?))
    }

    fn add(&self, app: &str, owner_id: &str, session_id: &str, new: Subscription) -> Result<()> {
        let url = reqwest::Url::parse(&new.endpoint).map_err(|_| AppError::invalid())?;
        let secure = url.scheme() == "https" || self.allow_private && url.scheme() == "http";
        let length = |text: &str, n: usize| B64.decode(text).is_ok_and(|b| b.len() == n);
        if !secure
            || url.host_str().is_none()
            || !url.username().is_empty()
            || url.password().is_some()
            || new.endpoint.len() > 2000
            || !length(&new.keys.p256dh, 65)
            || !length(&new.keys.auth, 16)
        {
            return Err(AppError::invalid());
        }
        let mut device = Device {
            owner_id: owner_id.into(),
            session_id: session_id.into(),
            endpoint: new.endpoint,
            keys: new.keys,
            apps: vec![app.into()],
        };
        self.change(|stored| {
            let known = stored
                .devices
                .iter()
                .find(|d| d.endpoint == device.endpoint);
            if let Some(known) = known.filter(|d| d.owner_id == owner_id) {
                let others = known.apps.iter().filter(|a| *a != app);
                device.apps.extend(others.cloned());
            }
            stored.devices.retain(|d| d.endpoint != device.endpoint);
            let own = |d: &Device| d.owner_id == owner_id;
            if stored.devices.iter().filter(|d| own(d)).count() >= PER_USER
                && let Some(oldest) = stored.devices.iter().position(own)
            {
                stored.devices.remove(oldest);
            }
            stored.devices.push(device);
        })
    }

    /// True when the browser still wants to hear another app.
    fn leave(&self, app: &str, owner_id: &str, endpoint: &str) -> Result<bool> {
        self.change(|stored| {
            let own = |d: &Device| d.owner_id == owner_id && d.endpoint == endpoint;
            for device in stored.devices.iter_mut().filter(|d| own(d)) {
                device.apps.retain(|a| a != app);
            }
            stored.devices.retain(|d| !own(d) || !d.apps.is_empty());
            stored.devices.iter().any(own)
        })
    }

    fn remove(&self, endpoint: &str) {
        let _ = self.change(|s| s.devices.retain(|d| d.endpoint != endpoint));
    }

    /// `GET`, `POST` and `DELETE` of an app's `push`.
    pub(crate) fn answer(
        &self,
        method: &Method,
        app: &str,
        owner_id: &str,
        session_id: &str,
        body: Value,
    ) -> Result<Value> {
        match *method {
            Method::GET => Ok(json!({ "key": self.key()? })),
            Method::POST => {
                let device = serde_json::from_value(body).map_err(|_| AppError::invalid())?;
                self.add(app, owner_id, session_id, device)?;
                Ok(json!({ "ok": true }))
            }
            Method::DELETE => {
                let endpoint = body["endpoint"].as_str().ok_or_else(AppError::invalid)?;
                Ok(json!({ "used": self.leave(app, owner_id, endpoint)? }))
            }
            _ => Err(AppError::new("methodNotAllowed", 405)),
        }
    }

    pub(crate) fn forget_session(&self, session_id: &str) {
        let known = {
            let stored = self.stored.lock().expect("devices");
            stored.devices.iter().any(|d| d.session_id == session_id)
        };
        if known {
            let _ = self.change(|s| s.devices.retain(|d| d.session_id != session_id));
        }
    }

    fn devices(&self, app: &str, owner_id: &str) -> Vec<Device> {
        let stored = self.stored.lock().expect("devices");
        let own = |d: &&Device| d.owner_id == owner_id && d.apps.iter().any(|a| a == app);
        stored.devices.iter().filter(own).cloned().collect()
    }

    /// Sends a message to the user's devices that want to hear an app, as long as their sessions
    /// may still read it: `allowed` asks the database.
    pub(crate) fn send<F>(
        &self,
        app: &str,
        owner_id: &str,
        topic: &str,
        message: Value,
        keep: Duration,
        allowed: impl Fn(String) -> F + Send + 'static,
    ) where
        F: Future<Output = Result<Value>> + Send,
    {
        let devices = self.devices(app, owner_id);
        if devices.is_empty() {
            return;
        }
        // What a service takes: at most 32 characters.
        let topic = B64.encode(&Sha256::digest(topic)[..18]);
        let push = self.clone();
        tokio::spawn(async move {
            for device in devices {
                let gone = match allowed(device.session_id.clone()).await {
                    Ok(_) => matches!(
                        push.deliver(&device, &topic, &message, keep).await,
                        Ok(false)
                    ),
                    Err(e) => matches!(e.status, 401 | 403),
                };
                if gone {
                    push.remove(&device.endpoint);
                }
            }
        });
    }

    /// Hands a message to a device's service. False when the device is gone.
    async fn deliver(
        &self,
        device: &Device,
        topic: &str,
        message: &Value,
        keep: Duration,
    ) -> Result<bool> {
        let url = reqwest::Url::parse(&device.endpoint).map_err(|_| AppError::invalid())?;
        let host = url.host_str().ok_or_else(AppError::invalid)?.to_owned();
        let port = url.port_or_known_default().unwrap_or(443);
        // The address comes from a browser, so it must not lead into the private network.
        let address = tokio::net::lookup_host((host.trim_matches(['[', ']']), port))
            .await
            .map_err(|_| AppError::internal())?
            .find(|a| self.allow_private || crate::net::public_address(a.ip()))
            .ok_or_else(AppError::invalid)?;
        let client = reqwest::Client::builder()
            .resolve(&host, address)
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy()
            .timeout(TIMEOUT)
            .build()
            .map_err(|_| AppError::internal())?;
        let secret = loop {
            if let Ok(key) = SecretKey::from_slice(&crate::auth::random_bytes::<32>()) {
                break key;
            }
        };
        let body = encrypt(
            &device.keys,
            &secret,
            &crate::auth::random_bytes::<16>(),
            message.to_string().as_bytes(),
        )
        .ok_or_else(AppError::invalid)?;
        let signer = self.signer()?;
        let token = token(&signer, &url.origin().ascii_serialization());
        let answer = client
            .post(url)
            .header("ttl", keep.as_secs())
            .header("urgency", "high")
            // A newer message about the same topic replaces one that was not shown yet.
            .header("topic", topic)
            .header("content-encoding", "aes128gcm")
            .header("content-type", "application/octet-stream")
            .header(
                "authorization",
                format!("vapid t={token}, k={}", public(&signer)),
            )
            .body(body)
            .send()
            .await
            .map_err(|_| AppError::internal())?;
        match answer.status().as_u16() {
            404 | 410 => Ok(false),
            200..=299 => Ok(true),
            status => {
                eprintln!("A notification service answered {status}.");
                Ok(true)
            }
        }
    }
}

/// The script that shows them. A browser wants it at the top of the site.
pub(crate) fn worker() -> Response {
    let headers = [
        (header::CONTENT_TYPE, "text/javascript; charset=utf-8"),
        (header::CACHE_CONTROL, "no-cache"),
    ];
    (headers, include_str!("push-worker.js")).into_response()
}

fn public(key: &SigningKey) -> String {
    B64.encode(key.verifying_key().to_encoded_point(false).as_bytes())
}

/// Proves to a service that the message is from the one the browser allowed (RFC 8292).
fn token(key: &SigningKey, audience: &str) -> String {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let claims =
        json!({ "aud": audience, "exp": now + KEEP.as_secs(), "sub": "mailto:push@dar.invalid" });
    let text = format!(
        "{}.{}",
        B64.encode(r#"{"typ":"JWT","alg":"ES256"}"#),
        B64.encode(claims.to_string())
    );
    let signature: Signature = key.sign(text.as_bytes());
    format!("{text}.{}", B64.encode(signature.to_bytes()))
}

fn hmac(key: &[u8], parts: &[&[u8]]) -> [u8; 32] {
    let mut mac = <Hmac<Sha256> as Mac>::new_from_slice(key).expect("any length");
    for part in parts {
        mac.update(part);
    }
    mac.finalize().into_bytes().into()
}

/// One record of `aes128gcm` for the device's key (RFC 8291).
fn encrypt(keys: &Keys, secret: &SecretKey, salt: &[u8; 16], text: &[u8]) -> Option<Vec<u8>> {
    let device = B64.decode(&keys.p256dh).ok()?;
    let auth = B64.decode(&keys.auth).ok()?;
    let theirs = PublicKey::from_sec1_bytes(&device).ok()?;
    let own = secret.public_key().to_encoded_point(false);
    let shared = p256::ecdh::diffie_hellman(secret.to_nonzero_scalar(), theirs.as_affine());
    let first = hmac(&auth, &[shared.raw_secret_bytes()]);
    let input = hmac(&first, &[b"WebPush: info\0", &device, own.as_bytes(), &[1]]);
    let base = hmac(salt, &[&input]);
    let key = hmac(&base, &[b"Content-Encoding: aes128gcm\0", &[1]]);
    let nonce = hmac(&base, &[b"Content-Encoding: nonce\0", &[1]]);
    let cipher = Aes128Gcm::new(Key::<Aes128Gcm>::from_slice(&key[..16]));
    // The byte 2 ends the last record.
    let sealed = cipher
        .encrypt(
            Nonce::from_slice(&nonce[..12]),
            [text, &[2]].concat().as_slice(),
        )
        .ok()?;
    let mut body = salt.to_vec();
    body.extend(4096u32.to_be_bytes());
    body.push(own.len() as u8);
    body.extend(own.as_bytes());
    body.extend(sealed);
    Some(body)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_message_is_encrypted_as_in_the_standard() {
        // RFC 8291, appendix A.
        let keys = Keys {
            p256dh: "BCVxsr7N_eNgVRqvHtD0zTZsEc6-VV-JvLexhqUzORcxaOzi6-AYWXvTBHm4bjyPjs7Vd8pZGH6SRpkNtoIAiw4".into(),
            auth: "BTBZMqHH6r4Tts7J_aSIgg".into(),
        };
        let secret = B64
            .decode("yfWPiYE-n46HLnH0KqZOF1fJJU3MYrct3AELtAQ-oRw")
            .unwrap();
        let salt = B64.decode("DGv6ra1nlYgDCS1FRnbzlw").unwrap();
        let body = encrypt(
            &keys,
            &SecretKey::from_slice(&secret).unwrap(),
            &salt.try_into().unwrap(),
            b"When I grow up, I want to be a watermelon",
        );
        assert_eq!(
            B64.encode(body.unwrap()),
            "DGv6ra1nlYgDCS1FRnbzlwAAEABBBP4z9KsN6nGRTbVYI_c7VJSPQTBtkgcy27mlmlMoZIIgDll6e3vCYLocInmYWAmS6TlzAC8wEqKK6PBru3jl7A_yl95bQpu6cVPTpK4Mqgkf1CXztLVBSt2Ks3oZwbuwXPXLWyouBWLVWGNWQexSgSxsj_Qulcy4a-fN"
        );
    }

    #[test]
    fn devices_outlive_a_restart_but_not_their_session() {
        let dir = std::env::temp_dir().join(format!("dar-push-{}", crate::auth::uuid()));
        std::fs::create_dir(&dir).unwrap();
        let file = dir.join("push.json");
        let subscription = |endpoint: &str| Subscription {
            endpoint: endpoint.into(),
            keys: Keys {
                p256dh: B64.encode([4; 65]),
                auth: B64.encode([1; 16]),
            },
        };
        let push = Push::open(file.clone(), false).unwrap();
        let key = push.key().unwrap();
        let add = |app: &str, session: &str, endpoint: &str| {
            push.add(app, "a", session, subscription(endpoint))
        };
        add("agent", "one", "https://push.example/1").unwrap();
        add("agent", "two", "https://push.example/2").unwrap();
        add("chat", "two", "https://push.example/2").unwrap();
        assert!(add("agent", "two", "http://push.example/2").is_err());
        let push = Push::open(file, false).unwrap();
        assert_eq!(push.key().unwrap(), key);
        push.forget_session("one");
        assert!(!push.leave("chat", "b", "https://push.example/2").unwrap());
        let left = |app: &str| -> Vec<String> {
            let devices = push.devices(app, "a").into_iter();
            devices.map(|d| d.endpoint).collect()
        };
        assert_eq!(left("agent"), ["https://push.example/2"]);
        assert_eq!(left("chat"), ["https://push.example/2"]);
        assert!(push.leave("agent", "a", "https://push.example/2").unwrap());
        assert_eq!(left("agent"), [""; 0]);
        assert_eq!(left("chat"), ["https://push.example/2"]);
        assert!(!push.leave("chat", "a", "https://push.example/2").unwrap());
        assert_eq!(left("chat"), [""; 0]);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
