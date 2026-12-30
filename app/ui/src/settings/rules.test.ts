import assert from "node:assert/strict";
import { test } from "node:test";
import type { Settings } from "../types.ts";
import type { Read } from "./rules.ts";
import { dangers, mistakes } from "./rules.ts";
import { t } from "./text.ts";

const DEFAULTS: Settings = {
  listen: "127.0.0.1:8090",
  listen_tls: null,
  cert: null,
  key: null,
  auth: null,
  no_auth: false,
  hosts: [],
  cache: 64,
  read_ahead: 75,
  by_time: false,
  seconds_ahead: 45,
  seconds_behind: 15,
  preload: 32,
  connections: 50,
  disconnect_timeout: 30,
  download_limit: null,
  upload_limit: null,
  dht: true,
  pex: true,
  utp: true,
  encryption: "auto",
  ipv6: "auto",
  trackers: null,
  downloads: "/downloads",
  s3_endpoint: null,
  s3_region: null,
  s3_bucket: null,
  s3_prefix: null,
  s3_access_key: null,
  s3_secret_key: null,
};

const having =
  (change: Partial<Settings>): Read =>
  (key) =>
    ({ ...DEFAULTS, ...change })[key];

const keys = (change: Partial<Settings>): Array<string> => Object.keys(mistakes(having(change)));

void test("what the server would refuse is found at its field", () => {
  assert.deepEqual(keys({}), []);
  assert.deepEqual(keys({ cache: 15, connections: 201, disconnect_timeout: 4 }), ["cache", "connections", "disconnect_timeout"]);
  assert.deepEqual(keys({ cache: 32 }), []);
  assert.deepEqual(keys({ by_time: true, seconds_ahead: 0, seconds_behind: 3601 }), ["seconds_ahead", "seconds_behind"]);
  assert.deepEqual(keys({ by_time: true, seconds_ahead: 3600, seconds_behind: 0 }), []);
  assert.deepEqual(keys({ cache: 32, preload: 32, download_limit: 0 }), ["download_limit"]);
  assert.deepEqual(keys({ auth: "me" }), ["auth"]);
  assert.deepEqual(keys({ auth: "@users" }), []);
  assert.deepEqual(keys({ cert: "a.pem" }), ["listen_tls", "key"]);
  assert.deepEqual(keys({ listen: "0.0.0.0:8090" }), ["auth"]);
  assert.deepEqual(keys({ listen_tls: "[::]:443", cert: "a", key: "b" }), ["auth"]);
  assert.deepEqual(keys({ listen: "0.0.0.0:8090", auth: "***" }), []);
  assert.deepEqual(keys({ no_auth: true, auth: "***" }), ["no_auth"]);
  assert.deepEqual(keys({ listen: "nas" }), ["listen", "auth"]);
  const secure = { auth: "***", cert: "a", key: "b" };
  assert.deepEqual(keys({ ...secure, listen_tls: "[::1]" }), ["listen_tls"]);
  assert.deepEqual(keys({ ...secure, listen_tls: "0.0.0.0:8090" }), ["listen_tls"]);
  assert.deepEqual(keys({ ...secure, listen_tls: "127.0.0.2:8090" }), []);
  assert.deepEqual(keys({ s3_endpoint: "http://nas:9000" }), ["s3_bucket"]);
  assert.deepEqual(keys({ s3_bucket: "films" }), ["s3_endpoint"]);
  assert.deepEqual(keys({ s3_bucket: "films", s3_endpoint: "nas:9000" }), ["s3_endpoint"]);
  assert.deepEqual(keys({ s3_bucket: "films", s3_endpoint: "https://s3.example/base" }), []);
});

void test("losing access is warned of", () => {
  const open = { listen: "0.0.0.0:8090", auth: "***" };
  const warned = (change: Partial<Settings>, host = "10.0.0.2", from: Partial<Settings> = open): Array<string> =>
    dangers(having(from), having({ ...from, ...change }), host);
  assert.deepEqual(warned({ cache: 128, hosts: ["a.example"] }), []);
  assert.deepEqual(warned({ cache: 2048 }), [t().muchMemory(2048)]);
  assert.deepEqual(dangers(having({}), having({ cache: 2048 }), "nas", 4096), []);
  assert.deepEqual(dangers(having({}), having({ cache: 300 }), "nas", 512), [t().muchMemory(300)]);
  assert.deepEqual(warned({ listen: "127.0.0.1:8090" }), [t().hidden]);
  assert.deepEqual(warned({ listen: "0.0.0.0:80", auth: "me:x" }), [t().moved(t().port("80")), t().newPassword]);
  assert.deepEqual(warned({ listen: "10.0.0.3:8090" }), [t().moved("10.0.0.3:8090")]);
  assert.deepEqual(warned({ listen: "[::]:8090" }), []);
  assert.deepEqual(warned({ listen: "0.0.0.0:8090" }, "nas", { ...open, listen: "127.0.0.1:8090" }), []);
  assert.deepEqual(warned({ listen: "0.0.0.0:8090" }, "nas", { ...open, listen: "[::]:8090" }), [t().moved(t().port("8090"))]);
  const free = { auth: null, no_auth: true };
  assert.deepEqual(warned(free), [t().open]);
  assert.deepEqual(warned(free, "tv.example"), [t().open, t().unnamed("tv.example")]);
  assert.deepEqual(warned({ ...free, hosts: ["TV.example"] }, "tv.example"), [t().open]);
  assert.deepEqual(warned({ hosts: [] }, "tv.example", { ...free, hosts: ["tv.example"] }), [t().unnamed("tv.example")]);
});
