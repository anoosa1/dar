//! Chat: WhatsApp and Discord accounts, chats, servers, channels, voice calls,
//! formatting, media lightbox, voice notes, inspector, onboarding, and settings.

pub mod conversation;
pub mod group;
pub mod inspector;
pub mod marked;
pub mod model;
pub mod onboarding;
pub mod panes;
pub mod places;
pub mod presence;
pub mod settings;
pub mod sidebar;
pub mod thread_list;
pub mod voice;
pub mod workspace;

pub use model::*;
pub use presence::{Face, Presence};
pub use workspace::ChatWorkspace;
