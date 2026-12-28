//! What is accepted has one spelling: written again from its values it is the same bytes.

#![no_main]

use libfuzzer_sys::fuzz_target;
use tsr_wire::bencode::{Value, parse, parse_prefix, put_bytes, put_int};

fn write(out: &mut Vec<u8>, value: Value<'_>) {
    match value {
        Value::Int(value) => put_int(out, value),
        Value::Bytes(bytes) => put_bytes(out, bytes),
        Value::List(list) => {
            out.push(b'l');
            list.iter().for_each(|item| write(out, item));
            out.push(b'e');
        }
        Value::Dict(dict) => {
            let start = out.len();
            out.push(b'd');
            for (key, value) in dict.iter() {
                put_bytes(out, key);
                write(out, value);
            }
            out.push(b'e');
            assert_eq!(&out[start..], dict.raw());
        }
    }
}

fuzz_target!(|data: &[u8]| {
    let Ok((value, rest)) = parse_prefix(data) else {
        return;
    };
    let read = &data[..data.len() - rest.len()];
    let mut out = Vec::new();
    write(&mut out, value);
    assert_eq!(out, read);
    assert_eq!(parse(read), Ok(value));
});
