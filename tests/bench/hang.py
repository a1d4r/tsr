#!/usr/bin/env python3
"""Seeks, pauses and torn blocks that have hung or corrupted a server before.

hang.py --work DIR --target new --scenarios player,back,stall,flap,drip --pieces 4,16 --caches 16,32,64

Every byte is compared with the source. Exits with 1 if anything hung, differed or crashed.
"""
import argparse, collections, mmap, random, socket, sys, time, urllib.parse
from pathlib import Path

from run import FAST, FILE_LEN, MIB, SWARM, TAIL, TARGETS, Stand, private_network


class Broken(Exception):
    pass


class Reader:
    """One player's connection, reading from `offset` on."""

    def __init__(self, stand, offset, timeout, end=FILE_LEN):
        self.at, self.got, self.timeout = offset, 0, timeout
        url = urllib.parse.urlsplit(stand.srv.url())
        self.sock = socket.create_connection((url.hostname, url.port), timeout)
        # A small buffer, so a paused player stops the server soon.
        self.sock.setsockopt(socket.SOL_SOCKET, socket.SO_RCVBUF, 64 << 10)
        self.sock.sendall(f"GET {url.path}?{url.query} HTTP/1.1\r\nHost: {url.netloc}\r\n"
                          f"Range: bytes={offset}-{end - 1}\r\n\r\n".encode())
        self.head = b""

    def receive(self):
        try:
            data = self.sock.recv(64 << 10)
        except TimeoutError:
            raise Broken(f"hang: no data for {self.timeout} s") from None
        except OSError as e:
            raise Broken(type(e).__name__) from None
        if not data:
            raise Broken("closed")
        return data

    def read(self, size, source):
        """Reads until `size` bytes of the file have come over this connection."""
        while self.got < size:
            data = self.receive()
            if self.head is not None:
                self.head += data
                head, end, data = self.head.partition(b"\r\n\r\n")
                if not end:
                    continue
                if b" 206 " not in head.split(b"\r\n")[0]:
                    raise Broken(repr(head.split(b"\r\n")[0]))
                self.head = None
            if data != source[self.at:self.at + len(data)]:
                raise Broken("wrong bytes")
            self.at += len(data)
            self.got += len(data)

    def close(self):
        self.sock.close()


def attempt(problems, what, reader, size, source):
    try:
        reader.read(size, source)
    except Broken as e:
        problems.append(f"{what}: {e} at {reader.got / MIB:.2f} MiB")


def back(stand, source, rng, problems):
    """Watches for 3 s, then starts again a little earlier: the cache is full of what lies ahead."""
    for i, step in enumerate((5, 7, 10, 14)):
        start = (i * 200 + 103) * MIB
        r = Reader(stand, start, 20)
        end = time.time() + 3
        try:
            while time.time() < end:
                r.read(r.got + 1, source)
                time.sleep(0.013)
        except Broken as e:
            problems.append(f"watching: {e}")
        r.close()
        r = Reader(stand, start - step * MIB, 20)
        attempt(problems, f"{step} MiB back", r, 3 * MIB, source)
        r.close()


def stall(stand, source, rng, problems):
    """Players on pause must not take the cache from the one that plays."""
    for paused in (1, 2, 3, 5):
        idle = []
        for i in range(paused):
            idle.append(Reader(stand, (i + 1) * FILE_LEN // 8 + 3 * MIB, 20))
            attempt(problems, f"player {i + 1} before its pause", idle[-1], MIB, source)
        r = Reader(stand, 0, 20)
        attempt(problems, f"playing beside {paused} paused", r, 200 * MIB, source)
        for r in (r, *idle):
            r.close()


def flap(stand, source, rng, problems):
    """Seeks faster than data comes, mostly between three places."""
    spots = [i * FILE_LEN // 4 + rng.randrange(4 * MIB) for i in range(3)]
    for i in range(100):
        offset = spots[i % 3] if i % 7 else rng.randrange(FILE_LEN - 8 * MIB)
        size = rng.choice([0, 1, 1 << 16, MIB, 3 * MIB])
        r = Reader(stand, offset, 8)
        attempt(problems, f"seek {i} to {offset}", r, size, source)
        if not size:
            time.sleep(rng.choice([0, 0.02, 0.055, 0.07]))
        r.close()


def drip(stand, source, rng, problems):
    """Blocks come in two halves; between them the player leaves the piece and returns to it."""
    for i in range(12):
        here, there = (40 + i * 48) * MIB, (900 - i * 16) * MIB
        r = Reader(stand, here, 8)
        time.sleep(0.075)
        r.close()
        r = Reader(stand, there, 8)
        time.sleep(0.015)
        r.close()
        r = Reader(stand, here, 8)
        attempt(problems, f"return {i}", r, 200 << 10, source)
        r.close()
        time.sleep(0.3)


def player(stand, source, rng, problems):
    """How VLC and PotPlayer open a file: the start, then the index at the end on a connection of its
    own while the first stays open, then the place to play from. A seek asks for the index again.
    With more connections than pieces in the cache one that took nothing for a while is closed: the
    player connects again."""
    for place in (0, 333 * MIB + 77777, 700 * MIB + 1):
        start = Reader(stand, 0, 20)
        attempt(problems, "the start", start, 300 << 10, source)
        index = Reader(stand, FILE_LEN - 5 * MIB, 20)
        end = Reader(stand, FILE_LEN - (200 << 10), 20)
        attempt(problems, "the end", end, 200 << 10, source)
        attempt(problems, "before the end", index, 100 << 10, source)
        # This range ends right before the last piece, which is short and here already.
        film = Reader(stand, FILE_LEN - TAIL - MIB, 20, FILE_LEN - TAIL - 10)
        attempt(problems, "up to the last piece", film, MIB - 10, source)
        film.close()
        playing = Reader(stand, place, 20)
        attempt(problems, f"playing from {place}", playing, 70 * MIB, source)
        again = Reader(stand, FILE_LEN - (200 << 10), 20)
        attempt(problems, "the end again", again, 200 << 10, source)
        try:
            playing.read(90 * MIB, source)
        except Broken as e:
            if str(e) != "closed":
                problems.append(f"playing on: {e} at {playing.got / MIB:.2f} MiB")
            playing.close()
            got = playing.got
            playing = Reader(stand, playing.at, 20)
            attempt(problems, "playing on, connected again", playing, 90 * MIB - got, source)
        for r in (start, index, end, playing, again):
            r.close()


SCENARIOS = {
    "player": (FAST, player),
    "player-swarm": (SWARM, player),
    "back": (FAST, back),
    "stall": (FAST, stall),
    "flap": (FAST, flap),
    "flap-swarm": (SWARM, flap),
    "drip": (["-peers", "4", "-split", "150ms"], drip),
}


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--work", type=Path, required=True)
    ap.add_argument("--target", default="new", help=",".join(TARGETS))
    ap.add_argument("--scenarios", default=",".join(SCENARIOS))
    ap.add_argument("--pieces", default="4,16", help="MiB")
    ap.add_argument("--caches", default="16,32,64", help="MiB")
    ap.add_argument("--seed", type=int, default=1)
    a = ap.parse_args()
    a.work = a.work.resolve()
    private_network()
    failed = False
    with open(a.work / "data/test.mkv", "rb") as f:
        source = mmap.mmap(f.fileno(), 0, access=mmap.ACCESS_READ)
    for scenario in a.scenarios.split(","):
        seeder_args, play = SCENARIOS[scenario]
        for piece in map(int, a.pieces.split(",")):
            for cache in map(int, a.caches.split(",")):
                for target in a.target.split(","):
                    problems = []
                    start = time.time()
                    with Stand(a.work, target, seeder_args, cache) as stand:
                        stand.add(piece)
                        try:
                            play(stand, source, random.Random(a.seed), problems)
                        except OSError as e:
                            problems.append(repr(e))
                        if stand.proc.poll() is not None:
                            problems.append(f"the server exited with {stand.proc.returncode}")
                    failed |= bool(problems)
                    print(f"{target} {scenario}, piece {piece}, cache {cache}, seed {a.seed}, "
                          f"{time.time() - start:.0f} s: {'FAILED' if problems else 'ok'}", flush=True)
                    kinds = collections.Counter(p.split(": ", 1)[-1].split(" at ")[0] for p in problems)
                    for kind, count in kinds.items():
                        first = next(p for p in problems if kind in p)
                        print(f"    {count} x {kind}; first: {first}", flush=True)
    sys.exit(failed)


if __name__ == "__main__":
    main()
