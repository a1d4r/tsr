//! Who may ask for what: passwords, and the names a request may call this server by.

use std::net::IpAddr;

use tsr_wire::authority;
use tsr_wire::head::Request;

/// Names that only a local network gives out, so no stranger can point one at this machine.
const LOCAL_NAMES: [&str; 3] = [".local", ".lan", ".home.arpa"];

/// The accounts, as the `Authorization` header of each. None: no password is asked for.
#[derive(Debug, Default)]
pub struct Accounts(Vec<String>);

impl Accounts {
    /// Reads `USER:PASSWORD`, one on a line.
    pub fn parse(text: &str) -> Result<Accounts, String> {
        let lines = text
            .lines()
            .map(str::trim_end)
            .filter(|line| !line.is_empty());
        let account = |line: &str| match line.split_once(':') {
            Some((_, "")) => Err("an account has no password".to_string()),
            Some(_) => Ok(base64(line.as_bytes())),
            // The line may be a password: it is not shown.
            None => Err("an account is not USER:PASSWORD".to_string()),
        };
        let accounts = lines.map(account).collect::<Result<Vec<_>, _>>()?;
        match accounts.is_empty() {
            true => Err("no account, USER:PASSWORD, is given".to_string()),
            false => Ok(Accounts(accounts)),
        }
    }

    /// Whether a password is needed at all.
    pub fn required(&self) -> bool {
        !self.0.is_empty()
    }

    /// Whether the request may do everything.
    pub fn admit(&self, request: &Request) -> bool {
        if !self.required() {
            return true;
        }
        let given = request.header("authorization").and_then(|value| {
            let (scheme, token) = value.split_once(|&byte| byte == b' ')?;
            scheme
                .eq_ignore_ascii_case(b"basic")
                .then(|| token.trim_ascii())
        });
        // Every byte is looked at, so the time taken does not tell how many were right.
        let same = |account: &String, given: &[u8]| {
            let pairs = account.bytes().zip(given);
            account.len() == given.len() && pairs.fold(0, |all, (a, b)| all | (a ^ b)) == 0
        };
        given.is_some_and(|given| {
            let right = self.0.iter().filter(|account| same(account, given));
            right.count() > 0
        })
    }
}

/// Whether the name in `Host` can be ours. A page of a stranger reaches us under a name of its
/// own once its DNS server gives our address for it, and may then read what we answer. With
/// passwords that is harmless: the browser has none for that name. `hosts` are names the owner
/// says are ours.
pub fn is_ours(request: &Request, hosts: &[String]) -> bool {
    let Some(host) = request.header("host") else {
        return true;
    };
    let host = std::str::from_utf8(host).ok();
    let Some((name, _)) = host.and_then(|host| authority::split(host).ok()) else {
        return false;
    };
    let name = name.trim_end_matches('.').to_ascii_lowercase();
    name.parse::<IpAddr>().is_ok()
        || !name.contains(['.', ':'])
        || LOCAL_NAMES.iter().any(|local| name.ends_with(local))
        || hosts
            .iter()
            .any(|host| host.trim_end_matches('.').eq_ignore_ascii_case(&name))
}

/// Whether a page of another site asks. Our own says `X-TSR`, as behind a proxy its name may be
/// another. A stranger's cannot: the browser would ask for leave first, and `X-TSR` is not among
/// the headers allowed.
pub fn is_foreign(request: &Request) -> bool {
    if request.header("x-tsr").is_some() {
        return false;
    }
    let Some(origin) = request.header("origin") else {
        return false;
    };
    let origin = std::str::from_utf8(origin).unwrap_or_default();
    let host = origin.split_once("://").map(|(_, host)| host.as_bytes());
    let ours = ["host", "x-forwarded-host"].into_iter();
    let mut ours = ours.filter_map(|name| request.header(name));
    host.is_none_or(|host| !ours.any(|ours| ours.eq_ignore_ascii_case(host)))
}

pub fn base64(input: &[u8]) -> String {
    const DIGITS: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in input.chunks(3) {
        let byte = |at: usize| u32::from(chunk.get(at).copied().unwrap_or(0));
        let bits = byte(0) << 16 | byte(1) << 8 | byte(2);
        for digit in 0..4 {
            match digit <= chunk.len() {
                true => out.push(char::from(DIGITS[(bits >> (18 - 6 * digit) & 63) as usize])),
                false => out.push('='),
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(header: &str) -> Request {
        let head = format!("GET / HTTP/1.1\r\n{header}\r\n\r\n");
        Request::parse(head.as_bytes(), &mut 0).unwrap().unwrap().0
    }

    #[test]
    fn only_right_passwords_open() {
        let accounts = Accounts::parse("me:se:cret\n\nпапа:x\r\n").unwrap();
        for (header, expected) in [
            ("Authorization: Basic bWU6c2U6Y3JldA==", true),
            ("authorization: basic  bWU6c2U6Y3JldA==", true),
            ("Authorization: Basic 0L/QsNC/0LA6eA==", true),
            ("Authorization: Basic bWU6c2U6Y3JldB==", false),
            ("Authorization: Basic bWU6c2U6Y3JldA", false),
            ("Authorization: Basic ", false),
            ("Authorization: Bearer bWU6c2U6Y3JldA==", false),
            ("Authorization: bWU6c2U6Y3JldA==", false),
            ("Host: a", false),
        ] {
            assert_eq!(accounts.admit(&request(header)), expected, "{header}");
        }
        assert!(Accounts::default().admit(&request("Host: a")));
        assert!(Accounts::parse("me").is_err());
        assert!(Accounts::parse("\n").is_err());
    }

    /// `--auth "$NAME:$PASSWORD"` with nothing in the variables would open the server to all.
    #[test]
    fn an_account_without_a_password_is_refused() {
        for account in [":", "me:", "me: ", "me:x\nyou:"] {
            assert!(Accounts::parse(account).is_err(), "{account}");
        }
    }

    #[test]
    fn names_a_stranger_can_own_are_not_ours() {
        for (host, expected) in [
            ("127.0.0.1:8090", true),
            ("192.168.1.5", true),
            ("[::1]:8090", true),
            ("[fd00::5]", true),
            ("localhost:8090", true),
            ("NAS", true),
            ("nas.local.", true),
            ("nas.lan:80", true),
            ("evil.example:8090", false),
            ("127.0.0.1.evil.example", false),
            ("local", true),
            ("evil.example.localx", false),
            ("a:b:c", false),
        ] {
            let request = request(&format!("Host: {host}"));
            assert_eq!(is_ours(&request, &[]), expected, "{host}");
        }
        assert!(is_ours(&request("A: b"), &[]));
        let hosts = ["TV.example".to_string()];
        for (host, expected) in [("tv.example.:80", true), ("a.tv.example", false)] {
            let request = request(&format!("Host: {host}"));
            assert_eq!(is_ours(&request, &hosts), expected, "{host}");
        }
    }
}
