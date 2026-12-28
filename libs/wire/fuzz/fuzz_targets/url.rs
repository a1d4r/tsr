//! A URL written from what was read is the same URL, and no redirect makes one that is not.

#![no_main]

use libfuzzer_sys::fuzz_target;
use tsr_wire::url::Url;

fuzz_target!(|input: (&str, &str)| {
    let (text, location) = input;
    let Ok(url) = Url::parse(text) else {
        return;
    };
    assert_eq!(Url::parse(&url.to_string()).as_ref(), Ok(&url));
    if let Ok(next) = Url::parse(&url.join(location)) {
        assert_eq!(Url::parse(&next.to_string()), Ok(next));
    }
});
