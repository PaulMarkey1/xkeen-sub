use std::collections::{BTreeMap, HashSet};
use std::error::Error;

use crate::{auto_update, backup, balancers, current_connection, install_config, maintenance, setup, test, update};
use crate::terminal::{command_item, error, info, menu_item, read_input, separator, title};

type AppResult<T> = Result<T, Box<dyn Error>>;
const VERSION: &str = env!("XKEEN_SUB_VERSION");

pub fn run() -> AppResult<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.is_empty() || args.as_slice() == ["help"] || args.as_slice() == ["--help"] || args.as_slice() == ["-h"] {
        return print_help();
    }
    if args.as_slice() == ["--version"] || args.as_slice() == ["-V"] {
        println!("xkeen-sub {VERSION}");
        return Ok(());
    }

    match args[0].as_str() {
        "setup" => match &args[1..] {
            [] => setup::run_menu(),
            [flag] if flag == "--help" || flag == "help" => print_setup_help(),
            _ => Err("Команда setup открывает только главное меню и не принимает действий. Используйте xkeen-sub subscriptions для управления подписками.".into()),
        },
        "subscriptions" => run_subscriptions(&args[1..]),
        "blacklist" => run_blacklist(&args[1..]),
        "backup" => {
            if args.get(1).map(String::as_str) == Some("--help") {
                backup::run_command(&["help".to_owned()])
            } else {
                backup::run_command(&args[1..])
            }
        }
        "auto-update" => {
            if args.get(1).map(String::as_str) == Some("--help") {
                print_auto_update_help()
            } else {
                auto_update::run_command(&args[1..])
            }
        }
        "node" => {
            if args.get(1).map(String::as_str) == Some("--help") {
                print_node_help()
            } else if args.get(1).map(String::as_str) == Some("tick") {
                if args.len() != 2 { return Err("node tick не принимает дополнительных параметров.".into()); }
                current_connection::tick()
            } else {
                current_connection::run_command(&args[1..])
            }
        }
        "balancers" => {
            if args.get(1).map(String::as_str) == Some("--help") {
                print_balancers_help()
            } else {
                balancers::run_command(&args[1..])
            }
        }
        "update" => run_update(&args[1..]),
        "test" => match &args[1..] {
            [] => test::run(),
            [flag] if flag == "--help" => print_test_help(),
            _ => Err("Команда test не принимает параметры. Используйте xkeen-sub test --help.".into()),
        },
        "uxs" => match &args[1..] {
            [] => maintenance::update(),
            [flag] if flag == "--help" => print_uxs_help(),
            _ => Err("Команда uxs не принимает параметры.".into()),
        },
        "reinstall" => run_reinstall(&args[1..]),
        "uninstall" => run_uninstall(&args[1..]),
        "install-check" if args.len() == 1 => install_config::run_install_config_check(),
        _ => {
            print_help()?;
            Err(format!("Неизвестная команда: {}.", args[0]).into())
        }
    }
}

fn run_subscriptions(args: &[String]) -> AppResult<()> {
    match args {
        [] => subscriptions_menu(),
        [action] if action == "--help" || action == "help" => print_subscriptions_help(),
        [action] if action == "list" => setup::list::run(),
        [action, rest @ ..] if action == "add" => {
            let (options, flags) = parse_args(rest, &["url", "name"], &["update-now"])?;
            let url = required(&options, "url")?;
            setup::add::add_from_cli(options.get("name").cloned(), url, flags.contains("update-now")).map(|_| ())
        }
        [action, rest @ ..] if action == "edit" => {
            let (options, flags) = parse_args(rest, &["id", "name", "url"], &["clear-name"])?;
            let id = required(&options, "id")?;
            let changes = usize::from(options.contains_key("name"))
                + usize::from(options.contains_key("url"))
                + usize::from(flags.contains("clear-name"));
            if changes != 1 {
                return Err("Для edit укажите ровно одно изменение: --name, --clear-name или --url.".into());
            }
            let name = if flags.contains("clear-name") { Some(None) }
                else { options.get("name").map(|value| Some(value.clone())) };
            setup::edit::edit_by_id(id, name, options.get("url").map(String::as_str))
        }
        [action, rest @ ..] if action == "delete" || action == "del" => {
            let (options, flags) = parse_args(rest, &["id"], &["yes"])?;
            if !flags.contains("yes") {
                return Err("Удаление подписки требует явного подтверждения: subscriptions delete --id subN --yes.".into());
            }
            setup::del::delete_by_id(required(&options, "id")?)
        }
        _ => Err("Неизвестное действие subscriptions. Используйте subscriptions --help.".into()),
    }
}

fn subscriptions_menu() -> AppResult<()> {
    loop {
        println!();
        title("XKEEN-SUB — ПОДПИСКИ");
        separator("────────────────────");
        menu_item("1", "Добавить подписку");
        menu_item("2", "Список подписок");
        menu_item("3", "Редактировать подписку");
        menu_item("4", "Удалить подписку");
        menu_item("0", "Назад");
        match read_input("Выберите пункт: ")?.as_str() {
            "1" => { if setup::add::run()? { return Ok(()); } }
            "2" => setup::list::run()?,
            "3" => { if setup::edit::run()? { return Ok(()); } }
            "4" => { if setup::del::run()? { return Ok(()); } }
            "0" => return Ok(()),
            _ => error("Введите цифру от 0 до 4."),
        }
    }
}

fn run_blacklist(args: &[String]) -> AppResult<()> {
    match args {
        [] => crate::blacklist::run_menu().map(|_| ()),
        [action] if action == "--help" || action == "help" => print_blacklist_help(),
        [action] if action == "list" => crate::blacklist::list_cli(),
        [action, flag, id] if action == "show" && flag == "--sub" => crate::blacklist::show_subscription_cli(id),
        [action, rest @ ..] if action == "block" || action == "unblock" => {
            let (options, flags) = parse_args(rest, &["sub", "tags"], &[])?;
            if !flags.is_empty() { return Err("Неожиданный параметр чёрного списка.".into()); }
            let tags: Vec<String> = required(&options, "tags")?.split(',')
                .map(str::trim).filter(|tag| !tag.is_empty()).map(str::to_owned).collect();
            crate::blacklist::set_tags_cli(required(&options, "sub")?, &tags, action == "block")
        }
        _ => Err("Неизвестное действие blacklist. Используйте blacklist --help.".into()),
    }
}

fn run_update(args: &[String]) -> AppResult<()> {
    match args {
        [] => update::run(None),
        [flag] if flag == "--help" => print_update_help(),
        [flag] if flag == "--all" => update::run(None),
        [id] if id.starts_with("sub") => update::run(Some(id)),
        [flag, id] if flag == "--sub" && id.starts_with("sub") => update::run(Some(id)),
        _ => Err("Использование: update [subN|--sub subN|--all].".into()),
    }
}

fn run_reinstall(args: &[String]) -> AppResult<()> {
    match args {
        [] => maintenance::reinstall(),
        [flag] if flag == "--help" => print_reinstall_help(),
        [flag, tag] if flag == "--version" => maintenance::reinstall_tag(tag),
        _ => Err("Использование: reinstall [--version TAG].".into()),
    }
}

fn run_uninstall(args: &[String]) -> AppResult<()> {
    match args {
        [] => maintenance::uninstall(),
        [flag] if flag == "--help" => print_uninstall_help(),
        _ => {
            let (options, flags) = parse_args(args, &[], &["yes", "delete-subscriptions"])?;
            if !options.is_empty() { return Err("uninstall не принимает параметры со значениями.".into()); }
            maintenance::uninstall_cli(flags.contains("delete-subscriptions"), flags.contains("yes"))
        }
    }
}

fn parse_args(
    args: &[String],
    value_options: &[&str],
    flag_options: &[&str],
) -> AppResult<(BTreeMap<String, String>, HashSet<String>)> {
    let mut values = BTreeMap::new();
    let mut flags = HashSet::new();
    let mut index = 0;
    while index < args.len() {
        let key = args[index].strip_prefix("--")
            .ok_or_else(|| format!("Ожидался параметр с --, получено: {}.", args[index]))?;
        if flag_options.contains(&key) {
            if !flags.insert(key.to_owned()) {
                return Err(format!("Параметр --{key} указан повторно.").into());
            }
            index += 1;
            continue;
        }
        if !value_options.contains(&key) {
            return Err(format!("Неизвестный параметр --{key}.").into());
        }
        if index + 1 >= args.len() || args[index + 1].starts_with("--") {
            return Err(format!("Для --{key} не указано значение.").into());
        }
        if values.insert(key.to_owned(), args[index + 1].clone()).is_some() {
            return Err(format!("Параметр --{key} указан повторно.").into());
        }
        index += 2;
    }
    Ok((values, flags))
}

fn required<'a>(options: &'a BTreeMap<String, String>, key: &str) -> AppResult<&'a str> {
    options.get(key).map(String::as_str)
        .ok_or_else(|| format!("Не указан обязательный параметр --{key}.").into())
}

fn print_help() -> AppResult<()> {
    title(&format!("XKEEN-SUB {VERSION}"));
    println!("Управление подписками и конфигурацией Xray в XKeen.");
    println!();
    separator("Основные команды");
    command_item("setup", "Только открыть главное меню");
    command_item("subscriptions", "Управление подписками");
    command_item("update [subN]", "Обновить все подписки или одну");
    command_item("blacklist", "Управление чёрным списком");
    command_item("node", "Текущий узел и ручной выбор");
    command_item("balancers", "Режим Simple / Advanced");
    command_item("auto-update", "Расписания автообновления");
    command_item("backup", "Резервные копии и восстановление");
    command_item("test", "Измерить скорость подключений");
    println!();
    separator("Управление программой");
    command_item("uxs", "Обновить программу до последнего релиза");
    command_item("reinstall --version TAG", "Установить конкретную версию");
    command_item("uninstall --yes", "Удалить программу");
    command_item("--help", "Показать эту справку");
    command_item("--version", "Показать версию программы");
    println!();
    info("Подробные параметры и примеры: xkeen-sub ИМЯ-КОМАНДЫ --help");
    Ok(())
}

fn print_setup_help() -> AppResult<()> {
    title("SETUP");
    command_item("xkeen-sub setup", "Открывает только главное меню.");
    command_item("xkeen-sub subscriptions", "Открывает управление подписками.");
    info("Действия через setup не выполняются. Для CLI используйте отдельные команды.");
    Ok(())
}

fn print_subscriptions_help() -> AppResult<()> {
    title("SUBSCRIPTIONS — ПОДПИСКИ");
    command_item("subscriptions", "Открыть меню подписок");
    command_item("subscriptions list", "Показать список");
    command_item("subscriptions add --url URL", "Добавить подписку");
    command_item("  --name NAME", "Необязательное имя");
    command_item("  --update-now", "Сразу обновить добавленную подписку");
    command_item("subscriptions edit --id sub1 --name NAME", "Изменить имя");
    command_item("subscriptions edit --id sub1 --clear-name", "Убрать имя");
    command_item("subscriptions edit --id sub1 --url URL", "Изменить ссылку");
    command_item("subscriptions delete --id sub1 --yes", "Удалить подписку");
    println!();
    info("Пример:");
    println!("xkeen-sub subscriptions add --url 'https://example.com/sub' --name Home");
    Ok(())
}

fn print_blacklist_help() -> AppResult<()> {
    title("BLACKLIST — ЧЁРНЫЙ СПИСОК");
    command_item("blacklist", "Открыть меню");
    command_item("blacklist list", "Показать все заблокированные подключения");
    command_item("blacklist show --sub sub1", "Показать все подключения подписки и их статус");
    command_item("blacklist block --sub sub1 --tags TAG1,TAG2", "Заблокировать подключения");
    command_item("blacklist unblock --sub sub1 --tags TAG1,TAG2", "Разблокировать подключения");
    println!();
    info("В --tags указываются исходные Tag из baseline, через запятую.");
    println!("xkeen-sub blacklist block --sub sub1 --tags 'node-1,node-2'");
    Ok(())
}

fn print_node_help() -> AppResult<()> {
    title("NODE — ТЕКУЩИЙ УЗЕЛ");
    command_item("node", "Открыть меню");
    command_item("node status", "Показать текущий узел и состояние");
    command_item("node select --tag TAG", "Принудительно выбрать подключение");
    command_item("node reset", "Вернуться к автоматическому выбору");
    command_item("node timeout --seconds N", "Задать время ручного выбора");
    command_item("node timeout --until-restart", "До перезагрузки Xray или обновления");
    println!();
    info("Пример: xkeen-sub node select --tag 'sub1--node-1'");
    Ok(())
}

fn print_balancers_help() -> AppResult<()> {
    title("BALANCERS — БАЛАНСИРОВКА");
    command_item("balancers", "Открыть меню");
    command_item("balancers show", "Показать текущий режим");
    command_item("balancers simple --yes", "Переключить в Simple");
    command_item("balancers advanced --yes", "Переключить в Advanced");
    info("Переключение заменяет правила routing и требует явного --yes.");
    Ok(())
}

fn print_auto_update_help() -> AppResult<()> {
    title("AUTO-UPDATE — РАСПИСАНИЯ");
    command_item("auto-update", "Открыть меню");
    command_item("auto-update list", "Список расписаний");
    command_item("auto-update log", "Журнал автообновления");
    command_item("auto-update add --target all --daily 07:30", "Ежедневное расписание");
    command_item("auto-update add --target sub1 --interval 1,0,0 --first 08:00", "Интервал: дни,часы,минуты");
    command_item("auto-update add --target all --calendar 2 --time 07:30 --date 2026-12-10", "Календарный интервал");
    command_item("auto-update edit --id 1 --target all --daily 07:30", "Изменить расписание и его цель");
    command_item("auto-update enable --id 1", "Включить расписание");
    command_item("auto-update disable --id 1", "Выключить расписание");
    command_item("auto-update delete --id 1", "Удалить расписание");
    println!();
    info("Для календарного интервала доступны --offset-hours N и --offset-minutes N.");
    Ok(())
}

fn print_update_help() -> AppResult<()> {
    title("UPDATE — ОБНОВЛЕНИЕ ПОДПИСОК");
    command_item("update", "Обновить все подписки");
    command_item("update sub2", "Обновить только sub2");
    command_item("update --sub sub2", "То же действие с именованным параметром");
    command_item("update --all", "Обновить все подписки");
    Ok(())
}

fn print_test_help() -> AppResult<()> {
    title("TEST — ПРОВЕРКА ПОДКЛЮЧЕНИЙ");
    command_item("test", "Проверить скорость всех рабочих подключений");
    info("Тест использует текущий 04_outbounds и не меняет рабочие файлы.");
    Ok(())
}

fn print_uxs_help() -> AppResult<()> {
    title("UXS — ОБНОВЛЕНИЕ ПРОГРАММЫ");
    command_item("uxs", "Проверить GitHub и установить последний релиз, если он новее");
    Ok(())
}

fn print_reinstall_help() -> AppResult<()> {
    title("REINSTALL — ПЕРЕУСТАНОВКА");
    command_item("reinstall", "Открыть выбор доступных версий");
    command_item("reinstall --version v0.3.10", "Установить конкретный тег релиза");
    Ok(())
}

fn print_uninstall_help() -> AppResult<()> {
    title("UNINSTALL — УДАЛЕНИЕ");
    command_item("uninstall", "Открыть интерактивное удаление");
    command_item("uninstall --yes", "Удалить программу, сохранив подписки");
    command_item("uninstall --yes --delete-subscriptions", "Удалить также sub.json");
    Ok(())
}

#[cfg(test)]
mod cli_argument_tests {
    use super::parse_args;

    #[test]
    fn parses_value_options_and_boolean_flags() {
        let args = ["--url", "https://example.com/sub", "--name", "Home", "--update-now"]
            .iter().map(|value| value.to_string()).collect::<Vec<_>>();
        let (values, flags) = parse_args(&args, &["url", "name"], &["update-now"]).unwrap();
        assert_eq!(values.get("url").map(String::as_str), Some("https://example.com/sub"));
        assert_eq!(values.get("name").map(String::as_str), Some("Home"));
        assert!(flags.contains("update-now"));
    }

    #[test]
    fn rejects_unknown_options() {
        let args = ["--url", "https://example.com/sub", "--force"]
            .iter().map(|value| value.to_string()).collect::<Vec<_>>();
        assert!(parse_args(&args, &["url"], &[]).is_err());
    }

    #[test]
    fn rejects_missing_values() {
        let args = ["--url"].iter().map(|value| value.to_string()).collect::<Vec<_>>();
        assert!(parse_args(&args, &["url"], &[]).is_err());
    }

    #[test]
    fn rejects_repeated_options_and_flags() {
        let values = ["--id", "sub1", "--id", "sub2"]
            .iter().map(|value| value.to_string()).collect::<Vec<_>>();
        assert!(parse_args(&values, &["id"], &[]).is_err());
        let flags = ["--yes", "--yes"].iter().map(|value| value.to_string()).collect::<Vec<_>>();
        assert!(parse_args(&flags, &[], &["yes"]).is_err());
    }
}

