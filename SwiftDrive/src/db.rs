//! What the cloud and this PC last agreed on.
use rusqlite::{Connection, OptionalExtension, Row, params};
use std::path::Path;

pub type Res<T> = rusqlite::Result<T>;

/// Known from the cloud, not on disk yet.
pub const NEW: i64 = 0;
/// On disk, and the same as in the cloud when last looked at.
pub const LOCAL: i64 = 1;
/// The cloud has newer content or details that could not be applied yet.
pub const STALE: i64 = 2;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Item {
    pub rid: i64,
    pub id: String,
    pub parent: i64,
    pub name: String,
    pub dir: bool,
    pub size: i64,
    pub mtime: i64,
    pub ctime: i64,
    pub etag: String,
    pub ctag: String,
    pub hash: Option<Vec<u8>>,
    /// NTFS file ID: finds the item again after a move made while we were not looking.
    pub fid: i64,
    pub state: i64,
}

pub struct Db {
    pub c: Connection,
}

const COLS: &str = "rid,id,parent,name,dir,size,mtime,ctime,etag,ctag,hash,fid,state";
/// Row ID of the sync root itself.
pub const ROOT: i64 = 1;

fn item(r: &Row) -> Res<Item> {
    Ok(Item {
        rid: r.get(0)?,
        id: r.get(1)?,
        parent: r.get(2)?,
        name: r.get(3)?,
        dir: r.get(4)?,
        size: r.get(5)?,
        mtime: r.get(6)?,
        ctime: r.get(7)?,
        etag: r.get(8)?,
        ctag: r.get(9)?,
        hash: r.get(10)?,
        fid: r.get(11)?,
        state: r.get(12)?,
    })
}

impl Db {
    pub fn open(path: &Path) -> Res<Db> {
        let c = Connection::open(path)?;
        c.busy_timeout(std::time::Duration::from_secs(10))?;
        c.set_prepared_statement_cache_capacity(64);
        // One write-ahead log, flushed at checkpoints. After a power cut the last
        // few changes can be missing; the start-up scan and the delta redo them.
        c.execute_batch("PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL; PRAGMA cache_size=-16000; PRAGMA temp_store=MEMORY;
            CREATE TABLE IF NOT EXISTS items(rid INTEGER PRIMARY KEY, id TEXT NOT NULL UNIQUE, parent INTEGER NOT NULL, name TEXT NOT NULL COLLATE NOCASE,
              dir INTEGER NOT NULL, size INTEGER NOT NULL, mtime INTEGER NOT NULL, ctime INTEGER NOT NULL, etag TEXT NOT NULL, ctag TEXT NOT NULL,
              hash BLOB, fid INTEGER NOT NULL DEFAULT 0, state INTEGER NOT NULL DEFAULT 0, gen INTEGER NOT NULL DEFAULT 0);
            CREATE INDEX IF NOT EXISTS by_name ON items(parent,name);
            CREATE INDEX IF NOT EXISTS by_fid ON items(fid) WHERE fid<>0;
            CREATE INDEX IF NOT EXISTS by_state ON items(state,parent) WHERE state<>1;
            CREATE TABLE IF NOT EXISTS meta(k TEXT PRIMARY KEY, v TEXT NOT NULL) WITHOUT ROWID;
            CREATE TABLE IF NOT EXISTS uploads(path TEXT PRIMARY KEY, url TEXT NOT NULL, size INTEGER NOT NULL, mtime INTEGER NOT NULL) WITHOUT ROWID;")?;
        Ok(Db { c })
    }
    pub fn meta(&self, k: &str) -> Option<String> {
        self.c.prepare_cached("SELECT v FROM meta WHERE k=?").ok()?.query_row([k], |r| r.get(0)).ok()
    }
    pub fn set_meta(&self, k: &str, v: &str) -> Res<()> {
        self.c.prepare_cached("INSERT OR REPLACE INTO meta VALUES(?,?)")?.execute([k, v]).map(drop)
    }
    pub fn del_meta(&self, k: &str) -> Res<()> {
        self.c.execute("DELETE FROM meta WHERE k=?", [k]).map(drop)
    }
    fn one(&self, cond: &str, p: impl rusqlite::Params) -> Res<Option<Item>> {
        self.c.prepare_cached(&format!("SELECT {COLS} FROM items WHERE {cond}"))?.query_row(p, item).optional()
    }
    pub fn get(&self, rid: i64) -> Res<Option<Item>> {
        self.one("rid=?", [rid])
    }
    pub fn by_id(&self, id: &str) -> Res<Option<Item>> {
        self.one("id=?", [id])
    }
    pub fn by_fid(&self, fid: i64) -> Res<Option<Item>> {
        self.one("fid=? AND fid<>0", [fid])
    }
    pub fn child(&self, parent: i64, name: &str) -> Res<Option<Item>> {
        self.one("parent=? AND name=?", params![parent, name])
    }
    pub fn children(&self, parent: i64) -> Res<Vec<Item>> {
        self.c
            .prepare_cached(&format!("SELECT {COLS} FROM items WHERE parent=? AND rid<>1"))?
            .query_map([parent], item)?
            .collect()
    }
    /// Look up a path relative to the sync root ("" is the root).
    pub fn at(&self, rel: &str) -> Res<Option<Item>> {
        let mut cur = self.get(ROOT)?;
        for part in rel.split('\\').filter(|s| !s.is_empty()) {
            let Some(c) = cur else { return Ok(None) };
            cur = self.child(c.rid, part)?;
        }
        Ok(cur)
    }
    pub fn path(&self, rid: i64) -> Res<Option<String>> {
        let mut parts = Vec::new();
        let mut cur = rid;
        let mut st = self.c.prepare_cached("SELECT parent,name FROM items WHERE rid=?")?;
        while cur != ROOT {
            let Some((p, n)) = st.query_row([cur], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))).optional()?
            else {
                return Ok(None);
            };
            parts.push(n);
            cur = p;
            if parts.len() > 512 {
                return Ok(None); // a loop would mean a damaged database
            }
        }
        parts.reverse();
        Ok(Some(parts.join("\\")))
    }
    /// Insert, or replace the item with the same cloud ID. Returns its row ID.
    pub fn put(&self, i: &Item) -> Res<i64> {
        self.c.prepare_cached("INSERT INTO items(id,parent,name,dir,size,mtime,ctime,etag,ctag,hash,fid,state) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12)
            ON CONFLICT(id) DO UPDATE SET parent=?2,name=?3,dir=?4,size=?5,mtime=?6,ctime=?7,etag=?8,ctag=?9,hash=?10,fid=?11,state=?12 RETURNING rid")?
            .query_row(params![i.id, i.parent, i.name, i.dir, i.size, i.mtime, i.ctime, i.etag, i.ctag, i.hash, i.fid, i.state], |r| r.get(0))
    }
    pub fn set_root(&self, id: &str) -> Res<()> {
        self.c.execute("INSERT INTO items(rid,id,parent,name,dir,size,mtime,ctime,etag,ctag,state) VALUES(1,?1,0,'',1,0,0,0,'','',1) ON CONFLICT(rid) DO UPDATE SET id=?1", [id]).map(drop)
    }
    pub fn set_local(&self, rid: i64, state: i64, fid: i64) -> Res<()> {
        self.c.prepare_cached("UPDATE items SET state=?2, fid=?3 WHERE rid=?1")?.execute([rid, state, fid]).map(drop)
    }
    pub fn set_gen(&self, rid: i64, n: i64) -> Res<()> {
        self.c.prepare_cached("UPDATE items SET gen=?2 WHERE rid=?1")?.execute([rid, n]).map(drop)
    }
    /// Everything below `rid`, itself included, parents first.
    pub fn subtree(&self, rid: i64) -> Res<Vec<(i64, bool)>> {
        self.c.prepare_cached("WITH RECURSIVE t(rid,dir) AS (SELECT rid,dir FROM items WHERE rid=?1 UNION ALL SELECT i.rid,i.dir FROM items i JOIN t ON i.parent=t.rid WHERE t.dir=1) SELECT rid,dir FROM t")?
            .query_map([rid], |r| Ok((r.get(0)?, r.get(1)?)))?.collect()
    }
    pub fn remove(&self, rid: i64) -> Res<()> {
        for (r, _) in self.subtree(rid)? {
            self.c.prepare_cached("DELETE FROM items WHERE rid=?")?.execute([r])?;
        }
        Ok(())
    }
    pub fn count(&self) -> Res<i64> {
        self.c.query_row("SELECT count(*) FROM items", [], |r| r.get(0))
    }
}

#[test]
fn tree() {
    let d = Db::open(Path::new(":memory:")).unwrap();
    d.set_root("root").unwrap();
    let mk = |id: &str, parent, name: &str, dir| {
        d.put(&Item { id: id.into(), parent, name: name.into(), dir, state: LOCAL, ..Default::default() }).unwrap()
    };
    let a = mk("a", ROOT, "Docs", true);
    let b = mk("b", a, "x.txt", false);
    assert_eq!(d.path(b).unwrap().unwrap(), "Docs\\x.txt");
    assert_eq!(d.at("docs\\X.TXT").unwrap().unwrap().rid, b);
    assert_eq!(mk("b", ROOT, "y.txt", false), b);
    assert_eq!(d.subtree(ROOT).unwrap().len(), 3);
    d.remove(a).unwrap();
    assert_eq!(d.count().unwrap(), 2);
}
