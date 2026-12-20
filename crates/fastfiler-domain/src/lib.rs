//! FastFiler のドメインロジック (GUI 非依存)。
//!
//! 公開モジュール:
//!  - `error` / `events`: 共通エラー型と event sink 抽象
//!  - `fs` / `file_ops` / `file_jobs` / `watcher`: ファイルシステム操作
//!  - `trash`: ごみ箱への削除と復元
//!  - `name_order`: 名前の並び順 (エクスプローラーと同じ自然順)
//!  - `query`: 検索の言葉 / `ledger`: FileDaicho の台帳を読む / `search`: フォルダの下の検索
//!  - `shell` / `shell_assoc` / `win_clipboard` / `virtual_files` / `icons`: Windows シェル統合
//!  - `templates` / `user_commands`: 新規ファイルテンプレートとユーザーコマンド
//!  - `undo`: in-memory Undo スタック (ADR 0006/0008)
//!  - `ascii_tree`: 選択フォルダの構造を ASCII (ボックス罫線) 文字列化
//!
//! 不採用モジュール (削除済):
//!  - プラグイン機構: ADR 0003
//!  - 内蔵ターミナル: ADR 0004
//!  - サムネイル / プレビュー: ADR 0005

pub mod ascii_tree;
mod copy_tree;
pub mod error;
pub mod events;
pub mod file_jobs;
pub mod file_ops;
pub mod fs;
#[cfg(windows)]
pub mod hdrop;
pub mod icons;
pub mod ledger;
pub mod name_order;
pub mod ole_dnd;
pub mod path_util;
pub mod query;
pub mod search;
pub mod shell;
pub mod shell_assoc;
pub mod templates;
pub mod trash;
pub mod undo;
pub mod user_commands;
pub mod virtual_files;
mod volume;
pub mod watcher;
pub mod win_clipboard;
#[cfg(windows)]
pub mod win_com;
#[cfg(windows)]
pub mod wstr;
