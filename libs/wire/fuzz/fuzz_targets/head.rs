//! A head that comes in pieces reads as one that comes at once, and takes no more than it says.

#![no_main]

use std::fmt::Debug;

use libfuzzer_sys::fuzz_target;
use tsr_wire::head::{Error, Request, Response};

type Read<T> = Result<Option<(T, usize)>, Error>;

fn check<T: Debug + PartialEq>(data: &[u8], parse: fn(&[u8], &mut usize) -> Read<T>) {
    let whole = parse(data, &mut 0);
    let mut seen = 0;
    let pieces = (0..=data.len()).find_map(|end| parse(&data[..end], &mut seen).transpose());
    assert_eq!(pieces.transpose(), whole);
    if let Ok(Some((head, used))) = whole {
        assert_eq!(parse(&data[..used], &mut 0), Ok(Some((head, used))));
    }
}

fuzz_target!(|data: &[u8]| {
    check(data, Request::parse);
    check(data, Response::parse);
    if let Ok(Some((request, _))) = Request::parse(data, &mut 0) {
        request.keep_alive();
        assert!(request.target.bytes().all(|byte| byte.is_ascii_graphic()));
    }
});
