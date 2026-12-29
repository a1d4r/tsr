import { dictionary, plural } from "../i18n.ts";

export const t = dictionary(
  {
    title: "Раздачи",
    add: "Добавить",
    addTitle: "Добавить раздачи",
    listActions: "Действия со списком",
    actions: (name: string) => `Действия: ${name}`,

    emptyTitle: "Раздач пока нет",
    emptyText: "Вставьте магнит-ссылку, адрес или хеш — или перетащите файл .torrent на эту страницу.",
    emptyAction: "Добавить первую раздачу",
    nothingTitle: "Ничего не нашлось",
    showAll: "Показать все",

    search: "Поиск по названию",
    category: "Категория",
    anyCategory: "Все категории",
    noCategory: "Без категории",
    movie: "Фильмы",
    tv: "Сериалы",
    music: "Музыка",
    other: "Другое",
    sort: "Порядок",
    added: "Сначала новые",
    name: "По названию",
    size: "Сначала большие",
    grid: "Плитка",
    rows: "Плотный список",

    peers: "Пиры: подключено из известных",

    links: "Магниты, ссылки или хеши",
    linksHint: "По одной в строке.",
    chooseFiles: "Выбрать файлы .torrent",
    orDrop: "или перетащите их сюда",
    dropHere: "Отпустите, чтобы добавить",
    files: "Выбранные файлы",
    removeFile: (name: string) => `Убрать ${name}`,
    titleLabel: "Название",
    titleHint: "Пустое возьмётся из раздачи.",
    poster: "Адрес постера",
    many: "Название и постер каждой раздачи можно задать потом: «Изменить» в её меню.",
    save: "Сохранить в списке",
    saveHint: "Иначе раздача исчезнет, как только закроется.",
    needSource: "Вставьте ссылку или выберите файл",
    notLink: "Это не магнит, не ссылка и не хеш",
    notFile: "Это не файл .torrent",
    adding: (done: number, all: number) => `Добавляем: ${done} из ${all}`,
    addedCount: (count: number) =>
      `${plural(count, "Добавлена", "Добавлены", "Добавлено")} ${count} ${plural(count, "раздача", "раздачи", "раздач")}`,
    already: "Эта раздача уже есть в списке",
    failedCount: (count: number) => `Не ${plural(count, "добавлена", "добавлены", "добавлено")}: ${count}`,

    edit: "Изменить",
    editTitle: "Изменить раздачу",
    saveChanges: "Сохранить",
    drop: "Отключить",
    dropTitle: "Отключить раздачу?",
    dropText: (name: string) => `${name}. Просмотр прервётся, кэш очистится. Несохранённая раздача исчезнет из списка.`,
    remove: "Удалить",
    removeTitle: "Удалить раздачу?",
    removeAll: "Удалить все",
    removeAllTitle: (count: number) => `Удалить все раздачи: ${count}?`,
    removeAllText: "Удалятся и те, что сейчас скрыты поиском или категорией. Вернуть их будет нельзя.",
    removing: "Удаляем раздачи",
    removedAll: "Все раздачи удалены",
  },
  {
    title: "Torrents",
    add: "Add",
    addTitle: "Add torrents",
    listActions: "List actions",
    actions: (name: string) => `Actions: ${name}`,

    emptyTitle: "No torrents yet",
    emptyText: "Paste a magnet link, an address or a hash, or drop a .torrent file on this page.",
    emptyAction: "Add the first torrent",
    nothingTitle: "Nothing found",
    showAll: "Show all",

    search: "Search by title",
    category: "Category",
    anyCategory: "All categories",
    noCategory: "No category",
    movie: "Movies",
    tv: "Series",
    music: "Music",
    other: "Other",
    sort: "Order",
    added: "Newest first",
    name: "By title",
    size: "Largest first",
    grid: "Tiles",
    rows: "Compact list",

    peers: "Peers: connected of known",

    links: "Magnets, links or hashes",
    linksHint: "One per line.",
    chooseFiles: "Choose .torrent files",
    orDrop: "or drop them here",
    dropHere: "Drop to add",
    files: "Chosen files",
    removeFile: (name: string) => `Take ${name} away`,
    titleLabel: "Title",
    titleHint: "Left empty, it comes from the torrent.",
    poster: "Poster address",
    many: "Titles and posters can be set later, with Edit in the menu of each torrent.",
    save: "Save to the list",
    saveHint: "Otherwise the torrent is gone as soon as it closes.",
    needSource: "Paste a link or choose a file",
    notLink: "Not a magnet, a link or a hash",
    notFile: "Not a .torrent file",
    adding: (done: number, all: number) => `Adding: ${done} of ${all}`,
    addedCount: (count: number) => `${count} ${plural(count, "torrent", "torrents")} added`,
    already: "This torrent is already in the list",
    failedCount: (count: number) => `Not added: ${count}`,

    edit: "Edit",
    editTitle: "Edit torrent",
    saveChanges: "Save",
    drop: "Disconnect",
    dropTitle: "Disconnect the torrent?",
    dropText: (name: string) => `${name}. Playback stops and the cache is freed. A torrent that is not saved leaves the list.`,
    remove: "Delete",
    removeTitle: "Delete the torrent?",
    removeAll: "Delete all",
    removeAllTitle: (count: number) => `Delete all torrents: ${count}?`,
    removeAllText: "Those hidden by the search or the category go too. This cannot be undone.",
    removing: "Deleting torrents",
    removedAll: "All torrents deleted",
  },
);

const CATEGORIES = ["movie", "tv", "music", "other"] as const;

/** The ones TorrServer and its clients know. Others are shown as they are. */
export function categoryName(category: string): string {
  const known = CATEGORIES.find((name) => name === category);
  return known ? t()[known] : category || t().noCategory;
}

/** Those to choose from, with the present one even if nobody knows it. */
export const categoryOptions = (present: string): Array<{ value: string; label: string }> =>
  [...new Set(["", ...CATEGORIES, present])].map((value) => ({ value, label: categoryName(value) }));
