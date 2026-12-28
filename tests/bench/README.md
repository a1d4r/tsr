# Стенд

Сравнивает TSR (`new`) с TorrServer (`ts`) в отдельном сетевом пространстве: раздающие, трекер и
плеер - программа `btbench`, каждый байт сверяется с исходным файлом. Нужны Go, Python 3, `unshare`
и около 2 ГБ места.

```sh
sh setup.sh WORK путь/к/TorrServer        # один раз
cp .../release/tsr WORK/bin/
python3 hang.py --work WORK               # перемотки, паузы, рваные блоки: зависания и неверные байты
python3 run.py --work WORK --target ts,new --scenarios swarm-paced --runs 5 --out x.jsonl
python3 summary.py x.jsonl                # CPU, память, время первого байта
sh baseline.sh WORK x.jsonl               # полный набор замеров
```

Числа сравнимы только внутри одного запуска, где программы чередуются. Во время замера на машине не
должно быть другой нагрузки.
