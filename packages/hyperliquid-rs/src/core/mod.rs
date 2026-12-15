//! HyperCore live read engine: `CoreBook`, `CoreReader`, `EventRace`, `GossipPriorityMonitor`,
//! `FreshInfoTransport`, `SpeculativeBooks`, `NodeBookFeed`, `HyperCoreNodeTransport`,
//! and `RegionalBookRelay`.
//!
//! Mirrors `packages/hyperliquid/src/core/` with 100% feature parity.

pub mod book;
pub mod metrics;
pub mod node;
pub mod reader;
pub mod relay;
pub mod routing;
pub mod speculative;

pub use book::{
    apply_l2_diff, format_units, project, snapshot, units, CoreBook, CoreLevel, PendingLevel,
};
pub use metrics::{
    EventRace, EventRaceStats, GossipPriorityMonitor, GossipPriorityStats, GossipPriorityWindow,
    SampleSummary, Samples,
};
pub use node::{
    HyperCoreNodeOptions, HyperCoreNodeTransport, NodeBookCallback, NodeBookFeed, NodeBookFrame,
    NODE_SUPPORTED_INFO_TYPES,
};
pub use reader::{
    BookReadOptions, BookValue, CoreReader, CoreReaderOptions, CoreSource, CoreValue,
    OnBookCallback, OnErrorCallback, StartupMode,
};
pub use relay::{
    decode_regional_stream, decode_relay_frame, encode_relay_frame, RegionalBookRelay,
    RegionalBookStream, RelayStream, RELAY_CONTENT_TYPE,
};
pub use routing::{FreshInfoOptions, FreshInfoRouteStats, FreshInfoTransport, ReadProvider};
pub use speculative::{ConfirmedBookFn, SpeculativeBookView, SpeculativeBooks, SpeculativeStats};
