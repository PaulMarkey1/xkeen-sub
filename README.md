# xkeen-sub

CLI-утилита для управления подписками Xray в XKeen на роутерах Keenetic с Entware.

## Возможности

- Добавление, просмотр, редактирование и удаление подписок.
- Загрузка и разбор подписок в форматах Xray JSON, Base64 и URI-ссылок.
- Ограничение размера ответа подписки — 10 МБ, чтобы защитить память роутера от чрезмерно больших загрузок.
- Поддерживаемые протоколы URI: VLESS, VMess, Trojan, Shadowsocks и Hysteria2.
- Обновление конфигураций Xray с проверкой итоговой конфигурации, резервным копированием и автоматическим откатом при ошибке.
- Управление резервными копиями.
- Отдельное меню чёрного списка: выбор подписки, блокировка/разблокировка отдельных подключений и просмотр всех действующих блокировок.
- Просмотр текущего узла, ручное переключение через RoutingService API и автоматический возврат к выбору балансировщика.
- Меню выбора режима балансировки с переключением между простым и продвинутым режимами; пользовательский режим определяется по действующей конфигурации.
- Автоматическое обновление всех подписок или выбранной подписки по расписанию (через cron Entware).
- Обновление, переустановка и удаление самой программы.

Проект находится в разработке. Перед использованием на рабочем роутере рекомендуется проверить работу на своей конфигурации.

## Установка

Требуются Entware, установленный XKeen, Xray и доступ к интернету. Перед загрузкой программы установщик проверяет пакетный менеджер Entware и наличие `curl`, `ca-bundle` и службы cron. Недостающие пакеты (`curl`, `ca-bundle`, `cron`) устанавливаются автоматически вместе с их зависимостями; используется штатный пакет Entware `cron` (Vixie cron), а при проверке службы поддерживаются демоны `cron` и `crond`. Остальные пакеты Entware не обновляются. Для установки пакетов необходима рабочая команда `wget`, которую использует `opkg`. Если Entware или сам пакетный менеджер не работают, установщик покажет причину и остановится, не заменяя текущую версию программы. Установщик определяет архитектуру Entware и загружает подходящую сборку. До замены программы он также проверяет конфигурацию Xray: при наличии пользовательских балансировщиков предложит заменить их на `xkeen-sub-balancer` и перенаправить существующие правила `balancerTag`; пользовательские правила `outboundTag` не меняются. Если настройки Observatory отличаются от шаблона проекта, установщик отдельно предложит их заменить. Отказ от замены оставляет соответствующие настройки без изменений. Перед сохранением принятых изменений создаются резервные копии, а полный набор конфигураций проверяется через `xray run -test`; при ошибке активные файлы не изменяются. Если роутер был выключен и пропустил время запуска более чем на час, пропущенный запуск будет пропущен; расписание сохранит исходную привязку.

После публикации релиза выполните на роутере по SSH:

```sh
opkg update
sh -c "$(curl -fsSL https://raw.githubusercontent.com/PaulMarkey1/xkeen-sub/main/install.sh)"
```

Поддерживаемые архитектуры: `aarch64`, `mipsel`, `mips`.

Последние версии и файлы для скачивания: [GitHub Releases](https://github.com/PaulMarkey1/xkeen-sub/releases).

## Команды

```sh
# Главное меню: только меню, без выполнения действий
xkeen-sub setup

# Подписки
xkeen-sub subscriptions
xkeen-sub subscriptions list
xkeen-sub subscriptions add --url 'https://example.com/sub' --name Home
xkeen-sub subscriptions add --url 'https://example.com/sub' --update-now
xkeen-sub subscriptions edit --id sub1 --name Travel
xkeen-sub subscriptions edit --id sub1 --clear-name
xkeen-sub subscriptions edit --id sub1 --url 'https://example.com/new'
xkeen-sub subscriptions delete --id sub1 --yes

# Обновление подписок
xkeen-sub update
xkeen-sub update sub2

# Чёрный список: в --tags указываются исходные Tag из baseline
xkeen-sub blacklist list
xkeen-sub blacklist show --sub sub1
xkeen-sub blacklist block --sub sub1 --tags 'node-1,node-2'
xkeen-sub blacklist unblock --sub sub1 --tags 'node-1'

# Текущий узел
xkeen-sub node status
xkeen-sub node select --tag 'sub1--node-1'
xkeen-sub node timeout --seconds 3600
xkeen-sub node timeout --until-restart
xkeen-sub node reset

# Режим балансировки. --yes обязателен, так как заменяются правила routing
xkeen-sub balancers show
xkeen-sub balancers simple --yes
xkeen-sub balancers advanced --yes

# Автоматическое обновление
xkeen-sub auto-update list
xkeen-sub auto-update add --target all --daily 07:30
xkeen-sub auto-update add --target sub1 --interval 1,0,0 --first 08:00
xkeen-sub auto-update add --target all --calendar 2 --time 07:30 --date 2026-12-10
xkeen-sub auto-update enable --id 1
xkeen-sub auto-update disable --id 1
xkeen-sub auto-update delete --id 1
xkeen-sub auto-update log

# Резервные копии
xkeen-sub backup
xkeen-sub backup user-backup --yes
xkeen-sub backup limit 10
xkeen-sub backup mode auto
xkeen-sub backup mode unlimited
xkeen-sub backup list
xkeen-sub backup list '08-12-2026--backup1'
xkeen-sub backup show '08-12-2026--backup1'
xkeen-sub backup log '08-12-2026--backup1'
xkeen-sub backup files '08-12-2026--backup1'
xkeen-sub backup restore '08-12-2026--backup1' --yes
xkeen-sub backup delete '08-12-2026--backup1' --yes
xkeen-sub backup clear --yes

# Проверка подключений и обслуживание программы
xkeen-sub test
xkeen-sub uxs
xkeen-sub reinstall --version v0.3.10
xkeen-sub uninstall --yes
xkeen-sub uninstall --yes --delete-subscriptions
```

Каждая команда поддерживает собственную справку:

```sh
xkeen-sub setup --help
xkeen-sub subscriptions --help
xkeen-sub blacklist --help
xkeen-sub node --help
xkeen-sub balancers --help
xkeen-sub auto-update --help
xkeen-sub backup --help
xkeen-sub update --help
xkeen-sub test --help
xkeen-sub uxs --help
xkeen-sub reinstall --help
xkeen-sub uninstall --help
```

Правила CLI:
- `xkeen-sub setup` только открывает главное меню.
- `subscriptions`, `blacklist`, `node`, `balancers`, `auto-update` и `backup` без действия открывают соответствующее меню.
- Если действие указано, все обязательные параметры передаются через командную строку. Неполная команда завершается сообщением об ошибке, а не задаёт неожиданные интерактивные вопросы.
- Удаление подписки требует `--yes`; переключение режима балансировки требует `--yes`; удаление программы требует `--yes`.
- `xkeen-sub` или `xkeen-sub --help` показывает краткую справку. Подробные параметры и примеры находятся в справке конкретной команды.

## Данные

Файлы программы хранятся в `/opt/etc/xkeen-sub/`.

- `sub.json` — список подписок.
- `baseline/` — исходные данные подписок.
- `backup/` — резервные копии и журналы операций.
- `old-user-outbound.json` — архив пользовательских подключений.
- `auto-update.json` — расписания автоматического обновления.
- `blacklist.json` — чёрный список подключений, привязанный к ID подписки и исходному Tag.
- `node.json` — настройка длительности принудительного выбора подключения.
- `node-state.json` — временное состояние принудительного подключения; удаляется после возврата к автоматическому выбору.

Исполняемый файл: `/opt/sbin/xkeen-sub`.
