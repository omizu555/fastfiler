//! アプリ全体の reducer (計画書 §5.3)。タブ操作 + ペインへのルーティング。

use std::path::PathBuf;

use crate::app_model::{AppModel, TAB_W_MAX, TAB_W_MIN};
use crate::bsp::SplitDir;
use crate::effect::Effect;
use crate::model::{Overlay, PaneId};
use crate::msg::PaneMsg;
use crate::transfer::ConflictChoice;
use crate::tree::TreeMsg;
use crate::update::{navigate, start_transfer, update_pane};

#[derive(Debug, Clone)]
pub enum AppMsg {
    /// 特定ペイン宛 (FileList イベント / domain イベントの振り分け)。
    Pane(PaneId, PaneMsg),
    /// フォーカスペイン宛 (キーボード操作)。
    Focused(PaneMsg),
    Tab(TabMsg),
    /// ワークスペースツリー (F-801〜F-803)。
    Tree(TreeMsg),
    /// 内部 D&D (F-601/F-604/F-605)。
    Drag(DragMsg),
    /// 削除を頼まれた項目のうち、ごみ箱に入らず完全に消えるもの
    /// (`Effect::DeleteToTrash` の返し。まだ消していない)。
    NoTrash {
        pane: PaneId,
        paths: Vec<PathBuf>,
        moved: bool,
    },
    /// フォルダを表示し、`select` があればその名前の行にカーソルを置く (検索の窓から)。
    ShowLocation {
        folder: PathBuf,
        select: Option<String>,
    },
}

#[derive(Debug, Clone)]
pub enum DragMsg {
    /// ドラッグ開始 (閾値超)。選択に含まれる行なら選択全体を運ぶ。
    Started {
        pane: PaneId,
        row: usize,
        right_button: bool,
    },
    /// ホバー更新 (行 = Some(フォルダ行) or None = ペイン背景)。
    Hover { pane: PaneId, row: Option<usize> },
    /// ドロップ。修飾キーは GUI 層が焼き込む (F-604)。
    Dropped {
        pane: PaneId,
        row: Option<usize>,
        ctrl: bool,
        shift: bool,
        at: (f32, f32),
        /// ドロップメニュー用コマンド (右ボタン時に GUI 層が採取)。
        commands: Vec<crate::menu::CommandInfo>,
    },
    /// ウィンドウ外リリース等でのキャンセル。
    Cancel,
    /// 外部 (OLE) からのドロップ確定 (F-602)。ペイン解決は GUI 層が行う。
    External {
        pane: PaneId,
        paths: Vec<std::path::PathBuf>,
        /// DROPEFFECT: 1=コピー / 2=移動
        effect: u32,
        /// 右ボタンドロップ (メニューで効果を選ぶ)。
        right_button: bool,
        at: (f32, f32),
        commands: Vec<crate::menu::CommandInfo>,
    },
    /// 宛先フォルダの中身が分かった (`Effect::ListDropDest` の返し)。
    DestListed {
        pane: PaneId,
        req: crate::transfer::DropRequest,
        /// Err = 宛先を読めなかった理由。
        names: Result<Vec<String>, String>,
    },
    /// 外部への OLE ドラッグが MOVE で完了した (F-606: 安全側削除)。
    ExternalMoveDone { paths: Vec<std::path::PathBuf> },
}

#[derive(Debug, Clone)]
pub enum TabMsg {
    /// ＋ボタン: アクティブペインと同じフォルダで開く (F-101)。
    Add,
    Select(usize),
    /// Ctrl+Tab / Ctrl+Shift+Tab (F-102)。
    Next,
    Prev,
    Close(usize),
    /// 中クリック: ロック切替 (F-104)。
    ToggleLock(usize),
    /// タブ D&D 並べ替え (F-103)。
    Reorder {
        from: usize,
        to: usize,
    },
    /// ホットキー等の「フォーカスペインを分割」(F-201)。
    SplitFocused(SplitDir),
    /// ペイン右上 ↔ ↕ — 押されたボタンのペインを分割する
    /// (フォーカス側とは限らない — 実機要望 2026-09-02)。
    SplitPane(PaneId, SplitDir),
    /// ペイン右上 × (F-202)。
    ClosePane(PaneId),
    /// F6 (F-204)。
    CycleFocus,
    /// 分割境界ドラッグ (F-203)。delta_ratio は比率差分 (px→比率変換は view 側)。
    Resize {
        split_id: u64,
        handle_ix: usize,
        delta_ratio: f32,
        min_ratio: f32,
    },
    /// タブバー幅リサイズ (F-106)。
    SetTabWidth(f32),
    /// 指定フォルダを新規タブで開く (フォルダを指す .lnk のダブルクリック —
    /// GUI 層がショートカット解決後に発行する。ロックタブの OpenTabFor と同じ展開)。
    OpenFor(PathBuf),
}

/// アプリ全体の入力を処理する。ペイン宛はロック状態を添えて `update_pane` へ委譲し、
/// ロックタブからの `OpenTabFor` はここで新タブに展開する (F-104)。
pub fn update_app(m: &mut AppModel, msg: AppMsg) -> Vec<Effect> {
    let mut fx = dispatch(m, msg);
    open_waiting_dialog(m);
    fx.extend(follow_location(m));
    fx
}

/// ツリーをフォーカスペインの現在地へ追従させ、UNC は自動登録する (F-802/F-803)。
/// 場所が変わったときだけ動く — 読み直しのたびに追従すると、ユーザーが閉じたノードや
/// 登録解除したサーバが、フォルダの中身が変わっただけで戻ってしまう。
fn follow_location(m: &mut AppModel) -> Vec<Effect> {
    let path = &m.panes[m.focused_pane()].cur_path;
    if m.tree.current.as_ref() == Some(path) {
        return vec![];
    }
    let path = path.clone();
    let registered = m.tree.register_unc(&path);
    let mut fx = m.tree.reveal(&path);
    if registered {
        fx.push(Effect::ScheduleSessionSave);
    }
    fx
}

fn dispatch(m: &mut AppModel, msg: AppMsg) -> Vec<Effect> {
    match msg {
        AppMsg::NoTrash { pane, paths, moved } => {
            let pane = alive_or_focused(m, pane);
            if moved {
                return vec![Effect::DeleteForever { pane, paths }];
            }
            m.waiting_dialogs
                .push_back((pane, Overlay::DeleteForever { paths }));
            vec![]
        }
        AppMsg::ShowLocation { folder, select } => {
            let id = m.focused_pane();
            let mut fx = Vec::new();
            // 入力や確認の途中のペインと、ロックしたタブは動かさない
            if m.active_tab().locked || m.panes[id].overlay.is_some() {
                fx.extend(open_new_tab(m, folder));
            } else {
                fx.extend(dispatch(m, AppMsg::Pane(id, PaneMsg::SearchClose)));
                fx.extend(navigate(&mut m.panes[id], id, folder));
            }
            let shown = m.focused_pane();
            m.panes[shown].pending_cursor_name = select;
            fx.push(Effect::ScheduleSessionSave);
            fx
        }
        AppMsg::Focused(pmsg) => {
            let id = m.focused_pane();
            dispatch(m, AppMsg::Pane(id, pmsg))
        }
        AppMsg::Pane(id, pmsg) => {
            // 閉じたペインへの遅延メッセージ (Task/Subscription 残り) は無害に捨てる
            if !m.panes.contains_key(id) {
                return vec![];
            }
            // タブ index は 1 回だけ引く (フォーカス移動と locked 判定で共用)
            let tix = tab_of(m, id);
            // クリック系はそのペインへフォーカスを移す (F-204)。
            // 右クリック系 (メニュー) も移す — overlay はフォーカスペインのものしか
            // 描画されないため、移さないと非フォーカスペインのフッタ/行/背景の
            // 右クリックメニューが「開いたのに見えない」= 無反応になる (実機報告。
            // 右ドラッグの DropMenu は Dropped 側で focused を移す先例あり)
            if matches!(
                pmsg,
                PaneMsg::RowPressed { .. }
                    | PaneMsg::RowDoubleClicked { .. }
                    | PaneMsg::BlankPressed
                    | PaneMsg::HeaderClicked(_)
                    | PaneMsg::OpenPathEdit
                    | PaneMsg::RightPressed { .. }
                    | PaneMsg::OpenMenu { .. }
                    | PaneMsg::ShellMenuRequest { .. }
            ) {
                if let Some(tix) = tix {
                    // フォーカスが別ペインへ移るときは移動元の入力オーバーレイ
                    // (パスバー編集・入力モーダル) を破棄する (エクスプローラ準拠。
                    // 残すと不可視のまま持ち越される上、モーダルは GUI 層の単一
                    // エディタ状態 (modal_editor) と食い違う)
                    let prev = m.focused_pane();
                    if prev != id {
                        if let Some(pp) = m.panes.get_mut(prev) {
                            if matches!(
                                pp.overlay,
                                Some(crate::model::Overlay::PathEdit { .. })
                                    | Some(crate::model::Overlay::Modal { .. })
                            ) {
                                pp.overlay = None;
                            }
                        }
                    }
                    m.active = tix;
                    m.tabs[tix].focused = id;
                }
            }
            let locked = tix.map(|t| m.tabs[t].locked).unwrap_or(false);
            let col_resized = matches!(pmsg, PaneMsg::ColResized { .. });
            let (old_path, old_tabs) = (m.panes[id].cur_path.clone(), m.tabs.len());
            let effects = update_pane(&mut m.panes[id], id, locked, pmsg);
            let mut out = expand_effects(m, effects);
            // セッション保存の対象は列幅・パス・タブの変化 (800ms デバウンス)。
            // LoadDir の有無で決めてはいけない — 同じフォルダの読み直しでも出るため、
            // 保存先フォルダを開いていると「保存 → 監視 → 読み直し → 保存」が止まらない
            if col_resized || m.panes[id].cur_path != old_path || m.tabs.len() != old_tabs {
                out.push(Effect::ScheduleSessionSave);
            }
            out
        }
        AppMsg::Tab(tmsg) => {
            let mut out = update_tab(m, tmsg);
            out.push(Effect::ScheduleSessionSave);
            out
        }
        AppMsg::Tree(tmsg) => m.tree.update(tmsg),
        AppMsg::Drag(dmsg) => update_drag(m, dmsg),
    }
}

/// 内部 D&D の状態遷移 (F-601/F-604/F-605)。
fn update_drag(m: &mut AppModel, msg: DragMsg) -> Vec<Effect> {
    use crate::app_model::DragState;
    use crate::transfer::{self, TransferOp};
    match msg {
        DragMsg::Started {
            pane,
            row,
            right_button,
        } => {
            let Some(p) = m.panes.get(pane) else {
                return vec![];
            };
            if p.showing_search() {
                return vec![]; // 検索結果からのドラッグは対象外 (安全側)
            }
            // 選択中の行をドラッグすると選択全体を運ぶ (USAGE.md §2)
            let paths: Vec<std::path::PathBuf> = if p.selected.contains(&row) {
                p.selected_paths()
            } else {
                p.entries
                    .get(row)
                    .map(|e| p.cur_path.join(&*e.name))
                    .into_iter()
                    .collect()
            };
            if paths.is_empty() {
                return vec![];
            }
            m.drag = Some(DragState {
                paths,
                from_pane: pane,
                right_button,
                over: None,
            });
            vec![]
        }
        DragMsg::Hover { pane, row } => {
            // フォルダ行のみハイライト対象 (ファイル行はペイン背景扱い)
            let dir_row = row.filter(|&ix| {
                m.panes
                    .get(pane)
                    .and_then(|p| p.entries.get(ix))
                    .is_some_and(|e| e.is_dir)
            });
            if let Some(d) = &mut m.drag {
                d.over = Some((pane, dir_row));
            }
            vec![]
        }
        DragMsg::Cancel => {
            m.drag = None;
            vec![]
        }
        DragMsg::External {
            pane,
            paths,
            effect,
            right_button,
            at,
            commands,
        } => {
            let Some(p) = m.panes.get_mut(pane) else {
                return vec![];
            };
            let dest = p.cur_path.clone();
            // 自分のフォルダへのドロップは無視 (エクスプローラ同様)
            if paths.iter().all(|src| transfer::is_directly_in(src, &dest)) {
                return vec![];
            }
            if right_button {
                let items = crate::menu::build_drop_menu(&commands);
                p.overlay = Some(crate::model::Overlay::DropMenu {
                    items,
                    at,
                    paths,
                    dest,
                });
                m.tabs[m.active].focused = pane;
                return vec![];
            }
            let op = if effect == 2 {
                TransferOp::ExternalMove
            } else {
                TransferOp::Copy
            };
            start_drop_transfer(m, pane, op, paths, dest)
        }
        DragMsg::DestListed { pane, req, names } => match names {
            Ok(names) => run_drop_request(m, pane, req, names.into_iter().collect()),
            // 中身が分からないまま始めると確認なしの上書きになり得るので、やめて知らせる
            Err(e) => {
                let pane = alive_or_focused(m, pane);
                m.panes[pane].status_msg = Some(format!("ドロップ先を確認できません: {e}"));
                vec![]
            }
        },
        DragMsg::ExternalMoveDone { paths } => {
            // 外部への MOVE 完了: PerformedDropEffect==MOVE のときだけ呼ばれる
            // (判定は domain ole_dnd — F-606 の安全側削除)。元をゴミ箱へ送る
            // (完全削除より安全側に倒す。エクスプローラの挙動とも一致)。写せたかは
            // 相手のアプリ任せなので、ごみ箱が無ければ消す前に確認する
            vec![Effect::DeleteToTrash {
                pane: m.focused_pane(),
                paths,
                moved: false,
            }]
        }
        DragMsg::Dropped {
            pane,
            row,
            ctrl,
            shift,
            at,
            commands,
        } => {
            let Some(drag) = m.drag.take() else {
                return vec![];
            };
            let Some(p) = m.panes.get_mut(pane) else {
                return vec![];
            };
            // ドロップ先: フォルダ行ならそのフォルダ、それ以外は表示中フォルダ (F-601)
            let dest = match row.and_then(|ix| p.entries.get(ix)) {
                Some(e) if e.is_dir => p.cur_path.join(&*e.name),
                _ => p.cur_path.clone(),
            };
            // 右ボタン: ドロップメニューで効果を選ぶ (F-605)
            if drag.right_button {
                let items = crate::menu::build_drop_menu(&commands);
                p.overlay = Some(crate::model::Overlay::DropMenu {
                    items,
                    at,
                    paths: drag.paths,
                    dest,
                });
                m.tabs[m.active].focused = pane;
                return vec![];
            }
            // 修飾キー規則 (F-604): Ctrl=コピー / Shift=移動 /
            // なし = 同一ドライブなら移動、別ドライブならコピー
            let same_vol = drag
                .paths
                .first()
                .is_some_and(|src| transfer::same_volume(src, &dest));
            let op = transfer::decide_op(ctrl, shift, same_vol);
            start_drop_transfer(m, pane, op, drag.paths, dest)
        }
    }
}

/// ドロップの転送開始 (衝突検出は貼り付けと同じ plan_transfer 経路 — F-503 全経路共通)。
pub(crate) fn start_drop_transfer(
    m: &mut AppModel,
    pane: PaneId,
    op: crate::transfer::TransferOp,
    paths: Vec<std::path::PathBuf>,
    dest: std::path::PathBuf,
) -> Vec<Effect> {
    let Some(p) = m.panes.get(pane) else {
        return vec![];
    };
    // 自己ネストのガード: ドラッグ項目自身/その配下へのドロップは不正 (フォルダを
    // 自分の子孫へ移動/コピーしてしまう)。エクスプローラ同様 no-op にする
    if crate::transfer::nests_into_itself(&paths, &dest) {
        return vec![];
    }
    // フォルダ行へのドロップは宛先の中身がまだ分からない — 一覧を取ってから続ける
    // (分からないまま始めると同名ファイルを確認なしで上書きする)
    let existing = (dest == p.cur_path).then(|| p.entries.iter().map(|e| &e.name).collect());
    let req = crate::transfer::DropRequest { op, paths, dest };
    match existing {
        Some(existing) => run_drop_request(m, pane, req, existing),
        None => vec![Effect::ListDropDest { pane, req }],
    }
}

/// 宛先にある名前が揃った状態でドロップの転送を始める。衝突があれば確認待ちに
/// 加える (表示は `open_waiting_dialog`)。
fn run_drop_request(
    m: &mut AppModel,
    pane: PaneId,
    req: crate::transfer::DropRequest,
    existing: crate::transfer::NameSet,
) -> Vec<Effect> {
    let pane = alive_or_focused(m, pane);
    let plan = crate::transfer::plan_transfer(req.op, &req.paths, &req.dest, existing);
    if plan.conflicts.is_empty() {
        return start_transfer(pane, &plan, ConflictChoice::Overwrite);
    }
    m.waiting_dialogs
        .push_back((pane, Overlay::Conflict { plan }));
    vec![]
}

/// 宛先の一覧を待つ間に閉じられたペインの代わりに、今のペインを使う。
fn alive_or_focused(m: &AppModel, pane: PaneId) -> PaneId {
    if m.panes.contains_key(pane) {
        pane
    } else {
        m.focused_pane()
    }
}

/// 待っている確認があり、ほかに何も開いていなければダイアログを出す
/// (開いている入力欄や確認を置き換えると、入力や先の操作が黙って消える)。
fn open_waiting_dialog(m: &mut AppModel) {
    let Some(&(owner, _)) = m.waiting_dialogs.front() else {
        return;
    };
    let pane = alive_or_focused(m, owner);
    let busy = |id: PaneId| m.panes[id].overlay.is_some();
    if busy(pane) || busy(m.focused_pane()) {
        return;
    }
    if let Some((_, dialog)) = m.waiting_dialogs.pop_front() {
        m.panes[pane].overlay = Some(dialog);
    }
    // ダイアログはフォーカスペインのものしか描画されない。待つ間にタブを
    // 切り替えられていても見えるよう、持ち主のタブごと前に出す
    if let Some(tab) = tab_of(m, pane) {
        m.active = tab;
        m.tabs[tab].focused = pane;
    }
}

fn update_tab(m: &mut AppModel, msg: TabMsg) -> Vec<Effect> {
    match msg {
        TabMsg::Add => {
            let path = m.panes[m.focused_pane()].cur_path.clone();
            open_new_tab(m, path)
        }
        TabMsg::Select(ix) => {
            if ix < m.tabs.len() {
                m.active = ix;
            }
            vec![]
        }
        TabMsg::Next => {
            m.active = (m.active + 1) % m.tabs.len();
            vec![]
        }
        TabMsg::Prev => {
            m.active = (m.active + m.tabs.len() - 1) % m.tabs.len();
            vec![]
        }
        TabMsg::Close(ix) => m
            .close_tab(ix)
            .into_iter()
            .map(Effect::PaneClosed)
            .collect(),
        TabMsg::ToggleLock(ix) => {
            if let Some(t) = m.tabs.get_mut(ix) {
                t.locked = !t.locked;
            }
            vec![]
        }
        TabMsg::Reorder { from, to } => {
            if from < m.tabs.len() && to < m.tabs.len() && from != to {
                let t = m.tabs.remove(from);
                m.tabs.insert(to, t);
                // アクティブタブの位置を追従
                m.active = match m.active {
                    a if a == from => to,
                    a if from < a && a <= to => a - 1,
                    a if to <= a && a < from => a + 1,
                    a => a,
                };
            }
            vec![]
        }
        TabMsg::SplitFocused(dir) => {
            let target = m.focused_pane();
            split_pane_effects(m, target, dir)
        }
        TabMsg::SplitPane(pane, dir) => split_pane_effects(m, pane, dir),
        TabMsg::ClosePane(id) => match m.close_pane(id) {
            Some(closed) => vec![Effect::PaneClosed(closed)],
            None => vec![],
        },
        TabMsg::CycleFocus => {
            m.cycle_focus();
            vec![]
        }
        TabMsg::Resize {
            split_id,
            handle_ix,
            delta_ratio,
            min_ratio,
        } => {
            m.active_tab_mut()
                .root
                .resize(split_id, handle_ix, delta_ratio, min_ratio);
            vec![]
        }
        TabMsg::SetTabWidth(w) => {
            m.tab_width = w.clamp(TAB_W_MIN, TAB_W_MAX);
            vec![]
        }
        TabMsg::OpenFor(path) => open_new_tab(m, path),
    }
}

/// ペイン分割の実体 (SplitFocused / SplitPane 共通)。新ペインは同じフォルダを
/// 読み込み (ロックはタブ単位なので自動継承)、フォーカスは新ペインへ移る。
/// target が現在タブに無い古い ID なら何もしない。
fn split_pane_effects(m: &mut AppModel, target: PaneId, dir: SplitDir) -> Vec<Effect> {
    let prev = m.focused_pane();
    let Some(new) = m.split_pane(target, dir) else {
        return vec![];
    };
    // フォーカスが移るので、移動元の入力オーバーレイは破棄する
    // (ペインメッセージ経由のフォーカス移動 (上の 131 行) と同じ作法 —
    // 残すと不可視のまま持ち越される)
    if prev != new {
        if let Some(pp) = m.panes.get_mut(prev) {
            if matches!(
                pp.overlay,
                Some(crate::model::Overlay::PathEdit { .. })
                    | Some(crate::model::Overlay::Modal { .. })
            ) {
                pp.overlay = None;
            }
        }
    }
    let path = m.panes[new].cur_path.clone();
    navigate(&mut m.panes[new], new, path)
}

/// update_pane が返した Effect の後処理展開 (1 パス):
/// - `DropTransfer` → 衝突検出込みの転送へ (DropMenu 確定経路)
/// - `OpenTabFor` → 新タブ + 読み込みへ (ロックタブの逃がし)
fn expand_effects(m: &mut AppModel, effects: Vec<Effect>) -> Vec<Effect> {
    let mut out = Vec::with_capacity(effects.len());
    for e in effects {
        match e {
            Effect::DropTransfer {
                pane,
                op,
                paths,
                dest,
            } => out.extend(start_drop_transfer(m, pane, op, paths, dest)),
            Effect::OpenTabFor { path } => out.extend(open_new_tab(m, path)),
            other => out.push(other),
        }
    }
    out
}

fn open_new_tab(m: &mut AppModel, path: PathBuf) -> Vec<Effect> {
    let pane = m.add_tab(path.clone());
    navigate(&mut m.panes[pane], pane, path)
}

fn tab_of(m: &AppModel, id: PaneId) -> Option<usize> {
    m.tabs.iter().position(|t| t.root.contains(id))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain_event::DomainEvent;
    use crate::msg::PaneMsg;
    use crate::transfer::TransferOp;

    #[test]
    fn show_location_opens_the_folder_and_points_at_the_file() {
        let show = |m: &mut AppModel| {
            let folder = PathBuf::from("D:\\docs");
            let select = Some("a.txt".to_string());
            let fx = update_app(m, AppMsg::ShowLocation { folder, select });
            let p = &m.panes[m.focused_pane()];
            assert_eq!(p.cur_path, PathBuf::from("D:\\docs"));
            assert_eq!(p.pending_cursor_name.as_deref(), Some("a.txt"));
            assert!(p.search.is_none(), "検索結果が出たままだと一覧が見えない");
            fx
        };
        let focused = |m: &mut AppModel, msg| update_app(m, AppMsg::Focused(msg));

        let mut m = model();
        focused(&mut m, PaneMsg::OpenSearch);
        focused(&mut m, PaneMsg::SearchInput("x".into()));
        focused(&mut m, PaneMsg::SearchCommit);
        focused(&mut m, PaneMsg::SearchStarted(7));
        let fx = show(&mut m);
        assert_eq!(m.tabs.len(), 1);
        assert!(fx.contains(&Effect::CancelSearch { job_id: 7 }));
        assert!(fx.contains(&Effect::ScheduleSessionSave));
        // 同じフォルダにいても、カーソルは移る
        show(&mut m);

        let mut m = model();
        update_app(&mut m, AppMsg::Tab(TabMsg::ToggleLock(0)));
        show(&mut m);
        assert_eq!(m.tabs.len(), 2, "ロックしたタブは動かさない");

        let mut m = model();
        focused(&mut m, PaneMsg::OpenNewFolder);
        show(&mut m);
        assert_eq!(m.tabs.len(), 2, "入力の途中のペインは動かさない");
        assert!(m.panes[m.tabs[0].focused].overlay.is_some());
    }

    fn model() -> AppModel {
        let mut m = AppModel::new(PathBuf::from("C:\\root"));
        // テスト用にダミー entries を持たせる
        let id = m.focused_pane();
        m.panes[id].entries = vec![crate::model::Entry::new(
            "sub".into(),
            true,
            0,
            0,
            None,
            false,
        )];
        // 起動後と同じく、ツリーは現在地に追従済み
        follow_location(&mut m);
        m
    }

    #[test]
    fn split_pane_splits_clicked_pane_not_focused_one() {
        // 分割ボタンは押されたペインを分割する (フォーカス側ではない —
        // 実機報告 2026-09-02: 非アクティブ側のボタンでアクティブ側が分裂した)
        let mut m = model();
        let first = m.focused_pane();
        update_app(&mut m, AppMsg::Tab(TabMsg::SplitFocused(SplitDir::Row)));
        let second = m.focused_pane();
        assert_ne!(first, second);
        // フォーカスは second のまま、first (非フォーカス側) のボタンを押す
        let fx = update_app(
            &mut m,
            AppMsg::Tab(TabMsg::SplitPane(first, SplitDir::Column)),
        );
        let third = m.focused_pane();
        assert!(third != first && third != second, "フォーカスは新ペインへ");
        assert!(fx.iter().any(|e| matches!(e, Effect::LoadDir { .. })));
        // 表示順: first が分割されたので [first, third, second]
        // (second が割れていれば [first, second, third] になる)
        assert_eq!(m.tabs[0].root.leaves(), vec![first, third, second]);

        // フォーカス移動に伴い、移動元 (second) の入力オーバーレイは破棄される
        update_app(&mut m, AppMsg::Pane(second, PaneMsg::OpenPathEdit));
        assert_eq!(m.focused_pane(), second);
        assert!(m.panes[second].overlay.is_some());
        update_app(
            &mut m,
            AppMsg::Tab(TabMsg::SplitPane(first, SplitDir::Column)),
        );
        assert!(m.panes[second].overlay.is_none());

        // 現在タブに無い古い ID は無視 (閉じた直後のボタン連打等)。
        // Tab メッセージには常に ScheduleSessionSave が付くので LoadDir の
        // 有無 (= 分割が走ったか) で判定する
        let stale = m.focused_pane();
        update_app(&mut m, AppMsg::Tab(TabMsg::ClosePane(stale)));
        let n_before = m.tabs[0].root.leaves().len();
        let fx = update_app(&mut m, AppMsg::Tab(TabMsg::SplitPane(stale, SplitDir::Row)));
        assert!(!fx.iter().any(|e| matches!(e, Effect::LoadDir { .. })));
        assert_eq!(m.tabs[0].root.leaves().len(), n_before);
    }

    #[test]
    fn locked_tab_opens_navigation_in_new_tab() {
        let mut m = model();
        m.tabs[0].locked = true;
        let fx = update_app(&mut m, AppMsg::Focused(PaneMsg::RowDoubleClicked { ix: 0 }));
        // 新タブが増え、元タブのペインは動いていない
        assert_eq!(m.tabs.len(), 2);
        assert_eq!(m.active, 1);
        let old = m.tabs[0].root.first_leaf();
        assert_eq!(m.panes[old].cur_path, PathBuf::from("C:\\root"));
        let new = m.tabs[1].root.first_leaf();
        assert_eq!(m.panes[new].cur_path, PathBuf::from("C:\\root\\sub"));
        assert!(fx.iter().any(|e| matches!(e, Effect::LoadDir { .. })));
        // 新タブはロックされていない
        assert!(!m.tabs[1].locked);
    }

    /// ツリーで手で閉じたフォルダは、読み直しでは開き直さない。
    #[test]
    fn rereading_keeps_the_tree_as_the_user_left_it() {
        let mut m = model();
        let root = PathBuf::from("C:\\");
        let id = m.focused_pane();
        update_app(&mut m, AppMsg::Pane(id, PaneMsg::Reload));
        assert!(m.tree.expanded.contains(&root), "最初は現在地まで開く");
        update_app(&mut m, AppMsg::Tree(TreeMsg::Toggle(root.clone())));
        update_app(&mut m, AppMsg::Pane(id, PaneMsg::Reload));
        assert!(!m.tree.expanded.contains(&root), "閉じたまま");

        // 移動すれば、また現在地まで開く
        update_app(&mut m, AppMsg::Focused(PaneMsg::RowDoubleClicked { ix: 0 }));
        assert!(m.tree.expanded.contains(&root));
    }

    /// F-803: ツリーは「今いる場所」を指す。場所が変わる操作すべてで追従する。
    #[test]
    fn tree_follows_the_current_location() {
        let here = |m: &AppModel| m.tree.current.clone().unwrap();
        let (a, b) = (PathBuf::from("C:\\root"), PathBuf::from("D:\\work\\x"));
        let mut m = model();
        let first = m.focused_pane();
        let fx = update_app(&mut m, AppMsg::Tab(TabMsg::OpenFor(b.clone())));
        assert_eq!(here(&m), b, "新しいタブ");
        assert!(fx
            .iter()
            .any(|e| matches!(e, Effect::LoadTreeChildren { .. })));
        update_app(&mut m, AppMsg::Tab(TabMsg::Select(0)));
        assert_eq!(here(&m), a, "タブの切り替え");
        update_app(&mut m, AppMsg::Tab(TabMsg::Next));
        assert_eq!(here(&m), b, "次のタブ");
        update_app(&mut m, AppMsg::Tab(TabMsg::Close(1)));
        assert_eq!(here(&m), a, "タブを閉じた");

        // 分割した別のペインへ移る
        update_app(&mut m, AppMsg::Tab(TabMsg::SplitPane(first, SplitDir::Row)));
        let second = m.focused_pane();
        navigate(&mut m.panes[second], second, b.clone());
        update_app(&mut m, AppMsg::Pane(first, PaneMsg::BlankPressed));
        assert_eq!(here(&m), a, "クリックしたペイン");
        update_app(&mut m, AppMsg::Tab(TabMsg::CycleFocus));
        assert_eq!(here(&m), b, "F6");
    }

    /// 一覧から外したサーバは、読み直しでは戻らない。開き直せば戻り、保存もされる。
    #[test]
    fn removed_server_comes_back_only_when_opened_again() {
        let mut m = model();
        let unc = PathBuf::from("\\\\nas\\media");
        update_app(&mut m, AppMsg::Tab(TabMsg::OpenFor(unc.clone())));
        assert_eq!(m.tree.unc_shares.len(), 1);
        update_app(&mut m, AppMsg::Tree(TreeMsg::RemoveServer("nas".into())));
        update_app(&mut m, AppMsg::Focused(PaneMsg::Reload));
        assert!(m.tree.unc_shares.is_empty(), "読み直し");
        update_app(&mut m, AppMsg::Tab(TabMsg::Select(0)));
        let fx = update_app(&mut m, AppMsg::Tab(TabMsg::Select(1)));
        assert_eq!(m.tree.unc_shares.len(), 1);
        assert!(saves(&fx));
    }

    fn saves(fx: &[Effect]) -> bool {
        fx.iter().any(|e| matches!(e, Effect::ScheduleSessionSave))
    }

    fn loads(fx: &[Effect]) -> bool {
        fx.iter().any(|e| matches!(e, Effect::LoadDir { .. }))
    }

    /// 保存先フォルダを開いていると「保存 → 監視が変化を検知 → 読み直し → 保存」の
    /// 輪になるため、読み直しだけでは保存を予約しない。
    #[test]
    fn rereading_the_same_folder_does_not_schedule_a_save() {
        let mut m = model();
        let id = m.focused_pane();
        let changed = DomainEvent::FsChange {
            path: "C:\\root".into(),
        };
        let fx = update_app(&mut m, AppMsg::Pane(id, PaneMsg::Domain(changed)));
        let Some(Effect::Debounce { seq, .. }) = fx.first() else {
            panic!("監視の変化は読み直しを予約する: {fx:?}");
        };
        let fx = update_app(&mut m, AppMsg::Pane(id, PaneMsg::ReloadTick(*seq)));
        assert!(loads(&fx));
        assert!(!saves(&fx), "監視による読み直し");

        let fx = update_app(&mut m, AppMsg::Pane(id, PaneMsg::Reload));
        assert!(loads(&fx));
        assert!(!saves(&fx), "F5");
    }

    #[test]
    fn moving_to_another_folder_schedules_a_save() {
        let mut m = model();
        let fx = update_app(&mut m, AppMsg::Focused(PaneMsg::RowDoubleClicked { ix: 0 }));
        assert!(saves(&fx), "フォルダを開いた");
        let fx = update_app(&mut m, AppMsg::Focused(PaneMsg::GoBack));
        assert!(saves(&fx), "戻った");

        m.tabs[0].locked = true;
        let id = m.focused_pane();
        m.panes[id].entries = model().panes.values().next().unwrap().entries.clone();
        let fx = update_app(&mut m, AppMsg::Focused(PaneMsg::RowDoubleClicked { ix: 0 }));
        assert_eq!(m.tabs.len(), 2);
        assert!(saves(&fx), "ロックタブから新しいタブで開いた");
    }

    /// 開けなかったフォルダのまま保存が残ると、次の起動でそのフォルダを開こうとする。
    #[test]
    fn returning_from_an_unreadable_folder_schedules_a_save() {
        let mut m = model();
        let id = m.focused_pane();
        m.panes[id].loaded_path = Some(PathBuf::from("C:\\root"));
        update_app(&mut m, AppMsg::Focused(PaneMsg::RowDoubleClicked { ix: 0 }));
        let failed = PaneMsg::LoadFailed {
            generation: m.panes[id].load_gen,
            error: "x".into(),
        };
        let fx = update_app(&mut m, AppMsg::Pane(id, failed));
        assert_eq!(m.panes[id].cur_path, PathBuf::from("C:\\root"));
        assert!(saves(&fx));
    }

    #[test]
    fn locked_tab_history_shows_message() {
        let mut m = model();
        m.tabs[0].locked = true;
        let id = m.focused_pane();
        m.panes[id].history_back.push(PathBuf::from("C:\\old"));
        let fx = update_app(&mut m, AppMsg::Focused(PaneMsg::GoBack));
        assert!(fx.is_empty()); // 不動作 (表示のみ)
        assert_eq!(
            m.panes[id].status_msg.as_deref(),
            Some("タブはロックされています")
        );
        assert_eq!(m.panes[id].cur_path, PathBuf::from("C:\\root"));
    }

    #[test]
    fn tab_close_emits_pane_closed_for_all_leaves() {
        let mut m = model();
        update_app(&mut m, AppMsg::Tab(TabMsg::Add));
        update_app(&mut m, AppMsg::Tab(TabMsg::SplitFocused(SplitDir::Row)));
        assert_eq!(m.panes.len(), 3);
        let fx = update_app(&mut m, AppMsg::Tab(TabMsg::Close(1)));
        let closed = fx
            .iter()
            .filter(|e| matches!(e, Effect::PaneClosed(_)))
            .count();
        assert_eq!(closed, 2);
        assert_eq!(m.panes.len(), 1);
    }

    #[test]
    fn reorder_tracks_active_tab() {
        let mut m = model();
        update_app(&mut m, AppMsg::Tab(TabMsg::Add)); // tab1
        update_app(&mut m, AppMsg::Tab(TabMsg::Add)); // tab2 (active=2)
        update_app(&mut m, AppMsg::Tab(TabMsg::Reorder { from: 2, to: 0 }));
        assert_eq!(m.active, 0);
        update_app(&mut m, AppMsg::Tab(TabMsg::Reorder { from: 1, to: 2 }));
        assert_eq!(m.active, 0);
        update_app(&mut m, AppMsg::Tab(TabMsg::Reorder { from: 0, to: 2 }));
        assert_eq!(m.active, 2);
    }

    #[test]
    fn click_on_other_pane_moves_focus() {
        let mut m = model();
        let first = m.focused_pane();
        update_app(&mut m, AppMsg::Tab(TabMsg::SplitFocused(SplitDir::Row)));
        let second = m.focused_pane();
        assert_ne!(first, second);
        update_app(&mut m, AppMsg::Pane(first, PaneMsg::BlankPressed));
        assert_eq!(m.focused_pane(), first);
        // F6 巡回
        update_app(&mut m, AppMsg::Tab(TabMsg::CycleFocus));
        assert_eq!(m.focused_pane(), second);
    }

    #[test]
    fn click_on_other_pane_cancels_path_edit() {
        // パスバー編集中に別ペインをクリック: フォーカス移動と同時に編集を破棄する
        // (残すと編集状態が不可視のまま持ち越され、戻ったときに古い入力が現れる)
        let mut m = model();
        let first = m.focused_pane();
        update_app(&mut m, AppMsg::Tab(TabMsg::SplitFocused(SplitDir::Row)));
        let second = m.focused_pane();
        update_app(&mut m, AppMsg::Pane(second, PaneMsg::OpenPathEdit));
        assert!(matches!(
            m.panes[second].overlay,
            Some(crate::model::Overlay::PathEdit { .. })
        ));
        update_app(&mut m, AppMsg::Pane(first, PaneMsg::BlankPressed));
        assert_eq!(m.focused_pane(), first);
        assert!(m.panes[second].overlay.is_none());
    }

    #[test]
    fn click_on_other_pane_cancels_modal() {
        // 入力モーダル (F7 等) 中に別ペインをクリック: PathEdit と同じく破棄する。
        // 残すと不可視のまま持ち越され、GUI 層の単一エディタ状態 (modal_editor)
        // と食い違って「表示と確定値が別ペインのもの」になる
        let mut m = model();
        let first = m.focused_pane();
        update_app(&mut m, AppMsg::Tab(TabMsg::SplitFocused(SplitDir::Row)));
        let second = m.focused_pane();
        update_app(&mut m, AppMsg::Pane(second, PaneMsg::OpenNewFolder));
        update_app(
            &mut m,
            AppMsg::Pane(second, PaneMsg::ModalInput("typed".into())),
        );
        assert!(matches!(
            m.panes[second].overlay,
            Some(crate::model::Overlay::Modal { .. })
        ));
        update_app(&mut m, AppMsg::Pane(first, PaneMsg::BlankPressed));
        assert_eq!(m.focused_pane(), first);
        assert!(m.panes[second].overlay.is_none());
    }

    #[test]
    fn open_menu_on_unfocused_pane_moves_focus() {
        // overlay はフォーカスペインのものしか描画されない — 右クリックメニューを
        // 開くときにフォーカスが移らないと「開いたのに見えない」(実機報告:
        // フッタ右クリックの反応が悪い)
        let mut m = model();
        let first = m.focused_pane();
        update_app(&mut m, AppMsg::Tab(TabMsg::SplitFocused(SplitDir::Row)));
        assert_ne!(m.focused_pane(), first);
        update_app(
            &mut m,
            AppMsg::Pane(
                first,
                PaneMsg::OpenMenu {
                    at: (10.0, 10.0),
                    row: None,
                    templates: vec![],
                    commands: vec![],
                    templates_dir: String::new(),
                    can_paste: false,
                },
            ),
        );
        assert_eq!(m.focused_pane(), first);
        assert!(matches!(
            m.panes[first].overlay,
            Some(crate::model::Overlay::ContextMenu { .. })
        ));
    }

    #[test]
    fn tab_open_for_opens_new_tab_at_path() {
        // フォルダを指す .lnk のダブルクリック: GUI 層がショートカットを解決し
        // TabMsg::OpenFor を発行 → 新規タブ + 読み込み
        let mut m = model();
        let tabs_before = m.tabs.len();
        let fx = update_app(
            &mut m,
            AppMsg::Tab(TabMsg::OpenFor(PathBuf::from("C:\\sub"))),
        );
        assert_eq!(m.tabs.len(), tabs_before + 1);
        assert_eq!(m.panes[m.focused_pane()].cur_path, PathBuf::from("C:\\sub"));
        assert!(fx.iter().any(|e| matches!(e, Effect::LoadDir { .. })));
    }

    #[test]
    fn stale_pane_messages_are_dropped() {
        let mut m = model();
        update_app(&mut m, AppMsg::Tab(TabMsg::Add));
        let doomed = m.focused_pane();
        update_app(&mut m, AppMsg::Tab(TabMsg::Close(1)));
        // 閉じたペイン宛の遅延メッセージは無害
        let fx = update_app(&mut m, AppMsg::Pane(doomed, PaneMsg::Reload));
        assert!(fx.is_empty());
    }

    #[test]
    fn drop_into_own_subtree_is_rejected() {
        let mut m = AppModel::new(std::path::PathBuf::from(r"C:\a"));
        let pane = m.focused_pane();
        // C:\a\sub をドラッグして dest = 自分自身 / 自分の配下
        let src = vec![std::path::PathBuf::from(r"C:\a\sub")];
        let fx = start_drop_transfer(
            &mut m,
            pane,
            TransferOp::Move,
            src.clone(),
            std::path::PathBuf::from(r"C:\a\sub"),
        );
        assert!(fx.is_empty());
        let fx = start_drop_transfer(
            &mut m,
            pane,
            TransferOp::Copy,
            src,
            std::path::PathBuf::from(r"C:\a\sub\inner"),
        );
        assert!(fx.is_empty());
    }

    /// `C:\\root` のペインから、フォルダ行 (= 中身を表示していない宛先) へ落とす。
    fn drop_on_folder_row(m: &mut AppModel, op: TransferOp) -> Vec<Effect> {
        let pane = m.focused_pane();
        start_drop_transfer(
            m,
            pane,
            op,
            vec![PathBuf::from(r"C:\root\a.txt")],
            PathBuf::from(r"C:\root\sub"),
        )
    }

    /// 宛先の一覧が返ってきたことにする。
    fn answer(m: &mut AppModel, fx: Vec<Effect>, names: &[&str]) -> Vec<Effect> {
        let [Effect::ListDropDest { pane, req }] = fx.as_slice() else {
            panic!("先に宛先の一覧を取るはず: {fx:?}");
        };
        update_app(
            m,
            AppMsg::Drag(DragMsg::DestListed {
                pane: *pane,
                req: req.clone(),
                names: Ok(names.iter().map(|s| s.to_string()).collect()),
            }),
        )
    }

    #[test]
    fn drop_on_folder_row_asks_before_overwriting() {
        use crate::transfer::ConflictChoice;
        let mut m = model();
        let fx = drop_on_folder_row(&mut m, TransferOp::Move);
        let fx = answer(&mut m, fx, &["A.TXT"]);
        assert!(fx.is_empty(), "確認なしで実行した: {fx:?}");
        let pane = m.focused_pane();
        assert!(matches!(
            m.panes[pane].overlay,
            Some(crate::model::Overlay::Conflict { .. })
        ));
        // 別名は宛先フォルダの中身を基準に振る
        let fx = update_app(
            &mut m,
            AppMsg::Pane(pane, PaneMsg::Conflict(ConflictChoice::RenameBoth)),
        );
        assert_eq!(
            fx,
            vec![Effect::SpawnJob {
                pane,
                op: crate::transfer::TransferOp::Move,
                items: vec![(
                    PathBuf::from(r"C:\root\a.txt"),
                    PathBuf::from(r"C:\root\sub\a (2).txt")
                )],
            }]
        );
    }

    #[test]
    fn drop_on_folder_row_runs_at_once_without_conflict() {
        let mut m = model();
        let fx = drop_on_folder_row(&mut m, TransferOp::Move);
        let fx = answer(&mut m, fx, &["other.txt"]);
        assert!(matches!(fx.as_slice(), [Effect::SpawnJob { .. }]), "{fx:?}");
    }

    #[test]
    fn external_move_stays_external_after_the_conflict_dialog() {
        use crate::transfer::ConflictChoice;
        let mut m = model();
        let fx = drop_on_folder_row(&mut m, TransferOp::ExternalMove);
        answer(&mut m, fx, &["a.txt"]);
        let fx = update_app(
            &mut m,
            AppMsg::Focused(PaneMsg::Conflict(ConflictChoice::Overwrite)),
        );
        assert!(
            matches!(
                fx.as_slice(),
                [Effect::SpawnJob {
                    op: TransferOp::ExternalMove,
                    ..
                }]
            ),
            "{fx:?}"
        );
    }

    fn no_trash(m: &mut AppModel, pane: PaneId, moved: bool) -> Vec<Effect> {
        let paths = vec![PathBuf::from(r"\\nas\data\a.txt")];
        update_app(m, AppMsg::NoTrash { pane, paths, moved })
    }

    fn asks_to_delete_forever(m: &AppModel, pane: PaneId) -> bool {
        matches!(
            m.panes[pane].overlay,
            Some(crate::model::Overlay::DeleteForever { .. })
        )
    }

    #[test]
    fn items_without_a_trash_are_deleted_only_after_confirmation() {
        let mut m = model();
        let pane = m.focused_pane();
        let esc = AppMsg::Focused(PaneMsg::ClearSelection);
        let confirm = AppMsg::Focused(PaneMsg::ConfirmDeleteForever);

        assert!(no_trash(&mut m, pane, false).is_empty(), "確認の前に消した");
        assert!(asks_to_delete_forever(&m, pane));
        // ほかの操作では消えない
        assert!(update_app(&mut m, AppMsg::Focused(PaneMsg::RequestDelete)).is_empty());
        assert!(asks_to_delete_forever(&m, pane));
        // Esc でやめる。閉じた後に遅れて届いた確定も無視する
        assert!(update_app(&mut m, esc).is_empty());
        assert!(m.panes[pane].overlay.is_none());
        assert!(update_app(&mut m, confirm.clone()).is_empty());

        no_trash(&mut m, pane, false);
        assert_eq!(
            update_app(&mut m, confirm),
            vec![Effect::DeleteForever {
                pane,
                paths: vec![PathBuf::from(r"\\nas\data\a.txt")],
            }]
        );
        assert!(m.panes[pane].overlay.is_none());
    }

    #[test]
    fn delete_confirmation_waits_and_shows_up_on_its_own_tab() {
        let mut m = model();
        let pane = m.focused_pane();
        update_app(&mut m, AppMsg::Tab(TabMsg::Add));
        // 名前の入力中に届いても、入力を消さない
        update_app(&mut m, AppMsg::Focused(PaneMsg::OpenNewFile));
        no_trash(&mut m, pane, false);
        assert_eq!(m.active, 1);
        update_app(&mut m, AppMsg::Focused(PaneMsg::ModalCancel));
        assert_eq!((m.active, m.focused_pane()), (0, pane));
        assert!(asks_to_delete_forever(&m, pane));
    }

    #[test]
    fn sources_of_a_finished_move_are_deleted_without_asking() {
        let mut m = model();
        let pane = m.focused_pane();
        let fx = no_trash(&mut m, pane, true);
        assert!(
            matches!(fx.as_slice(), [Effect::DeleteForever { .. }]),
            "{fx:?}"
        );
        assert!(m.panes[pane].overlay.is_none());
    }

    #[test]
    fn conflict_dialog_appears_even_after_switching_tabs() {
        // 宛先の一覧を待つ間にタブを切り替えても、確認は見える所に出る
        let mut m = model();
        let pane = m.focused_pane();
        let fx = drop_on_folder_row(&mut m, TransferOp::Move);
        update_app(&mut m, AppMsg::Tab(TabMsg::Add));
        assert_eq!(m.active, 1);
        answer(&mut m, fx, &["a.txt"]);
        assert_eq!((m.active, m.focused_pane()), (0, pane));
    }

    fn conflict_source(m: &AppModel, pane: PaneId) -> Option<PathBuf> {
        match &m.panes[pane].overlay {
            Some(crate::model::Overlay::Conflict { plan }) => Some(plan.items[0].from.clone()),
            _ => None,
        }
    }

    #[test]
    fn conflict_dialog_waits_until_the_open_dialog_closes() {
        use crate::transfer::ConflictChoice;
        let mut m = model();
        let pane = m.focused_pane();
        let first = drop_on_folder_row(&mut m, TransferOp::Move);
        let second = start_drop_transfer(
            &mut m,
            pane,
            crate::transfer::TransferOp::Copy,
            vec![PathBuf::from(r"D:\b.txt")],
            PathBuf::from(r"C:\root\sub"),
        );
        // 名前の入力中に届いても、入力を消さない
        update_app(&mut m, AppMsg::Focused(PaneMsg::OpenNewFile));
        answer(&mut m, first, &["a.txt"]);
        answer(&mut m, second, &["b.txt"]);
        assert!(matches!(
            m.panes[pane].overlay,
            Some(crate::model::Overlay::Modal { .. })
        ));
        // 閉じたら届いた順に 1 つずつ確認する
        update_app(&mut m, AppMsg::Focused(PaneMsg::ModalCancel));
        assert_eq!(
            conflict_source(&m, pane),
            Some(PathBuf::from(r"C:\root\a.txt"))
        );
        let choose = |m: &mut AppModel, c| update_app(m, AppMsg::Focused(PaneMsg::Conflict(c)));
        assert!(choose(&mut m, ConflictChoice::Cancel).is_empty());
        assert_eq!(conflict_source(&m, pane), Some(PathBuf::from(r"D:\b.txt")));
        assert_eq!(choose(&mut m, ConflictChoice::Overwrite).len(), 1);
        assert!(m.panes[pane].overlay.is_none());
    }

    #[test]
    fn drop_survives_closing_its_pane() {
        // 宛先の一覧を待つ間にタブを閉じても、頼んだ転送は黙って消えない
        for (names, asks) in [(vec!["other.txt"], false), (vec!["a.txt"], true)] {
            let mut m = model();
            let fx = drop_on_folder_row(&mut m, TransferOp::Move);
            update_app(&mut m, AppMsg::Tab(TabMsg::Add));
            update_app(&mut m, AppMsg::Tab(TabMsg::Close(0)));
            let now = m.focused_pane();
            let fx = answer(&mut m, fx, &names);
            assert_eq!(conflict_source(&m, now).is_some(), asks);
            let started = matches!(fx.as_slice(), [Effect::SpawnJob { pane, .. }] if *pane == now);
            assert_eq!(started, !asks, "{fx:?}");
        }
    }

    #[test]
    fn unreadable_drop_dest_stops_the_transfer_with_a_reason() {
        let mut m = model();
        let fx = drop_on_folder_row(&mut m, TransferOp::Move);
        let [Effect::ListDropDest { pane, req }] = fx.as_slice() else {
            panic!("{fx:?}");
        };
        let fx = update_app(
            &mut m,
            AppMsg::Drag(DragMsg::DestListed {
                pane: *pane,
                req: req.clone(),
                names: Err("拒否".into()),
            }),
        );
        assert!(fx.is_empty(), "中身が分からないまま始めた: {fx:?}");
        let status = m.panes[m.focused_pane()].status_msg.as_deref();
        assert_eq!(status, Some("ドロップ先を確認できません: 拒否"));
    }

    #[test]
    fn external_right_drop_menu_executes_copy_and_move() {
        // 再現: エクスプローラからの右ボタンドロップ → チューザー → 転送実行
        let mut m = AppModel::new(std::path::PathBuf::from(r"C:\dest"));
        follow_location(&mut m); // 起動後と同じく追従済み
        let pane = m.focused_pane();
        let fx = update_app(
            &mut m,
            AppMsg::Drag(DragMsg::External {
                pane,
                paths: vec![std::path::PathBuf::from(r"E:\src.txt")],
                effect: 1,
                right_button: true,
                at: (10.0, 10.0),
                commands: vec![],
            }),
        );
        assert!(fx.is_empty(), "右ドロップはメニュー表示のみのはず: {fx:?}");
        let Some(crate::model::Overlay::DropMenu { items, .. }) = &m.panes[pane].overlay else {
            panic!("DropMenu が開いていない: {:?}", m.panes[pane].overlay);
        };
        assert_eq!(items[0].label, "ここにコピー");
        assert_eq!(items[1].label, "ここに移動");
        // 「ここにコピー」をクリック → SpawnJob(Copy)
        let fx = update_app(&mut m, AppMsg::Pane(pane, PaneMsg::MenuClicked(vec![0])));
        assert!(
            fx.iter().any(|e| matches!(
                e,
                Effect::SpawnJob {
                    op: TransferOp::Copy,
                    ..
                }
            )),
            "コピーの SpawnJob が出ない: {fx:?}"
        );
        assert!(m.panes[pane].overlay.is_none(), "メニューが閉じていない");
        // 「ここに移動」も同様
        let _ = update_app(
            &mut m,
            AppMsg::Drag(DragMsg::External {
                pane,
                paths: vec![std::path::PathBuf::from(r"E:\src.txt")],
                effect: 1,
                right_button: true,
                at: (10.0, 10.0),
                commands: vec![],
            }),
        );
        let fx = update_app(&mut m, AppMsg::Pane(pane, PaneMsg::MenuClicked(vec![1])));
        assert!(
            fx.iter().any(|e| matches!(
                e,
                Effect::SpawnJob {
                    op: TransferOp::Move,
                    ..
                }
            )),
            "移動の SpawnJob が出ない: {fx:?}"
        );
    }
}
