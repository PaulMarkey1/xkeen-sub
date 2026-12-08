use std::error::Error;
use crate::subscription_identity::{number_from_id, SubscriptionIdentity};
use crate::subscription_url::normalize_subscription_url;
use crate::subscriptions::{load_subscriptions, save_subscriptions, Subscription};
use crate::terminal::{error, info, menu_item, read_input, success, title, warning};
use crate::update;

type AppResult<T> = Result<T, Box<dyn Error>>;

pub fn run() -> AppResult<bool> {
    let name = loop {
        title("ДОБАВЛЕНИЕ ПОДПИСКИ");
        info("Сначала можно задать имя подписки. Его будет видно в списке.");
        menu_item("1", "Да");
        menu_item("2", "Нет");
        menu_item("0", "Назад");
        menu_item("9", "Выход");
        match read_input("Выберите пункт: ")?.as_str() {
            "1" => {
                let value = read_input("Введите название для подписки: ")?;
                let trimmed = value.trim();
                if trimmed.is_empty() {
                    error("Имя не может быть пустым. Если имя не нужно, выберите «Нет».");
                    continue;
                }
                break Some(trimmed.to_owned());
            }
            "2" => break None,
            "0" => return Ok(false),
            "9" => return Ok(true),
            _ => error("Неизвестный пункт. Введите 1, 2 или 0."),
        }
    };

    let mut subscriptions = load_subscriptions()?;
    let url = loop {
        let value = read_input("Введите URL подписки (0 — отмена): ")?;
        if value.trim() == "0" {
            info("Добавление подписки отменено.");
            return Ok(false);
        }
        match normalize_subscription_url(value.trim()) {
            Ok(valid_url) => {
                let already_exists = subscriptions.subscriptions.iter().any(|subscription| {
                    normalize_subscription_url(subscription.url.trim())
                        .map(|existing_url| existing_url == valid_url)
                        .unwrap_or(false)
                });
                if already_exists {
                    error("Такая подписка уже есть в списке. Введите другой URL или 0 для отмены.");
                    continue;
                }
                break valid_url;
            },
            Err(reason) => error(&format!(
                "Ссылка не подошла: {}. Проверьте адрес и попробуйте ещё раз.",
                reason.add_prompt_message()
            )),
        }
    };

    let next_number = subscriptions.subscriptions.iter()
        .filter_map(|subscription| number_from_id(&subscription.id))
        .max()
        .unwrap_or(0)
        .checked_add(1)
        .and_then(|number| usize::try_from(number).ok())
        .ok_or("Не удалось определить следующий номер подписки.")?;

    let identity = SubscriptionIdentity::from_number(
        next_number,
        name.as_deref(),
    );

    subscriptions.subscriptions.push(Subscription {
        id: identity.id.clone(),
        name,
        url,
        prefix: identity.prefix,
    });

    save_subscriptions(&subscriptions)?;
    success("Готово! Подписка добавлена.");

    let update_now = loop {
        title("ОБНОВИТЬ НОВУЮ ПОДПИСКУ?");
        menu_item("1", "Да, обновить только что добавленную подписку");
        menu_item("2", "Нет, обновить позже");
        match read_input("Выберите пункт: ")?.as_str() {
            "1" => break true,
            "2" => break false,
            _ => error("Неизвестный пункт. Введите 1 или 2."),
        }
    };

    if update_now {
        update::run(Some(&identity.id))?;
    } else {
        warning(&format!(
            "Подписка сохранена, но ещё не обновлена. Запустите «xkeen-sub update {}» вручную или дождитесь автоматического обновления.",
            identity.id
        ));
    }

    Ok(false)
}

/// Adds a subscription without prompting. Used by the command-line interface.
pub fn add_from_cli(name: Option<String>, url: &str, update_now: bool) -> AppResult<()> {
    let name = name.map(|value| value.trim().to_owned()).filter(|value| !value.is_empty());
    let url = normalize_subscription_url(url.trim())
        .map_err(|reason| format!("Некорректная ссылка подписки: {}", reason.add_prompt_message()))?;
    let mut store = load_subscriptions()?;
    if store.subscriptions.iter().any(|item| {
        normalize_subscription_url(item.url.trim()).map(|existing| existing == url).unwrap_or(false)
    }) {
        return Err("Такая подписка уже есть в списке.".into());
    }
    let next = store.subscriptions.iter()
        .filter_map(|item| number_from_id(&item.id))
        .max().unwrap_or(0)
        .checked_add(1)
        .and_then(|value| usize::try_from(value).ok())
        .ok_or("Не удалось определить следующий номер подписки.")?;
    let identity = SubscriptionIdentity::from_number(next, name.as_deref());
    let id = identity.id.clone();
    store.subscriptions.push(Subscription { id: id.clone(), name, url, prefix: identity.prefix });
    save_subscriptions(&store)?;
    success(&format!("Подписка {id} добавлена."));
    if update_now {
        update::run(Some(&id))?;
    }
    Ok(())
}
