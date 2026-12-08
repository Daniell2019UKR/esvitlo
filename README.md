# єСвітло 3.1.0

Графіки відключень електроенергії, пошук черги за адресою, [HTTP API](docs/api.md) і сповіщення для Telegram та Android. Сервер, збирач і служба сповіщень працюють на Rust. У Telegram доступні кольорові картки, текстові інтервали та погодинна шкала. Зображення генеруються у PNG.

Попередня версія на Node.js доступна у гілці [legacy](https://github.com/Daniell2019UKR/esvitlo/tree/legacy).

## Запуск

```sh
mkdir -p data/snapshots
export ESVITLO_UID=$(id -u) ESVITLO_GID=$(id -g)
docker compose up -d --build
curl -fsS http://127.0.0.1:3000/health
```

Збирач опитує джерела раз на три хвилини і зберігає останні підтверджені графіки в `data/snapshots`. Вебсервер читає цей каталог. Якщо офіційне джерело не відповідає, збирач використовує [регіональне дзеркало](https://github.com/retro20201/svitlo-mirror) та доступні резервні джерела. Після відмови ДТЕК враховується `Retry-After`.

Для офіційних сторінок ДТЕК порядок такий: основний пул, OpenVPN, PPTP, пряме з’єднання. Для основного пулу вкажіть `DTEK_PROXY_GATEWAY_URL`, шлях до ключа в контейнері `DTEK_PROXY_GATEWAY_KEY_FILE` і дозволені країни в `DTEK_PROXY_COUNTRIES` (наприклад, `UA,EU`). Для VPN використовуйте `DTEK_OPENVPN_PROXY_URL`, `DTEK_PROXY_URL` та відповідні `DTEK_OPENVPN_HEALTH_URL`, `DTEK_PROXY_HEALTH_URL`. Перевірка стану має повертати `{"healthy":true}`. Відповідь 403 або 429 призупиняє звернення до джерела на всіх маршрутах. Дзеркала й адресний пошук використовують власні HTTP-клієнти.

Основний пул чергує HTTP CONNECT, SOCKS4/4a і SOCKS5. Для змішаного пулу приберіть параметр `type` з `PROXY_FEED_URL` на шлюзі. Записи індексу з типом `HTTPS` також використовують HTTP CONNECT.

## Telegram і Firebase

Для профілю `notifications` потрібні `secrets/telegram-token`, JSON сервісного облікового запису у `secrets/firebase.json`, а також `ESVITLO_FCM_PROJECT_ID` і `ESVITLO_PUBLIC_BOT_USERNAME`. Файли секретів мають бути доступні лише користувачу контейнера. Для Firebase можна перевірити авторизацію змінною `ESVITLO_FCM_VALIDATE_ONLY=1`. У цьому режимі сервер завершується після перевірки запиту і Firebase не розсилає повідомлення.

Під час міграції з Node.js зупиніть старого відправника, дочекайтеся порожньої черги та перенесіть підписки, позицію Telegram і історію нагадувань у `data/notifications/telegram.json`. Для міграції або підготовки стану нового бота скористайтеся скриптом нижче. Перенесіть також `android-release-push.txt`, якщо файл існує. Перший знімок після запуску стає базовим станом для сповіщень.

```sh
mkdir -m 700 -p data/notifications
python3 scripts/telegram-state.py secrets/telegram-token data/notifications/telegram.json /path/to/legacy/telegram.json
docker compose --profile notifications up -d
```

Для нового бота опустіть останній аргумент скрипту. Для відкату спершу зупиніть новий відправник, щоб два екземпляри з одним токеном не читали Telegram одночасно. Стан старого бота є резервною копією на момент переходу.

## Перевірки

```sh
cargo test --locked
```

Для порівняння API з Node.js використайте [скрипт паритету](tests/parity.mjs) та локальну копію тегу `v2.6.0`.

Планові графіки можуть відрізнятися залежно від доступності джерел. Міграційна перевірка Firebase підтверджує прийом запиту сервером. Доставку на Android слід перевіряти окремо.
