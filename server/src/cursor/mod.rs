//! Exposes the Cursor protocol adapter and its conversation runtime.

pub mod checkpoint;
pub mod compile;
pub mod conversation;
pub mod inference;
pub(crate) mod model_selection;
pub mod prompting;
pub mod protocol;
mod replay;
pub mod services;
pub mod tools;
pub mod transport;
pub(crate) mod variant;

pub use conversation::TransportCommand;
pub use transport::{TransportHandle, TransportParent, TransportRegistry, TransportRoute};
