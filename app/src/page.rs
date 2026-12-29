//! The web interface: one page that has its scripts and styles in it.

use std::io;

use rustls::crypto::ring::cipher_suite::TLS13_AES_128_GCM_SHA256;
use tsr_wire::head::Request;

use crate::access::base64;
use crate::server::{Connection, Head};

const PAGE: &str = include_str!("../ui/dist/index.html");

pub struct Page {
    text: &'static str,
    tag: String,
    policy: String,
}

impl Page {
    pub fn new() -> Page {
        Page {
            text: PAGE,
            tag: format!("\"{}\"", sha256(PAGE)),
            policy: policy(PAGE),
        }
    }

    pub async fn answer(&self, to: &mut Connection, request: &Request) -> io::Result<()> {
        let common = |status| {
            Head::new(status)
                .header("ETag", self.tag.as_str())
                .header("Cache-Control", "no-cache")
                .header("Content-Security-Policy", self.policy.as_str())
                .header("X-Frame-Options", "DENY")
                .header("X-Content-Type-Options", "nosniff")
                .header("Referrer-Policy", "no-referrer")
        };
        let known = request.header("if-none-match").unwrap_or_default();
        // A proxy that compresses the page makes the tag a weak one.
        if known.strip_prefix(b"W/").unwrap_or(known) == self.tag.as_bytes() {
            return to.respond_head(&common(304)).await;
        }
        let head = common(200).header("Content-Type", "text/html; charset=utf-8");
        to.respond(head, self.text.as_bytes()).await
    }
}

/// Lets the page run the scripts in it and none that got in later, and talk to this server only.
/// Posters are from anywhere.
fn policy(page: &str) -> String {
    let mut scripts = String::new();
    let mut rest = page;
    while let Some((_, script)) = rest.split_once("<script")
        && let Some((_, script)) = script.split_once('>')
        && let Some((script, after)) = script.split_once("</script>")
    {
        // The browser takes the hash after it has done so.
        let script = script.replace("\r\n", "\n");
        scripts.push_str(&format!(" 'sha256-{}'", sha256(&script)));
        rest = after;
    }
    let scripts = if scripts.is_empty() {
        " 'none'"
    } else {
        &scripts
    };
    format!(
        "default-src 'none'; script-src{scripts}; style-src 'unsafe-inline'; \
         img-src 'self' http: https: data:; media-src 'self'; connect-src 'self'; \
         base-uri 'none'; form-action 'none'; frame-ancestors 'none'"
    )
}

fn sha256(text: &str) -> String {
    let rustls::SupportedCipherSuite::Tls13(suite) = TLS13_AES_128_GCM_SHA256 else {
        unreachable!("it is a suite of TLS 1.3");
    };
    base64(suite.common.hash_provider.hash(text.as_bytes()).as_ref())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_scripts_of_the_page_may_run() {
        let page =
            "<script type=\"module\">alert(1)</script><p><script>let a = '<script>';\r\n</script>";
        let policy = policy(page);
        // Of `printf 'alert(1)' | openssl dgst -sha256 -binary | base64`.
        let first = "'sha256-bhHHL3z2vDgxUt0W3dWQOrprscmda2Y5pLsLg4GF+pI='";
        assert!(
            policy.contains(&format!("script-src {first} 'sha256-")),
            "{policy}"
        );
        assert_eq!(policy.matches("'sha256-").count(), 2);
    }
}
