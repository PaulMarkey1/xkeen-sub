use std::error::Error;
use std::process::{Command, Output};
use std::os::unix::process::ExitStatusExt;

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

/// Verifies that the selected download utility can start and load its runtime libraries.
///
/// This check runs once before subscription processing, so a broken curl
/// installation is reported before attempting each individual download.
pub(crate) fn check_download_tool() -> AppResult<()> {
    if command_exists("curl") {
        let output = run_curl_version();
        if output.status.success() {
            return Ok(());
        }

        eprintln!(
            "curl не прошёл проверку запуска. Пробуем восстановить curl/libcurl по очереди."
        );
        let initial_error = command_output_details(&output);

        // Refresh package indexes once, then upgrade the runtime library and
        // executable separately. Never run a blanket "opkg upgrade".
        let update = Command::new("opkg").arg("update").output()
            .map_err(|error| format!("Не удалось запустить opkg update для восстановления curl: {error}"))?;
        if !update.status.success() {
            return Err(format!(
                "curl не запускается: {initial_error}\nНе удалось обновить списки Entware (opkg update): {}\nДиагностика:\n{}",
                command_output_details(&update),
                collect_curl_diagnostics()
            ).into());
        }

        for package in ["libcurl", "curl"] {
            eprintln!("Проверяем обновление пакета {package}...");
            let upgrade = Command::new("opkg").args(["upgrade", package]).output()
                .map_err(|error| format!("Не удалось запустить opkg upgrade {package}: {error}"))?;

            if !upgrade.status.success() {
                eprintln!(
                    "Не удалось обновить {package}: {}. Проверяем curl и продолжаем восстановление.",
                    command_output_details(&upgrade)
                );
            }

            let check = run_curl_version();
            if check.status.success() {
                eprintln!("curl восстановлен после проверки пакета {package}.");
                return Ok(());
            }
        }

        let final_error = run_curl_version();
        return Err(format!(
            "Не удалось восстановить curl последовательным обновлением libcurl и curl.\nПервоначальная ошибка: {initial_error}\nПоследняя ошибка: {}\nДиагностика окружения:\n{}",
            command_output_details(&final_error),
            collect_curl_diagnostics()
        ).into());
    }

    if command_exists("wget") {
        let output = Command::new("wget").arg("--version").output()
            .map_err(|error| format!("Не удалось запустить wget для предварительной проверки: {error}"))?;
        if output.status.success() {
            return Ok(());
        }
        return Err(format!(
            "Обнаружен wget, но он не проходит проверку запуска (wget --version, код {}). {}",
            output.status,
            command_output_details(&output)
        ).into());
    }

    Err("Для загрузки подписок требуется curl или wget.".into())
}

fn run_curl_version() -> Output {
    Command::new("curl")
        .arg("--version")
        .output()
        .unwrap_or_else(|error| Output {
            status: std::process::ExitStatus::from_raw(127 << 8),
            stdout: Vec::new(),
            stderr: format!("Не удалось запустить curl: {error}").into_bytes(),
        })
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
        run_curl(&subscription.url).map_err(|error| {
            format!("Не удалось запустить curl для подписки {}: {error}", subscription.id)
        })?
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

    if output.stdout.is_empty() {
        return Err(format!("Подписка {} вернула пустой ответ.", subscription.id).into());
    }

    Ok(output.stdout)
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
            url,
        ])
        .output()
}


