# TSR

Потоковый торрент-сервер: качает раздачу кусками в оперативную память и сразу отдаёт видео по
HTTP. Аналог TorrServer с упором на малый расход процессора и памяти. Клиенты: Lampa, TorrServe,
VLC, PotPlayer. Платформы: Linux x86_64 и ARM64.

Проект в начале пути. Уже работает: видео из файла `.torrent` с пиров по TCP и HTTP-трекеров,
перемотка, несколько плееров сразу. Ещё нет магнитов, DHT, uTP, шифрования, раздачи, паролей и
остального API TorrServer.

## Сборка

Нужны `clang` и `rustup`; нужную версию Rust он поставит сам.

```sh
cargo build --release --locked --target x86_64-unknown-linux-musl
cargo build --release --locked --target aarch64-unknown-linux-musl
```

Получится один статический файл `target/<платформа>/release/tsr`.

## Запуск

```sh
./tsr --listen 127.0.0.1:8090 --cache 64
curl -F file=@film.torrent http://127.0.0.1:8090/torrent/upload
vlc 'http://127.0.0.1:8090/stream/film.mkv?link=ХЕШ&index=1&play'
```

`ХЕШ` и номера файлов (`index`, с единицы) есть в ответе на загрузку. Все флаги: `./tsr --help`.

- `--cache` - предел памяти под видео в МиБ, общий для всех раздач. Один кусок раздачи обязан
  поместиться целиком, иначе она не добавится. При кусках по 16 МиБ и больше стоит дать 128: запас
  впереди плеера меряется целыми кусками.
- Паролей пока нет, поэтому сервер по умолчанию отвечает только этой машине. Чтобы открыть его
  домашней сети, нужны внешний адрес в `--listen` и явное согласие `--no-auth`.

## Проверки

```sh
cargo fmt --check
cargo clippy --all-targets --locked -- -D warnings
cargo test --locked
cargo deny check
```

Фаззинг разборщиков: `libs/wire/fuzz/run.sh 60` (нужны `cargo-fuzz` и nightly). Стенд для сравнения с TorrServer - в `tests/bench`.

## Лицензия

GPL-3.0-or-later. Происхождение заимствованного кода - в `NOTICE`.
