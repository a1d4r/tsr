import assert from "node:assert/strict";
import { test } from "node:test";
import type { Torrent } from "../types.ts";
import type { Filter } from "./list.ts";
import { isLink, pick, readLinks } from "./list.ts";

const torrent = (hash: string, title: string, category: string, timestamp: number, size?: number): Torrent => ({
  hash,
  title,
  category,
  timestamp,
  torrent_size: size,
  poster: "",
  stat: 5,
  stat_string: "",
});

void test("the list is searched, filtered and sorted", () => {
  const all = [
    torrent("b", "Show 10", "tv", 5, 30),
    torrent("a", "Show 2", "tv", 5),
    torrent("c", "A film", "movie", 9, 20),
    torrent("d", "Other", "", 1, 40),
  ];
  const hashes = (filter: Partial<Filter>): string =>
    pick(all, { search: "", category: undefined, sort: "added", ...filter })
      .map((found) => found.hash)
      .join("");
  assert.equal(hashes({}), "cabd");
  assert.equal(hashes({ sort: "name" }), "cdab");
  assert.equal(hashes({ sort: "size" }), "dbca");
  assert.equal(hashes({ category: "tv" }), "ab");
  assert.equal(hashes({ category: "" }), "d");
  assert.equal(hashes({ search: " 10 SHOW " }), "b");
});

void test("links are read line by line", () => {
  const hash = "0123456789abcdef0123456789ABCDEF01234567";
  assert.deepEqual(readLinks(` ${hash}\r\n\n${hash}\nmagnet:?xt=1&dn=a b\n`), [hash, "magnet:?xt=1&dn=a b"]);
  for (const good of [hash, "magnet:?xt=urn:btih:1", "HTTP://host/a", "a2".repeat(16)]) {
    assert.ok(isLink(good), good);
  }
  for (const bad of ["film", hash.slice(1), "ftp://host/a", "magnet:"]) {
    assert.ok(!isLink(bad), bad);
  }
});
