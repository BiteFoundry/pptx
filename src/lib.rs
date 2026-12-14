//! Edit presentations in memory and retain a history of changed package parts.
//!
//! ```
//! use bitefoundry_pptx::PptxEdit;
//! use pptx_cli::session::DeckSession;
//!
//! let mut session = DeckSession::blank()?;
//! let id = session.deck().slides()[0].slide_id;
//! let edit = PptxEdit::SetSlideHidden { slide_id: id, hidden: true };
//! session.apply_edits(&[edit], &Default::default())?;
//! assert!(session.deck().slides()[0].hidden);
//! session.undo()?;
//! assert!(!session.deck().slides()[0].hidden);
//! # Ok::<(), pptx_cli::ops::OpsError>(())
//! ```

pub mod api;
pub mod audit;
pub mod cli;
pub mod export;
pub mod index;
pub mod mcp;
pub mod ops;
pub mod render;
pub mod serve;
pub mod session;
pub mod studio;
