use std::error::Error;
use std::process::{Command, Output};

use crate::subscription_url::parse_subscription_url;
use crate::subscriptions::Subscription;
use crate::system::command_exists;

type AppResult<T> = Result<T, Box<dyn Error>>;

// Keep the download in memory: this module must not modify XKeen files or
// the subscription baseline. Parsing and applying the response belong to
// later update stages.
const CONNECT_TIMEOUT_SECONDS: &str = "10";
const TOTAL_TIMEOUT_SECONDS: &str = "30";
const MAX_REDIRECTS: &str = "5";
const MAX_SUBSCRIPTION_BYTES: usize = 10 * 1024 * 1024;
const MAX_SUBSCRIPTION_BYTES_ARG: &str = "10485760";

/// Attempts recovery only after curl reports a dynamic-linker symbol error.
fn recover_curl_after_symbol_error(initial: &Output) -> Result<(), String> {
    let initial_details = command_output_details(initial);
    let versions = installed_curl_package_versions()?;
    let curl_version = versions.get("curl").ok_or_else(|| {
        format!("Не удалось определить установленную версию пакета curl.\n{initial_details}")
    })?;
    let libcurl_version = versions.get("libcurl").ok_or_else(|| {
        format!("Не удалось определить установленную версию пакета libcurl.\n{initial_details}")
    })?;

    if curl_version == libcurl_version {
        return Err(format!(
            "Обнаружена ошибка динамической библиотеки curl, но версии пакетов совпадают ({curl_version}). Автоматическое обновление не выполнялось.\n{initial_details}\nДиагностика:\n{}",
            collect_curl_diagnostics()
        ));
    }

    eprintln!(
        "Обнаружено расхождение версий curl ({curl_version}) и libcurl ({libcurl_version}). Обновляем пакеты по одному."
    );

    let update = Command::new("opkg").arg("update").output()
        .map_err(|error| format!("Не удалось запустить opkg update: {error}"))?;
    if !update.status.success() {
        return Err(format!(
            "Не удалось обновить списки пакетов Entware: {}\nИсходная ошибка curl: {initial_details}\nДиагностика:\n{}",
            command_output_details(&update),
            collect_curl_diagnostics()
        ));
    }

    for package in ["libcurl", "curl"] {
        eprintln!("Обновляем пакет {package}...");
        let upgrade = Command::new("opkg").args(["upgrade", package]).output()
            .map_err(|error| format!("Не удалось запустить opkg upgrade {package}: {error}"))?;
        if !upgrade.status.success() {
            eprintln!("Не удалось обновить {package}: {}", command_output_details(&upgrade));
        }

        let check = run_curl_version();
        let versions_after = installed_curl_package_versions();
        match (check, versions_after) {
            (Ok(output), Ok(versions)) => {
                let curl_works = output.status.success();
                let packages_match = curl_packages_match(&versions);
                eprintln!(
                    "Проверка после {package}: curl {}; версии curl/libcurl {}.",
                    if curl_works { "работает" } else { "не запускается" },
                    if packages_match { "совпадают" } else { "различаются" }
                );
                if curl_works && packages_match {
                    return Ok(());
                }
            }
            (check, versions) => {
                eprintln!(
                    "Не удалось проверить результат обновления {package}: curl={}; версии пакетов={}.",
                    check.map(|output| command_output_details(&output)).unwrap_or_else(|error| error.to_string()),
                    versions.err().unwrap_or_else(|| "неизвестно".to_owned())
                );
            }
        }
    }

    let final_details = run_curl_version()
        .map(|output| command_output_details(&output))
        .unwrap_or_else(|error| error.to_string());
    let final_versions = installed_curl_package_versions()
        .map(|versions| format!("curl={}, libcurl={}", versions.get("curl").map(String::as_str).unwrap_or("?"), versions.get("libcurl").map(String::as_str).unwrap_or("?")))
        .unwrap_or_else(|error| error);
    Err(format!(
        "Не удалось восстановить curl после последовательной проверки пакетов libcurl и curl.\nИсходная ошибка: {initial_details}\nПоследняя ошибка: {final_details}\nВерсии пакетов: {final_versions}\nДиагностика:\n{}",
        collect_curl_diagnostics()
    ))
}

fn curl_packages_match(versions: &std::collections::BTreeMap<String, String>) -> bool {
    matches!((versions.get("curl"), versions.get("libcurl")), (Some(curl), Some(libcurl)) if curl == libcurl)
}

fn installed_curl_package_versions() -> Result<std::collections::BTreeMap<String, String>, String> {
    let output = Command::new("opkg").arg("list-installed").output()
        .map_err(|error| format!("Не удалось получить список установленных пакетов Entware: {error}"))?;
    if !output.status.success() {
        return Err(format!("opkg list-installed завершился с ошибкой: {}", command_output_details(&output)));
    }

    let mut versions = std::collections::BTreeMap::new();
    for line in String::from_utf8_lossy(&output.stdout).lines() {
        let mut fields = line.split_whitespace();
        let Some(package) = fields.next() else { continue };
        let Some(_) = fields.next() else { continue };
        let Some(version) = fields.next() else { continue };
        if package == "curl" || package == "libcurl" {
            versions.insert(package.to_owned(), version.to_owned());
        }
    }
    Ok(versions)
}

fn is_dynamic_symbol_error(output: &Output) -> bool {
    let details = format!(
        "{}\n{}",
        String::from_utf8_lossy(&output.stderr),
        String::from_utf8_lossy(&output.stdout)
    ).to_ascii_lowercase();
    details.contains("symbol lookup error") || details.contains("undefined symbol")
}

fn run_curl_version() -> std::io::Result<Output> {
    Command::new("curl").arg("--version").output()
}

fn command_output_details(output: &Output) -> String {
    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
    let stdout = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    match (stderr.is_empty(), stdout.is_empty()) {
        (false, false) => format!("stderr: {stderr}; stdout: {stdout}"),
        (false, true) => format!("stderr: {stderr}"),
        (true, false) => format!("stdout: {stdout}"),
        (true, true) => "Утилита завершилась с ошибкой без диагностического сообщения.".to_owned(),
    }
}

fn collect_curl_diagnostics() -> String {
    const SCRIPT: &str = r#"
echo "PATH=$PATH"
echo "LD_LIBRARY_PATH=$LD_LIBRARY_PATH"
echo "curl path: $(command -v curl 2>/dev/null || echo not-found)"
echo "installed packages:"
opkg list-installed 2>/dev/null | grep -E '^(curl|libcurl) ' || true
echo "libcurl files:"
find /opt/lib /opt/usr/lib -name 'libcurl.so*' -print 2>/dev/null
"#;
    Command::new("sh")
        .args(["-c", SCRIPT])
        .output()
        .map(|output| {
            let text = String::from_utf8_lossy(&output.stdout).trim().to_owned();
            if text.is_empty() {
                "Не удалось получить сведения об окружении.".to_owned()
            } else {
                text
            }
        })
        .unwrap_or_else(|error| format!("Не удалось собрать диагностику: {error}"))
}

/// Downloads a subscription response and returns its raw bytes.
///
/// HTTP errors, transport errors, missing download tools, and empty
/// responses are reported to the caller. The response is deliberately not
/// parsed here.
pub fn download_subscription(subscription: &Subscription) -> AppResult<Vec<u8>> {
    parse_subscription_url(&subscription.url).map_err(|error| {
        format!("Некорректный URL подписки {}: {error}", subscription.id)
    })?;

    let output = if command_exists("curl") {
        let first_attempt = run_curl(&subscription.url).map_err(|error| {
            format!("Не удалось запустить curl для подписки {}: {error}", subscription.id)
        })?;
        if !first_attempt.status.success() && is_dynamic_symbol_error(&first_attempt) {
            recover_curl_after_symbol_error(&first_attempt)
                .map_err(|error| format!("Не удалось восстановить curl для подписки {}: {error}", subscription.id))?;
            run_curl(&subscription.url).map_err(|error| {
                format!("Не удалось повторно запустить curl для подписки {}: {error}", subscription.id)
            })?
        } else {
            first_attempt
        }
    } else if command_exists("wget") {
        run_wget(&subscription.url).map_err(|error| {
            format!("Не удалось запустить wget для подписки {}: {error}", subscription.id)
        })?
    } else {
        return Err("Для загрузки подписок требуется curl или wget.".into());
    };

    if !output.status.success() {
        let details = String::from_utf8_lossy(&output.stderr).trim().to_owned();
        let status = output.status;
        let message = if details.is_empty() {
            format!("Не удалось загрузить подписку {}: {status}.", subscription.id)
        } else {
            format!("Не удалось загрузить подписку {}: {details} (код процесса: {status}).", subscription.id)
        };
        return Err(message.into());
    }

    validate_response_size(output.stdout.len(), &subscription.id)?;
    if output.stdout.is_empty() {
        return Err(format!("Подписка {} вернула пустой ответ.", subscription.id).into());
    }

    Ok(output.stdout)
}

fn validate_response_size(size: usize, subscription_id: &str) -> AppResult<()> {
    if size > MAX_SUBSCRIPTION_BYTES {
        return Err(format!(
            "Подписка {subscription_id} вернула слишком большой ответ ({size} байт; предел {MAX_SUBSCRIPTION_BYTES} байт)."
        ).into());
    }
    Ok(())
}

fn run_curl(url: &str) -> std::io::Result<Output> {
    Command::new("curl")
        .args([
            "--fail",
            "--location",
            "--silent",
            "--show-error",
            "--connect-timeout",
            CONNECT_TIMEOUT_SECONDS,
            "--max-time",
            TOTAL_TIMEOUT_SECONDS,
            "--max-redirs",
            MAX_REDIRECTS,
            "--max-filesize",
            MAX_SUBSCRIPTION_BYTES_ARG,
            url,
        ])
        .output()
}

fn run_wget(url: &str) -> std::io::Result<Output> {
    Command::new("wget")
        .args([
            "--quiet",
            "--output-document=-",
            "--timeout=30",
            "--tries=1",
            "--quota=10m",
            url,
        ])
        .output()
}



#[cfg(test)]
mod curl_recovery_detection_tests {
    use super::is_dynamic_symbol_error;
    use std::process::Command;

    #[test]
    fn rejects_subscription_response_above_memory_limit() {
        assert!(super::validate_response_size(super::MAX_SUBSCRIPTION_BYTES, "sub1").is_ok());
        assert!(super::validate_response_size(super::MAX_SUBSCRIPTION_BYTES + 1, "sub1").is_err());
    }

    #[test]
    fn package_versions_must_match_after_recovery() {
        let matching = std::collections::BTreeMap::from([
            ("curl".to_owned(), "8.23.0-1".to_owned()),
            ("libcurl".to_owned(), "8.23.0-1".to_owned()),
        ]);
        assert!(super::curl_packages_match(&matching));

        let mismatched = std::collections::BTreeMap::from([
            ("curl".to_owned(), "8.23.0-1".to_owned()),
            ("libcurl".to_owned(), "8.15.0-1".to_owned()),
        ]);
        assert!(!super::curl_packages_match(&mismatched));
    }

    #[test]
    fn recognizes_only_dynamic_linker_symbol_errors() {
        let mut output = Command::new("sh").args(["-c", "echo 'curl: symbol lookup error: undefined symbol: curl_multi_notify_enable' >&2; exit 127"]).output().unwrap();
        assert!(is_dynamic_symbol_error(&output));
        output = Command::new("sh").args(["-c", "echo 'curl: (28) Operation timed out' >&2; exit 28"]).output().unwrap();
        assert!(!is_dynamic_symbol_error(&output));
        output = Command::new("sh").args(["-c", "echo 'HTTP 403 Forbidden' >&2; exit 22"]).output().unwrap();
        assert!(!is_dynamic_symbol_error(&output));
    }
}
