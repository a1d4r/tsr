//! Parsers and writers of wire formats. They take and fill byte slices and do no I/O; what they
//! are given is hostile, so every length and offset is checked before it is used.

pub mod authority;
pub mod bencode;
pub mod chunked;
pub mod extension;
pub mod head;
pub mod json;
pub mod peer;
pub mod range;
pub mod torrent;
pub mod url;
