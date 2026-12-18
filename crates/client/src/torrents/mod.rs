//! Dar Torrents client: shared API/WebSocket models, pure-Rust DFS file tree index,
//! typed REST/WebSocket transport, virtualized file explorer, workspace, inspector,
//! pre-download `.torrent`/magnet picker, and settings sheet.

pub mod add;
pub mod api;
pub mod file_tree;
pub mod inspector;
pub mod list;
pub mod model;
pub mod settings;
pub mod sidebar;
pub mod tree_index;
pub mod workspace;

pub use workspace::TorrentsWorkspace;
