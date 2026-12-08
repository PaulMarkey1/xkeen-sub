use std::error::Error;

use crate::subscriptions::{load_subscriptions, save_subscriptions};
use crate::terminal::{error, info, menu_item, read_input, success, title};

type AppResult<T> = Result<T, Box<dyn Error>>;

pub fn run() -> AppResult<bool> {
    loop {
        let mut store = load_subscriptions()?;

        if store.subscriptions.is_empty() {
            title("XKEEN-SUB — РЕДАКТИРОВАНИЕ ПОДПИСОК");
            info("Подписок пока нет. Сначала добавьте подписку.");
            return Ok(false);
        }

        println!();
        title("XKEEN-SUB — ВЫБОР ПОДПИСКИ");
        for (index, subscription) in store.subscriptions.iter().enumerate() {
            menu_item(&(index + 1).to_string(), &subscription.prefix);
        }

        let return_number = store.subscriptions.len() + 1;
        menu_item(&return_number.to_string(), "Вернуться");
        menu_item("0", "Выход");

        let choice = read_input("Введите номер подписки для редактирования: ")?;
        if choice == "0" {
            return Ok(true);
        }
        if choice == return_number.to_string() {
            return Ok(false);
        }

        let index = match choice.parse::<usize>() {
            Ok(number) if number > 0 && number <= store.subscriptions.len() => number - 1,
            _ => {
                error("Некорректный номер подписки.");
                continue;
            }
        };

        loop {
            let subscription = &store.subscriptions[index];
            println!();
            title("XKEEN-SUB — РЕДАКТИРОВАНИЕ ПОДПИСКИ");
            info(&subscription.prefix);
            menu_item("1", "Изменить название");
            menu_item("2", "Изменить ссылку");
            menu_item("3", "Вернуться");
            menu_item("0", "Выход");

            match read_input("Выберите пункт: ")?.as_str() {
                "1" => {
                    let value = read_input(
                        "Введите новое название (пустая строка — убрать название): ",
                    )?;
                    let name = if value.trim().is_empty() {
                        None
                    } else {
                        Some(value.trim().to_owned())
                    };
                    let new_prefix = make_prefix(
                        &store.subscriptions[index].id,
                        name.as_deref(),
                    );

                    println!();
                    title("ПОДТВЕРДИТЬ ПЕРЕИМЕНОВАНИЕ?");
                    info(&format!("Текущее имя: {}", store.subscriptions[index].prefix));
                    info(&format!("Новое имя: {new_prefix}"));
                    menu_item("1", "Да, переименовать");
                    menu_item("2", "Нет, отменить");
                    menu_item("3", "Вернуться");

                    match read_input("Выберите действие: ")?.as_str() {
                        "1" => {
                            crate::subscription_rename::rename_subscription(
                                &mut store,
                                index,
                                name,
                            )?;
                            success("Переименование завершено.");
                        }
                        "2" => info("Переименование отменено."),
                        "3" => break,
                        "0" => return Ok(true),
                        _ => error("Неизвестный пункт. Переименование отменено."),
                    }
                }
                "2" => {
                    let url = loop {
                        let value = read_input("Введите новый URL подписки: ")?;
                        match validate_url(value.trim()) {
                            Ok(url) => break url,
                            Err(message) => error(&format!("Ссылка не подошла: {message}. Проверьте адрес и попробуйте ещё раз.")),
                        }
                    };

                    let id = store.subscriptions[index].id.clone();
                    edit_by_id(&id, None, Some(&url))?;
                    store = load_subscriptions()?;
                }
                "3" => break,
                "0" => return Ok(true),
                _ => error("Неизвестный пункт. Введите 1, 2, 3 или 0."),
            }
        }
    }
}

fn make_prefix(id: &str, name: Option<&str>) -> String {
    match name {
        Some(name) => format!("{id}--{name}--"),
        None => format!("{id}--"),
    }
}

fn validate_url(value: &str) -> Result<String, &'static str> {
    let parsed = url::Url::parse(value).map_err(|_| "не удалось разобрать адрес")?;
    match parsed.scheme() {
        "http" | "https" => {}
        _ => return Err("разрешены только схемы HTTP и HTTPS"),
    }
    if parsed.host().is_none() {
        return Err("в адресе отсутствует host");
    }
    Ok(parsed.to_string())
}

#[cfg(test)]
mod tests {
    use super::{make_prefix, validate_url};

    #[test]
    fn prefix_includes_name_when_present() {
        assert_eq!(make_prefix("sub2", Some("Germany")), "sub2--Germany--");
    }

    #[test]
    fn prefix_omits_name_when_absent() {
        assert_eq!(make_prefix("sub2", None), "sub2--");
    }

    #[test]
    fn accepts_http_and_https_urls() {
        assert_eq!(
            validate_url("https://example.com/sub").unwrap(),
            "https://example.com/sub"
        );
        assert_eq!(
            validate_url("http://example.com/sub").unwrap(),
            "http://example.com/sub"
        );
    }

    #[test]
    fn rejects_unsupported_url_scheme() {
        assert!(validate_url("ftp://example.com/sub").is_err());
    }

    #[test]
    fn rejects_url_without_host() {
        assert!(validate_url("https://").is_err());
    }
}

/// Changes exactly one subscription field without prompting.
pub fn edit_by_id(id: &str, name: Option<Option<String>>, url: Option<&str>) -> AppResult<()> {
    if name.is_some() == url.is_some() {
        return Err("Укажите ровно один параметр: --name, --clear-name или --url.".into());
    }
    let mut store = load_subscriptions()?;
    let index = store.subscriptions.iter().position(|item| item.id == id)
        .ok_or_else(|| format!("Подписка {id} не найдена."))?;

    if let Some(name) = name {
        let name = name.map(|value| value.trim().to_owned()).filter(|value| !value.is_empty());
        crate::subscription_rename::rename_subscription(&mut store, index, name)?;
        success(&format!("Имя подписки {id} изменено."));
    } else if let Some(value) = url {
        let _lock = crate::update_lock::FileLock::acquire("/opt/var/run/xkeen-sub-update.lock")?
            .ok_or("Сейчас выполняется обновление или другая операция с конфигурацией. Повторите изменение позже.")?;
        store = load_subscriptions()?;
        let index = store.subscriptions.iter().position(|item| item.id == id)
            .ok_or_else(|| format!("Подписка {id} больше не существует."))?;
        let normalized = crate::subscription_url::normalize_subscription_url(value.trim())
            .map_err(|reason| format!("Некорректная ссылка подписки: {}", reason.add_prompt_message()))?;
        if store.subscriptions.iter().enumerate().any(|(other_index, item)| {
            other_index != index
                && crate::subscription_url::normalize_subscription_url(item.url.trim())
                    .map(|existing| existing == normalized).unwrap_or(false)
        }) {
            return Err("Такая ссылка уже используется другой подпиской.".into());
        }
        store.subscriptions[index].url = normalized;
        save_subscriptions(&store)?;
        success(&format!("Ссылка подписки {id} изменена."));
    }
    Ok(())
}
