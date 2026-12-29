//! A stand-in for Microsoft Graph, for tests and benchmarks. Follows the documented
//! answers: paged changes, redirects to content, eTags, upload sessions, throttling.
use crate::{hash, time};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::sync::{Arc, Mutex};

#[derive(Clone)]
pub struct Node {
    pub parent: String,
    pub name: String,
    pub dir: bool,
    pub data: Arc<Vec<u8>>,
    pub hash: [u8; 20],
    pub mtime: i64,
    pub ctime: i64,
    pub tag: u64,
    pub ctag: u64,
    pub seq: u64,
    pub gone: bool,
    /// Earlier contents, oldest first.
    pub old: Vec<(Arc<Vec<u8>>, i64)>,
}
#[derive(Default)]
pub struct Store {
    pub nodes: HashMap<String, Node>,
    names: HashMap<(String, String), String>,
    seq: u64,
    next: u64,
    pub sessions: HashMap<String, Session>,
    /// Everything in order of change, as of this `seq`.
    sorted: (u64, Vec<(String, u64)>),
    /// Changes older than this are forgotten: the client must list everything again.
    pub forget_before: u64,
}
pub struct Session {
    parent: String,
    name: String,
    replace: Option<String>,
    made: String,
    mtime: Option<i64>,
    data: Vec<u8>,
}
#[derive(Default)]
pub struct Mock {
    pub s: Mutex<Store>,
    pub port: AtomicUsize,
    /// Fail every n-th request (0: never).
    pub fail_every: AtomicUsize,
    /// Cut every n-th download or fragment short.
    pub drop_every: AtomicUsize,
    /// Added to every request, in milliseconds.
    pub latency: AtomicUsize,
    pub requests: AtomicUsize,
    pub page: AtomicUsize,
    /// Bytes per second for each download (0: as fast as possible).
    pub speed: AtomicUsize,
    /// Seconds to wait that go with a made-up failure.
    pub retry_after: AtomicUsize,
    /// The next fragment is refused, as the address has expired. 2: and what it left cannot be replaced.
    pub expire: AtomicUsize,
    /// Names of such uploads, with the number.
    pub taken: Mutex<HashMap<String, usize>>,
    /// Refuse to make a folder with this name so many times.
    pub refuse: Mutex<(String, usize)>,
    /// Damage this many downloads.
    pub corrupt: AtomicUsize,
    drops: AtomicUsize,
}
pub const ROOT: &str = "M!root";

struct Reply(u16, Vec<(String, String)>, Arc<Vec<u8>>, std::ops::Range<usize>);
fn js(st: u16, v: Value) -> Reply {
    let b = v.to_string().into_bytes();
    let n = b.len();
    Reply(st, vec![("Content-Type".into(), "application/json".into())], Arc::new(b), 0..n)
}
fn fail(st: u16, code: &str) -> Reply {
    js(st, json!({"error": {"code": code, "message": code}}))
}
fn unesc(s: &str) -> String {
    let b = s.as_bytes();
    let (mut o, mut i) = (Vec::new(), 0);
    while i < b.len() {
        if b[i] == b'%'
            && i + 2 < b.len()
            && let Ok(v) = u8::from_str_radix(&s[i + 1..i + 3], 16)
        {
            o.push(v);
            i += 3;
            continue;
        }
        o.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&o).into_owned()
}

impl Store {
    fn key(p: &str, n: &str) -> (String, String) {
        (p.into(), n.to_lowercase())
    }
    fn touch(&mut self, id: &str, content: bool) {
        self.seq += 1;
        let q = self.seq;
        let n = self.nodes.get_mut(id).unwrap();
        n.seq = q;
        n.tag += 1;
        if content {
            n.ctag += 1
        }
    }
    pub fn add(&mut self, parent: &str, name: &str, data: Option<Vec<u8>>, mtime: i64) -> String {
        self.next += 1;
        let id = format!("M!{}", self.next);
        let h = data.as_ref().map_or([0; 20], |d| hash::of(d));
        self.nodes.insert(
            id.clone(),
            Node {
                parent: parent.into(),
                name: name.into(),
                dir: data.is_none(),
                data: Arc::new(data.unwrap_or_default()),
                hash: h,
                mtime,
                ctime: mtime,
                tag: 0,
                ctag: 0,
                seq: 0,
                gone: false,
                old: vec![],
            },
        );
        self.names.insert(Self::key(parent, name), id.clone());
        self.touch(&id, true);
        id
    }
    pub fn child(&self, parent: &str, name: &str) -> Option<String> {
        self.names.get(&Self::key(parent, name)).cloned()
    }
    pub fn find(&self, path: &str) -> Option<String> {
        path.split('/').filter(|s| !s.is_empty()).try_fold(ROOT.to_owned(), |p, n| self.child(&p, n))
    }
    pub fn write(&mut self, id: &str, data: Vec<u8>) {
        let n = self.nodes.get_mut(id).unwrap();
        n.hash = hash::of(&data);
        n.old.push((std::mem::replace(&mut n.data, Arc::new(data)), n.mtime));
        n.mtime = time::now();
        self.touch(id, true);
    }
    pub fn rename(&mut self, id: &str, parent: &str, name: &str) {
        let n = self.nodes.get_mut(id).unwrap();
        let old = Self::key(&n.parent, &n.name);
        n.parent = parent.into();
        n.name = name.into();
        self.names.remove(&old);
        self.names.insert(Self::key(parent, name), id.into());
        self.touch(id, false);
    }
    pub fn delete(&mut self, id: &str) {
        let kids: Vec<String> =
            self.nodes.iter().filter(|(_, n)| n.parent == id && !n.gone).map(|(k, _)| k.clone()).collect();
        for k in kids {
            self.delete(&k);
        }
        let n = self.nodes.get_mut(id).unwrap();
        n.gone = true;
        let k = Self::key(&n.parent, &n.name);
        self.names.remove(&k);
        self.touch(id, false);
    }
    /// Everything as `path -> content` (`None` for folders).
    pub fn tree(&self) -> BTreeMap<String, Option<Arc<Vec<u8>>>> {
        self.nodes
            .iter()
            .filter(|(k, n)| !n.gone && *k != ROOT && n.seq > 0)
            .map(|(_, n)| {
                let mut p = n.name.clone();
                let mut at = n.parent.clone();
                while at != ROOT {
                    let q = &self.nodes[&at];
                    p = format!("{}\\{p}", q.name);
                    at = q.parent.clone();
                }
                (p, (!n.dir).then(|| n.data.clone()))
            })
            .collect()
    }
    fn show(&self, id: &str) -> Value {
        let n = &self.nodes[id];
        let mut v = json!({"id": id, "name": n.name, "size": n.data.len(), "eTag": format!("\"{id},{}\"", n.tag), "cTag": format!("\"c:{id},{}\"", n.ctag),
            "webUrl": format!("https://example.invalid/{id}"), "parentReference": {"id": n.parent}, "fileSystemInfo": {"createdDateTime": time::to_iso(n.ctime), "lastModifiedDateTime": time::to_iso(n.mtime)}});
        if id == ROOT {
            v["root"] = json!({})
        }
        if n.gone {
            v["deleted"] = json!({"state": "deleted"})
        }
        if n.dir {
            v["folder"] = json!({"childCount": 0})
        } else {
            v["file"] = json!({"hashes": {"quickXorHash": hash::b64(&n.hash)}})
        }
        v
    }
}

impl Mock {
    pub fn start() -> Arc<Mock> {
        let m = Arc::new(Mock::default());
        m.page.store(1000, Relaxed);
        m.s.lock().unwrap().nodes.insert(
            ROOT.into(),
            Node {
                parent: String::new(),
                name: "root".into(),
                dir: true,
                data: Default::default(),
                hash: [0; 20],
                mtime: time::now(),
                ctime: time::now(),
                tag: 1,
                ctag: 1,
                seq: 1,
                gone: false,
                old: vec![],
            },
        );
        m.s.lock().unwrap().seq = 1;
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        m.port.store(l.local_addr().unwrap().port() as usize, Relaxed);
        let w = Arc::downgrade(&m);
        std::thread::spawn(move || {
            for s in l.incoming().flatten() {
                let Some(m) = w.upgrade() else { return };
                std::thread::spawn(move || m.serve(s));
            }
        });
        m
    }
    pub fn url(&self) -> String {
        format!("http://127.0.0.1:{}", self.port.load(Relaxed))
    }
    fn serve(&self, s: TcpStream) -> Option<()> {
        let _ = s.set_nodelay(true);
        let mut out = s.try_clone().ok()?;
        let mut rd = BufReader::with_capacity(1 << 16, s);
        loop {
            let mut line = String::new();
            if rd.read_line(&mut line).ok()? == 0 {
                return None;
            }
            let mut it = line.split_whitespace();
            let (method, target) = (it.next()?.to_owned(), it.next()?.to_owned());
            let mut hs = HashMap::new();
            loop {
                let mut l = String::new();
                rd.read_line(&mut l).ok()?;
                let Some((k, v)) = l.trim_end().split_once(':') else { break };
                hs.insert(k.to_lowercase(), v.trim().to_owned());
            }
            let mut body = vec![0; hs.get("content-length").and_then(|v| v.parse().ok()).unwrap_or(0)];
            let v = self.speed.load(Relaxed);
            for c in body.chunks_mut(if v > 0 { (v / 20).max(1) } else { usize::MAX }) {
                rd.read_exact(c).ok()?;
                if v > 0 && c.len() >= 65536.min(v / 20) {
                    std::thread::sleep(std::time::Duration::from_millis(50))
                }
            }
            let n = self.requests.fetch_add(1, Relaxed) + 1;
            let ms = self.latency.load(Relaxed);
            if ms > 0 {
                std::thread::sleep(std::time::Duration::from_millis(ms as u64))
            }
            let every = self.fail_every.load(Relaxed);
            let mut cut = false;
            let r = if every > 0 && n.is_multiple_of(every) {
                let mut r = fail(if (n / every).is_multiple_of(2) { 429 } else { 503 }, "tooBusy");
                r.1.push(("Retry-After".into(), self.retry_after.load(Relaxed).to_string()));
                r
            } else {
                let r = self.answer(&method, &target, &hs, body);
                let every = self.drop_every.load(Relaxed);
                cut = every > 0
                    && (target.starts_with("/raw/") || target.starts_with("/up/"))
                    && r.3.len() > 1
                    && (self.drops.fetch_add(1, Relaxed) + 1).is_multiple_of(every);
                r
            };
            let mut h = format!("HTTP/1.1 {} X\r\nContent-Length: {}\r\n", r.0, r.3.len());
            for (k, v) in &r.1 {
                h += &format!("{k}: {v}\r\n");
            }
            let mut msg = (h + "\r\n").into_bytes();
            let data = &r.2[r.3.clone()];
            if cut {
                msg.extend(&data[..data.len() / 2]);
                let _ = out.write_all(&msg);
                let _ = out.shutdown(std::net::Shutdown::Both);
                return None;
            }
            if data.len() < 65536 {
                msg.extend(data);
                out.write_all(&msg).ok()?;
            } else {
                out.write_all(&msg).ok()?;
                let v = self.speed.load(Relaxed);
                for c in data.chunks(if v > 0 { (v / 20).max(1) } else { data.len() }) {
                    out.write_all(c).ok()?;
                    if v > 0 {
                        std::thread::sleep(std::time::Duration::from_millis(50))
                    }
                }
            }
        }
    }
    fn answer(&self, method: &str, target: &str, hs: &HashMap<String, String>, body: Vec<u8>) -> Reply {
        let (path, query) = target.split_once('?').unwrap_or((target, ""));
        let mut s = self.s.lock().unwrap();
        let range = hs.get("range").and_then(|r| {
            r.strip_prefix("bytes=")?
                .split_once('-')
                .map(|(a, b)| (a.parse::<usize>().unwrap_or(0), b.parse::<usize>().unwrap_or(usize::MAX - 1)))
        });
        if let Some(rest) = path.strip_prefix("/raw/") {
            if hs.contains_key("authorization") {
                return fail(400, "tokenLeaked");
            }
            let Some(n) = s.nodes.get(&unesc(rest)).filter(|n| !n.gone) else { return fail(404, "itemNotFound") };
            let mut data = match query.strip_prefix("v=").and_then(|v| v.parse::<usize>().ok()) {
                Some(v) => n.old[v].0.clone(),
                None => n.data.clone(),
            };
            let len = data.len();
            let (a, b) = range.unwrap_or((0, usize::MAX - 1));
            let b = (b + 1).min(len);
            if a >= b && len > 0 {
                return fail(416, "invalidRange");
            }
            if self.corrupt.load(Relaxed) > 0 {
                self.corrupt.fetch_sub(1, Relaxed);
                let mut d = (*data).clone();
                d[a] ^= 1;
                data = Arc::new(d);
            }
            return Reply(206, vec![("Content-Range".into(), format!("bytes {a}-{}/{len}", b.max(1) - 1))], data, a..b);
        }
        if let Some(k) = path.strip_prefix("/up/") {
            if method == "DELETE" {
                let Some(se) = s.sessions.remove(k) else { return js(404, json!({})) };
                if se.replace.is_none() && s.nodes[&se.made].seq == 0 {
                    s.nodes.remove(&se.made);
                    if s.child(&se.parent, &se.name).as_ref() == Some(&se.made) {
                        s.names.remove(&Store::key(&se.parent, &se.name));
                    }
                }
                return js(204, json!({}));
            }
            let Some(se) = s.sessions.get_mut(k) else { return fail(404, "itemNotFound") };
            if method == "PUT" && self.expire.load(Relaxed) > 0 {
                self.taken.lock().unwrap().insert(se.name.clone(), self.expire.swap(0, Relaxed));
            }
            if se.replace.is_none() && self.taken.lock().unwrap().contains_key(&se.name) {
                return fail(401, "unauthenticated");
            }
            if method == "GET" {
                return js(200, json!({"nextExpectedRanges": [format!("{}-", se.data.len())]}));
            }
            let cr = hs.get("content-range").cloned().unwrap_or_default();
            let (r, total) = cr.trim_start_matches("bytes ").split_once('/').unwrap_or(("0-0", "0"));
            let at: usize = r.split('-').next().unwrap().parse().unwrap_or(0);
            let total: usize = total.parse().unwrap_or(0);
            if at != se.data.len() {
                return fail(416, "invalidRange");
            }
            if !body.len().is_multiple_of(327680) && at + body.len() != total {
                return fail(400, "badFragment");
            }
            se.data.extend(&body);
            if se.data.len() < total {
                return js(202, json!({"nextExpectedRanges": [format!("{}-", se.data.len())]}));
            }
            let se = s.sessions.remove(k).unwrap();
            let id = match se.replace {
                Some(id) => {
                    s.write(&id, se.data);
                    id
                }
                None if s.child(&se.parent, &se.name) != Some(se.made.clone()) => {
                    return fail(409, "nameAlreadyExists");
                }
                None => {
                    s.write(&se.made, se.data);
                    se.made
                }
            };
            if let Some(t) = se.mtime {
                s.nodes.get_mut(&id).unwrap().mtime = t
            }
            return js(201, s.show(&id));
        }
        if hs.get("authorization").map(String::as_str) != Some("Bearer test") {
            return fail(401, "InvalidAuthenticationToken");
        }
        let Some(p) = path.strip_prefix("/me/drive") else { return fail(404, "itemNotFound") };
        if p.is_empty() {
            return js(
                200,
                json!({"id": "drive", "quota": {"used": 1, "total": 1u64 << 40}, "webUrl": "https://example.invalid/"}),
            );
        }
        if p == "/root" {
            return js(200, s.show(ROOT));
        }
        if p == "/root/delta" {
            let arg =
                |k: &str| query.split('&').find_map(|q| q.strip_prefix(k)?.strip_prefix('=')?.parse::<u64>().ok());
            let from = arg("token").unwrap_or(0);
            if from > 0 && from < s.forget_before {
                return fail(410, "resyncRequired");
            }
            let full = arg("token").is_none() || arg("full").is_some();
            if s.sorted.0 != s.seq {
                let mut o: Vec<(String, u64)> = s.nodes.iter().map(|(k, n)| (k.clone(), n.seq)).collect();
                o.sort_by_key(|x| x.1);
                s.sorted = (s.seq, o);
            }
            let at = s.sorted.1.partition_point(|x| x.1 <= from);
            let mut v: Vec<(&String, u64)> = s.sorted.1[at..]
                .iter()
                .filter(|(k, _)| !(full && s.nodes[k].gone))
                .take(self.page.load(Relaxed) + 1)
                .map(|(k, q)| (k, *q))
                .collect();
            let page = self.page.load(Relaxed);
            let more = v.len() > page;
            v.truncate(page);
            let last = v.last().map_or(s.seq, |x| x.1);
            let value: Vec<Value> = v.iter().map(|(k, _)| s.show(k)).collect();
            let link = format!(
                "{}/me/drive/root/delta?token={}{}",
                self.url(),
                if more { last } else { s.seq },
                if more && full { "&full=1" } else { "" }
            );
            return js(
                200,
                if more {
                    json!({"value": value, "@odata.nextLink": link})
                } else {
                    json!({"value": value, "@odata.deltaLink": link})
                },
            );
        }
        let Some(rest) = p.strip_prefix("/items/") else { return fail(404, "itemNotFound") };
        // {id}[:/{name}:][/verb]
        let (id, name, verb) = match rest.split_once(":/") {
            Some((id, r)) => {
                let (n, v) = r.rsplit_once(':').unwrap_or((r, ""));
                (unesc(id), Some(unesc(n)), v.trim_start_matches('/'))
            }
            None => {
                let (id, v) = rest.split_once('/').unwrap_or((rest, ""));
                (unesc(id), None, v)
            }
        };
        if s.nodes.get(&id).is_none_or(|n| n.gone) {
            return fail(404, "itemNotFound");
        }
        let found = match &name {
            Some(n) => s.child(&id, n),
            None => Some(id.clone()),
        };
        let stale =
            |s: &Store, id: &str| hs.get("if-match").is_some_and(|t| *t != format!("\"{id},{}\"", s.nodes[id].tag));
        let info = |v: &Value, k: &str| v["fileSystemInfo"][k].as_str().and_then(time::from_iso);
        let v: Value = if matches!(method, "POST" | "PATCH") {
            serde_json::from_slice(&body).unwrap_or_default()
        } else {
            Value::Null
        };
        match (method, verb) {
            ("GET", "") => found.map_or(fail(404, "itemNotFound"), |i| js(200, s.show(&i))),
            ("GET", "content") => {
                Reply(302, vec![("Location".into(), format!("{}/raw/{}", self.url(), id))], Default::default(), 0..0)
            }
            ("GET", "versions") => {
                // Named 1.0, 2.0 and so on; the last is the present one.
                let n = &s.nodes[&id];
                let mut v: Vec<Value> = n.old.iter().map(|o| (o.0.len(), o.1)).chain([(n.data.len(), n.mtime)]).enumerate().map(|(i, (z, t))| json!({"id": format!("{}.0", i + 1), "size": z, "lastModifiedDateTime": time::to_iso(t)})).collect();
                v.reverse();
                js(200, json!({"value": v}))
            }
            (_, v) if v.starts_with("versions/") => {
                let (n, what) = v[9..].split_once('/').unwrap_or(("", ""));
                let i = n.trim_end_matches(".0").parse::<usize>().unwrap_or(0).wrapping_sub(1);
                let Some(o) = s.nodes[&id].old.get(i).cloned() else { return fail(404, "itemNotFound") };
                match (method, what) {
                    ("GET", "content") => Reply(
                        302,
                        vec![("Location".into(), format!("{}/raw/{id}?v={i}", self.url()))],
                        Default::default(),
                        0..0,
                    ),
                    ("POST", "restoreVersion") => {
                        s.write(&id, (*o.0).clone());
                        Reply(204, vec![], Default::default(), 0..0)
                    }
                    _ => fail(400, "invalidRequest"),
                }
            }
            ("GET", "thumbnails/0/large/content") => {
                // Pictures stand for themselves.
                let d = s.nodes[&id].data.clone();
                let n = d.len();
                Reply(200, vec![], d, 0..n)
            }
            ("PUT", "content") => match (name, found) {
                (Some(_), Some(_)) => fail(409, "nameAlreadyExists"),
                (Some(n), None) => {
                    let i = s.add(&id, &n, Some(body), time::now());
                    js(201, s.show(&i))
                }
                _ if stale(&s, &id) => fail(412, "resourceModified"),
                _ => {
                    s.write(&id, body);
                    js(200, s.show(&id))
                }
            },
            ("POST", "createUploadSession") => {
                if name.is_some() && found.is_some() {
                    return fail(409, "nameAlreadyExists");
                }
                if self.taken.lock().unwrap().get(&s.nodes[&id].name).is_some_and(|t| *t > 1) {
                    return fail(409, "nameAlreadyExists");
                }
                if name.is_none() && stale(&s, &id) {
                    return fail(412, "resourceModified");
                }
                s.next += 1;
                let k = format!("s{}", s.next);
                let replace = name.is_none().then(|| id.clone());
                // The service makes an empty file at once, which the list of changes does not show.
                let made = match &name {
                    Some(n) => {
                        let i = s.add(&id, n, Some(vec![]), time::now());
                        s.nodes.get_mut(&i).unwrap().seq = 0;
                        i
                    }
                    None => id.clone(),
                };
                s.sessions.insert(
                    k.clone(),
                    Session {
                        parent: id,
                        name: name.unwrap_or_default(),
                        replace,
                        made,
                        mtime: info(&v["item"], "lastModifiedDateTime"),
                        data: vec![],
                    },
                );
                js(200, json!({"uploadUrl": format!("{}/up/{k}", self.url())}))
            }
            ("POST", "createLink") => js(201, json!({"link": {"webUrl": format!("https://example.invalid/s/{id}")}})),
            ("POST", "children") => {
                let n = v["name"].as_str().unwrap_or("").to_owned();
                if s.child(&id, &n).is_some() {
                    return fail(409, "nameAlreadyExists");
                }
                let mut no = self.refuse.lock().unwrap();
                if no.0 == n && no.1 > 0 {
                    no.1 -= 1;
                    return fail(400, "invalidRequest");
                }
                let i = s.add(&id, &n, None, time::now());
                js(201, s.show(&i))
            }
            ("PATCH", "") => {
                let n = s.nodes[&id].clone();
                let name = v["name"].as_str().unwrap_or(&n.name).to_owned();
                let parent = v["parentReference"]["id"].as_str().unwrap_or(&n.parent).to_owned();
                if s.nodes.get(&parent).is_none_or(|p| p.gone) {
                    return fail(404, "itemNotFound");
                }
                if s.child(&parent, &name).is_some_and(|o| o != id) {
                    return fail(409, "nameAlreadyExists");
                }
                if (&name, &parent) != (&n.name, &n.parent) {
                    s.rename(&id, &parent, &name)
                }
                if let Some(t) = info(&v, "lastModifiedDateTime") {
                    s.nodes.get_mut(&id).unwrap().mtime = t;
                    s.touch(&id, false);
                }
                js(200, s.show(&id))
            }
            ("DELETE", "") => {
                s.delete(&id);
                Reply(204, vec![], Default::default(), 0..0)
            }
            _ => fail(400, "invalidRequest"),
        }
    }
}
