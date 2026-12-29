import assert from "node:assert/strict";
import { test } from "node:test";
import { episodes, folders, grid, players, resumeAt, upNext } from "./media.ts";

const files = ["Show/S2/e1.mkv", "Show/S1/e10.mkv", "Show/S1/e2.mkv", "Show/S1/e2.rus.mka", "Show/info.txt"].map((path, at) => ({
  id: at + 1,
  path,
}));

void test("files go by folders, and what to watch goes on after the last watched", () => {
  const all = folders(files);
  assert.deepEqual(
    all.map((folder) => [folder.path, folder.files.map((file) => file.id)]),
    [
      ["", [5]],
      ["S1", [3, 4, 2]],
      ["S2", [1]],
    ],
  );
  const list = episodes(all);
  assert.deepEqual(
    [[], [3], [2], [1, 3]].map((viewed) => upNext(list, new Map(viewed.map((id) => [id, 0])))?.id),
    [3, 2, 1, undefined],
  );
  assert.equal(
    upNext(
      list,
      new Map([
        [3, 0],
        [2, 700],
      ]),
    )?.id,
    2,
  );
  assert.deepEqual(
    [5, 700, 2900].map((time) => resumeAt(time, 3000)),
    [0, 700, 0],
  );
  assert.equal(folders([{ id: 1, path: "Show/S1/e1.mkv" }])[0]?.path, "");
});

void test("a device gets links it can open", () => {
  const url = "http://tv:8090/stream/a%3B.mkv?link=1&index=1&play";
  const links = (agent: string): Array<string> => players(url, "x/a;.mkv", agent).map((player) => player.href);
  assert.deepEqual(links("Windows NT 10.0"), [`vlc://${url}`, `potplayer://${url}`]);
  assert.deepEqual(links("Linux; Android 14"), [
    "intent://tv:8090/stream/a%3B.mkv?link=1&index=1&play#Intent;scheme=http;action=android.intent.action.VIEW;type=video/*;S.title=a%3B.mkv;end",
  ]);
  assert.deepEqual(links("Linux; Tizen 7"), []);
});

void test("the map holds every piece and stays low", () => {
  for (const [width, pieces] of [
    [1300, 1],
    [1300, 3000],
    [330, 200_000],
  ] as const) {
    const { cell, columns, rows, share } = grid(width, pieces);
    assert.ok(columns * rows * share >= pieces && rows * cell <= 240 && columns * cell <= width, `${width} ${pieces}`);
  }
});
