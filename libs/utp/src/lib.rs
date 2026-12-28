//! uTP (BEP 29): a state machine without I/O and a thin layer over tokio.
//!
//! Made for downloading: what arrives is acknowledged in batches, a connection has no timer of
//! its own, and its memory is bounded whatever the peer sends.

#[doc(hidden)]
pub mod packet;
