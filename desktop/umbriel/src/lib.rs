//! Umbriel stock observation and explicit native control boundaries.
#![forbid(unsafe_code)]

pub mod diff;
pub mod edge;
pub mod geometry;
pub mod layout;
mod reducer;
mod source;
pub mod stock;
pub mod winstate_stock;
pub use reducer::{ReduceError, Reducer};
pub use source::{
    IntakeTap, IntakeTapEvent, Options, PrimaryIntakeOutcome, Source, WindowsRefresh, subscribe,
    subscribe_layout, subscribe_with_tap,
};
pub use umbriel_client::{Discovery, Endpoint, Reconnect, SubscriptionOptions};
#[doc(hidden)]
pub use winstate_stock::{
    AttachCommitOutcome, AttachTap, AttachTapEvent, WinstateStockTaps,
    attach_stock_with_tap as attach_winstate_stock_with_tap,
    subscribe_stock_with_tap as subscribe_winstate_stock_with_tap,
};
pub use winstate_stock::{
    WinstateStockReducer, attach_stock as attach_winstate_stock,
    subscribe_stock as subscribe_winstate_stock,
};
