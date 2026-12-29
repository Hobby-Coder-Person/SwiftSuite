//! Microsoft Graph, the documented way into a OneDrive.
use crate::db::Item;
use crate::{hash, time};
use serde::{Deserialize, Serialize};
use std::io::Read;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[derive(Debug, Clone)]
pub enum Error {
    /// The service answered with an error.
    Http { status: u16, code: String },
    /// No answer: offline, timeout, dropped connection.
    Net(String),
    /// Sign-in is needed.
    Auth(String),
    /// A problem on this PC.
    Local(String),
}
impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        match self {
            Error::Http { status, code } => write!(f, "server said {status} {code}"),
            Error::Net(s) => write!(f, "network: {s}"),
            Error::Auth(s) => write!(f, "sign-in: {s}"),
            Error::Local(s) => write!(f, "{s}"),
        }
    }
}
impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        Error::Local(e.to_string())
    }
}
impl Error {
    pub fn status(&self) -> u16 {
        if let Error::Http { status, .. } = self { *status } else { 0 }
    }
}
pub type Res<T> = Result<T, Error>;

/// Something that is only looked at for being there.
#[derive(Debug, Clone)]
pub struct Here;
impl<'a> Deserialize<'a> for Here {
    fn deserialize<D: serde::Deserializer<'a>>(d: D) -> Result<Here, D::Error> {
        serde::de::IgnoredAny::deserialize(d).map(|_| Here)
    }
}
impl Serialize for Here {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_bool(true)
    }
}

#[derive(Deserialize, Serialize, Debug, Clone, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct Remote {
    pub id: String,
    pub name: String,
    pub size: i64,
    pub e_tag: String,
    pub c_tag: String,
    pub web_url: String,
    pub parent_reference: Parent,
    pub file_system_info: Times,
    pub file: Option<FileFacet>,
    pub folder: Option<Here>,
    pub root: Option<Here>,
    pub deleted: Option<Here>,
    pub package: Option<Here>,
    pub remote_item: Option<Here>,
}
#[derive(Deserialize, Serialize, Debug, Clone, Default)]
#[serde(default)]
pub struct Parent {
    pub id: String,
}
#[derive(Deserialize, Serialize, Debug, Clone, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct Times {
    pub created_date_time: String,
    pub last_modified_date_time: String,
}
#[derive(Deserialize, Serialize, Debug, Clone, Default)]
#[serde(default)]
pub struct FileFacet {
    pub hashes: Hashes,
}
#[derive(Deserialize, Serialize, Debug, Clone, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct Hashes {
    pub quick_xor_hash: Option<String>,
}

impl Remote {
    pub fn hash(&self) -> Option<Vec<u8>> {
        hash::unb64(self.file.as_ref()?.hashes.quick_xor_hash.as_ref()?)
    }
    pub fn item(&self, parent: i64) -> Item {
        let now = time::now();
        let dir = self.folder.is_some();
        Item {
            rid: 0,
            id: self.id.clone(),
            parent,
            name: self.name.clone(),
            dir,
            size: if dir { 0 } else { self.size },
            mtime: time::from_iso(&self.file_system_info.last_modified_date_time).unwrap_or(now),
            ctime: time::from_iso(&self.file_system_info.created_date_time).unwrap_or(now),
            etag: self.e_tag.clone(),
            ctag: self.c_tag.clone(),
            hash: self.hash(),
            fid: 0,
            state: 0,
        }
    }
}

#[derive(Deserialize, Default)]
pub struct Page {
    #[serde(default)]
    pub value: Vec<Remote>,
    #[serde(rename = "@odata.nextLink")]
    pub next: Option<String>,
    #[serde(rename = "@odata.deltaLink")]
    pub delta: Option<String>,
}

pub struct Graph {
    http: ureq::Agent,
    pub base: String,
    token: Box<dyn Fn(bool) -> Res<String> + Send + Sync>,
    /// Nobody sends before this moment (FILETIME): the service asked us to slow down.
    gate: AtomicI64,
    /// When a connection problem was last logged.
    told: AtomicI64,
    pub up: AtomicI64,
    pub down: AtomicI64,
    /// Bytes handed to the network, counted as they go. `up` counts what has arrived.
    pub sent: AtomicI64,
    /// Files on their way, for showing progress.
    pub moves: Mutex<Vec<Arc<Move>>>,
}

/// One file being sent or fetched.
pub struct Move {
    pub rel: String,
    pub up: bool,
    pub size: i64,
    pub done: AtomicI64,
    pub since: std::time::Instant,
    /// Says whether sending the rest has become pointless.
    pub over: Mutex<Option<Box<dyn Fn() -> bool + Send>>>,
    pub ended: AtomicBool,
    asked: AtomicI64,
}
impl Move {
    /// Asks at most once a second, as this runs for every piece that is sent.
    pub fn ended(&self) -> bool {
        let now = self.since.elapsed().as_millis() as i64;
        let last = self.asked.load(Relaxed);
        if !self.ended.load(Relaxed) && now - last >= 1000 && self.asked.swap(now, Relaxed) == last {
            let over = self.over.lock().unwrap().as_ref().is_some_and(|f| f());
            self.ended.store(over, Relaxed);
        }
        self.ended.load(Relaxed)
    }
}
/// Takes the file off the list when dropped.
pub struct Moving<'a>(&'a Graph, pub Arc<Move>);
impl Drop for Moving<'_> {
    fn drop(&mut self) {
        self.0.moves.lock().unwrap().retain(|m| !Arc::ptr_eq(m, &self.1));
    }
}

pub enum Body<'a> {
    None,
    Json(String),
    /// Content of a file, with the place it starts at.
    File(&'a [u8], &'a Move, i64),
}

/// Hands content over in small pieces and says how far it is.
struct Told<'a> {
    left: &'a [u8],
    to: &'a Move,
    all: &'a AtomicI64,
}
impl std::io::Read for Told<'_> {
    fn read(&mut self, b: &mut [u8]) -> std::io::Result<usize> {
        if self.to.ended() {
            return Err(std::io::Error::other(ENDED));
        }
        let n = b.len().min(self.left.len()).min(64 << 10);
        b[..n].copy_from_slice(&self.left[..n]);
        self.left = &self.left[n..];
        self.to.done.fetch_add(n as i64, Relaxed);
        self.all.fetch_add(n as i64, Relaxed);
        Ok(n)
    }
}

type Response = ureq::http::Response<ureq::Body>;

const ENDED: &str = "the file was deleted, moved away or changed while it was sent";

/// Largest file sent in a single request; bigger ones use an upload session.
pub const SIMPLE_MAX: i64 = 10 << 20;
/// Upload sessions want multiples of 320 KiB.
pub const FRAGMENT: usize = 32 * 320 * 1024;

/// OneDrive in the browser.
pub const HOME: &str = "https://onedrive.live.com/my";
/// Where to see an item in the browser. For the drive as a whole the service names its
/// storage address, which answers "File Not Found" to people.
pub fn page(url: &str) -> &str {
    let host = url.strip_prefix("https://").and_then(|u| u.split(['/', '?']).next()).unwrap_or("");
    if host.eq_ignore_ascii_case("my.microsoftpersonalcontent.com") { HOME } else { url }
}
#[test]
fn pages() {
    assert_eq!(page("https://my.microsoftpersonalcontent.com/personal/0/Documents"), HOME);
    for u in ["https://onedrive.live.com?cid=1&id=1!2", "https://example.invalid/my.microsoftpersonalcontent.com"] {
        assert_eq!(page(u), u)
    }
}

pub fn esc(s: &str) -> String {
    s.bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) {
                (b as char).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect()
}

impl Graph {
    pub fn new(base: &str, token: Box<dyn Fn(bool) -> Res<String> + Send + Sync>) -> Graph {
        let http = ureq::Agent::config_builder()
            .http_status_as_error(false)
            .max_redirects(0)
            .max_redirects_will_error(false)
            .max_idle_connections(64)
            .max_idle_connections_per_host(32)
            .timeout_connect(Some(Duration::from_secs(15)))
            .timeout_recv_response(Some(Duration::from_secs(100)))
            .user_agent("SwiftDrive/0.1")
            .build()
            .into();
        Graph {
            http,
            base: base.trim_end_matches('/').into(),
            token,
            gate: AtomicI64::new(0),
            told: AtomicI64::new(0),
            up: AtomicI64::new(0),
            down: AtomicI64::new(0),
            sent: AtomicI64::new(0),
            moves: Default::default(),
        }
    }

    /// Seconds until requests go out again, if the service asked us to wait.
    pub fn waiting(&self) -> Option<i64> {
        let s = (self.gate.load(Relaxed) - time::now() + 9_999_999) / 10_000_000;
        (s > 0).then_some(s)
    }

    /// One request with retries for everything that is worth retrying. `auth`
    /// must be false for the pre-signed addresses Graph hands out.
    fn send(&self, method: &str, url: &str, auth: bool, headers: &[(&str, &str)], body: &Body) -> Res<Response> {
        let mut fresh = false;
        let mut wait = Duration::from_millis(500);
        for attempt in 0.. {
            loop {
                if let Body::File(_, to, _) = body
                    && to.ended()
                {
                    return Err(Error::Local(ENDED.into()));
                }
                let ms = (self.gate.load(Relaxed) - time::now()) / 10_000;
                if ms <= 0 {
                    break;
                }
                std::thread::sleep(Duration::from_millis(ms.min(1000) as u64));
            }
            let mut b = ureq::http::Request::builder().method(method).uri(url);
            if auth {
                b = b.header("Authorization", format!("Bearer {}", (self.token)(fresh)?));
            }
            for (k, v) in headers {
                b = b.header(*k, *v);
            }
            let bad = |e: ureq::http::Error| Error::Local(e.to_string());
            let r = match body {
                Body::None if matches!(method, "POST" | "PUT" | "PATCH") => {
                    self.http.run(b.body(&[][..]).map_err(bad)?)
                }
                Body::None => self.http.run(b.body(()).map_err(bad)?),
                Body::Json(s) => {
                    self.http.run(b.header("Content-Type", "application/json").body(s.as_bytes()).map_err(bad)?)
                }
                Body::File(d, to, at) => {
                    // A second try starts over.
                    to.done.store(*at, Relaxed);
                    let mut r = Told { left: d, to, all: &self.sent };
                    self.http.run(
                        b.header("Content-Type", "application/octet-stream")
                            .header("Content-Length", d.len())
                            .body(ureq::SendBody::from_reader(&mut r))
                            .map_err(bad)?,
                    )
                }
            };
            if let Body::File(_, to, _) = body
                && r.is_err()
                && to.ended()
            {
                return Err(Error::Local(ENDED.into()));
            }
            let err = match r {
                Ok(mut r) => {
                    let st = r.status().as_u16();
                    if st < 400 {
                        return Ok(r);
                    }
                    if st == 401 && auth && !fresh {
                        fresh = true;
                        continue;
                    }
                    if let Some(s) = r.headers().get("retry-after").and_then(|v| v.to_str().ok()?.parse::<i64>().ok()) {
                        let until = time::now() + s.min(300) * 10_000_000;
                        // Many requests get the same answer at once: one line is enough.
                        if self.gate.fetch_max(until, Relaxed) + 20_000_000 < until {
                            crate::log(format!("The service answered {st} and asked to wait {s} s"))
                        }
                    }
                    let text = r.body_mut().read_to_string().unwrap_or_default();
                    let v = serde_json::from_str::<serde_json::Value>(&text).unwrap_or_default();
                    let code = v["error"]["code"].as_str().unwrap_or_default().to_owned();
                    if matches!(st, 400 | 403) || st == 409 && url.ends_with("/createUploadSession") {
                        crate::log(format!("The service answered {st} to a {method}: {}", v["error"]))
                    }
                    // Without our sign-in, it is the address that has expired.
                    let e = if st == 401 && auth { Error::Auth(code) } else { Error::Http { status: st, code } };
                    if !matches!(st, 408 | 429 | 500 | 502 | 503 | 504 | 509) {
                        return Err(e);
                    }
                    e
                }
                Err(e) => {
                    let (now, last) = (time::now(), self.told.load(Relaxed));
                    if now - last > 100_000_000 && self.told.compare_exchange(last, now, Relaxed, Relaxed).is_ok() {
                        crate::log(format!("No answer to a {method}, try {}: {e}", attempt + 1))
                    }
                    Error::Net(e.to_string())
                }
            };
            if attempt >= 4 {
                return Err(err);
            }
            std::thread::sleep(wait);
            wait *= 2;
        }
        unreachable!()
    }
    fn json<T: serde::de::DeserializeOwned>(
        &self,
        method: &str,
        url: &str,
        headers: &[(&str, &str)],
        body: &Body,
    ) -> Res<T> {
        let mut r = self.send(method, url, true, headers, body)?;
        parse(&mut r)
    }
    fn url(&self, tail: &str) -> String {
        format!("{}{tail}", self.base)
    }

    pub fn moving(&self, rel: &str, up: bool, size: i64) -> Moving<'_> {
        let m = Arc::new(Move {
            rel: rel.into(),
            up,
            size,
            done: AtomicI64::new(0),
            since: std::time::Instant::now(),
            over: Mutex::new(None),
            ended: AtomicBool::new(false),
            asked: AtomicI64::new(0),
        });
        self.moves.lock().unwrap().push(m.clone());
        Moving(self, m)
    }
    pub fn drive(&self) -> Res<serde_json::Value> {
        self.json("GET", &self.url("/me/drive?$select=id,quota,owner"), &[], &Body::None)
    }
    pub fn root(&self) -> Res<Remote> {
        self.json("GET", &self.url("/me/drive/root"), &[], &Body::None)
    }
    /// One page of changes. `link` is the address the last page gave, or none to list everything.
    pub fn delta(&self, link: Option<&str>) -> Res<Page> {
        let first = self.url("/me/drive/root/delta?$top=1000&$select=id,name,size,eTag,cTag,parentReference,file,folder,root,deleted,package,remoteItem,fileSystemInfo");
        self.json("GET", link.unwrap_or(&first), &[], &Body::None)
    }
    pub fn item(&self, id: &str) -> Res<Remote> {
        self.json("GET", &self.url(&format!("/me/drive/items/{}", esc(id))), &[], &Body::None)
    }
    pub fn child(&self, parent: &str, name: &str) -> Res<Remote> {
        self.json("GET", &self.url(&format!("/me/drive/items/{}:/{}:", esc(parent), esc(name))), &[], &Body::None)
    }
    pub fn mkdir(&self, parent: &str, name: &str) -> Res<Remote> {
        let b = serde_json::json!({"name": name, "folder": {}, "@microsoft.graph.conflictBehavior": "fail"});
        self.json(
            "POST",
            &self.url(&format!("/me/drive/items/{}/children", esc(parent))),
            &[],
            &Body::Json(b.to_string()),
        )
    }
    pub fn patch(&self, id: &str, body: serde_json::Value) -> Res<Remote> {
        self.json("PATCH", &self.url(&format!("/me/drive/items/{}", esc(id))), &[], &Body::Json(body.to_string()))
    }
    pub fn delete(&self, id: &str) -> Res<()> {
        match self.send("DELETE", &self.url(&format!("/me/drive/items/{}", esc(id))), true, &[], &Body::None) {
            Err(e) if e.status() == 404 => Ok(()),
            r => r.map(drop),
        }
    }
    /// A link anyone can open to view the item.
    pub fn share(&self, id: &str) -> Res<String> {
        let v: serde_json::Value = self.json(
            "POST",
            &self.url(&format!("/me/drive/items/{}/createLink", esc(id))),
            &[],
            &Body::Json(r#"{"type":"view"}"#.into()),
        )?;
        v["link"]["webUrl"].as_str().map(Into::into).ok_or(Error::Net("no link in the answer".into()))
    }
    /// A small picture of the file, made by the service: nothing is downloaded in full.
    pub fn thumbnail(&self, id: &str) -> Res<Vec<u8>> {
        let r = self.send(
            "GET",
            &self.url(&format!("/me/drive/items/{}/thumbnails/0/large/content", esc(id))),
            true,
            &[],
            &Body::None,
        )?;
        let mut r = match r.headers().get("location") {
            Some(l) => self.send("GET", l.to_str().unwrap_or(""), false, &[], &Body::None)?,
            None => r,
        };
        r.body_mut().read_to_vec().map_err(|e| Error::Net(e.to_string()))
    }

    /// Earlier versions, newest first: ID, time and size. The present one is left out.
    pub fn versions(&self, id: &str) -> Res<Vec<(String, i64, i64)>> {
        let v: serde_json::Value =
            self.json("GET", &self.url(&format!("/me/drive/items/{}/versions", esc(id))), &[], &Body::None)?;
        let mut o: Vec<_> = v["value"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|x| {
                Some((
                    x["id"].as_str()?.to_owned(),
                    time::from_iso(x["lastModifiedDateTime"].as_str()?)?,
                    x["size"].as_i64()?,
                ))
            })
            .collect();
        o.sort_by_key(|x| std::cmp::Reverse(x.1));
        Ok(o.split_off(o.len().min(1)))
    }
    /// Make an earlier version the present one. The present one becomes a version.
    pub fn restore_version(&self, id: &str, version: &str) -> Res<()> {
        self.send(
            "POST",
            &self.url(&format!("/me/drive/items/{}/versions/{}/restoreVersion", esc(id), esc(version))),
            true,
            &[],
            &Body::None,
        )
        .map(drop)
    }

    /// The pre-signed address of the content. Good for about an hour.
    pub fn content_url(&self, id: &str) -> Res<String> {
        self.address_of(&format!("/me/drive/items/{}/content", esc(id)))
    }
    pub fn version_url(&self, id: &str, version: &str) -> Res<String> {
        self.address_of(&format!("/me/drive/items/{}/versions/{}/content", esc(id), esc(version)))
    }
    fn address_of(&self, what: &str) -> Res<String> {
        let r = self.send("GET", &self.url(what), true, &[("Range", "bytes=0-0")], &Body::None)?;
        r.headers()
            .get("location")
            .and_then(|l| Some(l.to_str().ok()?.to_owned()))
            .ok_or(Error::Net("no download address".into()))
    }
    /// Read `len` bytes at `offset`, handing them to `sink` in pieces of `piece`
    /// bytes (the last may be shorter). Picks up where it was after a drop.
    /// `total` is the size the file must have.
    pub fn read_range(
        &self,
        url: &str,
        offset: i64,
        len: i64,
        total: i64,
        piece: usize,
        sink: &mut dyn FnMut(i64, &[u8]) -> Res<()>,
    ) -> Res<()> {
        let mut buf = vec![0u8; piece.min(len as usize)];
        let (mut pos, end, mut drops) = (offset, offset + len, 0);
        while pos < end {
            let r = self.send("GET", url, false, &[("Range", &format!("bytes={pos}-{}", end - 1))], &Body::None)?;
            let size =
                r.headers().get("content-range").and_then(|v| v.to_str().ok()?.rsplit('/').next()?.parse::<i64>().ok());
            if size.is_some_and(|s| s != total) || size.is_none() && (pos != 0 || end != total) {
                return Err(Error::Http { status: 412, code: "contentChanged".into() });
            }
            let mut rd = r.into_body().into_with_config().limit(u64::MAX).reader();
            let mut n = 0;
            'read: while pos < end {
                let want = buf.len().min((end - pos) as usize);
                let t = std::time::Instant::now();
                // On a slow line, hand over what is there every second: Windows gives up
                // on a reader that hears nothing for a minute. Only whole 4 KB blocks may be given.
                while n < want && !(n >= 4096 && t.elapsed().as_secs() >= 1) {
                    match rd.read(&mut buf[n..want]) {
                        Ok(0) | Err(_) => break 'read,
                        Ok(k) => n += k,
                    }
                }
                let k = if n == want { n } else { n & !4095 };
                self.down.fetch_add(k as i64, Relaxed);
                sink(pos, &buf[..k])?;
                buf.copy_within(k..n, 0);
                n -= k;
                pos += k as i64;
                drops = 0;
            }
            if pos < end {
                drops += 1;
                if drops > 4 {
                    return Err(Error::Net("the download keeps stopping".into()));
                }
                std::thread::sleep(Duration::from_millis(200 << drops));
            }
        }
        Ok(())
    }

    /// Where content goes: a new name in a folder, or a new version of an item.
    fn target(&self, t: &Target) -> String {
        match t {
            Target::New { parent, name } => self.url(&format!("/me/drive/items/{}:/{}:", esc(parent), esc(name))),
            Target::Replace { id, .. } => self.url(&format!("/me/drive/items/{}", esc(id))),
        }
    }
    pub fn upload_small(&self, t: &Target, data: &[u8], to: &Move) -> Res<Remote> {
        let mut url = format!("{}/content", self.target(t));
        let mut h = vec![];
        match t {
            Target::New { .. } => url += "?@microsoft.graph.conflictBehavior=fail",
            Target::Replace { etag, .. } => h.push(("If-Match", *etag)),
        }
        let r = self.json("PUT", &url, &h, &Body::File(data, to, 0))?;
        self.up.fetch_add(data.len() as i64, Relaxed);
        Ok(r)
    }
    pub fn session(&self, t: &Target, mtime: i64, ctime: i64) -> Res<String> {
        let mut item = serde_json::json!({"fileSystemInfo": {"lastModifiedDateTime": time::to_iso(mtime), "createdDateTime": time::to_iso(ctime)}});
        let mut h = vec![];
        match t {
            Target::New { name, .. } => {
                item["@microsoft.graph.conflictBehavior"] = "fail".into();
                item["name"] = (*name).into();
            }
            Target::Replace { etag, .. } => {
                item["@microsoft.graph.conflictBehavior"] = "replace".into();
                h.push(("If-Match", *etag));
            }
        }
        let v: serde_json::Value = self.json(
            "POST",
            &format!("{}/createUploadSession", self.target(t)),
            &h,
            &Body::Json(serde_json::json!({"item": item}).to_string()),
        )?;
        v["uploadUrl"].as_str().map(Into::into).ok_or(Error::Net("no upload address".into()))
    }
    /// The first byte the session still needs.
    pub fn session_pos(&self, url: &str) -> Res<i64> {
        let v: serde_json::Value = parse(&mut self.send("GET", url, false, &[], &Body::None)?)?;
        v["nextExpectedRanges"][0]
            .as_str()
            .and_then(|s| s.split('-').next()?.parse().ok())
            .ok_or(Error::Net("no range in the answer".into()))
    }
    /// Give up a session, so that the service drops what it has of the file.
    pub fn end_session(&self, url: &str) -> Res<()> {
        self.send("DELETE", url, false, &[], &Body::None).map(drop)
    }
    /// Send one fragment. The finished item comes back with the last one.
    pub fn fragment(&self, url: &str, pos: i64, data: &[u8], total: i64, to: &Move) -> Res<Option<Remote>> {
        let range = format!("bytes {pos}-{}/{total}", pos + data.len() as i64 - 1);
        let mut r = self.send("PUT", url, false, &[("Content-Range", &range)], &Body::File(data, to, pos))?;
        self.up.fetch_add(data.len() as i64, Relaxed);
        if r.status().as_u16() == 202 { Ok(None) } else { parse(&mut r).map(Some) }
    }
}

pub enum Target<'a> {
    New { parent: &'a str, name: &'a str },
    Replace { id: &'a str, etag: &'a str },
}

fn parse<T: serde::de::DeserializeOwned>(r: &mut Response) -> Res<T> {
    let t = Instant::now();
    let v = r.body_mut().with_config().limit(256 << 20).read_to_vec().map_err(|e| Error::Net(e.to_string()))?;
    serde_json::from_slice(&v).map_err(|e| Error::Net(format!("unreadable answer after {:?}: {e}", t.elapsed())))
}
