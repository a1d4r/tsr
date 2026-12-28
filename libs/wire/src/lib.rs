//! Parsers and writers of wire formats. They take and fill byte slices and do no I/O; what they
//! are given is hostile, so every length and offset is checked before it is used.
