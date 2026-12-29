//! The texts of elements can be read, and what is escaped comes back as it was.

#![no_main]

use libfuzzer_sys::fuzz_target;
use tsr_wire::xml::{elements, escape, text};

fuzz_target!(|xml: &str| {
    for part in elements(xml, "a") {
        assert!(!part.contains("</a>"));
        let _ = text(part, "b");
    }
    assert_eq!(text(&format!("<a>{}</a>", escape(xml)), "a").as_deref(), Some(xml));
});
