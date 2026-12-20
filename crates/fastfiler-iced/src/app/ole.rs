//! OLE ドラッグ&ドロップ (エクスプローラーなど、ほかのアプリとの受け渡し) と診断ログ。

use std::path::PathBuf;

use fastfiler_core::update_app::{update_app, AppMsg, DragMsg};
use fastfiler_core::{PaneId, PaneMsg};
use iced::{Size, Task};

use super::view::collect_pane_rects;
use super::{App, Msg};
use crate::effects;

/// Domain イベント受信カウンタ (診断: チャネル/Subscription の生死判定)。
pub(super) static DIAG_FSCHANGE: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);

pub(super) static DIAG_JOBDONE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

pub(super) type OleSnapshot =
    std::sync::Arc<std::sync::Mutex<Vec<(PaneId, iced::Rectangle, PathBuf)>>>;

/// OLE 受信の診断ログ (%APPDATA%\FastFiler\ole_diag.log へ追記)。
/// 外部 D&D はヘッドレステスト不可のため、実機からの報告用に常時軽量記録する
/// (enter/drop/登録時のみ — over では書かない)。
/// main.rs からも書けるログ入口。
pub fn ole_diag_pub(msg: &str) {
    ole_diag(msg);
}

pub(super) fn ole_diag(msg: &str) {
    use std::io::Write as _;
    let Some(dir) = fastfiler_core::persist::config_dir() else {
        return;
    };
    let path = dir.join("ole_diag.log");
    // 育ちすぎ防止: 1MB を超えていたら仕切り直す (診断ログに履歴価値はない)
    if std::fs::metadata(&path).is_ok_and(|m| m.len() > 1_000_000) {
        let _ = std::fs::remove_file(&path);
    }
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    {
        let _ = writeln!(f, "{msg}");
    }
}

impl App {
    /// OLE ヒットテスト表を最新化する (ペイン矩形 [物理px] + 表示フォルダ)。
    pub(super) fn refresh_ole_snapshot(&self) {
        // ペイン矩形を view と同じレイアウト式から直接計算する。
        // widget からの通知 (BoundsChanged) に依存すると「起動直後・タブ切替直後に
        // マウスを動かすまで表が空 = 全ドロップ拒否」になる (OLE ドラッグ中は
        // 通常のマウスイベントが届かず、表が埋まる機会がない — 実機で確認)。
        let scale = self.scale_factor;
        let mut rows: Vec<(PaneId, iced::Rectangle, PathBuf)> = Vec::new();
        let tree_w = if self.model.tree.visible {
            self.model.tree.width + 6.0
        } else {
            0.0
        };
        let x0 = self.model.tab_width + 6.0 + tree_w;
        let area = iced::Rectangle {
            x: x0,
            y: 0.0,
            width: (self.window_size.width - x0).max(0.0),
            height: self.window_size.height,
        };
        if let Some(tab) = self.model.tabs.get(self.model.active) {
            collect_pane_rects(&tab.root, area, &mut rows, &self.model);
        }
        for (_, rect, _) in &mut rows {
            *rect = iced::Rectangle::new(
                (rect.x * scale, rect.y * scale).into(),
                Size::new(rect.width * scale, rect.height * scale),
            );
        }
        if let Ok(mut snap) = self.ole_snapshot.lock() {
            *snap = rows;
        }
    }

    /// 自前 IDropTarget を登録する (S-3 実証の本配線 — F-602)。
    /// enter/over はスナップショットから effect を即答し、drop はチャネルで
    /// update() へ運ぶ (コールバックは DoDragDrop のモーダルループ内で走る)。
    pub(super) fn register_ole_drop_target(&self, hwnd: isize) {
        use fastfiler_win::drop_target::{
            self, DropCallbacks, DROPEFFECT_COPY, DROPEFFECT_MOVE, DROPEFFECT_NONE,
        };
        let snap = std::sync::Arc::clone(&self.ole_snapshot);
        let latch = std::sync::Arc::clone(&self.ole_right_latch);
        let effect_at = move |paths: &[PathBuf], pos: (i32, i32), keys: u32, allowed: u32| {
            let Some((cx, cy)) =
                fastfiler_win::window_interop::screen_to_client(hwnd, pos.0, pos.1)
            else {
                return DROPEFFECT_NONE;
            };
            let point = iced::Point::new(cx as f32, cy as f32);
            let Ok(rows) = snap.lock() else {
                return DROPEFFECT_NONE;
            };
            match rows.iter().find(|(_, rect, _)| rect.contains(point)) {
                Some((_, _, dest)) => fastfiler_core::transfer::decide_drop_effect(
                    keys,
                    allowed,
                    paths.first().map(|p| p.as_path()),
                    dest,
                ),
                None => DROPEFFECT_NONE,
            }
        };
        // 右ボタンは drop 時に grfKeyState から消えるため enter/over でラッチする
        let latch_enter = std::sync::Arc::clone(&latch);
        let eff = effect_at.clone();
        let on_enter = move |paths: &[PathBuf], pos: (i32, i32), keys: u32, allowed: u32| {
            latch_enter.store(
                keys & fastfiler_win::drop_target::MK_RBUTTON != 0,
                std::sync::atomic::Ordering::Relaxed,
            );
            eff(paths, pos, keys, allowed)
        };
        let latch_over = std::sync::Arc::clone(&latch);
        let eff = effect_at.clone();
        let on_over = move |paths: &[PathBuf], pos: (i32, i32), keys: u32, allowed: u32| {
            if keys & fastfiler_win::drop_target::MK_RBUTTON != 0 {
                latch_over.store(true, std::sync::atomic::Ordering::Relaxed);
            }
            eff(paths, pos, keys, allowed)
        };
        let latch_drop = std::sync::Arc::clone(&latch);
        let on_drop = move |paths: &[PathBuf], pos: (i32, i32), keys: u32, allowed: u32| {
            let effect = effect_at(paths, pos, keys, allowed);
            // OLE への戻り値は MOVE でも COPY に丸める: MOVE を返すとソース
            // (エクスプローラ) が元の削除を試み、こちらのコピーとレースする。
            // 移動の実務 (コピー + ソース削除) はアプリ側で完結させる
            let ole_return = if effect == DROPEFFECT_MOVE {
                DROPEFFECT_COPY
            } else {
                effect
            };
            let right = latch_drop.swap(false, std::sync::atomic::Ordering::Relaxed);
            let keys = if right {
                keys | fastfiler_win::drop_target::MK_RBUTTON
            } else {
                keys
            };
            ole_diag(&format!(
                "drop paths={} pos={pos:?} keys={keys:#x} right={right} -> effect={effect}",
                paths.len()
            ));
            if effect != DROPEFFECT_NONE {
                // update() へ運ぶ (既存 domain チャネル — Subscription が拾う)
                use fastfiler_domain::events::EventSink as _;
                let sink = effects::ChannelSink::new();
                sink.emit_json(
                    "ole:drop",
                    serde_json::json!({
                        "paths": paths
                            .iter()
                            .map(|p| p.to_string_lossy().to_string())
                            .collect::<Vec<_>>(),
                        "x": pos.0,
                        "y": pos.1,
                        "keys": keys,
                        "effect": effect,
                    }),
                );
            }
            ole_return
        };
        let on_enter_logged = move |paths: &[PathBuf], pos: (i32, i32), keys: u32, allowed: u32| {
            let effect = on_enter(paths, pos, keys, allowed);
            ole_diag(&format!(
                "enter paths={} pos={pos:?} keys={keys:#x} allowed={allowed:#x} -> effect={effect}",
                paths.len()
            ));
            effect
        };
        let r = drop_target::register(
            hwnd,
            DropCallbacks {
                on_enter: Box::new(on_enter_logged),
                on_over: Box::new(on_over),
                on_leave: Box::new(|| {}),
                on_drop: Box::new(on_drop),
            },
        );
        match r {
            Ok(()) => ole_diag(&format!(
                "register ok hwnd={hwnd:#x} pid={}",
                std::process::id()
            )),
            Err(e) => {
                ole_diag(&format!("register FAILED: {e}"));
                eprintln!("OLE 受信登録に失敗: {e}");
            }
        }
    }

    /// 外部からのドロップ確定 (ole:drop チャネルイベント)。
    pub(super) fn handle_ole_drop(&mut self, payload: &serde_json::Value) -> Task<Msg> {
        let paths: Vec<PathBuf> = payload["paths"]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|v| v.as_str())
                    .map(PathBuf::from)
                    .collect()
            })
            .unwrap_or_default();
        if paths.is_empty() {
            return Task::none();
        }
        let keys = payload["keys"].as_u64().unwrap_or(0) as u32;
        let effect = payload["effect"].as_u64().unwrap_or(1) as u32;
        let (sx, sy) = (
            payload["x"].as_i64().unwrap_or(0) as i32,
            payload["y"].as_i64().unwrap_or(0) as i32,
        );
        // ペイン解決: effect 判定と同一のヒットテスト表 (物理 px) を引く
        let Some(hwnd) = self.hwnd else {
            return Task::none();
        };
        let Some((cx, cy)) = fastfiler_win::window_interop::screen_to_client(hwnd, sx, sy) else {
            return Task::none();
        };
        let phys = iced::Point::new(cx as f32, cy as f32);
        let resolved = self.ole_snapshot.lock().ok().and_then(|rows| {
            rows.iter()
                .find(|(_, rect, _)| rect.contains(phys))
                .map(|(id, _, _)| *id)
        });
        let Some(pane) = resolved.filter(|id| self.model.panes.contains_key(*id)) else {
            ole_diag(&format!(
                "handle: NO PANE at client=({cx},{cy}) scale={}",
                self.scale_factor
            ));
            return Task::none();
        };
        let snap_summary: Vec<String> = self
            .ole_snapshot
            .lock()
            .map(|rows| {
                rows.iter()
                    .map(|(_, r, p)| {
                        format!(
                            "[{:.0},{:.0} {:.0}x{:.0} {:?}]",
                            r.x,
                            r.y,
                            r.width,
                            r.height,
                            p.file_name().unwrap_or_default()
                        )
                    })
                    .collect()
            })
            .unwrap_or_default();
        ole_diag(&format!(
            "handle: client=({cx},{cy}) scale={} panes={} dest={:?} effect={effect} right={} rx_fs={} rx_done={}",
            self.scale_factor,
            snap_summary.join(" "),
            self.model.panes.get(pane).map(|p| p.cur_path.clone()),
            keys & fastfiler_win::drop_target::MK_RBUTTON != 0,
            DIAG_FSCHANGE.load(std::sync::atomic::Ordering::Relaxed),
            DIAG_JOBDONE.load(std::sync::atomic::Ordering::Relaxed),
        ));
        let point = iced::Point::new(cx as f32 / self.scale_factor, cy as f32 / self.scale_factor);
        let right_button = keys & fastfiler_win::drop_target::MK_RBUTTON != 0;
        let commands = if right_button {
            effects::collect_menu_context().1
        } else {
            vec![]
        };
        self.apply(AppMsg::Drag(DragMsg::External {
            pane,
            paths,
            effect,
            right_button,
            at: (point.x, point.y),
            commands,
        }))
    }

    /// 外部への OLE ドラッグ開始 (F-603/F-606)。UI スレッドで同期 (モーダルループ)。
    pub(super) fn start_external_drag(&mut self) -> Task<Msg> {
        use fastfiler_domain::ole_dnd::{
            self, DragButton, DragOutcome, DragRequest, PreferredEffect,
        };
        let Some(drag) = self.model.drag.clone() else {
            return Task::none();
        };
        let fx = update_app(&mut self.model, AppMsg::Drag(DragMsg::Cancel));
        debug_assert!(fx.is_empty(), "DragMsg::Cancel は Effect を返さない前提");
        let req = DragRequest {
            paths: drag.paths.clone(),
            preferred: PreferredEffect::Copy,
            button: if drag.right_button {
                DragButton::Right
            } else {
                DragButton::Left
            },
        };
        match ole_dnd::start_drag(req) {
            Ok(DragOutcome::Move {
                delete_source: true,
            }) => {
                // PerformedDropEffect==MOVE のときだけ元を削除 (安全側 — F-606)
                self.apply(AppMsg::Drag(DragMsg::ExternalMoveDone {
                    paths: drag.paths,
                }))
            }
            Ok(_) => Task::none(),
            Err(e) => {
                let id = self.model.focused_pane();
                self.apply(AppMsg::Pane(
                    id,
                    PaneMsg::StatusMsg(format!("ドラッグできません: {e}")),
                ))
            }
        }
    }
}
