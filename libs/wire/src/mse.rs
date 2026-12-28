//! Message stream encryption: the obfuscated handshake and RC4, on the side that connects.
//!
//! It hides the protocol from simple filters and keeps no secrets, so nothing here takes care to
//! run in constant time.
//!
//! [`begin`] gives the first bytes to send, [`Begun::answer`] takes the peer's key and gives the
//! next, and [`Offered::finish`] reads what the peer chose.

use sha1::{Digest, Sha1};

use crate::peer;

/// The length of a public key.
pub const KEY: usize = 96;
/// The longest padding.
pub const MAX_PAD: usize = 512;
/// The most bytes that come between the peer's key and its stream.
pub const MAX_CHOICE: usize = MAX_PAD + VC.len() + CHOICE + MAX_PAD;

const VC: [u8; 8] = [0; 8];
/// The method chosen and the length of the padding.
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
    /// Offers RC4 and a plain stream, as qBittorrent refuses the latter alone, and sends
    /// `handshake` along. `pad` is random and as long as in [`begin`]. Gives what to send next;
    /// after it nothing may be sent before the peer has chosen.
    pub fn answer(
        self,
        key: &[u8; KEY],
        handshake: &peer::Handshake,
        pad: &[u8],
    ) -> (Offered, Vec<u8>) {
        let shared = power(key, &self.secret);
        let torrent = &handshake.info_hash;
        let mut cipher = Cipher {
            send: Rc4::new(&hash(&[b"keyA", &shared, torrent])),
            receive: Rc4::new(&hash(&[b"keyB", &shared, torrent])),
        };
        let mut out = hash(&[b"req1", &shared]).to_vec();
        let (which, mask) = (hash(&[b"req2", torrent]), hash(&[b"req3", &shared]));
        out.extend(which.iter().zip(mask).map(|(which, mask)| which ^ mask));
        let sealed = out.len();
        let pad = padding(pad);
        out.extend_from_slice(&VC);
        out.extend_from_slice(&(PLAIN | RC4).to_be_bytes());
        out.extend_from_slice(&(pad.len() as u16).to_be_bytes());
        out.extend_from_slice(pad);
        out.extend_from_slice(&(peer::Handshake::LEN as u16).to_be_bytes());
        out.extend_from_slice(&handshake.encode());
        cipher.send.apply(&mut out[sealed..]);
        (Offered { cipher }, out)
    }
}

/// A handshake that waits for the peer's choice.
#[derive(Clone)]
pub struct Offered {
    cipher: Cipher,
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
        let window = &input[..input.len().min(MAX_PAD + mark.len())];
        let Some(pad) = window.windows(mark.len()).position(|bytes| bytes == mark) else {
            return if window.len() == MAX_PAD + mark.len() {
                Err("no answer to the encrypted handshake")
            } else {
                Ok(None)
            };
        };
        let rest = &input[pad + mark.len()..];
        let Some(&(mut choice)) = rest.first_chunk::<CHOICE>() else {
            return Ok(None);
        };
        cipher.receive.apply(&mut choice);
        let [a, b, c, d, high, low] = choice;
        let encrypted = match u32::from_be_bytes([a, b, c, d]) {
            PLAIN => false,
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
            used: pad + mark.len() + CHOICE + last,
            cipher: encrypted.then_some(cipher),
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
        for byte in data {
            i = i.wrapping_add(1);
            let a = state[usize::from(i)];
            j = j.wrapping_add(a as u8);
            let b = state[usize::from(j)];
            state[usize::from(i)] = b;
            state[usize::from(j)] = a;
            *byte ^= state[usize::from(a.wrapping_add(b) as u8)] as u8;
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
        let (offered, offer) = begun.answer(&key, &ours(), &vec![2; pads[1]]);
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

    #[test]
    fn padding_too_long_is_cut() {
        let (begun, hello) = begin([1; 20], &[0; MAX_PAD + 1]);
        assert_eq!(hello.len(), KEY + MAX_PAD);
        let (_, offer) = begun.answer(&[2; KEY], &ours(), &[0; 1 << 17]);
        assert_eq!(offer.len(), 40 + 16 + MAX_PAD + peer::Handshake::LEN);
    }
}
