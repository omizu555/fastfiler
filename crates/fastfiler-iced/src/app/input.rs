//! キーの割り当てと、入力欄のフォーカス。

use std::time::Instant;

use fastfiler_core::model::ModalKind;
use fastfiler_core::update_app::{update_app, AppMsg, TabMsg};
use fastfiler_core::{NavKey, Overlay, PaneId, PaneMsg};
use iced::keyboard::{self, key::Named, Key};
use iced::widget::text_editor;
use iced::Task;

use super::{App, Msg};

/// モーダル入力欄のウィジェット Id (開いたときのフォーカス/選択操作の宛先)。
pub(super) fn modal_input_id() -> iced::advanced::widget::Id {
    iced::advanced::widget::Id::new("modal-input")
}

pub(super) fn path_input_id() -> iced::advanced::widget::Id {
    iced::advanced::widget::Id::new("path-input")
}

pub(super) fn search_input_id() -> iced::advanced::widget::Id {
    iced::advanced::widget::Id::new("search-input")
}

/// フォーカス対象の入力オーバーレイの種別 (apply の「新たに開いたか」判定用)。
/// メニューや衝突ダイアログはフォーカス操作の対象外なので None。
pub(super) fn overlay_input_kind(
    p: &fastfiler_core::model::PaneState,
) -> Option<std::mem::Discriminant<Overlay>> {
    p.overlay
        .as_ref()
        .filter(|o| matches!(o, Overlay::PathEdit { .. } | Overlay::Modal { .. }))
        .map(std::mem::discriminant)
}

/// 割り当てを変えられないキー (変えられるものは hotkeys.rs)。
pub(super) fn key_to_msg(key: &Key, m: keyboard::Modifiers) -> Option<Msg> {
    use crate::hotkeys::{self, HotAction};
    let shift = m.shift();
    let pane = |p: PaneMsg| Some(Msg::Core(AppMsg::Focused(p)));
    let tab = |t: TabMsg| Some(Msg::Core(AppMsg::Tab(t)));
    // コマンド系はカスタマイズ可能 (iced_hotkeys.json — F-1104)
    if let Some(action) = hotkeys::action_for(&key.as_ref(), m) {
        return match action {
            HotAction::Open => pane(PaneMsg::ActivateCursor),
            HotAction::Parent => pane(PaneMsg::GoParent),
            HotAction::Delete => pane(PaneMsg::RequestDelete),
            HotAction::Rename => pane(PaneMsg::OpenRename),
            HotAction::NewFolder => pane(PaneMsg::OpenNewFolder),
            HotAction::NewFile => pane(PaneMsg::OpenNewFile),
            HotAction::Refresh => pane(PaneMsg::Reload),
            HotAction::Search => pane(PaneMsg::OpenSearch),
            HotAction::Undo => Some(Msg::PerformUndo),
            HotAction::Copy => pane(PaneMsg::RequestCopy),
            HotAction::Cut => pane(PaneMsg::RequestCut),
            HotAction::Paste => pane(PaneMsg::RequestPaste),
            HotAction::SelectAll => pane(PaneMsg::SelectAll),
            HotAction::Back => pane(PaneMsg::GoBack),
            HotAction::Forward => pane(PaneMsg::GoForward),
            HotAction::NextPane => tab(TabMsg::CycleFocus),
            HotAction::NextTab => tab(TabMsg::Next),
            HotAction::PrevTab => tab(TabMsg::Prev),
            HotAction::SearchWindow => Some(Msg::OpenSearchWindow),
        };
    }
    // 移動系と Esc は固定 (GPUI 版と同じ — Shift は範囲選択拡張)
    match key.as_ref() {
        Key::Named(Named::ArrowUp) => pane(PaneMsg::Nav(NavKey::Up, shift)),
        Key::Named(Named::ArrowDown) => pane(PaneMsg::Nav(NavKey::Down, shift)),
        Key::Named(Named::PageUp) => pane(PaneMsg::Nav(NavKey::PageUp, shift)),
        Key::Named(Named::PageDown) => pane(PaneMsg::Nav(NavKey::PageDown, shift)),
        Key::Named(Named::Home) => pane(PaneMsg::Nav(NavKey::Home, shift)),
        Key::Named(Named::End) => pane(PaneMsg::Nav(NavKey::End, shift)),
        Key::Named(Named::Escape) => pane(PaneMsg::ClearSelection),
        _ => None,
    }
}

/// 割り当ての無い文字キー → 一覧の文字キージャンプ。
pub(super) fn type_ahead_msg(text: Option<&str>, m: keyboard::Modifiers) -> Option<Msg> {
    static START: std::sync::LazyLock<Instant> = std::sync::LazyLock::new(Instant::now);
    let text = text.filter(|t| !t.is_empty() && !t.contains(char::is_control))?;
    if m.control() || m.alt() || m.logo() {
        return None;
    }
    Some(Msg::Core(AppMsg::Focused(PaneMsg::TypeAhead {
        text: text.to_owned(),
        at_ms: START.elapsed().as_millis() as u64,
    })))
}

/// 複数行モーダルエディタ (is_multiline) のキー割当: Esc=キャンセル /
/// Ctrl+Enter=確定 (全文同期を挟む ModalEditorCommit)。
/// text_editor の既定は Esc を Unfocus で capture するため、そのままでは
/// keyboard::listen のフォールバック (Esc=ClearSelection) に届かない。
/// Enter は既定のまま改行 (1 行 1 項目の列挙用)。
pub(super) fn modal_editor_key_binding(
    kp: text_editor::KeyPress,
) -> Option<text_editor::Binding<Msg>> {
    use text_editor::{Binding, Status};
    if matches!(kp.status, Status::Focused { .. }) {
        if matches!(kp.key.as_ref(), Key::Named(Named::Escape)) {
            return Some(Binding::Custom(Msg::Core(AppMsg::Focused(
                PaneMsg::ModalCancel,
            ))));
        }
        if matches!(kp.key.as_ref(), Key::Named(Named::Enter)) && kp.modifiers.command() {
            return Some(Binding::Custom(Msg::ModalEditorCommit));
        }
    }
    Binding::from_key_press(kp)
}

impl App {
    /// ペインの複数行モーダル (ModalKind::is_multiline) の value への参照。
    fn multiline_modal_value(&self, pane: PaneId) -> Option<&str> {
        self.model.panes.get(pane).and_then(|p| match &p.overlay {
            Some(Overlay::Modal { kind, value }) if kind.is_multiline() => Some(value.as_str()),
            _ => None,
        })
    }

    /// 複数行モーダルの text_editor::Content を overlay 状態へ追従させる
    /// (開いたら core の value から生成、閉じた/持ち主が変わったら破棄)。
    /// 編集中の全文は Content だけが持つため、破棄・付け替えの前に持ち主
    /// ペインの value へ書き戻す — タブ切替や OLE ドロップのように
    /// 「モーダルを破棄せずフォーカスだけ動かす」経路で Content が落ちても、
    /// 戻ってきたときに入力を復元できる。持ち主が変わったら必ず作り直す
    /// (使い回すと別ペインの内容を表示して確定値と食い違う)。
    pub(super) fn sync_modal_editor(&mut self) {
        let focused = self.model.focused_pane();
        let open = self.multiline_modal_value(focused).is_some();
        // 現スロットがフォーカスペインの開いているモーダルのものならそのまま
        // (編集中の再生成はカーソル/IME 状態を壊す)
        if open && matches!(&self.modal_editor, Some((owner, _)) if *owner == focused) {
            return;
        }
        // 破棄/付け替えの前に、持ち主のモーダルがまだ生きていれば全文を書き戻す
        if let Some((owner, content)) = self.modal_editor.take() {
            if self.multiline_modal_value(owner).is_some() {
                let value = content.text();
                let fx = update_app(
                    &mut self.model,
                    AppMsg::Pane(owner, PaneMsg::ModalInput(value)),
                );
                // apply を経由しない直接 update_app は「ModalInput は Effect を
                // 返さない」前提に依存する — 変わったらここを apply 経由へ
                debug_assert!(fx.is_empty(), "ModalInput が Effect を返すようになった");
            }
        }
        if open {
            if let Some(v) = self.multiline_modal_value(focused) {
                self.modal_editor = Some((focused, text_editor::Content::with_text(v)));
            }
        }
    }

    pub(super) fn overlay_focus_task(&self) -> Task<Msg> {
        use iced::widget::operation;
        let id = self.model.focused_pane();
        let Some(p) = self.model.panes.get(id) else {
            return Task::none();
        };
        match &p.overlay {
            Some(Overlay::PathEdit { .. }) => operation::focus(path_input_id()),
            Some(Overlay::Modal { kind, value }) => {
                let focus = operation::focus(modal_input_id());
                let select: Task<Msg> = match kind {
                    ModalKind::Rename { .. } => {
                        // F2 は拡張子手前まで選択された状態で開く (USAGE.md §2)
                        let stem_chars = fastfiler_core::transfer::split_name(value)
                            .0
                            .chars()
                            .count();
                        operation::select_range(modal_input_id(), 0, stem_chars)
                    }
                    _ => Task::none(),
                };
                Task::batch([focus, select])
            }
            _ => Task::none(),
        }
    }
}
