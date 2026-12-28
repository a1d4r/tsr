package main

import (
	"bufio"
	"bytes"
	"crypto/rand"
	"crypto/rc4"
	"crypto/sha1"
	"encoding/binary"
	"errors"
	"io"
	"math/big"
	"net"
)

var mseP, _ = new(big.Int).SetString("FFFFFFFFFFFFFFFFC90FDAA22168C234C4C6628B80DC1CD129024E088A67CC74020BBEA63B139B22514A08798E3404DDEF9519B3CD3A431B302B0A6DF25F14374FE1356D6D51C245E485B576625E7EC6F44C42E9A63A36210000000000090563", 16)

func hash(parts ...[]byte) []byte {
	h := sha1.New()
	for _, p := range parts {
		h.Write(p)
	}
	return h.Sum(nil)
}

func mseCipher(name string, s, skey []byte) *rc4.Cipher {
	c, err := rc4.NewCipher(hash([]byte(name), s, skey))
	must(err)
	var skip [1024]byte
	c.XORKeyStream(skip[:], skip[:])
	return c
}

// acceptMSE answers an encrypted-header handshake and always selects plaintext for the
// payload, as libtorrent does by default when the peer offers it. The TorrServer fork
// never falls back to a plain handshake, so a seeder without MSE gets no connections.
func (s *seeder) acceptMSE(c net.Conn, r *bufio.Reader) (io.Reader, error) {
	ya := make([]byte, 96)
	if _, err := io.ReadFull(r, ya); err != nil {
		return nil, err
	}
	xb := make([]byte, 20)
	rand.Read(xb)
	x := new(big.Int).SetBytes(xb)
	if _, err := c.Write(new(big.Int).Exp(big.NewInt(2), x, mseP).FillBytes(make([]byte, 96))); err != nil {
		return nil, err
	}
	secret := new(big.Int).Exp(new(big.Int).SetBytes(ya), x, mseP).FillBytes(make([]byte, 96))

	// PadA has no length field: scan for the known hash.
	want := hash([]byte("req1"), secret)
	win := make([]byte, 20)
	if _, err := io.ReadFull(r, win); err != nil {
		return nil, err
	}
	for skipped := 0; !bytes.Equal(win, want); skipped++ {
		if skipped > 512 {
			return nil, errors.New("mse: no sync")
		}
		b, err := r.ReadByte()
		if err != nil {
			return nil, err
		}
		win = append(win[1:], b)
	}
	obf := make([]byte, 20)
	if _, err := io.ReadFull(r, obf); err != nil {
		return nil, err
	}
	for i, b := range hash([]byte("req3"), secret) {
		obf[i] ^= b
	}
	var skey []byte
	for h := range s.hashes {
		if bytes.Equal(hash([]byte("req2"), h[:]), obf) {
			skey = h[:]
		}
	}
	if skey == nil {
		return nil, errors.New("mse: unknown torrent")
	}
	in := mseCipher("keyA", secret, skey)
	read := func(n int) ([]byte, error) {
		b := make([]byte, n)
		_, err := io.ReadFull(r, b)
		in.XORKeyStream(b, b)
		return b, err
	}
	head, err := read(14)
	if err != nil {
		return nil, err
	}
	if head[11]&1 == 0 {
		return nil, errors.New("mse: plaintext not offered")
	}
	if _, err = read(int(binary.BigEndian.Uint16(head[12:]))); err != nil {
		return nil, err
	}
	n, err := read(2)
	if err != nil {
		return nil, err
	}
	ia, err := read(int(binary.BigEndian.Uint16(n)))
	if err != nil {
		return nil, err
	}
	reply := []byte{0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 0, 0}
	mseCipher("keyB", secret, skey).XORKeyStream(reply, reply)
	if _, err := c.Write(reply); err != nil {
		return nil, err
	}
	return io.MultiReader(bytes.NewReader(ia), r), nil
}
