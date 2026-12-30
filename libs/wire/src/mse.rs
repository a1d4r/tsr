//! Message stream encryption: the obfuscated handshake and RC4.
//!
//! It hides the protocol from simple filters and keeps no secrets, so nothing here takes care to
//! run in constant time.
//!
//! On the side that connects [`begin`] gives the first bytes to send, [`Begun::answer`] takes the
//! peer's key and gives the next, and [`Offered::finish`] reads what the peer chose. On the other
//! side [`accept`] takes the peer's key and gives ours, and [`Accepting::finish`] chooses.

use sha1::{Digest, Sha1};

use crate::peer;

/// The length of a public key.
pub const KEY: usize = 96;
/// The longest padding.
pub const MAX_PAD: usize = 512;
/// The most bytes that come between the peer's key and its stream.
pub const MAX_CHOICE: usize = MAX_PAD + VC.len() + CHOICE + MAX_PAD;
/// The most bytes taken of what a peer sends along with its offer: its first messages.
const MAX_FIRST: usize = 8 << 10;
/// The most bytes that come between the peer's key and its stream when it is the peer that
/// connects.
pub const MAX_OFFER: usize = MAX_PAD + 40 + VC.len() + CHOICE + MAX_PAD + 2 + MAX_FIRST;

const VC: [u8; 8] = [0; 8];
/// The methods and the length of the padding.
const CHOICE: usize = 6;
const PLAIN: u32 = 1;
const RC4: u32 = 2;

/// Starts a handshake. `secret` and `pad` are random; of `pad` up to [`MAX_PAD`] bytes are used.
/// Gives what to send first.
pub fn begin(secret: [u8; 20], pad: &[u8]) -> (Begun, Vec<u8>) {
    let mut out = power(&TWO, &secret).to_vec();
    out.extend_from_slice(padding(pad));
    (Begun { secret }, out)
}

fn padding(pad: &[u8]) -> &[u8] {
    &pad[..pad.len().min(MAX_PAD)]
}

/// A handshake that waits for the peer's key, the first [`KEY`] bytes from it.
#[derive(Clone, Debug)]
pub struct Begun {
    secret: [u8; 20],
}

impl Begun {
    /// Offers RC4 and, if it will do, a plain stream, which qBittorrent refuses alone, and sends
    /// `handshake` along. `pad` is random and as long as in [`begin`]. Gives what to send next;
    /// after it nothing may be sent before the peer has chosen.
    pub fn answer(
        self,
        key: &[u8; KEY],
        handshake: &peer::Handshake,
        plain: bool,
        pad: &[u8],
    ) -> (Offered, Vec<u8>) {
        let shared = power(key, &self.secret);
        let torrent = &handshake.info_hash;
        let mut cipher = Cipher {
            send: Rc4::of(b"keyA", &shared, torrent),
            receive: Rc4::of(b"keyB", &shared, torrent),
        };
        let mut out = hash(&[b"req1", &shared]).to_vec();
        let (which, mask) = (hash(&[b"req2", torrent]), hash(&[b"req3", &shared]));
        out.extend(which.iter().zip(mask).map(|(which, mask)| which ^ mask));
        let sealed = out.len();
        let pad = padding(pad);
        out.extend_from_slice(&VC);
        let methods = if plain { PLAIN | RC4 } else { RC4 };
        out.extend_from_slice(&methods.to_be_bytes());
        out.extend_from_slice(&(pad.len() as u16).to_be_bytes());
        out.extend_from_slice(pad);
        out.extend_from_slice(&(peer::Handshake::LEN as u16).to_be_bytes());
        out.extend_from_slice(&handshake.encode());
        cipher.send.apply(&mut out[sealed..]);
        (Offered { cipher, plain }, out)
    }
}

/// A handshake that waits for the peer's choice.
#[derive(Clone)]
pub struct Offered {
    cipher: Cipher,
    plain: bool,
}

/// How the stream goes on.
#[derive(Clone)]
pub struct Agreed {
    /// How much of the input the handshake took. The peer's stream follows, encrypted if there is
    /// a cipher.
    pub used: usize,
    /// `None` if both sides go on in the open.
    pub cipher: Option<Cipher>,
}

/// The two directions of an encrypted stream.
#[derive(Clone)]
pub struct Cipher {
    pub send: Rc4,
    pub receive: Rc4,
}

impl Offered {
    /// Reads the peer's choice from all that came after its key. `None` means that more is
    /// needed, never once there are [`MAX_CHOICE`] bytes.
    pub fn finish(&self, input: &[u8]) -> Result<Option<Agreed>, &'static str> {
        let mut cipher = self.cipher.clone();
        let mut mark = VC;
        cipher.receive.apply(&mut mark);
        let Some(rest) = after(input, &mark)? else {
            return Ok(None);
        };
        let start = input.len() - rest.len();
        let Some(&(mut choice)) = rest.first_chunk::<CHOICE>() else {
            return Ok(None);
        };
        cipher.receive.apply(&mut choice);
        let [a, b, c, d, high, low] = choice;
        let encrypted = match u32::from_be_bytes([a, b, c, d]) {
            PLAIN if self.plain => false,
            RC4 => true,
            _ => return Err("encryption method never offered"),
        };
        let last = usize::from(u16::from_be_bytes([high, low]));
        if last > MAX_PAD {
            return Err("padding of the encrypted handshake too long");
        }
        if rest.len() < CHOICE + last {
            return Ok(None);
        }
        cipher.receive.apply(&mut [0; MAX_PAD][..last]);
        Ok(Some(Agreed {
            used: start + CHOICE + last,
            cipher: encrypted.then_some(cipher),
        }))
    }
}

/// What follows `mark`, which comes after padding of unknown length. `None` if it has not come
/// yet.
fn after<'a>(input: &'a [u8], mark: &[u8]) -> Result<Option<&'a [u8]>, &'static str> {
    let most = MAX_PAD + mark.len();
    let window = &input[..input.len().min(most)];
    match window.windows(mark.len()).position(|bytes| bytes == mark) {
        Some(pad) => Ok(Some(&input[pad + mark.len()..])),
        None if window.len() == most => Err("no encrypted handshake"),
        None => Ok(None),
    }
}

/// Goes on with a handshake the peer began with `key`, the first [`KEY`] bytes from it. `secret`
/// and `pad` are as in [`begin`]. Gives what to send.
pub fn accept(secret: [u8; 20], key: &[u8; KEY], pad: &[u8]) -> (Accepting, Vec<u8>) {
    let shared = power(key, &secret);
    let (_, out) = begin(secret, pad);
    (Accepting { shared }, out)
}

/// A handshake that waits for the peer's offer.
#[derive(Clone, Debug)]
pub struct Accepting {
    shared: [u8; KEY],
}

/// A handshake the peer began, at its end.
#[derive(Clone)]
pub struct Accepted {
    pub info_hash: [u8; 20],
    pub agreed: Agreed,
    /// The start of the peer's stream, in the open.
    pub first: Vec<u8>,
    /// What to send before our own stream, as it is.
    pub reply: Vec<u8>,
}

impl Accepting {
    /// Reads the peer's offer from all that came after its key, and takes the plain stream if it
    /// has the choice and `plain` is set. `torrents` are the hashes of those we have. `None` means that more is
    /// needed, never once there are [`MAX_OFFER`] bytes. `pad` is as in [`begin`].
    pub fn finish(
        &self,
        input: &[u8],
        torrents: impl IntoIterator<Item = [u8; 20]>,
        plain: bool,
        pad: &[u8],
    ) -> Result<Option<Accepted>, &'static str> {
        let shared = &self.shared;
        let Some(rest) = after(input, &hash(&[b"req1", shared]))? else {
            return Ok(None);
        };
        let Some((which, rest)) = rest.split_first_chunk::<20>() else {
            return Ok(None);
        };
        let mask = hash(&[b"req3", shared]);
        let which: [u8; 20] = std::array::from_fn(|at| which[at] ^ mask[at]);
        let info_hash = torrents
            .into_iter()
            .find(|torrent| hash(&[b"req2", torrent]) == which)
            .ok_or("another torrent")?;
        let mut cipher = Cipher {
            send: Rc4::of(b"keyB", shared, &info_hash),
            receive: Rc4::of(b"keyA", shared, &info_hash),
        };
        let mut start = input.len() - rest.len();
        // The parts come one after another in the encrypted stream.
        let mut next = |length| {
            let mut part = input.get(start..start + length)?.to_vec();
            cipher.receive.apply(&mut part);
            start += length;
            Some(part)
        };
        let Some(offer) = next(VC.len() + CHOICE) else {
            return Ok(None);
        };
        if offer[..VC.len()] != VC {
            return Err("malformed encrypted handshake");
        }
        let encrypted = match offer[VC.len() + 3] {
            methods if plain && u32::from(methods) & PLAIN != 0 => false,
            methods if u32::from(methods) & RC4 != 0 => true,
            _ => return Err("no encryption method known"),
        };
        let mut length = usize::from(u16::from_be_bytes([offer[12], offer[13]]));
        if length > MAX_PAD {
            return Err("padding of the encrypted handshake too long");
        }
        let Some(tail) = next(length + 2) else {
            return Ok(None);
        };
        length = usize::from(u16::from_be_bytes([tail[length], tail[length + 1]]));
        if length > MAX_FIRST {
            return Err("too much sent along with the encrypted handshake");
        }
        let Some(first) = next(length) else {
            return Ok(None);
        };
        let pad = padding(pad);
        let mut reply = VC.to_vec();
        reply.extend_from_slice(&(if encrypted { RC4 } else { PLAIN }).to_be_bytes());
        reply.extend_from_slice(&(pad.len() as u16).to_be_bytes());
        reply.extend_from_slice(pad);
        cipher.send.apply(&mut reply);
        Ok(Some(Accepted {
            info_hash,
            agreed: Agreed {
                used: start,
                cipher: encrypted.then_some(cipher),
            },
            first,
            reply,
        }))
    }
}

const LIMBS: usize = KEY / 8;
/// Below 2^768, the lowest limb first.
type Number = [u64; LIMBS];

const TWO: [u8; KEY] = {
    let mut two = [0; KEY];
    two[KEY - 1] = 2;
    two
};
const PRIME: Number = [
    0x0000000000090563,
    0xf44c42e9a63a3621,
    0xe485b576625e7ec6,
    0x4fe1356d6d51c245,
    0x302b0a6df25f1437,
    0xef9519b3cd3a431b,
    0x514a08798e3404dd,
    0x020bbea63b139b22,
    0x29024e088a67cc74,
    0xc4c6628b80dc1cd1,
    0xc90fdaa22168c234,
    0xffffffffffffffff,
];
/// 2^1536 modulo the prime.
const TO_MONTGOMERY: Number = [
    0x95f0194046281a8e,
    0xff0ca2a3d838c985,
    0x6d9f175993af6d83,
    0xd4c85168a99a751f,
    0x3423ecee2ddc6158,
    0xd515b23cd4ace6dd,
    0x112ce56282e51749,
    0x3361bff33a35e04b,
    0xafbc083554e85ee3,
    0xa95d0ecbc5679266,
    0x8d001cb98c6f28c7,
    0xa6130c9d54da3d53,
];
/// The negated inverse of the prime modulo 2^64.
const INVERSE: u64 = 0x6d5d6e6995075bb5;

/// `base` to the power of `exponent` modulo the prime. The highest bit of the exponent counts as
/// set, whatever it is.
fn power(base: &[u8; KEY], exponent: &[u8; 20]) -> [u8; KEY] {
    let mut number = [0; LIMBS];
    for (limb, bytes) in number.iter_mut().rev().zip(base.as_chunks().0) {
        *limb = u64::from_be_bytes(*bytes);
    }
    let base = multiply(&number, &TO_MONTGOMERY);
    let mut result = base;
    for bit in 1..exponent.len() * 8 {
        result = multiply(&result, &result);
        if exponent[bit / 8] & (0x80 >> (bit % 8)) != 0 {
            result = multiply(&result, &base);
        }
    }
    let mut one = [0; LIMBS];
    one[0] = 1;
    let mut out = [0; KEY];
    let limbs = multiply(&result, &one);
    for (bytes, limb) in out.as_chunks_mut().0.iter_mut().zip(limbs.iter().rev()) {
        *bytes = limb.to_be_bytes();
    }
    out
}

/// Montgomery's product: `a * b / 2^768` modulo the prime, which `b` must be below.
fn multiply(a: &Number, b: &Number) -> Number {
    let mut sum = [0; LIMBS];
    let mut top = 0u64;
    for &a in a {
        let mut carry = 0;
        for (sum, &b) in sum.iter_mut().zip(b) {
            (*sum, carry) = a.carrying_mul_add(b, *sum, carry);
        }
        let (high, over) = top.overflowing_add(carry);
        let factor = sum[0].wrapping_mul(INVERSE);
        (_, carry) = factor.carrying_mul_add(PRIME[0], sum[0], 0);
        for at in 1..LIMBS {
            (sum[at - 1], carry) = factor.carrying_mul_add(PRIME[at], sum[at], carry);
        }
        let (high, again) = high.overflowing_add(carry);
        sum[LIMBS - 1] = high;
        top = u64::from(over) + u64::from(again);
    }
    let mut less = sum;
    let mut borrow = false;
    for (limb, &prime) in less.iter_mut().zip(&PRIME) {
        (*limb, borrow) = limb.borrowing_sub(prime, borrow);
    }
    if top == 0 && borrow { sum } else { less }
}

fn hash(parts: &[&[u8]]) -> [u8; 20] {
    let mut hash = Sha1::new();
    for part in parts {
        hash.update(part);
    }
    hash.finalize().into()
}

/// RC4 without its first 1024 bytes.
#[derive(Clone)]
pub struct Rc4 {
    /// A permutation of bytes; in words, as it is then a third faster.
    state: [u32; 256],
    i: u8,
    j: u8,
}

impl Rc4 {
    /// The cipher of one direction.
    fn of(name: &[u8], shared: &[u8; KEY], torrent: &[u8; 20]) -> Rc4 {
        Rc4::new(&hash(&[name, shared, torrent]))
    }

    pub fn new(key: &[u8; 20]) -> Rc4 {
        let mut state = std::array::from_fn(|at| at as u32);
        let mut j = 0u8;
        for i in 0..state.len() {
            j = j
                .wrapping_add(state[i] as u8)
                .wrapping_add(key[i % key.len()]);
            state.swap(i, usize::from(j));
        }
        let mut cipher = Rc4 { state, i: 0, j: 0 };
        cipher.apply(&mut [0; 1024]);
        cipher
    }

    /// Encrypts or decrypts the next bytes of the stream in place.
    pub fn apply(&mut self, data: &mut [u8]) {
        let state = &mut self.state;
        let (mut i, mut j) = (self.i, self.j);
        // The next element is read before this one is written: the processor need not wait for that.
        let mut a = state[usize::from(i.wrapping_add(1))];
        for byte in data {
            i = i.wrapping_add(1);
            j = j.wrapping_add(a as u8);
            let b = state[usize::from(j)];
            let next = i.wrapping_add(1);
            let after = if j == next {
                a
            } else {
                state[usize::from(next)]
            };
            state[usize::from(i)] = b;
            state[usize::from(j)] = a;
            *byte ^= state[usize::from(a.wrapping_add(b) as u8)] as u8;
            a = after;
        }
        (self.i, self.j) = (i, j);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ours() -> peer::Handshake {
        peer::Handshake::new([7; 20], *b"-TS0010-abcdefghijkl")
    }

    /// The side that accepts: reads what we send and answers. `choice` is sent as it is.
    struct Peer {
        secret: [u8; 20],
        pad: Vec<u8>,
        choice: Vec<u8>,
        stream: Vec<u8>,
    }

    impl Peer {
        /// Gives the bytes after the key, and the cipher that reads what we send next.
        fn answer(&self, hello: &[u8], pad: usize, offer: &[u8]) -> (Vec<u8>, Rc4) {
            let shared = power(hello.first_chunk().unwrap(), &self.secret);
            let torrent = &ours().info_hash;
            let mask = hash(&[b"req3", &shared]);
            let (head, sealed) = offer.split_at(40);
            assert_eq!(head[..20], hash(&[b"req1", &shared]));
            let which: Vec<_> = head[20..].iter().zip(mask).map(|(a, b)| a ^ b).collect();
            assert_eq!(which, hash(&[b"req2", torrent]));
            let mut receive = Rc4::new(&hash(&[b"keyA", &shared, torrent]));
            let mut sealed = sealed.to_vec();
            receive.apply(&mut sealed);
            assert_eq!(sealed[..12], [0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 3]);
            assert_eq!(sealed[12..14], (pad as u16).to_be_bytes());
            assert_eq!(sealed[14 + pad..][..2], [0, 68]);
            assert_eq!(sealed[16 + pad..], ours().encode());

            let mut send = Rc4::new(&hash(&[b"keyB", &shared, torrent]));
            let mut answer = [&VC[..], &self.choice].concat();
            send.apply(&mut answer);
            let mut stream = self.stream.clone();
            if self.choice[3] == RC4 as u8 {
                send.apply(&mut stream);
            }
            ([&self.pad[..], &answer, &stream].concat(), receive)
        }
    }

    fn choice(method: u32, pad: usize) -> Vec<u8> {
        let length = (pad as u16).to_be_bytes();
        [&method.to_be_bytes()[..], &length, &vec![9; pad]].concat()
    }

    fn shake(peer: &Peer, pads: [usize; 2]) -> (Offered, Vec<u8>, Rc4) {
        let (begun, hello) = begin([0x5a; 20], &vec![1; pads[0]]);
        assert_eq!(hello.len(), KEY + pads[0]);
        let key = power(&TWO, &peer.secret);
        let (offered, offer) = begun.answer(&key, &ours(), true, &vec![2; pads[1]]);
        let (answer, receive) = peer.answer(&hello, pads[1], &offer);
        (offered, answer, receive)
    }

    fn peer(pad: usize, choice: Vec<u8>) -> Peer {
        Peer {
            secret: [0x33; 20],
            pad: vec![4; pad],
            choice,
            stream: b"what the peer says first".to_vec(),
        }
    }

    /// Against another RC4: the other tests encrypt and decrypt with the same one.
    #[test]
    fn the_keystream_is_that_of_rc4() {
        let mut stream = [0; 16];
        Rc4::new(&std::array::from_fn(|at| at as u8 + 1)).apply(&mut stream);
        assert_eq!(
            stream.map(|byte| format!("{byte:02x}")).concat(),
            "d0ef0c6b23f128219c352c15881d52c1"
        );
    }

    /// Against Python's `pow`, with a base above the prime.
    #[test]
    fn powers_are_right() {
        let secret = [
            0xdb, 0x22, 0x4a, 0x6b, 0x24, 0x8a, 0x1e, 0x92, 0x4e, 0x8f, 0xd0, 0xae, 0x2e, 0x1a,
            0x94, 0x92, 0xa3, 0x30, 0x5f, 0x18,
        ];
        let result = power(&[0xff; KEY], &secret);
        assert_eq!(
            result.map(|byte| format!("{byte:02x}")).concat(),
            "9198145f8cedce4dbcb5da1e78578fbc6a0a7bedf2e959ea8b2e7376f5b65013\
             dabb2b7110c88c8d1ec8a4a07496c7f17f80ae1e49433fc01f77fd3364edf2e8\
             270571c9a368ac33651aed57623aea6032ac04a1a3d5b3fa67445ea0a06deec4"
        );
        let mut one = [0; KEY];
        assert_eq!(power(&one, &secret), one);
        one[KEY - 1] = 1;
        assert_eq!(power(&one, &secret), one);
    }

    #[test]
    fn streams_go_on_as_the_peer_chose() {
        for (method, pads, theirs, last) in [
            (RC4, [0, 0], 0, 0),
            (RC4, [MAX_PAD, MAX_PAD], MAX_PAD, MAX_PAD),
            (PLAIN, [3, 5], 100, 7),
        ] {
            let peer = peer(theirs, choice(method, last));
            let (offered, answer, receive) = shake(&peer, pads);
            let used = answer.len() - peer.stream.len();
            assert!(used <= MAX_CHOICE);
            for end in 0..used {
                assert!(offered.finish(&answer[..end]).unwrap().is_none(), "{end}");
            }
            for end in used..=answer.len() {
                let agreed = offered.finish(&answer[..end]).unwrap().unwrap();
                assert_eq!(agreed.used, used);
                let mut stream = answer[used..end].to_vec();
                assert_eq!(agreed.cipher.is_some(), method == RC4);
                if let Some(mut cipher) = agreed.cipher {
                    cipher.receive.apply(&mut stream);
                    let mut sent = *b"what we say next";
                    cipher.send.apply(&mut sent);
                    receive.clone().apply(&mut sent);
                    assert_eq!(&sent, b"what we say next");
                }
                assert_eq!(stream, peer.stream[..end - used]);
            }
        }
    }

    #[test]
    fn bad_answers_are_refused() {
        for (pad, choice) in [
            (0, choice(0, 0)),
            (0, choice(PLAIN | RC4, 0)),
            (0, choice(RC4 << 8, 0)),
            (0, choice(RC4, MAX_PAD + 1)),
            (MAX_PAD + 1, choice(RC4, 0)),
        ] {
            let (offered, answer, _) = shake(&peer(pad, choice), [0, 0]);
            assert!(offered.finish(&answer).is_err());
        }
        let (offered, ..) = shake(&peer(0, choice(RC4, 0)), [0, 0]);
        assert!(offered.finish(&[1; MAX_PAD + 7]).unwrap().is_none());
        assert!(offered.finish(&[1; MAX_PAD + 8]).is_err());
    }

    /// The start of a connection to us: the hello, and with the key we answered with, the offer.
    fn offer(pads: [usize; 2]) -> (Accepting, Vec<u8>, Offered) {
        let (begun, hello) = begin([0x5a; 20], &vec![1; pads[0]]);
        let key = hello.first_chunk().unwrap();
        let (accepting, answer) = accept([0x33; 20], key, &[3; 9]);
        assert_eq!(answer.len(), KEY + 9);
        let key = answer.first_chunk().unwrap();
        let (offered, offer) = begun.answer(key, &ours(), true, &vec![2; pads[1]]);
        (accepting, [&hello[KEY..], &offer].concat(), offered)
    }

    const TORRENTS: [[u8; 20]; 2] = [[6; 20], [7; 20]];

    #[test]
    fn both_sides_come_to_the_same_end() {
        for pads in [[0, 0], [MAX_PAD, MAX_PAD], [3, 50]] {
            let (accepting, input, offered) = offer(pads);
            for end in 0..input.len() {
                let early = accepting.finish(&input[..end], TORRENTS, true, &[]);
                assert!(early.unwrap().is_none(), "{end}");
            }
            let more = [&input[..], b"more"].concat();
            let accepted = accepting.finish(&more, TORRENTS, true, &[5; 7]);
            let accepted = accepted.unwrap().unwrap();
            assert_eq!(accepted.info_hash, ours().info_hash);
            assert_eq!(accepted.first, ours().encode());
            assert_eq!(accepted.agreed.used, input.len());
            // We offer both ways, and the plain one costs less.
            assert!(accepted.agreed.cipher.is_none());
            let reply = [&[3; 9], &accepted.reply[..]].concat();
            let agreed = offered.finish(&reply).unwrap().unwrap();
            assert_eq!((agreed.used, agreed.cipher.is_some()), (reply.len(), false));
        }
    }

    /// Changes the methods in an offer without padding.
    fn with_methods(input: &mut [u8], methods: u32) {
        for (at, byte) in methods.to_be_bytes().into_iter().enumerate() {
            input[40 + VC.len() + at] ^= byte ^ [0, 0, 0, 3][at];
        }
    }

    #[test]
    fn a_peer_that_wants_encryption_gets_it() {
        let (accepting, mut input, offered) = offer([0, 0]);
        with_methods(&mut input, RC4);
        let accepted = accepting
            .finish(&input, TORRENTS, true, &[])
            .unwrap()
            .unwrap();
        let theirs = offered.finish(&accepted.reply).unwrap().unwrap().cipher;
        let (mut ours, mut theirs) = (accepted.agreed.cipher.unwrap(), theirs.unwrap());
        for (from, to) in [
            (&mut ours.send, &mut theirs.receive),
            (&mut theirs.send, &mut ours.receive),
        ] {
            let mut stream = *b"what is said next";
            from.apply(&mut stream);
            to.apply(&mut stream);
            assert_eq!(&stream, b"what is said next");
        }
    }

    #[test]
    fn a_plain_stream_is_not_taken_when_it_will_not_do() {
        let (accepting, mut input, _) = offer([0, 0]);
        let accepted = accepting.finish(&input, TORRENTS, false, &[]).unwrap();
        assert!(accepted.unwrap().agreed.cipher.is_some());
        with_methods(&mut input, PLAIN);
        assert!(accepting.finish(&input, TORRENTS, false, &[]).is_err());

        for (method, taken) in [(RC4, true), (PLAIN, false)] {
            let (mut offered, answer, _) = shake(&peer(0, choice(method, 0)), [0, 0]);
            offered.plain = false;
            assert_eq!(offered.finish(&answer).is_ok(), taken);
        }
    }

    #[test]
    fn bad_offers_are_refused() {
        let (accepting, input, _) = offer([0, 0]);
        assert!(accepting.finish(&input, [[6; 20]], true, &[]).is_err());
        for methods in [0, 4] {
            let mut input = input.clone();
            with_methods(&mut input, methods);
            assert!(accepting.finish(&input, TORRENTS, true, &[]).is_err());
        }
        // The mark, the length of the padding, and that of what follows.
        for at in [40, 52, 54] {
            let mut input = input.clone();
            input[at] ^= 0xff;
            assert!(
                accepting.finish(&input, TORRENTS, true, &[]).is_err(),
                "{at}"
            );
        }
        let noise = [1; MAX_PAD + 20];
        assert!(accepting.finish(&noise, TORRENTS, true, &[]).is_err());
        let early = accepting.finish(&noise[1..], TORRENTS, true, &[]);
        assert!(early.unwrap().is_none());
    }

    #[test]
    fn padding_too_long_is_cut() {
        let (begun, hello) = begin([1; 20], &[0; MAX_PAD + 1]);
        assert_eq!(hello.len(), KEY + MAX_PAD);
        let (_, offer) = begun.answer(&[2; KEY], &ours(), true, &[0; 1 << 17]);
        assert_eq!(offer.len(), 40 + 16 + MAX_PAD + peer::Handshake::LEN);
    }
}
