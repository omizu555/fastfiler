//! domain の文字列イベント + JSON ペイロードを型付きに変換する一元パーサ
//! (計画書 §5.3 / §10-8。GPUI 版 pane.rs on_domain_event の手掘り分岐を置き換える)。
//!
//! ペイロードの形は domain 側の Serialize 構造体が正:
//! - "fs-change"      → watcher.rs `FsChange { path, kind }`
//! - "fs:job:progress" → file_jobs.rs `JobProgress`
//! - "fs:job:done"     → file_jobs.rs `JobDone`
//! - "search-hits" / "search-done" / "search-details" → search.rs

use serde_json::Value;

use crate::model::Details;

#[derive(Debug, Clone, PartialEq)]
pub enum DomainEvent {
    /// 監視中フォルダに変化があった (150ms デバウンスで reload する)。
    FsChange { path: String },
    JobProgress {
        job_id: u64,
        kind: String,
        done_files: u64,
        total_files: u64,
        done_bytes: u64,
        total_bytes: u64,
        current: String,
    },
    JobDone {
        job_id: u64,
        kind: String,
        ok: bool,
        canceled: bool,
        error: Option<String>,
        done_files: u64,
        total_files: u64,
    },
    /// 検索で見つかった項目 (何回かに分けて届く)。
    SearchHits { job_id: u64, hits: Vec<SearchHit> },
    /// 届いた項目の `start` 番目からのサイズと日時 (無くなっていた項目は None)。
    /// 完了のあとにも届く。
    SearchDetails {
        job_id: u64,
        start: usize,
        details: Vec<Option<Details>>,
    },
    SearchDone {
        job_id: u64,
        /// 条件に合う件数 (届いた件数より多いことがある)。
        total: u64,
        /// 上限でやめた。`total` より多いかもしれない。
        more: bool,
        canceled: bool,
        /// 利用者に伝えること (台帳を使えなかった理由など)。
        note: Option<String>,
    },
    /// 未知イベント (前方互換のため落とさず無視できる形で返す)。
    Unknown { event: String },
}

#[derive(Debug, Clone, PartialEq)]
pub struct SearchHit {
    pub path: String,
    pub name: String,
    pub is_dir: bool,
    /// まだ調べていなければ None (あとから `SearchDetails` で届く)。
    pub details: Option<Details>,
}

pub fn parse(event: &str, payload: &Value) -> DomainEvent {
    let s = |k: &str| payload.get(k).and_then(Value::as_str).unwrap_or_default();
    let u = |k: &str| payload.get(k).and_then(Value::as_u64).unwrap_or(0);
    let b = |k: &str| payload.get(k).and_then(Value::as_bool).unwrap_or(false);
    match event {
        "fs-change" => DomainEvent::FsChange {
            path: s("path").to_string(),
        },
        "fs:job:progress" => DomainEvent::JobProgress {
            job_id: u("job_id"),
            kind: s("kind").to_string(),
            done_files: u("done_files"),
            total_files: u("total_files"),
            done_bytes: u("done_bytes"),
            total_bytes: u("total_bytes"),
            current: s("current").to_string(),
        },
        "fs:job:done" => DomainEvent::JobDone {
            job_id: u("job_id"),
            kind: s("kind").to_string(),
            ok: b("ok"),
            canceled: b("canceled"),
            error: payload
                .get("error")
                .and_then(Value::as_str)
                .map(String::from),
            done_files: u("done_files"),
            total_files: u("total_files"),
        },
        "search-hits" => DomainEvent::SearchHits {
            job_id: u("job_id"),
            hits: payload
                .get("hits")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .map(|h| SearchHit {
                    path: h["path"].as_str().unwrap_or_default().to_string(),
                    name: h["name"].as_str().unwrap_or_default().to_string(),
                    is_dir: h["is_dir"].as_bool().unwrap_or(false),
                    details: details(&h["details"]),
                })
                .collect(),
        },
        "search-details" => DomainEvent::SearchDetails {
            job_id: u("job_id"),
            start: u("start") as usize,
            details: payload
                .get("details")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .map(details)
                .collect(),
        },
        "search-done" => DomainEvent::SearchDone {
            job_id: u("job_id"),
            total: u("total"),
            more: b("more"),
            canceled: b("canceled"),
            note: payload
                .get("note")
                .and_then(Value::as_str)
                .map(String::from),
        },
        other => DomainEvent::Unknown {
            event: other.to_string(),
        },
    }
}

fn details(value: &Value) -> Option<Details> {
    Some(Details {
        size: value["size"].as_u64()?,
        modified: value["modified"].as_i64()?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parses_search_results() {
        let known = json!({"size": 7, "modified": 1_700_000_000});
        let details = Some(Details {
            size: 7,
            modified: 1_700_000_000,
        });
        let hit = json!({"path": "C:\\a\\b", "name": "b", "is_dir": true, "details": known});
        assert_eq!(
            parse("search-hits", &json!({"job_id": 3, "hits": [hit]})),
            DomainEvent::SearchHits {
                job_id: 3,
                hits: vec![SearchHit {
                    path: "C:\\a\\b".into(),
                    name: "b".into(),
                    is_dir: true,
                    details: details.clone(),
                }],
            }
        );
        let more = json!({"job_id": 3, "start": 100, "details": [null, known]});
        assert_eq!(
            parse("search-details", &more),
            DomainEvent::SearchDetails {
                job_id: 3,
                start: 100,
                details: vec![None, details],
            }
        );
        let done = json!({"job_id": 3, "total": 9, "more": true, "canceled": false, "note": "x"});
        assert_eq!(
            parse("search-done", &done),
            DomainEvent::SearchDone {
                job_id: 3,
                total: 9,
                more: true,
                canceled: false,
                note: Some("x".into()),
            }
        );
    }

    #[test]
    fn parses_fs_change() {
        let ev = parse("fs-change", &json!({"path": "C:\\dir", "kind": "modify"}));
        assert_eq!(
            ev,
            DomainEvent::FsChange {
                path: "C:\\dir".into()
            }
        );
    }

    #[test]
    fn parses_job_progress_and_done() {
        let p = json!({
            "job_id": 7, "kind": "copy", "phase": "copy",
            "total_files": 10, "done_files": 3,
            "total_bytes": 1000, "done_bytes": 300, "current": "a.txt"
        });
        assert_eq!(
            parse("fs:job:progress", &p),
            DomainEvent::JobProgress {
                job_id: 7,
                kind: "copy".into(),
                done_files: 3,
                total_files: 10,
                done_bytes: 300,
                total_bytes: 1000,
                current: "a.txt".into(),
            }
        );
        let d = json!({
            "job_id": 7, "kind": "move", "ok": false, "canceled": false,
            "error": "アクセス拒否", "total_files": 5, "done_files": 2,
            "total_bytes": 0, "done_bytes": 0
        });
        assert_eq!(
            parse("fs:job:done", &d),
            DomainEvent::JobDone {
                job_id: 7,
                kind: "move".into(),
                ok: false,
                canceled: false,
                error: Some("アクセス拒否".into()),
                done_files: 2,
                total_files: 5,
            }
        );
    }

    #[test]
    fn unknown_event_is_preserved_not_dropped() {
        assert_eq!(
            parse("future-event", &json!({})),
            DomainEvent::Unknown {
                event: "future-event".into()
            }
        );
    }

    #[test]
    fn missing_fields_default_instead_of_panicking() {
        let ev = parse("fs:job:done", &json!({}));
        assert_eq!(
            ev,
            DomainEvent::JobDone {
                job_id: 0,
                kind: String::new(),
                ok: false,
                canceled: false,
                error: None,
                done_files: 0,
                total_files: 0,
            }
        );
    }
}
