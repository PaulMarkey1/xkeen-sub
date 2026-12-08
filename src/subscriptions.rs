use serde::{Deserialize, Serialize};
use std::error::Error;
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;

pub(crate) const SUBSCRIPTIONS_FILE: &str = "/opt/etc/xkeen-sub/sub.json";

#[derive(Debug, Serialize, Deserialize, Default, Clone)]
pub struct SubscriptionStore {
    #[serde(default)]
    pub subscriptions: Vec<Subscription>,
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct Subscription {
    pub id: String,
    pub name: Option<String>,
    pub url: String,
    pub prefix: String,
}

pub fn load_subscriptions() -> Result<SubscriptionStore, Box<dyn Error>> {
    load_store(Path::new(SUBSCRIPTIONS_FILE))
}

fn load_store(path: &Path) -> Result<SubscriptionStore, Box<dyn Error>> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_symlink() => {
            return Err(format!("Файл подписок не должен быть символической ссылкой: {}", path.display()).into());
        }
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(SubscriptionStore::default());
        }
        Err(error) => return Err(error.into()),
    }
    let content = fs::read_to_string(path)?;
    Ok(serde_json::from_str(&content)?)
}

pub fn save_subscriptions(store: &SubscriptionStore) -> Result<(), Box<dyn Error>> {
    save_store(Path::new(SUBSCRIPTIONS_FILE), store)
}

fn save_store(path: &Path, store: &SubscriptionStore) -> Result<(), Box<dyn Error>> {
    let parent = path.parent().ok_or("Не удалось определить каталог файла подписок.")?;
    fs::create_dir_all(parent)?;
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_symlink() => {
            return Err(format!("Отказ от записи: файл подписок является символической ссылкой: {}", path.display()).into());
        }
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }

    let content = format!("{}\n", serde_json::to_string_pretty(store)?);
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_nanos();
    let file_name = path.file_name().and_then(|name| name.to_str())
        .ok_or("Некорректное имя файла подписок.")?;
    let temporary = parent.join(format!(".{file_name}.tmp.{}.{nonce}", std::process::id()));

    let result = (|| -> Result<(), Box<dyn Error>> {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&temporary)?;
        file.write_all(content.as_bytes())?;
        file.sync_all()?;
        fs::rename(&temporary, path)?;
        File::open(parent)?.sync_all()?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::{load_store, save_store, Subscription, SubscriptionStore};
    use std::fs;
    use std::path::PathBuf;

    fn temporary_path(label: &str) -> PathBuf {
        std::env::temp_dir().join(format!(
            "xkeen-sub-{label}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
        ))
    }

    #[test]
    fn subscription_store_is_saved_atomically_and_reloaded() {
        let path = temporary_path("subscriptions");
        let store = SubscriptionStore {
            subscriptions: vec![Subscription {
                id: "sub1".to_owned(),
                name: Some("main".to_owned()),
                url: "https://example.com/sub".to_owned(),
                prefix: "node".to_owned(),
            }],
        };
        save_store(&path, &store).unwrap();
        let loaded = load_store(&path).unwrap();
        assert_eq!(loaded.subscriptions.len(), 1);
        assert_eq!(loaded.subscriptions[0].id, "sub1");
        assert_eq!(loaded.subscriptions[0].name.as_deref(), Some("main"));
        let _ = fs::remove_file(path);
    }

    #[test]
    #[cfg(unix)]
    fn subscription_store_refuses_symlink_targets() {
        use std::os::unix::fs::symlink;
        let target = temporary_path("subscriptions-target");
        let link = temporary_path("subscriptions-link");
        fs::write(&target, "{}").unwrap();
        symlink(&target, &link).unwrap();
        assert!(save_store(&link, &SubscriptionStore::default()).is_err());
        assert!(load_store(&link).is_err());
        let _ = fs::remove_file(link);
        let _ = fs::remove_file(target);
    }
}
