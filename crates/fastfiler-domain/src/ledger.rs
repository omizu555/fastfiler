//! FileDaicho の台帳 (PC 全体のファイル一覧を収めた SQLite) を読んで検索する。
//!
//! 台帳の形と読み方は FileDaicho の `doc/SCHEMA.md` が正。約束されている `place` /
//! `item` / `dir` だけを読み、ほかの表には頼らない。接続は検索のたびに開いて閉じる
//! (読み続けると、台帳の更新の控えが大きくなり続けるため)。

use std::cmp::Ordering;
use std::collections::{BinaryHeap, HashMap, HashSet};
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use rusqlite::{params_from_iter, Connection, OpenFlags, OptionalExtension};

use crate::query::Query;

const APPLICATION_ID: i64 = 0x4644_6373;
const VERSION: i64 = 1;
/// 常駐中のドライブは、変わりがなくても 1 分ごとに確かめた時刻が進む。これを過ぎて
/// 止まっていれば、FileDaicho が動いていないとみなす。
const FRESH_SECS: i64 = 10 * 60;
/// 共有フォルダだけの台帳を使う期間。ふつうは 1 時間ごとに全体を読み直すが、大きい
/// 共有では何時間もかかる。
const SHARE_SECS: i64 = 24 * 60 * 60;
/// 索引を引くより全部読むほうが速くなるフォルダの数 (`scan` を参照)。
const MANY_FOLDERS: usize = 300_000;

/// 置き場所の一覧がどこまで信用できるか。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Trust {
    Current,
    /// たまっていた変更を反映している。
    Following,
    /// 全体を読み直している。古い項目が混ざる。
    Rebuilding,
    /// 一度も読み終えていない。
    Partial,
    /// つながらないか、変更を追えない。
    Unavailable,
    /// この秒数より後の変更は載っていない (FileDaicho が動いていない)。
    Old(i64),
    /// 最後に全体を読んでからの秒数。共有フォルダだけの台帳では、FileDaicho が
    /// 動いているかを時刻から見分けられない。
    Unsure(i64),
}

/// 台帳に載っているドライブか共有フォルダ。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Place {
    pub path: String,
    pub trust: Trust,
    /// 載せていないフォルダの指定 (1 行に 1 つ。名前だけか、一番上からのパス)。
    pub excludes: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hit {
    pub folder: String,
    pub name: String,
    pub is_dir: bool,
    /// 今つながっている場所か。false ならサイズなどを調べに行かない (長く待たされる)。
    pub reachable: bool,
}

impl Hit {
    pub fn path(&self) -> String {
        format!("{}\\{}", self.folder, self.name)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Found {
    /// 名前順の先頭。
    pub hits: Vec<Hit>,
    /// `hits` に入らなかった分も含む件数。
    pub total: usize,
    pub places: Vec<Place>,
    /// 探した範囲で、あるのに見つからないことがある理由。
    pub caveats: Vec<String>,
}

/// 探す範囲。
#[derive(Debug, Clone, Copy)]
pub enum Scope<'a> {
    Everywhere,
    /// このフォルダの下。台帳がいつの内容でも使う。
    Under(&'a Path),
    /// このフォルダの下。台帳が今の中身を表していなければ、使わずに理由を返す。
    UnderIfCurrent(&'a Path),
}

impl<'a> Scope<'a> {
    fn folder(self) -> Option<&'a Path> {
        match self {
            Self::Everywhere => None,
            Self::Under(folder) | Self::UnderIfCurrent(folder) => Some(folder),
        }
    }

    fn needs_current(self) -> bool {
        matches!(self, Self::UnderIfCurrent(_))
    }
}

/// 台帳で検索できなかった理由。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Unusable {
    Missing,
    OtherVersion,
    NotListed,
    Untrusted(Trust),
    Canceled,
    Failed(String),
}

impl fmt::Display for Trust {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        const MINUTE: i64 = 60;
        const HOUR: i64 = 60 * MINUTE;
        const DAY: i64 = 24 * HOUR;
        let secs = match *self {
            Self::Old(secs) | Self::Unsure(secs) => secs,
            _ => 0,
        };
        match self {
            Self::Current => f.write_str("最新"),
            Self::Following => f.write_str("変更の反映中"),
            Self::Rebuilding => f.write_str("作り直し中"),
            Self::Partial => f.write_str("まだ途中まで"),
            Self::Unavailable => f.write_str("確認できない状態"),
            _ if secs < HOUR => write!(f, "{}分前の内容", secs / MINUTE),
            _ if secs < DAY => write!(f, "{}時間前の内容", secs / HOUR),
            _ => write!(f, "{}日前の内容", secs / DAY),
        }
    }
}

impl fmt::Display for Unusable {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Missing => f.write_str("FileDaicho の台帳が見つかりません"),
            Self::OtherVersion => f.write_str("FileDaicho の台帳の版が合いません"),
            Self::NotListed => f.write_str("台帳に載っていない場所です"),
            Self::Untrusted(trust) => write!(f, "台帳は{trust}です"),
            Self::Canceled => f.write_str("検索をやめました"),
            Self::Failed(e) => write!(f, "台帳を読めません ({e})"),
        }
    }
}

/// 台帳がいつの内容かを 1 行で伝える。
pub fn describe(places: &[Place]) -> String {
    const SHOWN: usize = 2;
    if places.is_empty() {
        return "台帳に場所が登録されていません".into();
    }
    // 常駐が止まると、どの場所の時刻も止まる
    let current = places.iter().any(|p| p.trust == Trust::Current);
    let old = places.iter().find(|p| matches!(p.trust, Trust::Old(_)));
    if let (false, Some(p)) = (current, old) {
        return format!("FileDaicho が動いていません (台帳は{})", p.trust);
    }
    let stale: Vec<&Place> = places
        .iter()
        .filter(|p| p.trust != Trust::Current)
        .collect();
    if stale.is_empty() {
        return "台帳は最新".into();
    }
    let shown = stale.iter().take(SHOWN);
    let list: Vec<String> = shown.map(|p| format!("{} が{}", p.path, p.trust)).collect();
    let mut text = format!("台帳は {}", list.join("、"));
    if stale.len() > SHOWN {
        text += &format!("、ほか {} か所も最新ではない", stale.len() - SHOWN);
    }
    text
}

/// 今の時刻 (unix 秒)。
pub fn now() -> i64 {
    let since = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH);
    since.map_or(0, |d| d.as_secs() as i64)
}

pub fn default_path() -> Option<PathBuf> {
    let dir = std::env::var_os("LOCALAPPDATA")?;
    Some(path_in(Path::new(&dir)))
}

fn path_in(local_app_data: &Path) -> PathBuf {
    local_app_data.join("FileDaicho").join("ledger.db")
}

/// 台帳を検索する。`cancel` を立てると途中で止まる。
pub fn search(
    ledger: &Path,
    query: &Query,
    scope: Scope,
    limit: usize,
    now: i64,
    cancel: &Arc<AtomicBool>,
) -> Result<Found, Unusable> {
    let conn = open(ledger)?;
    let flag = cancel.clone();
    conn.progress_handler(10_000, Some(move || flag.load(Relaxed)))?;
    // 番号とパスの対応は更新で変わるため、最後まで 1 つの読み取りの中で行う
    let tx = conn.unchecked_transaction()?;
    let places = read_places(&tx, now)?;
    let top = scope
        .folder()
        .map(|folder| locate(&tx, &places, folder, scope.needs_current()))
        .transpose()?;
    let (kept, total) = scan(&tx, query, top, limit, MANY_FOLDERS)?;

    let mut folders = Folders::new(&tx)?;
    let mut hits = Vec::with_capacity(kept.len());
    for item in kept {
        let Some(folder) = folders.path(item.parent)? else {
            continue; // 親が見つからない項目は、開きようがない
        };
        let place = places.iter().find(|p| under(&folder, &p.path).is_some());
        hits.push(Hit {
            reachable: place.is_some_and(|p| p.trust != Trust::Unavailable),
            folder,
            name: item.name,
            is_dir: item.is_dir,
        });
    }
    let caveats = caveats(&tx, &mut folders, &places, scope)?;
    Ok(Found {
        hits,
        total,
        places,
        caveats,
    })
}

/// 台帳に中身が載っていないフォルダなどを、`scope` の範囲について集める。
fn caveats(
    conn: &Connection,
    folders: &mut Folders,
    places: &[Place],
    scope: Scope,
) -> rusqlite::Result<Vec<String>> {
    /// 権限が無い。FastFiler にも読めないので、伝えても仕方がない。
    const ACCESS_DENIED: i64 = 5;
    let needs_current = scope.needs_current();
    let scope = scope.folder().map(|s| s.to_string_lossy());
    let inside = |path: &str| scope.as_ref().map_or(true, |s| covers(s, path));
    let mut out = Vec::new();

    let holding = |p: &&Place| {
        let scope = scope.as_deref();
        scope.map_or(true, |s| covers(&p.path, s))
    };
    let mut excluded: Vec<&str> = Vec::new();
    for p in places.iter().filter(holding) {
        if let Trust::Unsure(_) = p.trust {
            // ほかの探し方では、置き場所の状態を呼ぶ側が伝える (`describe`)
            if needs_current {
                out.push(format!("台帳は{}です", p.trust));
            }
        }
        for spec in p.excludes.lines().filter(|s| !s.is_empty()) {
            // 名前だけの指定は、どこにあっても載らない
            let applies = !spec.contains('\\') || (covers(&p.path, spec) && inside(spec));
            if applies && !excluded.contains(&spec) {
                excluded.push(spec);
            }
        }
    }
    if !excluded.is_empty() {
        let list = first_few(&excluded);
        out.push(format!("除外したフォルダ ({list}) の中は探していません"));
    }

    // 奥のフォルダにも番号が入るので、一番上だけを見る
    let mut st = conn.prepare(
        "SELECT d.id FROM dir d LEFT JOIN dir up ON up.id = d.parent
          WHERE d.error IS NOT NULL AND d.error <> ?1 AND up.error IS NULL",
    )?;
    let mut unread = Vec::new();
    for id in st.query_map([ACCESS_DENIED], |r| r.get(0))? {
        unread.extend(folders.path(id?)?.filter(|path| inside(path)));
    }
    if !unread.is_empty() {
        let list = first_few(&unread);
        out.push(format!(
            "読めなかったフォルダ ({list}) の中は、載っていないことがあります"
        ));
    }
    Ok(out)
}

fn first_few<S: AsRef<str>>(names: &[S]) -> String {
    const SHOWN: usize = 2;
    let shown: Vec<&str> = names.iter().take(SHOWN).map(AsRef::as_ref).collect();
    let more = names.len().saturating_sub(SHOWN);
    let more = (more > 0).then(|| format!(" ほか {more} か所"));
    shown.join("、") + &more.unwrap_or_default()
}

impl From<rusqlite::Error> for Unusable {
    fn from(e: rusqlite::Error) -> Self {
        match e.sqlite_error_code() {
            Some(rusqlite::ErrorCode::OperationInterrupted) => Self::Canceled,
            _ => Self::Failed(e.to_string()),
        }
    }
}

fn open(ledger: &Path) -> Result<Connection, Unusable> {
    if !ledger.exists() {
        return Err(Unusable::Missing);
    }
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let conn = Connection::open_with_flags(ledger, flags)?;
    conn.busy_timeout(Duration::from_secs(2))?;
    let pragma = |name| conn.pragma_query_value(None, name, |r| r.get::<_, i64>(0));
    if pragma("application_id")? != APPLICATION_ID || pragma("user_version")? != VERSION {
        return Err(Unusable::OtherVersion);
    }
    Ok(conn)
}

fn read_places(conn: &Connection, now: i64) -> rusqlite::Result<Vec<Place>> {
    struct Row {
        path: String,
        state: String,
        age: i64,
        built: bool,
        excludes: String,
    }
    let mut st = conn.prepare("SELECT path, state, checked_at, built_at, excludes FROM place")?;
    let rows = st.query_map([], |r| {
        Ok(Row {
            path: r.get(0)?,
            state: r.get(1)?,
            age: now - r.get::<_, Option<i64>>(2)?.unwrap_or(0),
            built: r.get::<_, Option<i64>>(3)?.is_some(),
            excludes: r.get(4)?,
        })
    })?;
    let rows = rows.collect::<rusqlite::Result<Vec<_>>>()?;
    let is_drive = |r: &Row| r.path.ends_with(':');
    let has_drive = rows.iter().any(is_drive);
    let running = rows.iter().any(|r| is_drive(r) && r.age <= FRESH_SECS);
    let trust = |r: &Row| {
        // 共有フォルダの時刻は、全体を読んだときにしか進まない
        let followed = r.age <= FRESH_SECS || (running && (!is_drive(r) || r.state != "current"));
        match r.state.as_str() {
            _ if !r.built => Trust::Partial,
            "current" | "following" | "rebuilding" if !followed => {
                if !has_drive && r.age <= SHARE_SECS {
                    Trust::Unsure(r.age)
                } else {
                    Trust::Old(r.age)
                }
            }
            "current" => Trust::Current,
            "following" => Trust::Following,
            "rebuilding" => Trust::Rebuilding,
            _ => Trust::Unavailable,
        }
    };
    Ok(rows
        .iter()
        .map(|r| Place {
            trust: trust(r),
            path: r.path.clone(),
            excludes: r.excludes.clone(),
        })
        .collect())
}

/// `path` が `place` かその下なら、`place` より後ろの部分。
fn under<'a>(path: &'a str, place: &str) -> Option<Vec<&'a str>> {
    let mut parts = path.trim_end_matches('\\').split('\\');
    for p in place.split('\\') {
        let same = parts.next()?.to_lowercase() == p.to_lowercase();
        if !same {
            return None;
        }
    }
    Some(parts.collect())
}

/// `path` が `folder` かその下か。
fn covers(folder: &str, path: &str) -> bool {
    under(path, folder.trim_end_matches('\\')).is_some()
}

/// 探し始めるフォルダの番号。
fn locate(
    conn: &Connection,
    places: &[Place],
    folder: &Path,
    needs_current: bool,
) -> Result<i64, Unusable> {
    let folder = folder.to_string_lossy();
    let holding = places
        .iter()
        .filter_map(|p| Some((p, under(&folder, &p.path)?)));
    let (place, rest) = holding
        .min_by_key(|(_, rest)| rest.len())
        .ok_or(Unusable::NotListed)?;
    let usable = matches!(
        place.trust,
        Trust::Current | Trust::Following | Trust::Rebuilding | Trust::Unsure(_)
    );
    if needs_current && !usable {
        return Err(Unusable::Untrusted(place.trust));
    }
    let top = "SELECT id, error FROM dir WHERE parent IS NULL AND name = ?1";
    // 大文字と小文字だけが違うフォルダが並ぶこともあるので、同じ名前を先に選ぶ
    let child = "SELECT id, error FROM dir WHERE parent = ?2 AND name = ?1 COLLATE NOCASE
                 ORDER BY name = ?1 DESC LIMIT 1";
    let read = |r: &rusqlite::Row| Ok((r.get::<_, i64>(0)?, r.get::<_, Option<i64>>(1)?));
    let mut at = conn.query_row(top, [&place.path], read).optional()?;
    for name in &rest {
        let Some((parent, _)) = at else { break };
        at = conn
            .query_row(child, rusqlite::params![name, parent], read)
            .optional()?;
    }
    match at {
        Some((id, None)) => Ok(id),
        _ => Err(Unusable::NotListed),
    }
}

struct Item {
    name: String,
    parent: i64,
    is_dir: bool,
}

/// 名前順 (半角の英字は大文字と小文字を区別しない)。
fn name_cmp(a: &str, b: &str) -> Ordering {
    let lower = |c: u8| c.to_ascii_lowercase();
    a.bytes().map(lower).cmp(b.bytes().map(lower))
}

impl Ord for Item {
    fn cmp(&self, other: &Self) -> Ordering {
        name_cmp(&self.name, &other.name).then(self.parent.cmp(&other.parent))
    }
}
impl PartialOrd for Item {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}
impl PartialEq for Item {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other).is_eq()
    }
}
impl Eq for Item {}

/// 条件に合う項目を数えながら、名前順の先頭 `limit` 件だけを残す。
///
/// `top` の下のフォルダが `many` を超えたら、フォルダごとに索引を引くのをやめて、全部
/// 読んでここで絞る (56 万フォルダの C: で約半分の時間になる)。
fn scan(
    conn: &Connection,
    query: &Query,
    top: Option<i64>,
    limit: usize,
    many: usize,
) -> rusqlite::Result<(Vec<Item>, usize)> {
    const UNDER: &str = "WITH RECURSIVE u(id) AS (SELECT ?1 UNION ALL
                         SELECT dir.id FROM u JOIN dir ON dir.parent = u.id) ";
    let mut only: Option<HashSet<i64>> = None;
    let mut sql = String::new();
    let mut args: Vec<rusqlite::types::Value> = Vec::new();
    if let Some(id) = top {
        let mut st = conn.prepare(&format!("{UNDER} SELECT id FROM u"))?;
        let ids = st.query_map([id], |r| r.get(0))?;
        let ids = ids.collect::<rusqlite::Result<Vec<_>>>()?;
        if ids.len() > many {
            only = Some(ids.into_iter().collect());
        } else {
            sql.push_str(UNDER);
            args.push(id.into());
        }
    }
    sql.push_str("SELECT name, parent, kind FROM item WHERE ");
    let mut wheres = Vec::new();
    for word in query.like() {
        let mut any = Vec::new();
        for like in word {
            args.push(like.clone().into());
            any.push(format!("name LIKE ?{} ESCAPE '\\'", args.len()));
        }
        wheres.push(format!("({})", any.join(" OR ")));
    }
    if sql.starts_with(UNDER) {
        wheres.push("parent IN (SELECT id FROM u)".into());
    }
    sql.push_str(&wheres.join(" AND "));

    let mut st = conn.prepare(&sql)?;
    let mut rows = st.query(params_from_iter(args))?;
    let mut kept: BinaryHeap<Item> = BinaryHeap::new();
    let mut total = 0;
    while let Some(r) = rows.next()? {
        let parent: i64 = r.get(1)?;
        if only.as_ref().is_some_and(|ids| !ids.contains(&parent)) {
            continue;
        }
        let name = r.get_ref(0)?.as_str()?;
        if !query.like_is_exact() && !query.matches(name) {
            continue;
        }
        total += 1;
        if kept.len() >= limit {
            match kept.peek() {
                Some(last) if name_cmp(name, &last.name).is_lt() => kept.pop(),
                _ => continue,
            };
        }
        kept.push(Item {
            name: name.to_owned(),
            parent,
            is_dir: r.get::<_, i64>(2)? != 0,
        });
    }
    Ok((kept.into_sorted_vec(), total))
}

/// フォルダの番号からパスを組み立てる (1 度調べた親は覚えておく)。
struct Folders<'c> {
    parent_of: rusqlite::Statement<'c>,
    known: HashMap<i64, Option<String>>,
}

impl<'c> Folders<'c> {
    fn new(conn: &'c Connection) -> rusqlite::Result<Self> {
        Ok(Self {
            parent_of: conn.prepare("SELECT parent, name FROM dir WHERE id = ?1")?,
            known: HashMap::new(),
        })
    }

    /// 一番上までたどれなければ None。
    fn path(&mut self, id: i64) -> rusqlite::Result<Option<String>> {
        let mut chain = Vec::new();
        let mut at = Some(id);
        let mut path = loop {
            let Some(id) = at else {
                break Some(String::new());
            };
            if let Some(known) = self.known.get(&id) {
                break known.clone();
            }
            let row = self
                .parent_of
                .query_row([id], |r| Ok((r.get(0)?, r.get::<_, String>(1)?)))
                .optional()?;
            let Some((parent, name)) = row else {
                break None;
            };
            // 輪になっていると終わらないので、たどった分は「不明」にしておく
            self.known.insert(id, None);
            chain.push((id, name));
            at = parent;
        };
        for (id, name) in chain.into_iter().rev() {
            path = path.map(|mut p| {
                if !p.is_empty() {
                    p.push('\\');
                }
                p + &name
            });
            self.known.insert(id, path.clone());
        }
        Ok(path)
    }
}

/// テスト用の台帳。画面のテストからも使えるよう、`fixture` 機能で公開する。
#[cfg(any(test, feature = "fixture"))]
pub mod fixture {
    use super::*;
    use rusqlite::params;

    /// FileDaicho が作るものと同じ形の小さな台帳。
    pub struct Ledger {
        /// `%LOCALAPPDATA%` の代わりになるフォルダ。
        pub dir: tempfile::TempDir,
        conn: Connection,
        next: i64,
    }

    pub const NOW: i64 = 1_800_000_000;

    impl Ledger {
        #[allow(clippy::new_without_default)] // ファイルを作るので、既定値とは呼べない
        pub fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            std::fs::create_dir(dir.path().join("FileDaicho")).unwrap();
            let conn = Connection::open(path_in(dir.path())).unwrap();
            conn.execute_batch(
                "PRAGMA journal_mode = WAL;
                 PRAGMA application_id = 1178887027;
                 PRAGMA user_version = 1;
                 CREATE TABLE place(id INTEGER PRIMARY KEY, path TEXT NOT NULL UNIQUE,
                   state TEXT NOT NULL, checked_at INTEGER, built_at INTEGER,
                   excludes TEXT NOT NULL);
                 CREATE TABLE dir(id INTEGER PRIMARY KEY, parent INTEGER, name TEXT NOT NULL,
                   error INTEGER);
                 CREATE TABLE file(dir INTEGER NOT NULL, name TEXT NOT NULL,
                   kind INTEGER NOT NULL, PRIMARY KEY(dir, name)) WITHOUT ROWID;
                 CREATE INDEX dir_parent ON dir(parent);
                 CREATE VIEW item AS
                   SELECT parent, name, 1 AS kind FROM dir WHERE parent IS NOT NULL
                   UNION ALL SELECT dir, name, kind FROM file;",
            )
            .unwrap();
            Self { dir, conn, next: 0 }
        }

        pub fn path(&self) -> PathBuf {
            path_in(self.dir.path())
        }

        pub fn run(&self, sql: &str) {
            self.conn.execute_batch(sql).unwrap();
        }

        /// 最新の置き場所を足し、一番上のフォルダの番号を返す。
        pub fn place(&mut self, path: &str) -> i64 {
            let sql = "INSERT INTO place(path, state, checked_at, built_at, excludes)
                       VALUES(?1, 'current', ?2, ?2, '')";
            self.conn.execute(sql, params![path, NOW]).unwrap();
            self.folder(None, path)
        }

        pub fn folder(&mut self, parent: impl Into<Option<i64>>, name: &str) -> i64 {
            self.next += 1;
            let sql = "INSERT INTO dir(id, parent, name) VALUES(?1, ?2, ?3)";
            let row = params![self.next, parent.into(), name];
            self.conn.execute(sql, row).unwrap();
            self.next
        }

        pub fn file(&self, folder: i64, name: &str) {
            self.entry(folder, name, 0);
        }

        pub fn entry(&self, folder: i64, name: &str, kind: i64) {
            let sql = "INSERT INTO file VALUES(?1, ?2, ?3)";
            self.conn.execute(sql, params![folder, name, kind]).unwrap();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::fixture::{Ledger, NOW};
    use super::*;

    fn find(l: &Ledger, text: &str, scope: Option<&str>) -> Result<Found, Unusable> {
        let query = Query::parse(text).unwrap();
        let cancel = Arc::default();
        let scope = scope.map_or(Scope::Everywhere, |s| Scope::UnderIfCurrent(Path::new(s)));
        search(&l.path(), &query, scope, 100, NOW, &cancel)
    }

    fn paths(found: Result<Found, Unusable>) -> Vec<String> {
        found.unwrap().hits.iter().map(Hit::path).collect()
    }

    /// C: と共有フォルダに、似た名前を散らした台帳。
    fn sample() -> Ledger {
        let mut l = Ledger::new();
        let c = l.place("C:");
        let users = l.folder(c, "Users");
        let docs = l.folder(users, "Docs");
        let users2 = l.folder(c, "Users2");
        l.file(c, "Report-c.txt");
        l.file(users, "report-a.txt");
        l.file(docs, "REPORT-b.txt");
        l.file(docs, "other.txt");
        l.file(users2, "report-d.txt");
        let share = l.place("\\\\sv\\share\\資料");
        let plan = l.folder(share, "計画");
        l.file(plan, "report-e.txt");
        l
    }

    #[test]
    fn wide_letters_match_in_either_case() {
        let mut l = Ledger::new();
        let c = l.place("C:");
        for name in [
            "ＡＢＣ資料",
            "ａｂｃ資料",
            "Ａｂ資料",
            "xＡｂＣ",
            "Ｂ",
            "ab",
        ] {
            l.file(c, name);
        }
        let names = |text| {
            let found = find(&l, text, None).unwrap();
            let mut names: Vec<_> = found.hits.into_iter().map(|h| h.name).collect();
            names.sort();
            assert_eq!(names.len(), found.total);
            names
        };
        assert_eq!(names("ａｂc"), [""; 0], "半角と全角は別の文字");
        assert_eq!(names("ａＢｃ"), ["xＡｂＣ", "ＡＢＣ資料", "ａｂｃ資料"]);
        assert_eq!(names("ａｂ*"), ["ＡＢＣ資料", "Ａｂ資料", "ａｂｃ資料"]);
        assert_eq!(
            names("ｂ"),
            ["xＡｂＣ", "ＡＢＣ資料", "Ａｂ資料", "Ｂ", "ａｂｃ資料"]
        );
    }

    #[test]
    fn finds_names_everywhere_in_name_order() {
        let l = sample();
        assert_eq!(
            paths(find(&l, "report", None)),
            [
                "C:\\Users\\report-a.txt",
                "C:\\Users\\Docs\\REPORT-b.txt",
                "C:\\Report-c.txt",
                "C:\\Users2\\report-d.txt",
                "\\\\sv\\share\\資料\\計画\\report-e.txt",
            ]
        );
        let found = find(&l, "users", None).unwrap();
        assert!(found.hits.iter().all(|h| h.is_dir), "フォルダも見つかる");
    }

    #[test]
    fn keeps_the_first_names_and_counts_them_all() {
        let mut l = Ledger::new();
        let c = l.place("C:");
        for i in 0..50 {
            // 名前順とは違う順に入れる
            l.file(c, &format!("f{:02}", (i * 7) % 50));
        }
        let query = Query::parse("f").unwrap();
        let found = search(
            &l.path(),
            &query,
            Scope::Everywhere,
            3,
            NOW,
            &Arc::default(),
        )
        .unwrap();
        assert_eq!(found.total, 50);
        let names: Vec<_> = found.hits.iter().map(|h| h.name.as_str()).collect();
        assert_eq!(names, ["f00", "f01", "f02"]);
    }

    #[test]
    fn a_scope_limits_the_search_to_what_is_under_it() {
        let l = sample();
        let under = |scope| paths(find(&l, "report", Some(scope)));
        assert_eq!(
            under("C:\\Users"),
            ["C:\\Users\\report-a.txt", "C:\\Users\\Docs\\REPORT-b.txt"],
            "名前の似た Users2 は入らない"
        );
        assert_eq!(
            under("c:\\users\\DOCS\\"),
            ["C:\\Users\\Docs\\REPORT-b.txt"]
        );
        assert_eq!(under("C:\\").len(), 4, "ドライブの一番上から");
        assert_eq!(under("\\\\SV\\share\\資料").len(), 1);
        assert_eq!(under("\\\\sv\\share\\資料\\計画").len(), 1);
        assert_eq!(
            paths(find(&l, "docs", Some("C:\\Users\\Docs"))),
            [""; 0],
            "探し始めのフォルダ自身は結果に入れない"
        );
    }

    #[test]
    fn a_chosen_folder_is_searched_however_old_the_ledger_is() {
        let l = sample();
        l.run("UPDATE place SET checked_at = checked_at - 172800");
        let query = Query::parse("report").unwrap();
        let look = |scope| search(&l.path(), &query, scope, 100, NOW, &Arc::default());
        let users = Path::new("C:\\Users");
        assert_eq!(
            look(Scope::UnderIfCurrent(users)),
            Err(Unusable::Untrusted(Trust::Old(172800)))
        );
        assert_eq!(
            paths(look(Scope::Under(users))),
            ["C:\\Users\\report-a.txt", "C:\\Users\\Docs\\REPORT-b.txt"]
        );
        let nowhere = look(Scope::Under(Path::new("C:\\Nowhere")));
        assert_eq!(nowhere, Err(Unusable::NotListed));
    }

    #[test]
    fn a_chosen_folder_does_not_repeat_how_old_the_ledger_is() {
        let mut l = Ledger::new();
        let share = l.place("\\\\sv\\share");
        l.folder(share, "計画");
        l.run("UPDATE place SET checked_at = checked_at - 3600, excludes = 'old'");
        let query = Query::parse("a").unwrap();
        let caveats = |scope| {
            let found = search(&l.path(), &query, scope, 100, NOW, &Arc::default());
            found.unwrap().caveats
        };
        let plan = Path::new("\\\\sv\\share\\計画");
        let excluded = "除外したフォルダ (old) の中は探していません";
        assert_eq!(
            caveats(Scope::UnderIfCurrent(plan)),
            ["台帳は1時間前の内容です", excluded]
        );
        // 置き場所の状態は、呼ぶ側が `describe` で伝える
        assert_eq!(caveats(Scope::Under(plan)), [excluded]);
    }

    #[test]
    fn both_ways_of_narrowing_agree() {
        let l = sample();
        let conn = open(&l.path()).unwrap();
        let names = |text: &str, top: i64, many: usize| {
            let query = Query::parse(text).unwrap();
            let (kept, total) = scan(&conn, &query, Some(top), 100, many).unwrap();
            let names: Vec<String> = kept.into_iter().map(|i| i.name).collect();
            (names, total)
        };
        for text in ["report", "*", "ｒ", "e t"] {
            for top in 1..=6 {
                let (index, all) = (names(text, top, usize::MAX), names(text, top, 0));
                assert_eq!(index, all, "{text} {top}");
            }
        }
        assert_eq!(names("report", 1, 0).1, 4, "比べた結果が空ではない");
    }

    #[test]
    fn a_folder_that_is_not_in_the_ledger_is_refused() {
        let mut l = sample();
        for scope in [
            "D:\\",
            "C:\\Nowhere",
            "\\\\sv\\share",
            "\\\\sv\\share\\資料2",
        ] {
            let got = find(&l, "report", Some(scope));
            assert_eq!(got, Err(Unusable::NotListed), "{scope}");
        }
        // 中を読めなかったフォルダは、載っていないのと同じ
        let locked = l.folder(1, "Locked");
        l.run(&format!("UPDATE dir SET error = 121 WHERE id = {locked}"));
        let got = find(&l, "report", Some("C:\\Locked"));
        assert_eq!(got, Err(Unusable::NotListed));
    }

    #[test]
    fn junctions_are_folders_whose_inside_is_not_listed() {
        let mut l = Ledger::new();
        let c = l.place("C:");
        l.entry(c, "link", 2);
        assert!(find(&l, "link", None).unwrap().hits[0].is_dir);
        let got = find(&l, "a", Some("C:\\link"));
        assert_eq!(got, Err(Unusable::NotListed));
    }

    #[test]
    fn wide_letters_are_checked_again_after_sqlite() {
        let mut l = Ledger::new();
        let c = l.place("C:");
        l.file(c, "ＡＢＣ.txt");
        l.file(c, "xyz.txt");
        for scope in [None, Some("C:\\")] {
            let found = find(&l, "ａｂｃ", scope).unwrap();
            assert_eq!((found.hits.len(), found.total), (1, 1));
        }
    }

    #[test]
    fn trust_follows_the_state_and_the_clock() {
        const C: &str = "C:\\";
        const SHARE: &str = "\\\\sv\\share\\資料";
        let hour = 3600;
        let cases = [
            ("", C, Trust::Current),
            ("state = 'following'", C, Trust::Following),
            ("state = 'rebuilding'", C, Trust::Rebuilding),
            ("state = 'rebuilding', built_at = NULL", C, Trust::Partial),
            ("state = 'unavailable'", C, Trust::Unavailable),
            ("state = 'someday'", C, Trust::Unavailable),
            ("checked_at = checked_at - 3600", C, Trust::Old(hour)),
            ("checked_at = checked_at - 3600", SHARE, Trust::Old(hour)),
        ];
        for (change, scope, trust) in cases {
            let l = sample();
            if !change.is_empty() {
                l.run(&format!("UPDATE place SET {change}"));
            }
            let found = find(&l, "report", None).unwrap();
            let place = scope.trim_end_matches('\\');
            let got = found.places.iter().find(|p| p.path == place).unwrap();
            assert_eq!(got.trust, trust, "{change}");
            // フォルダの下を探すときは、今の中身と違うかもしれない場所を断る
            let usable = matches!(trust, Trust::Current | Trust::Following | Trust::Rebuilding);
            let expect = (!usable).then_some(Unusable::Untrusted(trust));
            assert_eq!(find(&l, "report", Some(scope)).err(), expect, "{change}");
        }
    }

    /// 共有フォルダの時刻は全体を読んだときにしか進まない。ドライブの時刻が進んで
    /// いれば FileDaicho は動いていて、共有フォルダも追えている。
    #[test]
    fn a_share_is_current_while_the_drives_are_being_followed() {
        let l = sample();
        l.run("UPDATE place SET checked_at = checked_at - 3600 WHERE path LIKE '\\\\%'");
        let found = find(&l, "report", None).unwrap();
        assert!(found.places.iter().all(|p| p.trust == Trust::Current));
    }

    /// 共有フォルダだけの台帳では、FileDaicho が動いているかを時刻から見分けられない。
    /// 1 日以内に読んだものなら使い、いつの内容かを伝える。
    #[test]
    fn a_ledger_of_shares_alone_is_usable_for_a_day() {
        let mut l = Ledger::new();
        let share = l.place("\\\\sv\\share");
        l.file(share, "report.txt");
        let scope = Some("\\\\sv\\share");
        let found = find(&l, "report", scope).unwrap();
        assert_eq!(
            (found.places[0].trust, found.caveats.len()),
            (Trust::Current, 0)
        );

        l.run("UPDATE place SET checked_at = checked_at - 7200");
        let found = find(&l, "report", scope).unwrap();
        assert_eq!(found.total, 1);
        assert_eq!(found.caveats, ["台帳は2時間前の内容です"]);
        assert_eq!(
            describe(&found.places),
            "台帳は \\\\sv\\share が2時間前の内容"
        );

        l.run("UPDATE place SET checked_at = checked_at - 86400");
        let old = Unusable::Untrusted(Trust::Old(86400 + 7200));
        assert_eq!(find(&l, "report", scope), Err(old));
    }

    /// 除外したフォルダは台帳に載らない。「0 件」が本当に無いという意味でないことを伝える。
    #[test]
    fn tells_which_folders_are_not_in_the_ledger() {
        let l = sample();
        let caveats = |l: &Ledger, scope| find(l, "report", scope).unwrap().caveats;
        assert!(caveats(&l, None).is_empty());

        l.run("UPDATE place SET excludes = 'node_modules\nc:\\users\\old' WHERE path = 'C:'");
        let both = "除外したフォルダ (node_modules、c:\\users\\old) の中は探していません";
        assert_eq!(caveats(&l, None), [both]);
        assert_eq!(caveats(&l, Some("C:\\Users")), [both]);
        let by_name = "除外したフォルダ (node_modules) の中は探していません";
        assert_eq!(caveats(&l, Some("C:\\Users2")), [by_name]);
        assert!(caveats(&l, Some("\\\\sv\\share\\資料")).is_empty());

        // 読めなかったフォルダ。奥のフォルダにも番号が入るので、一番上だけを伝える。
        // 権限が無いだけ (5) なら FastFiler にも読めないので、伝えない
        l.run("UPDATE place SET excludes = ''");
        l.run("UPDATE dir SET error = 121 WHERE name = 'Users'");
        l.run("UPDATE dir SET error = 1460 WHERE name = 'Docs'");
        l.run("UPDATE dir SET error = 5 WHERE name = 'Users2'");
        let unread = "読めなかったフォルダ (C:\\Users) の中は、載っていないことがあります";
        assert_eq!(caveats(&l, None), [unread]);
        assert_eq!(caveats(&l, Some("C:\\")), [unread]);
        assert!(caveats(&l, Some("\\\\sv\\share\\資料")).is_empty());
    }

    #[test]
    fn describes_how_old_the_ledger_is() {
        let say = |list: &[(&str, Trust)]| {
            let places = list.iter().map(|&(path, trust)| Place {
                path: path.into(),
                trust,
                excludes: String::new(),
            });
            describe(&places.collect::<Vec<_>>())
        };
        let old = Trust::Old(2 * 3600);
        assert_eq!(say(&[("C:", Trust::Current)]), "台帳は最新");
        assert_eq!(
            say(&[("C:", Trust::Current), ("D:", Trust::Following)]),
            "台帳は D: が変更の反映中"
        );
        assert_eq!(
            say(&[("C:", old), ("D:", old), ("\\\\sv\\a", Trust::Unavailable)]),
            "FileDaicho が動いていません (台帳は2時間前の内容)"
        );
        let many = ["C:", "D:", "E:", "F:"].map(|p| (p, Trust::Rebuilding));
        assert_eq!(
            say(&many),
            "台帳は C: が作り直し中、D: が作り直し中、ほか 2 か所も最新ではない"
        );
        assert_eq!(say(&[]), "台帳に場所が登録されていません");
    }

    #[test]
    fn hits_in_an_unavailable_place_are_marked() {
        let l = sample();
        l.run("UPDATE place SET state = 'unavailable' WHERE path = 'C:'");
        for h in find(&l, "report", None).unwrap().hits {
            assert_eq!(h.reachable, h.folder.starts_with("\\\\sv"), "{h:?}");
        }
    }

    #[test]
    fn other_files_are_not_mistaken_for_a_ledger() {
        let l = sample();
        let missing = l.dir.path().join("none.db");
        let query = Query::parse("a").unwrap();
        let open =
            |p: &Path| search(p, &query, Scope::Everywhere, 1, NOW, &Arc::default()).unwrap_err();
        assert_eq!(open(&missing), Unusable::Missing);
        assert!(!missing.exists(), "開くだけで作ってしまわない");

        l.run("PRAGMA user_version = 2");
        assert_eq!(open(&l.path()), Unusable::OtherVersion);
        l.run("PRAGMA user_version = 1; PRAGMA application_id = 1");
        assert_eq!(open(&l.path()), Unusable::OtherVersion);

        let text = l.dir.path().join("text.db");
        std::fs::write(&text, "x".repeat(5000)).unwrap();
        assert!(matches!(open(&text), Unusable::Failed(_)));
    }

    #[test]
    fn a_broken_parent_chain_skips_the_hit() {
        let mut l = sample();
        l.file(9999, "report-lost.txt");
        let (a, b) = (l.folder(1, "a"), l.folder(1, "b"));
        l.file(a, "report-loop.txt");
        l.run(&format!(
            "UPDATE dir SET parent = {b} WHERE id = {a}; UPDATE dir SET parent = {a} WHERE id = {b}"
        ));
        assert_eq!(paths(find(&l, "report", None)).len(), 5);
    }

    #[test]
    fn a_canceled_search_stops() {
        let mut l = Ledger::new();
        let c = l.place("C:");
        l.run("BEGIN");
        for i in 0..20_000 {
            l.file(c, &format!("f{i}"));
        }
        l.run("COMMIT");
        let query = Query::parse("f").unwrap();
        let cancel = Arc::new(AtomicBool::new(true));
        let got = search(&l.path(), &query, Scope::Everywhere, 10, NOW, &cancel);
        assert_eq!(got, Err(Unusable::Canceled));
    }
}
