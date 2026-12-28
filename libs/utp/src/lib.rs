//! uTP (BEP 29): a state machine without I/O and a thin layer over tokio.
//!
//! Made for downloading: what arrives is acknowledged in batches, a connection has no timer of
//! its own, and its memory is bounded whatever the peer sends.

mod congestion;
#[doc(hidden)]
pub mod connection;
#[doc(hidden)]
pub mod packet;

/// Time since an epoch of the caller's own.
#[doc(hidden)]
pub type Micros = u64;
