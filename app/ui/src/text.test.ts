import assert from "node:assert/strict";
import { test } from "node:test";
import { setLang } from "./i18n.ts";
import { told } from "./text.ts";

void test("what a system says is told in words for people", () => {
  setLang("ru");
  const texts = [
    "/data: No space left on device (os error 28)",
    "error parse link: status 404",
    "error parse link: timed out",
    "S3 at a:1: Connection refused (os error 111)",
    "S3 at a:1: no answer",
    "error parse link: not a torrent file",
    "cannot save the settings: Permission denied (os error 13)",
    "cannot delete the files: Permission denied (os error 13)",
    "S3: NoSuchBucket",
    "/data/a.mkv is gone, is its disk mounted? To download it again, remove the torrent and add it anew",
  ].map(told);
  assert.deepEqual(texts, [
    "/data: нет места на диске",
    "сайт ответил ошибкой 404",
    "нет ответа",
    "S3 at a:1: нет ответа",
    "S3 at a:1: нет ответа",
    "это не файл .torrent; возможно, сайт просит войти",
    "не удалось сохранить: нет прав",
    "не удалось удалить файлы: нет прав",
    "S3: NoSuchBucket",
    "/data/a.mkv не найден: диск не подключён? Чтобы скачать заново, удалите раздачу без файлов и добавьте снова",
  ]);
});
