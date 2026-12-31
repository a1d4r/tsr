//! uTP (BEP 29): a state machine without I/O and a thin layer over tokio.
//!
//! Made for downloading: what arrives is acknowledged in batches, a connection has no timer of
//! its own, and its memory is bounded whatever the peer sends.

mod batch;
mod congestion;
#[doc(hidden)]
pub mod connection;
mod endpoint;
#[doc(hidden)]
pub mod packet;

pub use connection::Stats;
pub use endpoint::{Datagram, Endpoint, Stream};

/// Time since an epoch of the caller's own.
#[doc(hidden)]
pub type Micros = u64;
