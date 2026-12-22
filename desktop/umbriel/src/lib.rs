//! Umbriel stock observation and explicit native control boundaries.
#![forbid(unsafe_code)]

pub mod edge;
pub mod geometry;
pub mod layout;
mod reducer;
mod source;
pub mod stock;
pub mod winstate_stock;
pub use reducer::{ReduceError, Reducer};
pub use source::{Options, Source, WindowsRefresh, subscribe, subscribe_layout};
pub use umbriel_client::{Discovery, Endpoint, Reconnect, SubscriptionOptions};
pub use winstate_stock::{attach_stock as attach_winstate_stock, subscribe_stock as subscribe_winstate_stock};
