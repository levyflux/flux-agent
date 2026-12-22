//! flux-agent's own tool layer.
//!
//! Upstream tools stay untouched and are used as backends, so upstream
//! security fixes keep merging cleanly.
//!
//! - [`page`]: the [`PageSource`] trait and the outcome types every source shares.
//! - [`sources`]: page sources backed by the `web_fetch` and `browser` tools.
//! - [`reader`]: [`WebReader`], which picks the source and decides when to stop.
//! - [`web_read`]: the one web reading tool the model sees.
//! - [`toolset`]: named sets of tools an agent may be given.

pub mod page;
pub mod reader;
pub mod sources;
pub mod toolset;
pub mod web_read;

pub use page::{Page, PageSource, ReadError, SourceKind};
pub use reader::{Render, WebReader};
pub use sources::{BrowserSource, HttpSource};
pub use web_read::WebReadTool;
