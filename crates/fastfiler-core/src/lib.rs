//! FastFiler のフレームワーク非依存コア。
//!
//! 設計原則 (doc/ARCHITECTURE.md §2):
//! - 状態 (`PaneState` / 将来の `AppModel`) と純ロジック (`update`) はここに置き、
//!   GUI フレームワークの型を一切参照しない。domain (OS 操作) にも依存しない。
//! - `update` は I/O をしない。副作用は `Effect` として返し、GUI 層が実行する。
//! - ここに置いたものには単体テストを書く。

pub mod app_model;
pub mod bsp;
pub mod domain_event;
pub mod effect;
pub mod format;
pub mod menu;
pub mod model;
pub mod msg;
pub mod persist;
pub mod saved_searches;
pub mod scrollbar;
pub mod search_window;
pub mod selection;
pub mod session;
pub mod transfer;
pub mod tree;
pub mod update;
pub mod update_app;

pub use app_model::{AppModel, TabState};
pub use bsp::{PaneNode, SplitDir};
pub use domain_event::DomainEvent;
pub use effect::Effect;
pub use model::{Column, Details, Entry, Overlay, PaneId, PaneState, SortState};
pub use msg::PaneMsg;
pub use selection::NavKey;
pub use update_app::{AppMsg, TabMsg};
