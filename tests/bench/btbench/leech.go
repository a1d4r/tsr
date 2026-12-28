package main

import (
	"bufio"
	"bytes"
	"encoding/binary"
	"io"
	"maps"
	"math/rand/v2"
	"net"
	"slices"
	"time"
)

const (
	block    = 16 << 10
	pipeline = 32
	dontHave = 3
)

// leech is a peer that has nothing and never has enough: it asks for blocks of the pieces it was
// told of over and over, and compares what comes with the file.
func (s *seeder) leech(c net.Conn, rate float64) {
	defer c.Close()
	r := bufio.NewReaderSize(c, 64<<10)
	var hs [68]byte
	if _, err := io.ReadFull(r, hs[:]); err != nil {
		return
	}
	pieceLen, ok := s.hashes[[20]byte(hs[28:48])]
	if !ok {
		return
	}
	clear(hs[20:28])
	hs[25], hs[27] = 0x10, 0x04
	copy(hs[48:], "-BB0001-leech")
	msg := append(hs[:], 0, 0, 0, 1, 15) // have none
	msg = appendExtended(msg, 0, "d1:md11:lt_donthavei3ee4:reqqi250ee", nil)
	msg = append(msg, 0, 0, 0, 1, 2) // interested
	if _, err := c.Write(msg); err != nil {
		return
	}

	held := map[uint32]bool{}
	asked := map[[12]byte]bool{}
	open := false
	next := time.Now()
	for {
		var ask []byte
		pieces := slices.Collect(maps.Keys(held))
		for open && len(pieces) > 0 && len(asked) < pipeline {
			index := pieces[rand.IntN(len(pieces))]
			size := min(pieceLen, len(s.data)-int(index)*pieceLen)
			begin := rand.IntN((size+block-1)/block) * block
			var q [12]byte
			binary.BigEndian.PutUint32(q[:], index)
			binary.BigEndian.PutUint32(q[4:], uint32(begin))
			binary.BigEndian.PutUint32(q[8:], uint32(min(block, size-begin)))
			if asked[q] {
				break
			}
			asked[q] = true
			ask = append(append(ask, 0, 0, 0, 13, 6), q[:]...)
		}
		if _, err := c.Write(ask); err != nil {
			return
		}
		var hdr [4]byte
		if _, err := io.ReadFull(r, hdr[:]); err != nil {
			return
		}
		l := binary.BigEndian.Uint32(hdr[:])
		if l == 0 {
			continue
		}
		if l > 1<<20 {
			s.wrong.Add(1)
			return
		}
		body := make([]byte, l)
		if _, err := io.ReadFull(r, body); err != nil {
			return
		}
		id, body := body[0], body[1:]
		switch {
		case id == 0:
			open = false
		case id == 1:
			open = true
		case id == 4:
			held[binary.BigEndian.Uint32(body)] = true
		case id == 5:
			for i := range len(body) * 8 {
				if body[i/8]<<(i%8)&0x80 != 0 {
					held[uint32(i)] = true
				}
			}
		case id == 16:
			s.refused.Add(1)
			delete(asked, [12]byte(body))
		case id == 20 && body[0] == dontHave:
			delete(held, binary.BigEndian.Uint32(body[1:]))
		case id == 7:
			var q [12]byte
			copy(q[:], body[:8])
			binary.BigEndian.PutUint32(q[8:], uint32(len(body)-8))
			off := int(binary.BigEndian.Uint32(q[:]))*pieceLen + int(binary.BigEndian.Uint32(q[4:]))
			if !asked[q] || !bytes.Equal(body[8:], s.data[off:off+len(body)-8]) {
				s.wrong.Add(1)
				return
			}
			delete(asked, q)
			s.given.Add(int64(len(body) - 8))
			if rate > 0 {
				next = next.Add(time.Duration(float64(len(body)) / rate * 1e9))
				time.Sleep(time.Until(next))
			}
		}
	}
}
