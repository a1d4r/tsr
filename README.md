# TSR

Потоковый торрент-сервер: качает раздачу кусками в оперативную память и сразу отдаёт видео по
HTTP. Аналог TorrServer с упором на малый расход процессора и памяти. Клиенты: Lampa, TorrServe,
VLC, PotPlayer. Платформы: Linux x86_64 и ARM64.

Проект в начале пути: сервер ещё не отдаёт видео.

## Сборка

Нужен `rustup`; нужную версию Rust он поставит сам.

```sh
cargo build --release --locked --target x86_64-unknown-linux-musl
cargo build --release --locked --target aarch64-unknown-linux-musl
```

Получится один статический файл `target/<платформа>/release/tsr`.

## Запуск

```sh
./tsr
```

Пока печатает только свою версию.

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
