# TSR в контейнере

Образ - один статический файл без оболочки, amd64 и arm64. Сервер работает от пользователя `65532`,
пишет только в `/data`: там список торрентов и, если раздачи скачивают, папка `downloads`.

```sh
dist/build.sh             # или положите готовые файлы в target/dist
docker build -t tsr .
```

Любой флаг задаётся и переменной: `--upload-limit` - `TSR_UPLOAD_LIMIT`. В образе уже стоят
`TSR_DIR=/data`, `TSR_DOWNLOADS=/data/downloads` и `TSR_LISTEN=0.0.0.0:8090`. Без пароля на внешнем адресе сервер не запустится. Отказаться
от пароля можно только явно, флагом `--no-auth`: тогда раздачи добавит и удалит любой, кто достучится до
порта.

## Настройки

Файл `tsr.json`; ключи те же, что в веб-интерфейсе. Смонтирован только на чтение - настройки в интерфейсе
видны, но заблокированы. Смонтирован на запись - их можно менять. Заданное переменной или флагом в
интерфейсе не меняется никогда. Файл читается при запуске: после правки снаружи нужен перезапуск.
Отдельно смонтированный файл сервер переписывает на месте: если питание пропадёт посреди записи, файл может
испортиться. Держите копию или монтируйте каталог.

## Загрузки

Скачанное лежит в томе `/data`, в папке `downloads`. Чтобы оно попадало в папку машины, смонтируйте её в
`/data/downloads` и отдайте серверу: `sudo chown 65532 /srv/video`; строка для этого есть в `compose.yaml`. В
Kubernetes увеличьте `persistence.size`. Вместо папки годится S3: ключи - в секрете, `TSR_S3_SECRET_KEY:
"@/run/secrets/s3"`, остальное - в `tsr.json`; в Kubernetes секретный ключ передают через `env`.

## Docker Compose

```sh
cd deploy
(umask 077; echo 'имя:пароль' > accounts)
sudo chown 65532 accounts
docker compose up -d
```

Сервер ответит на `http://IP-машины:8090`. Чтобы менять настройки в интерфейсе, в `compose.yaml` замените
`ro` на `rw` у `tsr.json` и отдайте файл серверу: `sudo chown 65532 tsr.json`.

## Kubernetes

Чарт Helm лежит в `helm`, все значения с пояснениями - в [helm/values.yaml](helm/values.yaml).

```yaml
# values.yaml; файл с паролем не кладите в git
auth:
  accounts: "имя:пароль"
config:
  cache: 128
```

```sh
helm upgrade --install tsr deploy/helm -f values.yaml
kubectl port-forward service/tsr 8090
```

- Телевизору и плеерам нужен адрес снаружи кластера: `service.type: LoadBalancer` или Gateway API.
- Настройки из `config` доступны только на чтение. Чтобы менять их в интерфейсе, задайте `config: null`: файл
  будет на томе, `/data/config.json`.
- Память считается от `config.cache`: запрос - кэш и ещё 32 МиБ, предел - кэш и ещё 128 МиБ. При
  `config: null` задайте `resources` сами.
- Реплика одна: две не могут делить `/data`.
- `helm uninstall` не удаляет том с раздачами: `kubectl delete pvc tsr`.

Маршрут к готовому Gateway, нужен Gateway API 1.2 или новее:

```yaml
httpRoute:
  enabled: true
  parentRefs:
    - name: my-gateway
      sectionName: https
  hostnames: [tsr.example.com]
```
