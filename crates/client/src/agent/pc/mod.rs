//! Agent threads on the user's PCs. `store.rs` holds what the page knows and every request; the
//! other files only show it.

mod ask;
mod automations;
mod composer;
mod entries;
mod export;
mod files;
mod find;
mod preview;
mod project;
pub mod push;
mod repository;
mod review;
mod runners;
mod side;
mod store;
mod thread;

pub use automations::AutomationsPage;
pub use composer::{AgentCommand, Habits};
pub use export::markdown;
pub use files::FileMedia;
pub use preview::PcPreview;
pub use project::{PcFolder, PcFolderPicker, source};
pub use repository::{PcRepository, RepositoryPicker};
pub use review::{PcReview, WorkTree};
pub use runners::{AddPc, PairSheet, PasswordSheet, PcSettings};
pub use side::SideChats;
pub use store::{Failure, Heard, Pcs};
pub use thread::{PcDetails, PcDraft, PcThread};
