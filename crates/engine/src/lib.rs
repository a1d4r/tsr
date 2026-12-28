//! Everything about torrents that is not a wire format: peers, trackers, DHT, the scheduler and
//! the piece cache. It hands out byte ranges of files and knows nothing of the HTTP server.

pub mod dht;
pub mod http1;
