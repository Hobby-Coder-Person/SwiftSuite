//! Numbers about the uploads under way: how much is done, how much is left, how fast, how long.
use crate::db::{Db, ROOT};
use crate::graph::Graph;
use crate::{cf, rules};
use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

/// Below this a file costs time for being a file, above it for its bytes.
const SMALL: i64 = 256 << 10;
/// Speeds are averages over this long.
const WINDOW: Duration = Duration::from_secs(8);

#[derive(Default)]
struct Inner {
    began: Option<Instant>,
    ended: Option<Instant>,
    files: i64,
    bytes: i64,
    freed: i64,
    /// Files and bytes still to send; unknown until they have been counted once.
    left: Option<(i64, i64)>,
    /// Count and seconds of small files, bytes and seconds of large ones. Old ones fade.
    small: (f64, f64),
    large: (f64, f64),
    /// Uploads at the same time, on average.
    wide: f64,
    /// When, bytes sent, files done.
    past: VecDeque<(Instant, i64, i64)>,
    idle: Option<Instant>,
    /// Files sent while a count is running.
    during: Option<Vec<u64>>,
}
#[derive(Default)]
pub struct Copy {
    i: Mutex<Inner>,
    wake: Condvar,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct View {
    pub active: bool,
    pub files: i64,
    pub bytes: i64,
    pub left: Option<(i64, i64)>,
    pub freed: i64,
    pub now: i64,
    /// Bytes and files a second.
    pub speed: f64,
    pub rate: f64,
    pub seconds: i64,
    pub seconds_left: Option<i64>,
    /// Seconds since it ended.
    pub ended: i64,
}
impl View {
    /// 0 to 1. Files and bytes count the same, so neither many small nor a few large files stand still.
    pub fn part(&self) -> Option<f32> {
        let (f, b) = self.left?;
        let p = |done: i64, left: i64| if done + left > 0 { done as f64 / (done + left) as f64 } else { 1.0 };
        Some(((p(self.files, f) + p(self.bytes, b)) / 2.0) as f32)
    }
}

impl Copy {
    /// An upload is about to start.
    pub fn start(&self, g: &Graph) {
        let mut i = self.i.lock().unwrap();
        i.idle = None;
        if i.began.is_some() && i.ended.is_none() {
            return;
        }
        *i = Inner {
            began: Some(Instant::now()),
            past: [(Instant::now(), g.sent.load(Relaxed), 0)].into(),
            ..Default::default()
        };
        self.wake.notify_all();
    }
    pub fn sent(&self, rel: &str, size: i64, took: Duration) {
        let mut i = self.i.lock().unwrap();
        if i.began.is_none() {
            return;
        }
        i.files += 1;
        i.bytes += size;
        if let Some(d) = &mut i.during {
            d.push(key(rel))
        }
        if let Some((f, b)) = &mut i.left {
            (*f, *b) = ((*f - 1).max(0), (*b - size).max(0))
        }
        let s = took.as_secs_f64();
        let (t, n) = if size <= SMALL { (&mut i.small, 1.0) } else { (&mut i.large, size as f64) };
        *t = (t.0 * 0.995 + n, t.1 * 0.995 + s);
    }
    pub fn freed(&self) {
        self.i.lock().unwrap().freed += 1;
    }
    /// Called with whether anything is left to do; a copy is over after two quiet seconds.
    pub fn quiet(&self, quiet: bool) {
        let mut i = self.i.lock().unwrap();
        if i.began.is_none() || i.ended.is_some() {
            return;
        }
        if !quiet {
            i.idle = None;
            return;
        }
        let t = *i.idle.get_or_insert_with(Instant::now);
        if t.elapsed() >= Duration::from_secs(2) {
            i.ended = Some(t);
            i.left = Some((0, 0));
        }
    }
    pub fn view(&self, g: &Graph) -> Option<View> {
        let (now, part) = {
            let m = g.moves.lock().unwrap();
            let v: Vec<_> = m.iter().filter(|m| m.up).collect();
            (v.len() as i64, v.iter().map(|m| m.done.load(Relaxed).min(m.size)).sum::<i64>())
        };
        let i = self.i.lock().unwrap();
        let active = i.ended.is_none();
        let (a, sent) = (*i.past.front()?, g.sent.load(Relaxed));
        let dt = a.0.elapsed().as_secs_f64().max(0.5);
        let mut v = View {
            active,
            files: i.files,
            bytes: i.bytes + part,
            left: i.left.map(|(f, b)| (f, (b - part).max(0))),
            freed: i.freed,
            now,
            seconds: i.ended.unwrap_or_else(Instant::now).duration_since(i.began?).as_secs() as i64,
            ended: i.ended.map_or(0, |e| e.elapsed().as_secs() as i64),
            ..Default::default()
        };
        if active {
            (v.speed, v.rate) = (((sent - a.1).max(0)) as f64 / dt, (i.files - a.2) as f64 / dt);
            // Before the first large file is through, the present speed has to do. Not among small
            // files though: their speed says nothing about large ones.
            v.seconds_left = v
                .left
                .and_then(|l| i.guess(l).or((v.rate < 1.0 && v.speed > 1000.0).then(|| (l.1 as f64 / v.speed) as i64)));
        }
        Some(v)
    }
}
impl Inner {
    /// Time per file and time per byte apart: neither alone says anything about a mix of both.
    fn guess(&self, (files, bytes): (i64, i64)) -> Option<i64> {
        if self.small.0 + self.large.1 < 3.0 {
            return None;
        }
        let each = if self.small.0 >= 3.0 { self.small.1 / self.small.0 } else { 1.0 };
        let mean = bytes as f64 / files.max(1) as f64;
        let byte = if self.large.0 > 0.0 {
            self.large.1 / self.large.0
        } else if mean > SMALL as f64 / 4.0 {
            return None;
        } else {
            0.0
        };
        Some(((files as f64 * each + bytes as f64 * byte) / self.wide.max(1.0)) as i64)
    }
}

/// Measures and counts while something is being sent, sleeps otherwise.
pub fn run(c: &Copy, g: &Arc<Graph>, stop: &AtomicBool, root: PathBuf, db: PathBuf, only: Option<String>) {
    let (mut next, mut of) = (Instant::now(), None);
    loop {
        {
            let mut i = c.i.lock().unwrap();
            while (i.began.is_none() || i.ended.is_some()) && !stop.load(Relaxed) {
                i = c.wake.wait_timeout(i, Duration::from_secs(5)).unwrap().0
            }
            if stop.load(Relaxed) {
                return;
            }
            if of != i.began {
                (of, next) = (i.began, Instant::now())
            }
            let now = g.moves.lock().unwrap().iter().filter(|m| m.up).count() as f64;
            i.wide = if i.wide == 0.0 { now } else { i.wide * 0.98 + now * 0.02 };
            let s = (Instant::now(), g.sent.load(Relaxed), i.files);
            i.past.push_back(s);
            while i.past.len() > 2 && i.past[1].0.elapsed() >= WINDOW {
                i.past.pop_front();
            }
        }
        if Instant::now() >= next {
            // Counting a million files takes half a minute, so it has a thread of its own and long breaks.
            let t = Instant::now();
            std::thread::scope(|s| {
                c.i.lock().unwrap().during = Some(vec![]);
                let h = s.spawn(|| count(&root, &db, only.as_deref(), stop));
                while !h.is_finished() {
                    std::thread::sleep(Duration::from_millis(100));
                    let mut i = c.i.lock().unwrap();
                    let s = (Instant::now(), g.sent.load(Relaxed), i.files);
                    i.past.push_back(s);
                    while i.past.len() > 2 && i.past[1].0.elapsed() >= WINDOW {
                        i.past.pop_front();
                    }
                }
                if let Ok(Some(found)) = h.join() {
                    let mut i = c.i.lock().unwrap();
                    let mut left = (found.len() as i64, found.values().sum::<i64>());
                    for k in i.during.take().unwrap_or_default() {
                        if let Some(size) = found.get(&k) {
                            left = (left.0 - 1, left.1 - size)
                        }
                    }
                    if i.ended.is_none() && i.began == of {
                        i.left = Some(left)
                    }
                }
            });
            next = Instant::now() + (t.elapsed() * 20).max(Duration::from_secs(3));
        }
        std::thread::sleep(Duration::from_millis(250));
    }
}

fn key(rel: &str) -> u64 {
    use std::hash::{DefaultHasher, Hash, Hasher};
    let mut h = DefaultHasher::new();
    rel.to_lowercase().hash(&mut h);
    h.finish()
}
/// Files that are not in the cloud as they are here, with their sizes.
fn count(root: &Path, db: &Path, only: Option<&str>, stop: &AtomicBool) -> Option<HashMap<u64, i64>> {
    use windows::Win32::System::Threading::*;
    unsafe {
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL);
    }
    let db = Db::open(db).ok()?;
    let from = only.unwrap_or("").to_owned();
    if only == Some("") {
        return Some(HashMap::new());
    }
    let rid = if from.is_empty() { Some(ROOT) } else { db.at(&from).ok()?.map(|i| i.rid) };
    let (mut found, mut buf, mut todo) = (HashMap::new(), Vec::new(), vec![(rid, from)]);
    while let Some((rid, rel)) = todo.pop() {
        if stop.load(Relaxed) {
            return None;
        }
        let kids: HashMap<String, (i64, bool)> = match rid {
            Some(r) => db.children(r).ok()?.into_iter().map(|i| (i.name.to_lowercase(), (i.rid, i.dir))).collect(),
            None => HashMap::new(),
        };
        let _ = cf::list(&root.join(&rel), &mut buf, |s| {
            if rules::ignored(&s.name) || rules::invalid(&s.name).is_some() || s.link() {
                return;
            }
            let p = if rel.is_empty() { s.name.clone() } else { format!("{rel}\\{}", s.name) };
            if p.chars().count() > rules::MAX_PATH {
                return;
            }
            let known = kids.get(&s.name.to_lowercase());
            if s.dir() {
                todo.push((known.filter(|k| k.1).map(|k| k.0), p));
                return;
            }
            if s.in_sync() || s.attrs & cf::RECALL != 0 || s.size > rules::MAX_FILE {
                return;
            }
            found.insert(key(&p), s.size);
        });
    }
    Some(found)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn time_left() {
        let mut i = Inner { wide: 10.0, ..Default::default() };
        assert_eq!(i.guess((100, 0)), None, "nothing measured yet");
        i.small = (100.0, 200.0);
        assert_eq!(i.guess((1000, 1000 * 1000)), Some(200));
        assert_eq!(i.guess((1000, 1000 << 20)), None, "large files, and none measured");
        i.large = (1e8, 100.0);
        assert_eq!(i.guess((1000, 1_000_000_000)), Some(300));
        let v = View { files: 50, bytes: 100, left: Some((50, 300)), ..Default::default() };
        assert_eq!(v.part(), Some(0.375));
    }
}
